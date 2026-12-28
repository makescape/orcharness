//! What the agent sends during a turn: its requests to orcharness, its `session/update`
//! notifications, and the answer to `session/prompt` that ends the turn.
use super::{err, AcpEngine, Waiting};
use crate::check::{self, Stray};
use crate::client::{self, Plan};
use crate::mcp::TOOL_NAME;
use crate::rpc::{self, Incoming};
use orcharness_kernel_core::engine::{DeltaKind, EngineError, EngineStep};
use orcharness_kernel_core::usage::TokenUsage;
use serde_json::{json, Value};

const METHOD_NOT_FOUND: i64 = -32601;
/// How many times in a turn an agent of the machine is told to go on through the kernel.
const REMINDERS: u32 = 3;

/// The closed list of `session/update`s that show the model writing new content, and so extend
/// the turn timeout ([`orcharness_kernel_core::engine::turn_deadline`]): a text chunk of its answer
/// or of its reasoning that is not empty. Only for this session's running prompt (the caller's
/// `provider`); an update names the session, not the prompt, so a late one of the previous
/// prompt cannot be told apart: the ceiling bounds that. Everything else extends nothing: tool
/// calls (their ids can repeat) and their progress, usage, mode, command and plan updates,
/// requests, another session's updates, and any notification not listed here.
pub(crate) fn model_activity(update: &Value) -> bool {
    matches!(
        update["sessionUpdate"].as_str(),
        Some("agent_message_chunk" | "agent_thought_chunk")
    ) && update["content"]["type"] == "text"
        && update["content"]["text"]
            .as_str()
            .is_some_and(|text| !text.is_empty())
}

impl AcpEngine {
    /// A fatal error stops the agent: a session that broke a rule does not go on.
    pub(super) fn handle_or_stop(&mut self, incoming: Incoming) -> Result<(), EngineError> {
        self.handle(incoming)
            .inspect_err(|error| self.stop(&error.0, false))
    }

    fn handle(&mut self, incoming: Incoming) -> Result<(), EngineError> {
        match incoming {
            Incoming::Call(call) => {
                if self.deadline.is_none() {
                    call.fail("no turn is running");
                } else if self.waiting.is_some() {
                    self.backlog.push_back(Incoming::Call(call));
                } else if self.config.agent.id == crate::opencode::OPENCODE.id
                    && call.name == crate::mcp::READ_TEXT
                {
                    let read = self
                        .cwd
                        .as_deref()
                        .ok_or_else(|| "working folder not set".to_owned())
                        .and_then(|root| client::read_tool(&call.arguments, root));
                    match read {
                        Ok(code) => {
                            if let Some(id) = call.arguments["_orcharnessCallId"]
                                .as_str()
                                .filter(|id| !id.is_empty() && id.len() <= 512)
                            {
                                self.tracker.served_call(id);
                            } else {
                                self.tracker.served();
                            }
                            self.queue_tool(
                                TOOL_NAME.into(),
                                json!({ "code": code }),
                                Waiting::ReadText(call),
                            );
                        }
                        Err(error) => call.fail(&error),
                    }
                } else if self.config.capabilities.offers(&call.name) {
                    self.tracker.served();
                    self.queue_tool(
                        call.name.clone(),
                        call.arguments.clone(),
                        Waiting::Call(call),
                    );
                } else {
                    let name = call.name.clone();
                    call.fail(&format!("unknown tool {name}"));
                }
                Ok(())
            }
            Incoming::Line(message) => self.message(message),
            Incoming::Closed(reason) => Err(EngineError(reason)),
        }
    }

    fn queue_tool(&mut self, name: String, input: Value, waiting: Waiting) {
        self.prompt_accepted = true;
        self.flush();
        let id = self.tool_id();
        self.steps
            .push_back(EngineStep::UseTool { id, name, input });
        self.waiting = Some(waiting);
    }

