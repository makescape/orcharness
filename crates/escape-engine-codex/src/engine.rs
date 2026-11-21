//! `Engine` over a Codex app-server thread. The model sees one tool,
//! `run_code`, declared as a dynamic tool; each call becomes a harness
//! `UseTool` and its result is sent back as the dynamic tool response.
//! Any other approval Codex asks for is declined: fail closed. In escape mode
//! the Codex version must be the one chosen (`CodexConfig::accepted_versions`) and
//! the tool list sent to the model is checked (`tools`) before any tool call is
//! honored, on every thread, whether its version was validated or not.
use super::client::{AppServer, Message};
use super::tools::ToolSet;
use super::{auth, CodexConfig, Mode, CODEX_VERSION};
use escape_core::engine::{
    compose_instructions, DeltaKind, Engine, EngineError, EngineStep, ModelChoice, StoppedUsage,
    ToolResult,
};
use escape_core::permissions::PermissionMode;
use escape_core::usage::{self, TokenUsage, FAST_SUFFIX};
use serde_json::{json, Value};
use std::path::PathBuf;
use std::time::{Duration, Instant};

pub const TOOL_NAME: &str = "run_code";

pub use escape_core::engine::{
    render_result, Capabilities, INSTRUCTIONS, NATIVE_INSTRUCTIONS, TOOL_DESCRIPTION,
};

pub fn tool_spec(capabilities: Capabilities) -> Value {
    json!({
        "type": "function",
        "name": TOOL_NAME,
        "description": capabilities.tool_description(),
        "inputSchema": escape_core::engine::tool_input_schema(),
    })
}

/// `dynamicTools` of an escape thread.
fn tool_specs(capabilities: Capabilities) -> Value {
    let mut tools = vec![tool_spec(capabilities)];
    // `delegate`, then the worker tools, as the task has them.
    for tool in capabilities.tools() {
        tools.push(json!({
            "type": "function",
            "name": tool.name,
            "description": tool.description,
            "inputSchema": tool.input_schema,
        }));
    }
    Value::Array(tools)
}

/// `thread/start` of a task. In escape mode the instructions are escape's, then the
/// project rules exactly as escape read them, which Codex no longer reads itself
/// (`project_doc_max_bytes=0`): the same block Claude Code gets.
fn thread_start_params(config: &CodexConfig, cwd: &std::path::Path) -> Value {
    let note = config.extra_instructions.as_deref();
    let mut params = match config.mode {
        Mode::Escape => json!({
            "cwd": cwd,
            "ephemeral": true,
            "approvalPolicy": "untrusted",
            "sandbox": "read-only",
            "environments": [],
            "dynamicTools": tool_specs(config.capabilities),
            "developerInstructions": compose_instructions(
                &config.capabilities.instructions(),
                config.rules.as_deref(),
                note,
            ),
            "serviceName": "escape-harness",
        }),
        // Native Codex reads the project's AGENTS.md itself, as shipped.
        Mode::Native => json!({
            "cwd": cwd,
            "ephemeral": true,
            "approvalPolicy": "never",
            "sandbox": "workspace-write",
            "developerInstructions": compose_instructions(NATIVE_INSTRUCTIONS, None, note),
            "serviceName": "escape-harness",
        }),
    };
    // Escape mode needs the raw `additional_tools` item to check the tool list.
    if config.trace || config.mode == Mode::Escape {
        params["experimentalRawEvents"] = json!(true);
    }
    if let Some(model) = &config.model {
        params["model"] = json!(model);
    }
    params
}

pub struct CodexEngine {
    runtime: bool,
    runtime_path: Option<PathBuf>,
    config: CodexConfig,
    server: AppServer,
    cwd: Option<PathBuf>,
    turn_timeout: Duration,
    thread_id: Option<String>,
    turn_id: Option<String>,
    turn_completed: bool,
    deadline: Option<Instant>,
    /// Server request waiting for the harness' tool result.
    pending_call: Option<Value>,
    /// Tool list of the thread, once checked (escape mode).
    tools: Option<ToolSet>,
    /// Sent with the next `turn/start`.
    turn_model: ModelChoice,
    /// Model of the thread, as `thread/start` answered it: a collaboration mode names one.
    thread_model: Option<String>,
    plan: bool,
    /// The tokens of the running turn, for the task's budget.
    turn_tokens: Vec<TokenUsage>,
    /// Absolute watermark of the active Codex thread, shared by live and
    /// trailing reports. The harness turn counters reset independently.
    thread_tokens: TokenUsage,
    absolute_token_usage: bool,
    last_request_tokens: Option<u64>,
    /// A step to give before reading the server again.
    queued: Option<EngineStep>,
    pub account: auth::Account,
    /// Announced by app-server in `initialize`.
    pub version: Option<String>,
}

