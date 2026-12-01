//! What a native agent sends during a turn: its permission requests, its `session/update`
//! notifications, and the answer to `session/prompt` that ends the turn.
use super::{err, permission, NativeAcpEngine};
use crate::engine::turn::{model_activity, turn_tokens};
use crate::rpc::{self, Incoming};
use serde_json::{json, Value};
use termorcharness_core::engine::{DeltaKind, EngineError, EngineStep};

const METHOD_NOT_FOUND: i64 = -32601;
const REFUSED: i64 = -32000;

impl NativeAcpEngine {
    /// A fatal error stops the agent: a session that broke a rule does not go on.
    pub(super) fn handle_or_stop(&mut self, incoming: Incoming) -> Result<(), EngineError> {
        self.handle(incoming)
            .inspect_err(|error| self.stop(&error.0, false))
    }

    fn handle(&mut self, incoming: Incoming) -> Result<(), EngineError> {
        match incoming {
            Incoming::Line(message) => self.message(message),
            Incoming::Closed(reason) => Err(EngineError(reason)),
            // No MCP server is handed to a native agent.
            Incoming::Call(call) => {
                call.fail("no MCP server for a native agent");
                Ok(())
            }
        }
    }

    fn message(&mut self, message: Value) -> Result<(), EngineError> {
        if rpc::is_response(&message) {
            if self.prompt.is_some() && self.prompt.as_ref() == message.get("id") {
                self.end_turn(&message);
            }
            return Ok(());
        }
        let method = message["method"].as_str().unwrap_or_default().to_owned();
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
        if method != "session/request_permission" {
            // It was told it has neither files nor terminals of termorcharness's.
            let text = format!("{method} not supported by termorcharness");
            return self
                .process()?
                .respond_error(&id, METHOD_NOT_FOUND, &text)
                .map_err(err);
        }
        if self.waiting.is_some() {
            self.backlog.push_back(message);
            return Ok(());
        }
        let params = &message["params"];
        let session = self.session.as_ref().map(|s| s.id.clone());
        match permission::read(&id, params, session.as_deref(), self.prompt.is_some()) {
            Ok(pending) => {
                self.prompt_accepted = true;
                self.flush();
                let tool = self.tool_id();
                self.steps.push_back(EngineStep::NativePermission {
                    id: tool,
                    name: format!("{}.{}", self.config.agent.id, pending.kind),
                    input: permission::card_input(params),
                    exit: permission::may_leave(&pending.kind),
                });
                self.waiting = Some(pending);
                Ok(())
            }
            Err(refused) => {
                let process = self.process()?;
                match &refused.answer {
                    Some(answer) => process.respond(&id, answer.clone()),
                    None => process.respond_error(&id, REFUSED, refused.reason),
                }
                .map_err(err)?;
                self.steps.push_back(EngineStep::Event {
                    kind: self.kind("permission"),
                    payload: json!({
                        "toolCallId": params["toolCall"]["toolCallId"],
                        "kind": params["toolCall"]["kind"],
                        "answer": "refused", "reason": refused.reason,
                    }),
                });
                Ok(())
            }
        }
    }

    fn update(&mut self, update: &Value, provider: bool) -> Result<(), EngineError> {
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
            "tool_call" | "tool_call_update" => {
                self.flush();
                self.prompt_accepted |= provider && update["toolCallId"].is_string();
                if let Some((payload, tool)) = self.calls.update(update).map_err(EngineError)? {
                    self.steps.push_back(EngineStep::NativeTool {
                        kind: self.kind("tool"),
                        payload,
                        tool,
                    });
                }
            }
            // Usage, modes, plans, commands and notices change nothing termorcharness holds.
            _ => {}
        }
        if let Some(deadline) = waited_for.filter(|_| self.prompt_accepted) {
            if let Some(at) =
                termorcharness_core::engine::live_activity(deadline, std::time::Instant::now())
            {
                self.last_activity = Some(at);
            }
        }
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
                let text = error.to_string();
                self.refusal = termorcharness_core::refusal::classify_text(&text);
                self.failed = Some(with_login_hint(self.config.agent.name, text));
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
        let usage = match result.get("usage").filter(|u| u.is_object()) {
            Some(usage) => {
                let model = self.session.as_ref().and_then(|s| s.model.clone());
                let tokens = turn_tokens(usage, model.or_else(|| self.config.model.clone()));
                self.steps.push_back(EngineStep::Usage(vec![tokens]));
                json!({ "measured": true, "stopReason": reason, "usage": usage })
            }
            None => json!({ "measured": false, "stopReason": reason }),
        };
        self.steps.push_back(EngineStep::Event {
            kind: self.kind("usage"),
            payload: usage,
        });
        self.steps.push_back(EngineStep::Done);
    }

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

/// A failed prompt that reads like a missing sign-in says how to sign in, in French. The
/// sign-in happens in the agent itself: termorcharness never handles its credentials.
fn with_login_hint(agent: &str, text: String) -> String {
    let lower = text.to_lowercase();
    let login = [
        "auth",
        "login",
        "log in",
        "sign in",
        "signed in",
        "credential",
    ]
    .iter()
    .any(|word| lower.contains(word));
    if login {
        format!(
            "{text}\n{agent} ne semble pas connecté : lancez-le une fois dans un terminal pour vous \
             connecter, puis réessayez."
        )
    } else {
        text
    }
}

#[cfg(test)]
mod tests {
    use super::with_login_hint;

    #[test]
    fn a_missing_sign_in_says_where_to_sign_in() {
        let text = with_login_hint(
            "Antigravity",
            "session/prompt : Authentication required".into(),
        );
        assert!(
            text.contains("lancez-le une fois dans un terminal"),
            "{text}"
        );
        let other = with_login_hint("Antigravity", "session/prompt : overloaded".into());
        assert_eq!(other, "session/prompt : overloaded");
    }
}