    fn message(&mut self, message: Value) -> Result<(), EngineError> {
        if rpc::is_response(&message) {
            if self.prompt.is_some() && self.prompt.as_ref() == message.get("id") {
                let ended = message["result"]["stopReason"] == "cancelled";
                match std::mem::take(&mut self.strayed) {
                    Stray::Cut => return self.remind(&message),
                    Stray::Refused if ended => return self.remind(&message),
                    _ => {}
                }
                self.end_turn(&message);
            }
            return Ok(());
        }
        let method = message["method"].as_str().unwrap_or_default().to_owned();
        if self.is_grok() {
            if let Some(own) = crate::grok::strayed(&method, &message["params"]) {
                return Err(EngineError(own));
            }
        }
        let Some(id) = message.get("id").cloned() else {
            if method == "session/update" {
                let params = &message["params"];
                let provider = self.prompt.is_some()
                    && self
                        .session
                        .as_ref()
                        .is_some_and(|s| params["sessionId"] == s.id);
                return self.update(&params["update"], provider);
            }
            return Ok(());
        };
        let params = &message["params"];
        if method == "session/request_permission" {
            self.prompt_accepted = true;
            let (answer, chosen) = match self.config.agent.found {
                Some(_) => {
                    let (answer, chosen, allowed) = check::permission_of_machine(params);
                    // Some end their turn on a refusal: it goes on (`remind`).
                    let more = self.reminders < REMINDERS;
                    if !allowed && more && self.strayed == Stray::No {
                        self.strayed = Stray::Refused;
                    }
                    (answer, chosen)
                }
                None => check::permission_answer(params),
            };
            self.process()?.respond(&id, answer).map_err(err)?;
            let call = &params["toolCall"];
            self.steps.push_back(EngineStep::Event {
                kind: self.kind("permission"),
                payload: json!({
                    "toolCallId": call["toolCallId"], "title": call["title"],
                    "kind": call["kind"], "answer": chosen,
                }),
            });
            return Ok(());
        }
        if !client::handles(&method) {
            let text = format!("{method} not supported by orcharness");
            return self
                .process()?
                .respond_error(&id, METHOD_NOT_FOUND, &text)
                .map_err(err);
        }
        if self.deadline.is_none() {
            return self
                .process()?
                .respond_error(&id, client::FAILED, "no turn is running")
                .map_err(err);
        }
        if self.waiting.is_some() {
            self.backlog.push_back(Incoming::Line(message));
            return Ok(());
        }
        let root = self.cwd.clone().unwrap_or_default();
        match client::plan(&method, params, &root, &mut self.terminals) {
            Plan::Cell { code, op } => {
                self.tracker.served();
                self.queue_tool(
                    TOOL_NAME.into(),
                    json!({ "code": code }),
                    Waiting::Client { id, op },
                );
                Ok(())
            }
            Plan::Answer(answer) => self.process()?.respond(&id, answer).map_err(err),
            Plan::Refuse(code, text) => {
                self.process()?.respond_error(&id, code, &text).map_err(err)
            }
        }
    }

    fn update(&mut self, update: &Value, provider: bool) -> Result<(), EngineError> {
        // Before the match, which may mark the acceptance: the deadline the update was waited
        // for, which an expired one must not revive.
        let waited_for = self
            .turn_deadline()
            .filter(|_| provider && model_activity(update));
        let text = || update["content"]["text"].as_str().unwrap_or_default();
        match update["sessionUpdate"].as_str().unwrap_or_default() {
            "agent_message_chunk" if update["content"]["type"] == "text" => {
                let id = update["messageId"].as_str();
                if id.is_some() && id != self.message_id.as_deref() {
                    self.flush_text();
                    self.message_id = id.map(str::to_owned);
                }
                self.prompt_accepted |= provider && update["content"]["text"].is_string();
                self.text.push_str(text());
                self.steps.push_back(EngineStep::Delta {
                    kind: DeltaKind::Text,
                    text: text().to_owned(),
                });
            }
            "agent_thought_chunk" if update["content"]["type"] == "text" => {
                self.prompt_accepted |= provider && update["content"]["text"].is_string();
                self.thought.push_str(text());
                self.steps.push_back(EngineStep::Delta {
                    kind: DeltaKind::Reasoning,
                    text: text().to_owned(),
                });
            }
            kind @ ("tool_call" | "tool_call_update") => {
                self.flush();
                if kind == "tool_call" {
                    self.steps.push_back(EngineStep::Event {
                        kind: self.kind("tool"),
                        payload: json!({
                            "toolCallId": update["toolCallId"], "title": update["title"],
                            "kind": update["kind"], "name": update["name"],
                        }),
                    });
                }
                if let Err(own) = self.tracker.update(update) {
                    self.stray(own)?;
                }
                self.prompt_accepted |= provider && update["toolCallId"].is_string();
            }
            "usage_update" => {
                self.context = Some(json!({
                    "measured": true, "used": update["used"], "size": update["size"],
                    "cost": update["cost"],
                }));
                if let Some(usd) = usd_cost(&update["cost"]).filter(|_| provider) {
                    // The session's cost only rises: a total that went down (the agent's own
                    // accounting) lowers nothing. The turn costs what it rose by since the
                    // turn started, whatever the order of its reports (10, 11, 10: 1).
                    let session = self.session_cost.map_or(usd, |s| s.max(usd));
                    self.session_cost = Some(session);
                    self.turn_cost = Some((session - self.turn_cost_from).max(0.0));
                }
            }
            "current_mode_update" => {
                if let (Some(session), Some(mode)) =
                    (self.session.as_mut(), update["currentModeId"].as_str())
                {
                    session.mode = Some(mode.to_owned());
                }
            }
            // Plans, commands, options and notices change nothing orcharness runs.
            _ => {}
        }
        // Read after the match, which marks the acceptance this update may bring.
        if let Some(deadline) = waited_for.filter(|_| self.prompt_accepted) {
            if let Some(at) =
                orcharness_kernel_core::engine::live_activity(deadline, std::time::Instant::now())
            {
                self.last_activity = Some(at);
            }
        }
        Ok(())
    }