fn err(error: impl std::fmt::Display) -> EngineError {
    EngineError(error.to_string())
}

impl CodexEngine {
    /// Connects and refuses to go on without a ChatGPT sign-in. Call `set_cwd`
    /// with the task worktree before the first turn. Without escape's sandbox
    /// nothing is spawned, not even `codex debug models`.
    pub fn connect(config: CodexConfig, turn_timeout: Duration) -> Result<Self, EngineError> {
        Self::connect_until(config, turn_timeout, None)
    }

    pub fn connect_until(
        config: CodexConfig,
        turn_timeout: Duration,
        deadline: Option<escape_core::harness::AgentDeadline>,
    ) -> Result<Self, EngineError> {
        escape_sandbox::require().map_err(err)?;
        let (mut server, version) = config.connect_versioned_until(deadline).map_err(err)?;
        if config.mode == Mode::Escape && !config.accepts(version.as_deref()) {
            return Err(EngineError(format!(
                "Codex {} n'est pas une version qu'escape fait tourner ({}) : installer la \
                 version {CODEX_VERSION} depuis escape, ou valider la nouvelle avec le test de contrat",
                version.as_deref().unwrap_or("de version inconnue"),
                config.accepted_versions.join(", ")
            )));
        }
        let account = auth::account(&mut server).map_err(err)?;
        if account.kind.is_none() && account.requires_openai_auth {
            return Err(EngineError(
                "aucun compte ChatGPT connecté : se connecter dans Forfait et usage, ou lancer `escape-harness login`".into(),
            ));
        }
        Ok(Self {
            runtime: false,
            runtime_path: None,
            config,
            server,
            turn_model: ModelChoice::default(),
            thread_model: None,
            plan: false,
            turn_tokens: Vec::new(),
            thread_tokens: TokenUsage::default(),
            absolute_token_usage: false,
            last_request_tokens: None,
            queued: None,
            cwd: None,
            turn_timeout,
            thread_id: None,
            turn_id: None,
            turn_completed: false,
            deadline: None,
            pending_call: None,
            tools: None,
            account,
            version,
        })
    }

    /// Working directory of the Codex thread: the task worktree. Fixed once the thread exists.
    pub fn set_cwd(&mut self, cwd: PathBuf) {
        if self.thread_id.is_none() {
            self.cwd = Some(cwd);
        }
    }

    pub fn thread_id(&self) -> Option<&str> {
        self.thread_id.as_deref()
    }

    fn ensure_thread(&mut self) -> Result<String, EngineError> {
        if let Some(id) = &self.thread_id {
            return Ok(id.clone());
        }
        let cwd = self
            .cwd
            .clone()
            .ok_or_else(|| EngineError("dossier de travail non défini (set_cwd)".into()))?;
        let mut params = thread_start_params(&self.config, &cwd);
        if self.runtime {
            params["config"] = json!({"model_auto_compact_token_limit":i64::MAX});
        }
        let result = self
            .server
            .request("thread/start", params, self.config.request_timeout)
            .map_err(err)?;
        let id = result
            .pointer("/thread/id")
            .and_then(Value::as_str)
            .ok_or_else(|| EngineError(format!("thread/start sans id : {result}")))?
            .to_owned();
        self.thread_model = result
            .get("model")
            .and_then(Value::as_str)
            .map(str::to_owned);
        self.runtime_path = result
            .pointer("/thread/path")
            .and_then(Value::as_str)
            .map(PathBuf::from);
        self.thread_id = Some(id.clone());
        self.thread_tokens = TokenUsage::default();
        self.absolute_token_usage = false;
        Ok(id)
    }

    fn interrupt(&mut self) {
        if let (Some(thread), Some(turn)) = (self.thread_id.clone(), self.turn_id.clone()) {
            let _ = self.server.request(
                "turn/interrupt",
                json!({ "threadId": thread, "turnId": turn }),
                Duration::from_secs(10),
            );
        }
    }

    fn usage_for_turn(&self, params: &Value) -> bool {
        self.turn_id.is_some()
            && params
                .get("turnId")
                .and_then(Value::as_str)
                .is_none_or(|id| Some(id) == self.turn_id.as_deref())
            && params
                .get("threadId")
                .and_then(Value::as_str)
                .is_none_or(|id| Some(id) == self.thread_id.as_deref())
    }

    fn account_token_usage(&mut self, params: &Value) -> bool {
        let model = self.turn_model_name();
        let last = params
            .pointer("/tokenUsage/last")
            .filter(|usage| usage.is_object())
            .map(|usage| request_tokens(usage, model.clone()));
        let delta = if let Some(total) = params
            .pointer("/tokenUsage/total")
            .filter(|usage| usage.is_object())
        {
            let total = request_tokens(total, model);
            let delta = total.since(&self.thread_tokens);
            self.absolute_token_usage = true;
            // The notification can repeat when only rate limits change, and
            // older notifications may already be queued during interruption.
            // Keep each counter's high watermark across turns.
            self.thread_tokens.add(&delta);
            delta
        } else {
            // Older/synthetic streams may only supply a per-request increment.
            // Once the absolute stream is seen, ignore reports without it.
            let Some(last) = last.as_ref().filter(|_| !self.absolute_token_usage) else {
                return false;
            };
            self.thread_tokens.add(last);
            last.clone()
        };
        if delta.total() == 0 {
            return false;
        }
        self.last_request_tokens = last.as_ref().map(TokenUsage::total);
        usage::add_to(&mut self.turn_tokens, &delta);
        true
    }

    /// Answers a Codex server request that is not our tool: always a refusal.
    fn decline(
        &mut self,
        id: &Value,
        method: &str,
        params: &Value,
    ) -> Result<Option<EngineStep>, EngineError> {
        let answer = match method {
            "item/commandExecution/requestApproval" | "item/fileChange/requestApproval" => {
                Some(json!({ "decision": "decline" }))
            }
            "execCommandApproval" | "applyPatchApproval" => Some(json!({ "decision": "denied" })),
            "mcpServer/elicitation/request" => Some(json!({ "action": "decline" })),
            "item/tool/requestUserInput" => Some(json!({ "answers": {} })),
            _ => None,
        };
        match answer {
            Some(result) => self.server.respond(id, result).map_err(err)?,
            None => self
                .server
                .respond_error(id, -32601, &format!("{method} refusé par escape harness"))
                .map_err(err)?,
        }
        Ok(Some(EngineStep::Event {
            kind: "codex.declined".into(),
            payload: json!({ "method": method, "params": params }),
        }))
    }

    /// Stops the turn: the tool list of the thread is not what escape allows.
    fn refuse_tools(&mut self, reason: String) -> EngineError {
        self.interrupt();
        self.deadline = None;
        EngineError(reason)
    }