    /// The agent did without the kernel. The arguments that keep a validated one from it did
    /// not hold: its session stops. One of the machine has no such promise, but the engine
    /// sandbox, where that tool ran: its prompt is cut.
    fn stray(&mut self, own: String) -> Result<(), EngineError> {
        if self.config.agent.found.is_none() || self.reminders == REMINDERS {
            return Err(EngineError(own));
        }
        if self.strayed == Stray::Cut {
            return Ok(());
        }
        self.strayed = Stray::Cut;
        self.steps.push_back(EngineStep::Event {
            kind: self.kind("own_tool"),
            // The session goes on this time.
            payload: json!({ "reason": own.trim_end_matches(": session stopped") }),
        });
        let session = self.session.as_ref().map(|session| session.id.clone());
        self.process()?
            .notify("session/cancel", json!({ "sessionId": session }))
            .map_err(err)
    }

    /// The cut prompt ended: its tokens count, and another one goes on with the turn.
    fn remind(&mut self, message: &Value) -> Result<(), EngineError> {
        self.reminders += 1;
        self.flush();
        if let Some(usage) = usage_of(&message["result"]) {
            let model = self.session.as_ref().and_then(|s| s.model.active());
            self.cut_tokens
                .add(&turn_tokens(usage, model.map(str::to_owned)));
            self.cut_tokens.model = model.map(str::to_owned);
            self.steps
                .push_back(EngineStep::Usage(vec![self.cut_tokens.clone()]));
        }
        let session = self.session.as_ref().map(|session| session.id.clone());
        let text = format!(
            "Your own tools are refused here: nothing they did counts. Go on with the task using \
             only `{TOOL_NAME}` of the MCP server `{}`, which reads the project and runs commands.",
            crate::MCP_SERVER
        );
        let params = json!({ "sessionId": session, "prompt": [{ "type": "text", "text": text }] });
        let id = self.process()?.start_request("session/prompt", params);
        self.prompt = Some(id.map_err(err)?);
        self.tracker.clear();
        Ok(())
    }

    /// The answer to `session/prompt`: what was written, the usage, then `Done`.
    fn end_turn(&mut self, message: &Value) {
        self.prompt = None;
        self.deadline = None;
        self.flush();
        let result = match rpc::answer("session/prompt", message) {
            Ok(result) => result,
            Err(error) => {
                let mut text = error.to_string();
                self.refusal = orcharness_kernel_core::refusal::classify_text(&text);
                if self.config.agent.id == "opencode"
                    && message["error"]["data"]["errorName"] == "provider.free-limit"
                {
                    text.push_str(
                        " OpenCode Console can also return this error when no compatible read \
                         tool is available. The same model may still work in OpenCode directly.",
                    );
                }
                self.failed = Some(text);
                return;
            }
        };
        let reason = result["stopReason"].as_str().unwrap_or("end_turn");
        if result["stopReason"].is_string() {
            self.prompt_accepted = true;
        }
        if reason == "refusal" {
            self.steps.push_back(EngineStep::Event {
                kind: self.kind("refusal"),
                payload: json!({ "stopReason": reason }),
            });
        }
        let model = self
            .session
            .as_ref()
            .and_then(|s| s.model.active())
            .map(str::to_owned);
        let usage = match usage_of(&result) {
            Some(usage) => {
                let mut tokens = turn_tokens(usage, model);
                tokens.add(&self.cut_tokens);
                tokens.cost_usd = self.turn_cost;
                self.steps.push_back(EngineStep::Usage(vec![tokens]));
                json!({ "measured": true, "stopReason": reason, "usage": usage })
            }
            None => {
                // A cost without tokens still counts against the budget in dollars.
                if let Some(usd) = self.turn_cost.filter(|usd| *usd > 0.0) {
                    self.steps.push_back(EngineStep::Usage(vec![TokenUsage {
                        model,
                        cost_usd: Some(usd),
                        ..TokenUsage::default()
                    }]));
                }
                json!({ "measured": false, "stopReason": reason })
            }
        };
        // The session's cost as the budget knows it: where a session loaded again counts from.
        let mut usage = usage;
        if let Some(usd) = self.session_cost {
            usage["sessionUsd"] = json!(usd);
        }
        self.steps.push_back(EngineStep::Event {
            kind: self.kind("usage"),
            payload: usage,
        });
        // Grok says beside ACP what its last request held.
        let held = result["_meta"]["totalTokens"].as_u64();
        let window = self.session.as_ref().and_then(|s| s.model.window());
        let told = held.zip(window).filter(|_| self.is_grok());
        let context = self.context.take().unwrap_or_else(|| match told {
            Some((used, size)) => json!({ "measured": true, "used": used, "size": size }),
            None => json!({ "measured": false }),
        });
        self.steps.push_back(EngineStep::Event {
            kind: self.kind("context"),
            payload: context,
        });
        self.steps.push_back(EngineStep::Done);
    }