    fn handle(&mut self, message: Message) -> Result<Option<EngineStep>, EngineError> {
        match message {
            Message::Request { id, method, .. }
                if method == "item/tool/call"
                    && self.config.mode == Mode::Escape
                    && self.tools.is_none() =>
            {
                let text = "Refused by the harness: the tool list of this thread was not verified.";
                self.server
                    .respond(&id, dynamic_response(false, text))
                    .map_err(err)?;
                Err(self.refuse_tools(
                    "appel d'outil avant la vérification des outils Codex : tour arrêté".into(),
                ))
            }
            Message::Request { id, method, params } if method == "item/tool/call" => {
                let tool = params
                    .get("tool")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned();
                let call_id = params
                    .get("callId")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned();
                if !self.config.capabilities.offers(&tool) {
                    let text = format!("Unknown tool {tool}: only {TOOL_NAME} exists.");
                    self.server
                        .respond(&id, dynamic_response(false, &text))
                        .map_err(err)?;
                    return Ok(None);
                }
                // Arguments arrive as an object; tolerate a JSON string.
                let mut input = params.get("arguments").cloned().unwrap_or(Value::Null);
                if let Value::String(raw) = &input {
                    input = serde_json::from_str(raw).unwrap_or(Value::Null);
                }
                self.pending_call = Some(id);
                Ok(Some(EngineStep::UseTool {
                    id: call_id,
                    name: tool,
                    input,
                }))
            }
            Message::Request { id, method, .. }
                if method == "account/chatgptAuthTokens/refresh" =>
            {
                match self.config.renew_cli_login() {
                    Ok(login) => self.server.respond(&id, login.refreshed()),
                    Err(e) => self.server.respond_error(&id, -32000, &e.to_string()),
                }
                .map_err(err)?;
                Ok(None)
            }
            Message::Request { id, method, params } => self.decline(&id, &method, &params),
            Message::Notification { method, params }
                if method == "rawResponseItem/completed" && self.config.mode == Mode::Escape =>
            {
                let Some(tools) = params.get("item").and_then(ToolSet::from_item) else {
                    return Ok(self.trace(method, params));
                };
                tools.check().map_err(|reason| self.refuse_tools(reason))?;
                let payload = json!({ "version": self.version, "tools": tools });
                self.tools = Some(tools);
                Ok(Some(EngineStep::Event {
                    kind: "codex.tools".into(),
                    payload,
                }))
            }
            Message::Notification { method, params } => Ok(match method.as_str() {
                "item/agentMessage/delta" | "item/plan/delta" => delta(DeltaKind::Text, &params),
                "item/reasoning/summaryTextDelta" => delta(DeltaKind::Reasoning, &params),
                "item/completed" => {
                    let item = params.get("item").cloned().unwrap_or(Value::Null);
                    match item.get("type").and_then(Value::as_str) {
                        // Plan mode: what the model proposes, in an item of its own.
                        Some("agentMessage" | "plan") => item
                            .get("text")
                            .and_then(Value::as_str)
                            .filter(|t| !t.trim().is_empty())
                            .map(|text| EngineStep::Say {
                                text: text.to_owned(),
                            }),
                        Some("reasoning") => {
                            let summary = item.get("summary").cloned().unwrap_or(Value::Null);
                            let empty =
                                summary.as_array().is_some_and(Vec::is_empty) || summary.is_null();
                            (!empty).then(|| EngineStep::Event {
                                kind: "codex.reasoning".into(),
                                payload: json!({ "summary": summary }),
                            })
                        }
                        // Our own tool and the echo of the user message are journaled elsewhere.
                        Some("dynamicToolCall") | Some("userMessage") | None => None,
                        Some(other) => Some(EngineStep::Event {
                            kind: "codex.item".into(),
                            payload: json!({ "type": other, "item": item }),
                        }),
                    }
                }
                "thread/tokenUsage/updated" => {
                    if !self.usage_for_turn(&params) {
                        return Ok(None);
                    }
                    if self.account_token_usage(&params) {
                        self.queued = Some(EngineStep::Usage(self.turn_tokens.clone()));
                    }
                    Some(EngineStep::Event {
                        kind: "codex.usage".into(),
                        payload: params,
                    })
                }
                "error" => Some(EngineStep::Event {
                    kind: "codex.error".into(),
                    payload: params,
                }),
                "model/rerouted" | "warning" | "configWarning" | "deprecationNotice" => {
                    Some(EngineStep::Event {
                        kind: format!("codex.{}", method.replace('/', ".")),
                        payload: params,
                    })
                }
                "turn/completed" => {
                    let turn = params.get("turn").cloned().unwrap_or(Value::Null);
                    if turn.get("id").and_then(Value::as_str) != self.turn_id.as_deref() {
                        return Ok(None);
                    }
                    self.turn_id = None;
                    self.deadline = None;
                    match turn.get("status").and_then(Value::as_str) {
                        Some("completed") => {
                            self.turn_completed = true;
                            Some(EngineStep::Done)
                        }
                        Some("interrupted") => {
                            return Err(EngineError("tour Codex interrompu".into()))
                        }
                        _ => {
                            let detail =
                                turn.get("error").map(Value::to_string).unwrap_or_default();
                            return Err(EngineError(format!("tour Codex en échec {detail}")));
                        }
                    }
                }
                _ => self.trace(method, params),
            }),
        }
    }

    /// Unhandled notification, journaled only when tracing.
    fn trace(&self, method: String, params: Value) -> Option<EngineStep> {
        (self.config.trace && !is_delta(&method) && !IGNORED.contains(&method.as_str())).then(
            || EngineStep::Event {
                kind: "codex.trace".into(),
                payload: json!({ "method": method, "params": params }),
            },
        )
    }
}

/// Already journaled in another form, or pure progress.
const IGNORED: &[&str] = &[
    "item/started",
    "turn/started",
    "thread/started",
    "thread/status/changed",
    "serverRequest/resolved",
];

fn is_delta(method: &str) -> bool {
    method.ends_with("/delta")
        || method.ends_with("Delta")
        || method.contains("Delta/")
        || method.ends_with("PartAdded")
}

/// A piece of text as Codex writes it.
fn delta(kind: DeltaKind, params: &Value) -> Option<EngineStep> {
    let text = params.get("delta").and_then(Value::as_str)?;
    (!text.is_empty()).then(|| EngineStep::Delta {
        kind,
        text: text.to_owned(),
    })
}

fn dynamic_response(success: bool, text: &str) -> Value {
    json!({ "success": success, "contentItems": [{ "type": "inputText", "text": text }] })
}

/// Codex 0.164 runs `run_code` from Code Mode: the result reaches the model's
/// JavaScript, and its `exec` helpers say an image reaches the model through
/// `image(...)`. Not checked without a model turn: the hint costs one line.
const CODE_MODE_IMAGES: &str =
    "If you called run_code from `exec`, pass each image item of this result to \
`image(...)` to look at it.";

/// The result of `run_code`: its text, then each image it showed as an
/// `inputImage` (`DynamicToolCallOutputContentItem` of the app-server schema),
/// with a base64 `data:` URL.
fn tool_response(result: &ToolResult) -> Value {
    let (success, mut text) = render_result(result);
    let images = result.images();
    if !images.is_empty() {
        text = format!("{text}\n{CODE_MODE_IMAGES}");
    }
    let mut response = dynamic_response(success, &text);
    for image in images {
        response["contentItems"]
            .as_array_mut()
            .expect("built above")
            .push(json!({ "type": "inputImage", "imageUrl": image.data_url() }));
    }
    response
}

impl Engine for CodexEngine {
    fn auxiliary(&self, instructions: &str) -> Result<Box<dyn Engine>, EngineError> {
        let mut config = self.config.clone();
        config.capabilities.agents = false;
        config.capabilities.workers = false;
        config.extra_instructions = Some(instructions.to_owned());
        let mut engine = Self::connect(config, self.turn_timeout)?;
        engine.cwd = self.cwd.clone();
        engine.set_model(&self.turn_model)?;
        Ok(Box::new(engine))
    }
    fn supports_runtime(&self) -> bool {
        self.config.mode == Mode::Escape
    }
    // v0.164's thread/resume cannot enable experimentalRawEvents: do not skip
    // attestation or advertise native resume until a newer contract proves it.
    fn supports_native_resume(&self) -> bool {
        false
    }
    fn runtime_identity(&self) -> String {
        format!(
            "codex:{:?}:{:?}",
            self.config.codex_home, self.config.program
        )
    }
    fn enable_runtime(&mut self, _: &str) -> Result<(), EngineError> {
        self.runtime = true;
        Ok(())
    }
    fn runtime_cache_paths(&self) -> Vec<PathBuf> {
        self.runtime_path.clone().into_iter().collect()
    }
    fn runtime_session(&self) -> Option<String> {
        self.thread_id.clone()
    }
    fn reset_context(&mut self) -> Result<(), EngineError> {
        if self.pending_call.is_some() {
            return Err(EngineError("appel d'outil encore en attente".into()));
        }
        self.thread_id = None;
        self.thread_model = None;
        self.runtime_path = None;
        self.tools = None;
        Ok(())
    }
    fn takes_rules(&self) -> bool {
        self.config.mode == Mode::Escape
    }

    fn name(&self) -> &str {
        self.config.mode.name()
    }

    fn id(&self) -> &str {
        "codex"
    }

    fn withheld_env(&self) -> Vec<String> {
        escape_core::engine_env::withheld()
    }

    fn exited(&mut self) -> Option<escape_core::engine::EngineExit> {
        self.server.exit()
    }