    /// The reasoning, then the text written so far, before what follows them.
    fn flush(&mut self) {
        let thought = std::mem::take(&mut self.thought);
        if !thought.trim().is_empty() {
            self.steps.push_back(EngineStep::Event {
                kind: self.kind("reasoning"),
                payload: json!({ "text": thought }),
            });
        }
        self.flush_text();
    }

    fn flush_text(&mut self) {
        let text = std::mem::take(&mut self.text);
        if !text.trim().is_empty() {
            self.steps.push_back(EngineStep::Say { text });
        }
    }
}

/// `usage_update.cost` (`{ "amount", "currency" }`) when it is in US dollars: the only
/// currency the budget counts. Any other, or an amount that is not a positive number, is
/// no cost: the price table counts the tokens then.
pub(crate) fn usd_cost(cost: &Value) -> Option<f64> {
    (cost["currency"].as_str()?.eq_ignore_ascii_case("USD"))
        .then(|| cost["amount"].as_f64())
        .flatten()
        .filter(|usd| usd.is_finite() && *usd >= 0.0)
}

/// The usage of an answer to `session/prompt`: `usage`, or where some agents put it (Grok).
fn usage_of(result: &Value) -> Option<&Value> {
    [&result["usage"], &result["_meta"]["usage"]]
        .into_iter()
        .find(|usage| usage.is_object())
}

/// The `usage` of an ACP turn, for the budget. ACP does not say whether its input
/// includes what was read from the cache, nor its output the reasoning: its total tells,
/// else both are counted apart, the larger reading, rather than too little.
pub(crate) fn turn_tokens(usage: &Value, model: Option<String>) -> TokenUsage {
    let field = |key: &str| usage.get(key).and_then(Value::as_u64).unwrap_or(0);
    let (input, output) = (field("inputTokens"), field("outputTokens"));
    let cached = field("cachedReadTokens") + field("cachedWriteTokens");
    if cached > 0 && field("totalTokens") == input + output {
        return TokenUsage {
            model,
            input: input.saturating_sub(cached),
            cache_read: field("cachedReadTokens"),
            cache_write: 0,
            cache_write_long: field("cachedWriteTokens"),
            output,
            cost_usd: None,
        };
    }
    TokenUsage {
        model,
        input: field("inputTokens"),
        cache_read: field("cachedReadTokens"),
        cache_write: 0,
        cache_write_long: field("cachedWriteTokens"),
        output: field("outputTokens") + field("thoughtTokens"),
        cost_usd: None,
    }
}

#[cfg(test)]
mod usage_tests {
    use super::*;

    #[test]
    fn a_turn_counts_every_kind_of_token_the_agent_reports() {
        let usage = json!({
            "totalTokens": 30, "inputTokens": 10, "outputTokens": 5, "thoughtTokens": 3,
            "cachedReadTokens": 8, "cachedWriteTokens": 4,
        });
        let tokens = turn_tokens(&usage, Some("anthropic/claude-opus-5-5".into()));
        assert_eq!(tokens.total(), 30);
        assert_eq!((tokens.output, tokens.cache_write_long), (8, 4));
        assert_eq!(turn_tokens(&json!({}), None).total(), 0);
        // One whose input holds what came from the cache, and that says so elsewhere.
        let result = json!({ "_meta": { "usage": {
            "totalTokens": 98, "inputTokens": 90, "outputTokens": 8, "cachedReadTokens": 80,
        } } });
        let tokens = turn_tokens(usage_of(&result).unwrap(), None);
        assert_eq!((tokens.input, tokens.total()), (10, 98));
    }

    #[test]
    fn only_a_cost_in_us_dollars_is_a_cost() {
        assert_eq!(
            usd_cost(&json!({ "amount": 0.42, "currency": "USD" })),
            Some(0.42)
        );
        assert_eq!(
            usd_cost(&json!({ "amount": 0.42, "currency": "EUR" })),
            None
        );
        assert_eq!(usd_cost(&json!({ "amount": -1, "currency": "USD" })), None);
        assert_eq!(usd_cost(&json!({ "currency": "USD" })), None);
        assert_eq!(usd_cost(&Value::Null), None);
    }
}