    fn abandon_turn(&mut self, _reason: &str) {
        // The thread goes on: only this turn stops.
        self.interrupt();
        self.turn_id = None;
        self.deadline = None;
        self.pending_call = None;
        self.queued = None;
    }

    fn stop_with_usage(&mut self, _reason: &str) -> StoppedUsage {
        let mut report = Vec::new();
        if let (Some(thread), Some(turn)) = (self.thread_id.clone(), self.turn_id.clone()) {
            let limit = Instant::now() + Duration::from_secs(3);
            let _ = self.server.request(
                "turn/interrupt",
                json!({ "threadId": thread, "turnId": turn }),
                Duration::from_secs(2),
            );
            // Requests may already be queued when the crossing is detected. They
            // are never answered here: that would let the model continue.
            while let Some(remaining) = limit.checked_duration_since(Instant::now()) {
                let (method, params) = match self.server.next_message(remaining) {
                    Ok(Some(Message::Notification { method, params })) => (method, params),
                    Ok(Some(Message::Request { .. })) => continue,
                    Ok(None) | Err(_) => break,
                };
                match method.as_str() {
                    "thread/tokenUsage/updated" if self.usage_for_turn(&params) => {
                        self.account_token_usage(&params);
                    }
                    "turn/completed"
                        if params.pointer("/turn/id").and_then(Value::as_str)
                            == Some(turn.as_str()) =>
                    {
                        self.turn_completed =
                            params.pointer("/turn/status").and_then(Value::as_str)
                                == Some("completed");
                        break;
                    }
                    _ => {}
                }
            }
            report.clone_from(&self.turn_tokens);
        }
        let complete = self.turn_completed && !self.turn_tokens.is_empty();
        self.turn_id = None;
        self.deadline = None;
        self.pending_call = None;
        self.queued = None;
        StoppedUsage { report, complete }
    }

    fn set_model(&mut self, choice: &ModelChoice) -> Result<(), EngineError> {
        self.turn_model = choice.clone();
        Ok(())
    }

    fn set_mode(&mut self, mode: PermissionMode) -> Result<(), EngineError> {
        self.plan = mode == PermissionMode::Plan;
        Ok(())
    }

    fn start_turn(&mut self, consigne: &str) -> Result<(), EngineError> {
        self.turn_completed = false;
        let thread = self.ensure_thread()?;
        let mut params =
            json!({ "threadId": thread, "input": [{ "type": "text", "text": consigne }] });
        // Both hold for the next turns too (`TurnStartParams` of app-server).
        if let Some(model) = &self.turn_model.model {
            params["model"] = json!(model);
        }
        if let Some(effort) = &self.turn_model.effort {
            params["effort"] = json!(effort);
        }
        // Holds for the next turns too: `null` goes back to the standard speed.
        params["serviceTier"] = json!(self.turn_model.fast);
        // Plan brings Codex's own instructions; `default` is sent too, to leave it.
        if let Some(model) = self
            .turn_model
            .model
            .as_ref()
            .or(self.thread_model.as_ref())
        {
            let mut settings = json!({ "model": model });
            if let Some(effort) = &self.turn_model.effort {
                settings["reasoning_effort"] = json!(effort);
            }
            let mode = if self.plan { "plan" } else { "default" };
            params["collaborationMode"] = json!({ "mode": mode, "settings": settings });
        }
        let result = self
            .server
            .request("turn/start", params, self.config.request_timeout)
            .map_err(err)?;
        let turn = result
            .pointer("/turn/id")
            .and_then(Value::as_str)
            .ok_or_else(|| EngineError(format!("turn/start sans id : {result}")))?;
        self.turn_id = Some(turn.to_owned());
        self.deadline = Some(Instant::now() + self.turn_timeout);
        self.turn_tokens.clear();
        self.last_request_tokens = None;
        self.queued = None;
        Ok(())
    }

    fn next(&mut self, last: Option<ToolResult>) -> Result<EngineStep, EngineError> {
        self.next_guarded(last, &mut || Ok(()))
    }

    fn continuation_tokens(&self, result: &ToolResult) -> Option<u64> {
        self.last_request_tokens.map(|previous| {
            // The response joins the existing conversation. Use bytes so a large
            // tool result cannot be admitted on a characters-per-token average.
            // One request can still report after an interrupt. Leave room for
            // that outstanding work as well as for the proposed continuation.
            previous
                .saturating_mul(2)
                .saturating_add(tool_response(result).to_string().len() as u64)
        })
    }

    fn next_guarded(
        &mut self,
        last: Option<ToolResult>,
        guard: &mut dyn FnMut() -> Result<(), EngineError>,
    ) -> Result<EngineStep, EngineError> {
        guard()?;
        if let Some(result) = last {
            let id = self
                .pending_call
                .take()
                .ok_or_else(|| EngineError("résultat d'outil sans appel en attente".into()))?;
            // A sub-agent or a card can take minutes: the limit is on the engine's own time.
            self.deadline = Some(Instant::now() + self.turn_timeout);
            self.server
                .respond(&id, tool_response(&result))
                .map_err(err)?;
        }
        loop {
            guard()?;
            if let Some(step) = self.queued.take() {
                return Ok(step);
            }
            let Some(deadline) = self.deadline else {
                return Ok(EngineStep::Done);
            };
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                self.interrupt();
                self.deadline = None;
                return Err(EngineError(format!(
                    "tour Codex de plus de {} s : interrompu",
                    self.turn_timeout.as_secs()
                )));
            }
            let message = self
                .server
                .next_message(remaining.min(Duration::from_secs(1)))
                .map_err(err)?;
            if let Some(step) = message.map(|m| self.handle(m)).transpose()?.flatten() {
                return Ok(step);
            }
        }
    }
}

impl CodexEngine {
    /// The model of the running turn, as the budget prices it: a fast tier apart.
    fn turn_model_name(&self) -> Option<String> {
        let model = self
            .turn_model
            .model
            .as_ref()
            .or(self.thread_model.as_ref())?;
        Some(match self.turn_model.fast {
            Some(_) => format!("{model}{FAST_SUFFIX}"),
            None => model.clone(),
        })
    }
}

/// One request of a Codex turn (`tokenUsage.last`), for the budget: its input counts
/// what was read from the cache, which is billed apart.
fn request_tokens(last: &Value, model: Option<String>) -> TokenUsage {
    let field = |key: &str| last.get(key).and_then(Value::as_u64).unwrap_or(0);
    let cached = field("cachedInputTokens");
    TokenUsage {
        model,
        input: field("inputTokens").saturating_sub(cached),
        cache_read: cached,
        output: field("outputTokens"),
        ..TokenUsage::default()
    }
}

impl Drop for CodexEngine {
    fn drop(&mut self) {
        // A turn abandoned mid-way (harness error) must not keep consuming the subscription.
        if self.turn_id.is_some() {
            self.interrupt();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_request_counts_its_cached_input_apart() {
        let last = json!({
            "totalTokens": 1300, "inputTokens": 1000, "cachedInputTokens": 800,
            "outputTokens": 300, "reasoningOutputTokens": 120,
        });
        let tokens = request_tokens(&last, Some("gpt-6.1-sol".into()));
        assert_eq!(
            (tokens.input, tokens.cache_read, tokens.output),
            (200, 800, 300)
        );
        assert_eq!(tokens.total(), 1300);
    }

    /// The rules block reaches `developerInstructions` as escape gave it, in escape
    /// mode only: native Codex reads the project's files itself.
    #[test]
    fn the_project_rules_go_as_is_into_the_developer_instructions() {
        let dir = tempfile::tempdir().unwrap();
        let mut config = CodexConfig::isolated(dir.path());
        let rules = "# Project rules\n\n<rules path=\"AGENTS.md\">\nUse tabs.\n</rules>";
        config.rules = Some(rules.into());
        config.extra_instructions = Some("recap".into());
        let params = thread_start_params(&config, dir.path());
        assert_eq!(
            params["developerInstructions"],
            compose_instructions(
                &config.capabilities.instructions(),
                Some(rules),
                Some("recap")
            )
        );
        assert!(params["developerInstructions"]
            .as_str()
            .unwrap()
            .contains(rules));
        config.mode = Mode::Native;
        let native = thread_start_params(&config, dir.path());
        assert_eq!(
            native["developerInstructions"],
            format!("{NATIVE_INSTRUCTIONS}\n\nOperator note for this task: recap")
        );
    }
}
