//! `Engine` over a Codex app-server thread. The model sees one tool,
//! `run_code`, declared as a dynamic tool; each call becomes a harness
//! `UseTool` and its result is sent back as the dynamic tool response.
//! Any other approval Codex asks for is declined: fail closed. In orcharness mode
//! the Codex version must be the one chosen (`CodexConfig::accepted_versions`) and
//! the tool list sent to the model is checked (`tools`) before any tool call is
//! honored, on every thread, whether its version was validated or not.
use super::client::{AppServer, Message};
use super::tools::{ToolSet, INERT_WEB_SEARCH_TOOLS};
use super::{auth, CodexConfig, Mode, CODEX_VERSION};
use orcharness_kernel_core::engine::{
    compose_instructions, DeltaKind, Engine, EngineError, EngineStep, ModelChoice, SteeringLine,
    SteeringPoll, SteeringResult, StoppedUsage, ToolResult, WebSearchSandbox,
};
use orcharness_kernel_core::harness::AgentDeadline;
use orcharness_kernel_core::image::ToolImage;
use orcharness_kernel_core::org_policy::Connection;
use orcharness_kernel_core::permissions::PermissionMode;
use orcharness_kernel_core::sound::Sound;
use orcharness_kernel_core::usage::{self, TokenUsage, FAST_SUFFIX};
use serde_json::{json, Map, Value};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

mod adopt;
mod async_input;

pub use adopt::{conversation_account, OTHER_ACCOUNT};

/// Function name announced to Codex for running a Python cell.
pub const TOOL_NAME: &str = "run_code";

pub use orcharness_kernel_core::engine::{
    render_result, turn_limit_note, Capabilities, INSTRUCTIONS, NATIVE_INSTRUCTIONS,
    TOOL_DESCRIPTION,
};

/// Builds the dynamic tool declaration for the enabled kernel helpers.
pub fn tool_spec(capabilities: &Capabilities) -> Value {
    json!({
        "type": "function",
        "name": TOOL_NAME,
        "description": capabilities.tool_description(),
        "inputSchema": orcharness_kernel_core::engine::tool_input_schema(),
    })
}

/// `dynamicTools` of a orcharness thread.
fn tool_specs(capabilities: &Capabilities) -> Value {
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

/// `thread/start` of a task. In orcharness mode the instructions are orcharness's, then the
/// project rules exactly as orcharness read them, which Codex no longer reads itself
/// (`project_doc_max_bytes=0`): the same block Claude Code gets.
fn thread_start_params(config: &CodexConfig, cwd: &std::path::Path) -> Value {
    let note = config.extra_instructions.as_deref();
    let mut params = match config.mode {
        Mode::Orcharness => json!({
            "cwd": cwd,
            "ephemeral": true,
            "approvalPolicy": "untrusted",
            "sandbox": "read-only",
            "environments": [],
            "dynamicTools": tool_specs(&config.capabilities),
            "developerInstructions": compose_instructions(
                &config.capabilities.instructions(),
                config.rules.as_deref(),
                note,
            ),
            "serviceName": "orcharness",
        }),
        // Native Codex reads the project's AGENTS.md itself, as shipped.
        Mode::Native => json!({
            "cwd": cwd,
            "ephemeral": true,
            "approvalPolicy": "never",
            "sandbox": "workspace-write",
            "developerInstructions": compose_instructions(NATIVE_INSTRUCTIONS, None, note),
            "serviceName": "orcharness",
        }),
    };
    // Orcharness mode needs the raw `additional_tools` item to check the tool list.
    if config.trace || config.mode == Mode::Orcharness {
        params["experimentalRawEvents"] = json!(true);
    }
    if let Some(model) = &config.model {
        params["model"] = json!(model);
    }
    params
}

fn read_search_config(
    server: &mut AppServer,
    cwd: &Path,
    timeout: Duration,
) -> Result<Value, EngineError> {
    server
        .request(
            "config/read",
            json!({"cwd": cwd, "includeLayers": false}),
            timeout,
        )
        .map_err(err)
}

fn search_mcp_servers(
    response: &Value,
    allow_web_search: bool,
) -> Result<Option<&Map<String, Value>>, EngineError> {
    let config = &response["config"];
    let mode = if allow_web_search { "live" } else { "disabled" };
    if config["web_search"] != mode
        || config["sandbox_mode"] != "read-only"
        || config["approval_policy"] != "never"
    {
        return Err(EngineError(
            "isolated search configuration refused by Codex".into(),
        ));
    }
    match config.get("mcp_servers") {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Object(servers)) => Ok(Some(servers)),
        _ => Err(EngineError(
            "Codex sent back an unreadable MCP server list for the search".into(),
        )),
    }
}

fn disable_mcp_servers(names: &[String]) -> String {
    // Codex splits dots in CLI paths even inside quotes. TOML inline tables
    // preserve each key and merge enabled=false into the existing server config.
    let entries = names
        .iter()
        .map(|name| {
            let key = json!(name).to_string().replace('\u{7f}', r"\u007f");
            format!("{key}={{enabled=false}}")
        })
        .collect::<Vec<_>>()
        .join(", ");
    format!("mcp_servers={{{entries}}}")
}

fn search_mcp_error(names: &[String], error: EngineError) -> EngineError {
    if names.is_empty() {
        return error;
    }
    let names = names
        .iter()
        .map(|name| format!("{name:?}"))
        .collect::<Vec<_>>()
        .join(", ");
    let reason = error.0;
    EngineError(format!(
        "cannot confirm that MCP is turned off for {names}: {reason}"
    ))
}

fn verify_search_config(
    response: &Value,
    names: &[String],
    allow_web_search: bool,
) -> Result<(), EngineError> {
    let servers = search_mcp_servers(response, allow_web_search)
        .map_err(|error| search_mcp_error(names, error))?;
    let unconfirmed = servers
        .into_iter()
        .flatten()
        .find_map(|(name, server)| (server["enabled"] != false).then_some(name))
        // The override changes a setting and leaves the server in the effective config.
        .or_else(|| {
            names
                .iter()
                .find(|name| servers.is_none_or(|servers| !servers.contains_key(*name)))
        });
    if let Some(name) = unconfirmed {
        return Err(EngineError(format!(
            "Codex did not confirm that MCP server {name:?} is turned off for the search"
        )));
    }
    Ok(())
}

struct WebSearchSession {
    _sandbox: WebSearchSandbox,
    cwd: PathBuf,
    mcp_names: Vec<String>,
}

/// Codex as a one-shot search runs it: on the search's own profile, which denies the
/// data directory whatever profile `config` had (none when its engine ran unconfined).
pub(crate) fn web_search_config(
    mut config: CodexConfig,
    search: &WebSearchSandbox,
) -> Result<CodexConfig, EngineError> {
    if search.allow_web_search && config.gateway.is_some() {
        return Err(EngineError(
            "this Codex provider offers no native search".into(),
        ));
    }
    // The parent's denied roots stay (a private folder it was kept out of), the data's added.
    let parent = config.sandbox.take().map(|s| s.denied).unwrap_or_default();
    let mut sandbox = search.profile_paths();
    sandbox.denied.extend(parent);
    config.sandbox = Some(sandbox);
    config.mode = Mode::Orcharness;
    Ok(config)
}

/// Codex engine that drives app-server threads and dispatches their dynamic tool calls.
pub struct CodexEngine {
    runtime: bool,
    runtime_path: Option<PathBuf>,
    config: CodexConfig,
    server: AppServer,
    cwd: Option<PathBuf>,
    web_search: Option<WebSearchSession>,
    turn_timeout: Duration,
    thread_id: Option<String>,
    turn_id: Option<String>,
    turn_completed: bool,
    /// The running turn's stop ([`Engine::watch_stop`]), watched once `turn/start` was
    /// answered (the turn Codex accepted).
    stop_probe: orcharness_kernel_core::engine::StopProbe,
    /// The last `account/rateLimits/updated` snapshot: names a used-up window.
    rate_limits: Option<Value>,
    /// The warning threshold each quota window was last journaled past, by window
    /// (`codex-secondary`), with the reset it was for ([`quota_threshold`]).
    quota_warned: std::collections::HashMap<String, (Option<i64>, i64)>,
    /// Why the provider refused the failed turn ([`crate::refusal::classify`]).
    refusal: Option<orcharness_kernel_core::refusal::Refusal>,
    context_overflow: bool,
    /// The turn timeout, counted from `turn/start` or the last tool result sent back.
    deadline: Option<Instant>,
    /// [`orcharness_kernel_core::engine::ACTIVITY_WINDOW`]; zero for an engine bounded by a
    /// sub-call's deadline (`connect_until` with one, a web search).
    activity_window: Duration,
    /// The last notification of the running turn that carries new output of its model
    /// ([`MODEL_ACTIVITY`]), since `turn/start` or the last tool result: what extends the
    /// turn timeout.
    last_activity: Option<Instant>,
    /// Server request or interactive question awaiting the harness' result.
    pending_call: Option<PendingCall>,
    /// An agentMessage may be repeated after its answer was handed over.
    asked_items: std::collections::HashSet<String>,
    /// Tool list of the thread, once checked (orcharness mode).
    tools: Option<ToolSet>,
    /// Sent with the next `turn/start`.
    turn_model: ModelChoice,
    /// A named setting to verify when app-server has acknowledged the next prompt.
    check_model_choice: bool,
    confirmed_turn_model: Option<ModelChoice>,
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
    /// Joined by the user to the next prompt ([`Engine::attach_images`]).
    images: Vec<ToolImage>,
    /// Likewise ([`Engine::attach_sounds`]).
    sounds: Vec<Sound>,
    output_schema: Option<orcharness_kernel_core::output_schema::OutputSchema>,
    structured_reply: Option<String>,
    /// The conversation of the Codex CLI that every thread of this engine starts with.
    adopted: Option<adopt::History>,
    /// Authentication metadata read when connecting the app-server.
    pub account: auth::Account,
    /// Announced by app-server in `initialize`.
    pub version: Option<String>,
}

fn err(error: impl std::fmt::Display) -> EngineError {
    EngineError(error.to_string())
}

impl CodexEngine {
    /// Connects and refuses to go on without a ChatGPT sign-in. Call `set_cwd`
    /// with the task worktree before the first turn. Without orcharness's sandbox
    /// nothing is spawned, not even `codex debug models`.
    pub fn connect(config: CodexConfig, turn_timeout: Duration) -> Result<Self, EngineError> {
        Self::connect_until(config, turn_timeout, None)
    }

    /// Connects and initializes app-server, optionally bounded by the overall agent deadline.
    pub fn connect_until(
        config: CodexConfig,
        turn_timeout: Duration,
        deadline: Option<AgentDeadline>,
    ) -> Result<Self, EngineError> {
        Self::connect_session(config, turn_timeout, deadline, None)
    }

    fn connect_session(
        config: CodexConfig,
        turn_timeout: Duration,
        deadline: Option<AgentDeadline>,
        search: Option<WebSearchSandbox>,
    ) -> Result<Self, EngineError> {
        orcharness_kernel_sandbox::require().map_err(err)?;
        let config = config.resolve_login().map_err(err)?;
        // Its turn timeout is then the sub-call's own deadline: activity never extends it.
        let activity_window = match deadline {
            Some(_) => Duration::ZERO,
            None => orcharness_kernel_core::engine::ACTIVITY_WINDOW,
        };
        let check_version = |version: Option<&str>| {
            if config.mode == Mode::Orcharness && !config.accepts(version) {
                return Err(EngineError(format!(
                    "Codex {} is not a version orcharness runs ({}): install \
                     version {CODEX_VERSION} from orcharness, or validate the new one with the contract test",
                    version.unwrap_or("of unknown version"),
                    config.accepted_versions.join(", ")
                )));
            }
            Ok(())
        };
        let search_cwd = search
            .as_ref()
            .map(|search| {
                // Keep the model catalog outside the thread's empty directory.
                let cwd = search.cwd.join("work");
                std::fs::create_dir(&cwd)?;
                config.write_search_model_catalog(&search.cwd)?;
                Ok::<_, std::io::Error>(cwd)
            })
            .transpose()
            .map_err(err)?;
        let (mut server, mut version) = config
            .start_app_server(deadline.as_ref(), search.as_ref(), None)
            .map_err(err)?;
        check_version(version.as_deref())?;
        let web_search = if let Some((sandbox, cwd)) = search.zip(search_cwd) {
            // Discovery uses only the config API. Close that process before
            // starting the one that can handle a search thread.
            let response = read_search_config(&mut server, &cwd, config.request_timeout)?;
            let mcp_names: Vec<_> = search_mcp_servers(&response, sandbox.allow_web_search)?
                .into_iter()
                .flat_map(Map::keys)
                .cloned()
                .collect();
            if !mcp_names.is_empty() {
                drop(server);
                (server, version) = config
                    .start_app_server(
                        deadline.as_ref(),
                        Some(&sandbox),
                        Some(&disable_mcp_servers(&mcp_names)),
                    )
                    .map_err(|error| search_mcp_error(&mcp_names, err(error)))?;
                check_version(version.as_deref())?;
            }
            Some(WebSearchSession {
                _sandbox: sandbox,
                cwd,
                mcp_names,
            })
        } else {
            None
        };
        config.give_login(&mut server).map_err(err)?;
        let account = auth::account(&mut server).map_err(err)?;
        // The key of the user's own Codex is billed to them: never spent without being chosen.
        if config.on_cli && !account.is_chatgpt() {
            return Err(EngineError(
                "the machine's Codex CLI is not signed in to ChatGPT (`codex login` in a terminal): pick another account".into(),
            ));
        }
        if account.kind.is_none() && account.requires_openai_auth {
            return Err(EngineError(
                "no ChatGPT account signed in: sign in from the Codex page of the settings, or run `orcharness-kernel login`".into(),
            ));
        }
        Ok(Self {
            runtime: false,
            runtime_path: None,
            config,
            server,
            turn_model: ModelChoice::default(),
            check_model_choice: false,
            confirmed_turn_model: None,
            thread_model: None,
            plan: false,
            turn_tokens: Vec::new(),
            thread_tokens: TokenUsage::default(),
            absolute_token_usage: false,
            last_request_tokens: None,
            queued: None,
            images: Vec::new(),
            sounds: Vec::new(),
            output_schema: None,
            structured_reply: None,
            cwd: None,
            web_search,
            turn_timeout,
            thread_id: None,
            turn_id: None,
            turn_completed: false,
            stop_probe: Default::default(),
            rate_limits: None,
            quota_warned: Default::default(),
            refusal: None,
            context_overflow: false,
            deadline: None,
            activity_window,
            last_activity: None,
            pending_call: None,
            asked_items: Default::default(),
            tools: None,
            adopted: None,
            account,
            version,
        })
    }

    /// Connects a dedicated, sandboxed web-search session under the provided deadline.
    pub fn connect_web_search(
        config: CodexConfig,
        worktree: &Path,
        data_dir: &Path,
        deadline: &AgentDeadline,
    ) -> Result<Self, EngineError> {
        let search = WebSearchSandbox::new(worktree, data_dir)?;
        let config = web_search_config(config, &search)?;
        Self::connect_session(
            config,
            deadline.remaining().map_err(err)?,
            Some(deadline.clone()),
            Some(search),
        )
    }

    /// Connect a tool-free ephemeral thread in its own sandbox, with tracing off.
    pub fn connect_without_tools(
        config: CodexConfig,
        worktree: &Path,
        data_dir: &Path,
        instructions: &str,
        deadline: &AgentDeadline,
    ) -> Result<Self, EngineError> {
        let scope = WebSearchSandbox::without_tools(worktree, data_dir, instructions)?;
        let mut config = web_search_config(config, &scope)?;
        config.request_timeout = Duration::from_secs(5).min(deadline.remaining().map_err(err)?);
        config.trace = false;
        Self::connect_session(
            config,
            deadline.remaining().map_err(err)?,
            Some(deadline.clone()),
            Some(scope),
        )
    }

    /// How long the spent turn timeout still waits after the model's last output
    /// ([`orcharness_kernel_core::engine::turn_deadline`]). The host and the CLI keep
    /// [`orcharness_kernel_core::engine::ACTIVITY_WINDOW`]; tests shorten it.
    pub fn set_activity_window(&mut self, window: Duration) {
        self.activity_window = window;
    }

    /// Working directory of the Codex thread: the task worktree. Fixed once the thread exists.
    pub fn set_cwd(&mut self, cwd: PathBuf) {
        if self.thread_id.is_none() && self.web_search.is_none() {
            self.cwd = Some(cwd);
        }
    }

    /// Previously loaded or started app-server thread ID, if any.
    pub fn thread_id(&self) -> Option<&str> {
        self.thread_id.as_deref()
    }

    fn ensure_thread(&mut self) -> Result<String, EngineError> {
        if let Some(id) = &self.thread_id {
            return Ok(id.clone());
        }
        let cwd = self
            .web_search
            .as_ref()
            .map(|search| &search.cwd)
            .or(self.cwd.as_ref())
            .ok_or_else(|| EngineError("working folder not set (set_cwd)".into()))?;
        let mut params = thread_start_params(&self.config, cwd);
        if let Some(search) = &self.web_search {
            let config = read_search_config(&mut self.server, cwd, self.config.request_timeout)
                .map_err(|error| search_mcp_error(&search.mcp_names, error))?;
            verify_search_config(&config, &search.mcp_names, search._sandbox.allow_web_search)?;
            params["dynamicTools"] = json!([]);
            params["approvalPolicy"] = json!("never");
            params["developerInstructions"] = if search._sandbox.allow_web_search {
                json!("You perform a single public web search and return structured results.")
            } else {
                json!(search._sandbox.instructions)
            };
        }
        let context = self.config.context_config(&self.turn_model, self.runtime)?;
        if !self.turn_model.model_context.is_default() {
            if let Some(model) = &self.turn_model.model {
                params["model"] = json!(model);
            }
        }
        if context != json!({}) {
            params["config"] = context;
        }
        let result = self
            .server
            .request("thread/start", params, self.config.request_timeout)
            .map_err(err)?;
        let id = result
            .pointer("/thread/id")
            .and_then(Value::as_str)
            .ok_or_else(|| EngineError(format!("thread/start without an id: {result}")))?
            .to_owned();
        // Before it is the task's thread: without them, it is not the conversation.
        self.inject_history(&id)?;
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
        let model = self.turn_model_name(params);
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
            _ => None,
        };
        match answer {
            Some(result) => self.server.respond(id, result).map_err(err)?,
            None => self
                .server
                .respond_error(id, -32601, &format!("{method} refused by orcharness"))
                .map_err(err)?,
        }
        Ok(Some(EngineStep::Event {
            kind: "codex.declined".into(),
            payload: json!({ "method": method, "params": params }),
        }))
    }

    /// Stops the turn: the tool list of the thread is not what orcharness allows.
    fn refuse_tools(&mut self, reason: String) -> EngineError {
        self.interrupt();
        self.deadline = None;
        EngineError(reason)
    }

    fn handle(&mut self, message: Message) -> Result<Option<EngineStep>, EngineError> {
        match message {
            Message::Request { method, params, .. }
                if self.web_search.is_some() && method != "account/chatgptAuthTokens/refresh" =>
            {
                // The search thread never answers an interactive tool request.
                let tool = match method.as_str() {
                    "item/tool/requestUserInput" => "functions.request_user_input",
                    "item/tool/call" => params["tool"].as_str().unwrap_or(&method),
                    _ => &method,
                };
                Err(self.refuse_tools(format!(
                    "Codex called a tool forbidden during the web search: {tool}"
                )))
            }
            Message::Request { id, method, .. }
                if self.pending_call.is_some()
                    && matches!(
                        method.as_str(),
                        "item/tool/call" | "item/tool/requestUserInput"
                    ) =>
            {
                let result = if method == "item/tool/call" {
                    dynamic_response(false, "Another request is still waiting for a response.")
                } else {
                    json!({ "answers": {} })
                };
                self.server.respond(&id, result).map_err(err)?;
                Ok(None)
            }
            Message::Request { id, method, params } if method == "item/tool/requestUserInput" => {
                let questions = params["questions"].as_array().and_then(|items| {
                    let questions = items
                        .iter()
                        .filter(|item| item["isSecret"] != true)
                        .map(|item| serde_json::from_value(item.clone()))
                        .collect::<Result<Vec<_>, _>>()
                        .ok()?;
                    orcharness_kernel_core::questions::prepare_questions(questions)
                });
                let Some(questions) = questions else {
                    self.server
                        .respond_error(&id, -32602, "No supported questions were supplied")
                        .map_err(err)?;
                    return Ok(None);
                };
                let call_id = id.to_string();
                self.pending_call = Some(PendingCall::Question(id));
                Ok(Some(EngineStep::Question {
                    id: call_id,
                    questions,
                }))
            }
            Message::Request { id, method, .. }
                if method == "item/tool/call"
                    && self.config.mode == Mode::Orcharness
                    && self.tools.is_none() =>
            {
                let text = "Refused by the harness: the tool list of this thread was not verified.";
                self.server
                    .respond(&id, dynamic_response(false, text))
                    .map_err(err)?;
                Err(self.refuse_tools(
                    "tool call before the Codex tools were checked: turn stopped".into(),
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
                self.pending_call = Some(PendingCall::Tool(id));
                Ok(Some(EngineStep::UseTool {
                    id: call_id,
                    name: tool,
                    input,
                }))
            }
            Message::Request { id, method, .. }
                if method == "account/chatgptAuthTokens/refresh" =>
            {
                // Only a login given for this connection asks: nothing here can renew it.
                self.server
                    .respond_error(&id, -32000, auth::GIVEN_LOGIN_EXPIRED)
                    .map_err(err)?;
                Ok(None)
            }
            Message::Request { id, method, params } => self.decline(&id, &method, &params),
            Message::Notification { method, params }
                if method == "rawResponseItem/completed"
                    && self.config.mode == Mode::Orcharness =>
            {
                let item = &params["item"];
                // Full Responses sends its tool definitions separately from input
                // items. Also check attempted calls in raw events on that transport.
                if let Some(search) = &self.web_search {
                    if let Some(tool) =
                        forbidden_search_call(item, search._sandbox.allow_web_search)
                    {
                        return Err(self.refuse_tools(format!(
                            "Codex called a tool forbidden during the web search: {tool}"
                        )));
                    }
                }
                let Some(tools) = ToolSet::from_item(item) else {
                    return Ok(self.trace(method, params));
                };
                let checked = if let Some(search) = &self.web_search {
                    if search._sandbox.allow_web_search {
                        tools.check_web_search()
                    } else {
                        tools.check_side_question()
                    }
                } else {
                    let native: Vec<String> = self
                        .config
                        .capabilities
                        .mcp_tools
                        .iter()
                        .map(|tool| tool.name.clone())
                        .collect();
                    tools.check(&native, self.config.native_search())
                };
                checked.map_err(|reason| self.refuse_tools(reason))?;
                let payload = json!({ "version": self.version, "tools": tools });
                self.tools = Some(tools);
                Ok(Some(EngineStep::Event {
                    kind: "codex.tools".into(),
                    payload,
                }))
            }
            Message::Notification { method, params } => Ok(match method.as_str() {
                "turn/started"
                    if self.check_model_choice
                        && self.turn_id.is_some()
                        && params["turn"]["id"].as_str() == self.turn_id.as_deref()
                        && params["threadId"].as_str() == self.thread_id.as_deref() =>
                {
                    self.check_model_choice = false;
                    self.confirmed_turn_model = self
                        .read_configured_model(params["threadId"].as_str().expect("checked above"));
                    None
                }
                "turn/plan/updated"
                    if self.web_search.is_none()
                        && self.thread_id.is_some()
                        && self.turn_id.is_some()
                        && params["threadId"].as_str() == self.thread_id.as_deref()
                        && params["turnId"].as_str() == self.turn_id.as_deref() =>
                {
                    checklist(&params)
                }
                "turn/plan/updated" => None,
                "item/agentMessage/delta" | "item/plan/delta" if self.output_schema.is_some() => {
                    None
                }
                "item/agentMessage/delta" | "item/plan/delta" => delta(DeltaKind::Text, &params),
                "item/reasoning/summaryTextDelta" => delta(DeltaKind::Reasoning, &params),
                "item/completed" => {
                    let item = params.get("item").cloned().unwrap_or(Value::Null);
                    match item.get("type").and_then(Value::as_str) {
                        Some("plan") => item["text"]
                            .as_str()
                            .filter(|text| !text.trim().is_empty())
                            .map(|text| EngineStep::Plan {
                                text: text.to_owned(),
                                tool_id: None,
                            }),
                        Some("agentMessage") if self.output_schema.is_some() => {
                            if self.turn_id.is_some()
                                && params["threadId"].as_str() == self.thread_id.as_deref()
                                && params["turnId"].as_str() == self.turn_id.as_deref()
                                && (item["phase"].is_null() || item["phase"] == "final_answer")
                            {
                                self.structured_reply = item["text"].as_str().map(str::to_owned);
                            }
                            None
                        }
                        Some("agentMessage") => async_input::agent_message(
                            &params,
                            self.thread_id.as_deref().zip(self.turn_id.as_deref()),
                            self.tools.as_ref().filter(|_| self.web_search.is_none()),
                            &mut self.asked_items,
                            &mut self.pending_call,
                        ),
                        Some("webSearch") if self.web_search.is_some() => Some(EngineStep::Event {
                            kind: "web.search_performed".into(),
                            payload: Value::Null,
                        }),
                        // The hosted search of a sub-agent: what it asked.
                        Some("webSearch") if self.config.native_search() => {
                            Some(EngineStep::Event {
                                kind: "web.search_performed".into(),
                                payload: json!({ "query": searched(&item) }),
                            })
                        }
                        Some("reasoning") => {
                            let summary = item.get("summary").cloned().unwrap_or(Value::Null);
                            let empty =
                                summary.as_array().is_some_and(Vec::is_empty) || summary.is_null();
                            (!empty).then(|| EngineStep::Event {
                                kind: "codex.reasoning".into(),
                                payload: json!({ "summary": summary }),
                            })
                        }
                        // Codex compacted the thread. The item carries only its id: no trigger
                        // nor sizes. The deprecated `thread/compacted` that follows it is the
                        // same compaction, left to the trace.
                        Some("contextCompaction") => Some(EngineStep::Event {
                            kind: "codex.compacted".into(),
                            payload: json!({ "id": item["id"], "turnId": params["turnId"] }),
                        }),
                        // Our own tool and the echo of the user message are journaled elsewhere.
                        Some("dynamicToolCall") | Some("userMessage") | None => None,
                        Some(other) => Some(EngineStep::Event {
                            kind: "codex.item".into(),
                            payload: json!({ "type": other, "item": item }),
                        }),
                    }
                }
                "item/started" => started_action(&params),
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
                            Some(match self.structured_reply.take() {
                                Some(text) => EngineStep::Say { text },
                                None => EngineStep::Done,
                            })
                        }
                        Some("interrupted") => {
                            return Err(EngineError("Codex turn interrupted".into()))
                        }
                        _ => {
                            let error = &turn["error"];
                            self.context_overflow = crate::refusal::context_overflow(error);
                            self.refusal = (!self.context_overflow)
                                .then(|| crate::refusal::classify(error, self.rate_limits.as_ref()))
                                .flatten();
                            let detail =
                                turn.get("error").map(Value::to_string).unwrap_or_default();
                            return Err(EngineError(format!("Codex turn failed {detail}")));
                        }
                    }
                }
                "account/rateLimits/updated" => {
                    let limits = params.get("rateLimits").filter(|l| !l.is_null()).cloned();
                    let warning = limits.as_ref().and_then(|l| self.quota_warning(l));
                    if limits.is_some() {
                        self.rate_limits = limits;
                    }
                    warning.or_else(|| self.trace(method, params))
                }
                _ => self.trace(method, params),
            }),
        }
    }

    /// The windows of `limits` past a warning threshold they had not reached yet in their
    /// current reset, as one `codex.rate_limits` event; named as the refusals name them
    /// (`<limit>-<primary|secondary>`).
    fn quota_warning(&mut self, limits: &Value) -> Option<EngineStep> {
        let limit = limits["limitId"]
            .as_str()
            .or_else(|| limits["limitName"].as_str())
            .unwrap_or("codex");
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0.0, |since| since.as_secs_f64());
        let mut windows = Vec::new();
        for slot in ["primary", "secondary"] {
            let window = &limits[slot];
            let Some(threshold) = quota_threshold(window, now) else {
                continue;
            };
            let name = format!("{limit}-{slot}");
            let reset = window["resetsAt"].as_i64();
            let warned = self.quota_warned.get(&name).filter(|(at, _)| *at == reset);
            if warned.is_some_and(|(_, past)| *past >= threshold) {
                continue;
            }
            self.quota_warned.insert(name.clone(), (reset, threshold));
            windows.push(json!({
                "limit": name, "usedPercent": window["usedPercent"], "threshold": threshold,
                "windowDurationMins": window["windowDurationMins"], "resetsAt": reset,
            }));
        }
        (!windows.is_empty()).then(|| EngineStep::Event {
            kind: "codex.rate_limits".into(),
            payload: json!({ "windows": windows }),
        })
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

fn forbidden_search_call(item: &Value, allow_web_search: bool) -> Option<String> {
    let kind = item["type"].as_str()?;
    match kind {
        "function_call" | "custom_tool_call" => {
            let name = item["name"].as_str().unwrap_or(kind);
            let tool = match item["namespace"].as_str().filter(|s| !s.is_empty()) {
                Some(namespace) => format!("{namespace}.{name}"),
                None => name.to_owned(),
            };
            (!allow_web_search
                || kind != "function_call"
                || !INERT_WEB_SEARCH_TOOLS.contains(&tool.as_str()))
            .then_some(tool)
        }
        "tool_search_call" | "mcp_call" | "local_shell_call" => Some(kind.to_owned()),
        "web_search_call" if !allow_web_search => Some(kind.to_owned()),
        _ => None,
    }
}

/// What a completed `webSearch` item looked up: its query, or the page it opened, which Code Mode
/// does not name (0.179.0).
fn searched(item: &Value) -> String {
    let action = &item["action"];
    let queries = action["queries"].as_array().into_iter().flatten();
    let texts = [&item["query"], &action["query"], &action["url"]];
    texts
        .into_iter()
        .chain(queries)
        .filter_map(Value::as_str)
        .find(|text| !text.trim().is_empty())
        .unwrap_or("a page of the results")
        .to_owned()
}

/// The closed list of notifications that show the model of the running turn writing new
/// content, and so extend its turn timeout ([`orcharness_kernel_core::engine::turn_deadline`]): its
/// text, plan and reasoning deltas, with a `delta` that is not empty. Each carries `threadId`
/// and `turnId` in the app-server schema (0.172.0, `codex app-server generate-json-schema`);
/// only those of this thread and this turn count. Everything else extends nothing: items
/// starting or completing (a native command's end is not the model writing), a reasoning
/// part announced, rate limits, token usage, warnings, an `error` announcing a retry, a
/// command's output, raw response items, server requests, another turn's or thread's
/// notifications, and any method not listed here.
const MODEL_ACTIVITY: &[&str] = &[
    "item/agentMessage/delta",
    "item/plan/delta",
    "item/reasoning/summaryTextDelta",
    "item/reasoning/textDelta",
];

/// Claude Code's early quota warnings (2.1.333, its `rateLimitType` table): a window of
/// this many minutes warns at the first use, in percent, reached while no more than this
/// share of the window has passed. Codex names its windows by length only: five hours and
/// a week, as Claude Code's `five_hour` and `seven_day`.
const QUOTA_WARNINGS: &[(i64, &[(i64, f64)])] = &[
    (300, &[(90, 0.72)]),
    (10_080, &[(75, 0.6), (50, 0.35), (25, 0.15)]),
];

/// The highest warning threshold a `RateLimitWindow` is past at `now` (Unix seconds), if
/// any ([`QUOTA_WARNINGS`]). Without `resetsAt`, how much of the window has passed is
/// unknown and only the use counts.
fn quota_threshold(window: &Value, now: f64) -> Option<i64> {
    let used = window["usedPercent"].as_f64()?;
    let minutes = window["windowDurationMins"].as_i64()?;
    let (_, thresholds) = QUOTA_WARNINGS
        .iter()
        .find(|(length, _)| *length == minutes)?;
    let length = minutes as f64 * 60.0;
    let passed = window["resetsAt"]
        .as_f64()
        .map(|reset| ((now - (reset - length)) / length).clamp(0.0, 1.0));
    thresholds
        .iter()
        .find(|(at, share)| used >= *at as f64 && passed.is_none_or(|p| p <= *share))
        .map(|(at, _)| *at)
}

/// A native command or patch as Codex starts it, journaled apart from its completion
/// (`codex.item`): a Stop after the n-th action counts it at the same point as the other
/// engines' tool calls. Its command line, or the paths its patch touches, are journaled with
/// it: a command a Stop interrupts never reaches `codex.item`, and what it ran must still be
/// readable. Codex's other items start silently.
fn started_action(params: &Value) -> Option<EngineStep> {
    let item = params.get("item")?;
    let kind = item.get("type").and_then(Value::as_str)?;
    let paths: Vec<&Value> = item["changes"]
        .as_array()
        .map(|changes| changes.iter().map(|c| &c["path"]).collect())
        .unwrap_or_default();
    matches!(kind, "commandExecution" | "fileChange").then(|| EngineStep::Event {
        kind: "codex.item_started".into(),
        payload: json!({ "type": kind, "id": item["id"], "turnId": params["turnId"],
            "command": item["command"], "paths": paths }),
    })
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

/// A user message as app-server's `UserInput` items: its text, then each image the user
/// joined to it as an `image` with a base64 `data:` URL, then each sound as an `audio`.
fn checklist(params: &Value) -> Option<EngineStep> {
    let todos = params["plan"]
        .as_array()?
        .iter()
        .filter_map(|step| {
            let content = step["step"].as_str()?;
            let status = match step["status"].as_str()? {
                "inProgress" | "in_progress" => "in_progress",
                "completed" => "completed",
                "pending" => "pending",
                _ => return None,
            };
            Some(json!({"content": content, "activeForm": content, "status": status}))
        })
        .collect::<Vec<_>>();
    Some(EngineStep::Event {
        kind: "codex.todo".into(),
        payload: json!({"todos": todos}),
    })
}

fn user_input(text: &str, images: &[ToolImage], sounds: &[Sound]) -> Value {
    let mut input = vec![json!({ "type": "text", "text": text })];
    input.extend(
        images
            .iter()
            .map(|image| json!({ "type": "image", "url": image.data_url() })),
    );
    input.extend(
        sounds
            .iter()
            .map(|sound| json!({ "type": "audio", "url": sound.data_url() })),
    );
    Value::Array(input)
}

fn steer_params(thread: &str, turn: &str, text: &str) -> Value {
    json!({ "threadId": thread, "expectedTurnId": turn, "input": user_input(text, &[], &[]) })
}

fn steer_reply(turn: &str, reply: Result<Value, super::client::ClientError>) -> SteeringResult {
    use super::client::ClientError;
    match reply {
        Ok(reply) if reply["turnId"] == turn => SteeringResult::Steered,
        Err(ClientError::Rpc { code: -32601, .. }) => SteeringResult::Unsupported,
        Err(ClientError::Rpc { .. }) => SteeringResult::Rejected,
        _ => SteeringResult::Uncertain,
    }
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
    // The harness's turn-limit note, an item apart from what the cell printed.
    if let Some(note) = turn_limit_note(result) {
        response["contentItems"]
            .as_array_mut()
            .expect("built above")
            .push(json!({ "type": "inputText", "text": note }));
    }
    response
}

enum PendingCall {
    Tool(Value),
    Question(Value),
    AsyncQuestion(async_input::Waiting),
}

impl PendingCall {
    /// A concurrent steer could be taken as the answer. Reject it immediately
    /// instead of letting it wait in the queue until the card closes.
    fn steering_override(&self) -> Option<SteeringLine> {
        match self {
            Self::AsyncQuestion(_) => Some(Box::new(|_| SteeringResult::Busy)),
            _ => None,
        }
    }

    fn abort(self, server: &mut AppServer) {
        let _ = match self {
            Self::Tool(id) => server.respond(&id, dynamic_response(false, "Operation aborted")),
            Self::Question(id) => server.respond_error(&id, -32000, "Operation aborted"),
            // A notification has no server request to abort. Never steer on stop.
            Self::AsyncQuestion(_) => return,
        };
    }
}

impl Engine for CodexEngine {
    fn connection(&self) -> Connection {
        if self.config.gateway.is_some() {
            return Connection::Openrouter;
        }
        // What Codex itself says it is signed in with, a key of ours included.
        match self.account.kind.as_deref() {
            Some("chatgpt") if self.config.secret_env.is_empty() => Connection::Account,
            Some("chatgpt" | "apiKey") => Connection::Api,
            _ => Connection::Other,
        }
    }

    fn cli_version(&self) -> Option<&str> {
        self.version.as_deref()
    }

    fn auxiliary(&self, instructions: &str) -> Result<Box<dyn Engine>, EngineError> {
        let mut config = self.config.clone();
        config.capabilities.agents = false;
        config.capabilities.workers = false;
        config.extra_instructions = Some(instructions.to_owned());
        let mut engine = Self::connect(config, self.turn_timeout)?;
        engine.activity_window = self.activity_window;
        engine.cwd = self.cwd.clone();
        engine.set_model(&self.turn_model)?;
        Ok(Box::new(engine))
    }
    fn web_search(
        &self,
        worktree: &Path,
        data_dir: &Path,
        deadline: &orcharness_kernel_core::harness::AgentDeadline,
    ) -> Option<Result<Box<dyn Engine>, EngineError>> {
        (self.config.mode == Mode::Orcharness).then(|| {
            let mut config = self.config.clone();
            config.model = self.turn_model.model.clone().or(config.model);
            let mut engine = Self::connect_web_search(config, worktree, data_dir, deadline)?;
            engine.set_model(&self.turn_model)?;
            Ok(Box::new(engine) as Box<dyn Engine>)
        })
    }

    fn searches_natively(&self) -> bool {
        self.web_search.is_none() && self.config.native_search()
    }

    fn supports_runtime(&self) -> bool {
        self.config.mode == Mode::Orcharness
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
            return Err(EngineError("tool call still pending".into()));
        }
        self.thread_id = None;
        self.thread_model = None;
        self.runtime_path = None;
        self.tools = None;
        Ok(())
    }
    fn adopt_conversation(
        &mut self,
        adopted: orcharness_kernel_core::engine::AdoptedConversation<'_>,
    ) -> Result<(), EngineError> {
        self.adopt(adopted)
    }
    fn takes_rules(&self) -> bool {
        self.config.mode == Mode::Orcharness
    }

    fn name(&self) -> &str {
        self.config.mode.name()
    }

    fn id(&self) -> &str {
        "codex"
    }

    fn withheld_env(&self) -> Vec<String> {
        orcharness_kernel_core::engine_env::withheld()
    }

    fn exited(&mut self) -> Option<orcharness_kernel_core::engine::EngineExit> {
        self.server.exit().or_else(|| {
            self.context_overflow.then(|| {
                orcharness_kernel_core::engine::EngineExit::stopped(
                    "Codex context window exceeded",
                    true,
                )
            })
        })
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
            // are never answered here: that would let the model continue. The tool calls
            // among them are answered as aborted once the interrupt is confirmed.
            let mut calls = Vec::new();
            while let Some(remaining) = limit.checked_duration_since(Instant::now()) {
                let (method, params) = match self.server.next_message(remaining) {
                    Ok(Some(Message::Notification { method, params })) => (method, params),
                    Ok(Some(Message::Request { id, method, .. })) => {
                        match method.as_str() {
                            "item/tool/call" => calls.push(PendingCall::Tool(id)),
                            "item/tool/requestUserInput" => calls.push(PendingCall::Question(id)),
                            _ => {}
                        }
                        continue;
                    }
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
                        // The turn is over: a call it left waiting can no longer let the
                        // model go on, and an answer keeps the thread free of a dangling
                        // call (the same text Claude gets, `engine/mcp.rs`).
                        for call in self.pending_call.take().into_iter().chain(calls.drain(..)) {
                            call.abort(&mut self.server);
                        }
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

    fn auto_compact(&self) -> orcharness_kernel_core::engine::AutoCompact {
        self.turn_model.model_context.auto_compact
    }

    fn needs_context_restart(&self, choice: &ModelChoice) -> bool {
        self.thread_id.is_some()
            && !self.awaits_first_message()
            && (self.turn_model.model_context != choice.model_context
                || (!choice.model_context.is_default() && self.turn_model.model != choice.model))
    }

    fn set_model(&mut self, choice: &ModelChoice) -> Result<(), EngineError> {
        if self.needs_context_restart(choice) {
            return Err(EngineError(
                "Codex context limits require a new thread with a recap".into(),
            ));
        }
        if *choice != self.turn_model && !choice.model_context.is_default() {
            self.config.context_config(choice, self.runtime)?;
        }
        if self.awaits_first_message() && self.turn_model.model_context != choice.model_context {
            // Its limits are those of its start: nothing was said there yet, another one opens.
            self.reset_context()?;
        }
        self.turn_model = choice.clone();
        self.check_model_choice = self.web_search.is_none() && *choice != ModelChoice::default();
        Ok(())
    }

    fn confirms_model_in_turn(&self) -> bool {
        true
    }

    fn confirmed_model_for_turn(&self) -> Option<ModelChoice> {
        self.confirmed_turn_model.clone()
    }

    /// The thread of the task (`thread/start`), which the first turn otherwise opens: the
    /// app-server already runs since the connection. No turn is started on it.
    fn warm(&mut self) -> Result<(), EngineError> {
        if self.web_search.is_some() || self.runtime {
            return Ok(());
        }
        self.ensure_thread().map(drop)
    }

    fn set_mode(&mut self, mode: PermissionMode) -> Result<(), EngineError> {
        self.plan = mode == PermissionMode::Plan;
        Ok(())
    }

    fn refusal(&self) -> Option<orcharness_kernel_core::refusal::Refusal> {
        self.refusal.clone()
    }

    fn attach_images(&mut self, images: Vec<ToolImage>) -> Result<(), EngineError> {
        self.images = images;
        Ok(())
    }

    fn attach_sounds(&mut self, sounds: Vec<Sound>) {
        self.sounds = sounds;
    }

    fn set_output_schema(
        &mut self,
        schema: Option<orcharness_kernel_core::output_schema::OutputSchema>,
    ) -> Result<(), EngineError> {
        if schema.is_some() && self.web_search.is_some() {
            return Err(EngineError(
                "outputSchema is unavailable on the web search helper".into(),
            ));
        }
        self.output_schema = schema;
        self.structured_reply = None;
        Ok(())
    }

    fn output_schema(&self) -> Option<&orcharness_kernel_core::output_schema::OutputSchema> {
        self.output_schema.as_ref()
    }

    fn start_turn(&mut self, consigne: &str) -> Result<(), EngineError> {
        self.dispatch_turn(consigne, &mut || Ok(()))
    }

    fn dispatch_turn(
        &mut self,
        consigne: &str,
        before_send: &mut dyn FnMut() -> Result<(), EngineError>,
    ) -> Result<(), EngineError> {
        self.confirmed_turn_model = None;
        if self.output_schema.is_some() && self.plan {
            return Err(EngineError(
                "outputSchema is unavailable in Plan mode".into(),
            ));
        }
        self.turn_completed = false;
        if self.context_overflow {
            self.reset_context()?;
            self.context_overflow = false;
        }
        self.refusal = None;
        self.structured_reply = None;
        let images = std::mem::take(&mut self.images);
        let mut sounds = std::mem::take(&mut self.sounds);
        let thread = self.ensure_thread()?;
        self.check_history_fits()?;
        if !sounds.is_empty() {
            let model = self.turn_model.model.as_ref();
            let model = model.or(self.thread_model.as_ref());
            if !model.is_some_and(|model| self.config.hears(model)) {
                sounds.clear();
            }
        }
        let noted = self.first_message(consigne);
        let consigne = noted.as_deref().unwrap_or(consigne);
        let mut params =
            json!({ "threadId": thread, "input": user_input(consigne, &images, &sounds) });
        if self
            .web_search
            .as_ref()
            .is_some_and(|scope| scope._sandbox.allow_web_search)
        {
            params["outputSchema"] = json!({
                "type": "object",
                "properties": {
                    "results": {
                        "type": "array",
                        "items": {
                            "type": "object",
                            "properties": {
                                "title": { "type": "string" },
                                "url": { "type": "string" },
                                "snippet": { "type": "string" }
                            },
                            "required": ["title", "url", "snippet"],
                            "additionalProperties": false
                        }
                    }
                },
                "required": ["results"],
                "additionalProperties": false
            });
        } else if let Some(schema) = &self.output_schema {
            params["outputSchema"] = schema.document().clone();
        }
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
        before_send()?;
        let result = self
            .server
            .request("turn/start", params, self.config.request_timeout)
            .map_err(err)?;
        let turn = result
            .pointer("/turn/id")
            .and_then(Value::as_str)
            .ok_or_else(|| EngineError(format!("turn/start without an id: {result}")))?;
        self.turn_id = Some(turn.to_owned());
        self.first_message_sent();
        self.asked_items.clear();
        self.last_activity = None;
        self.deadline = Some(Instant::now() + self.turn_timeout);
        self.turn_tokens.clear();
        self.last_request_tokens = None;
        self.queued =
            (!images.is_empty()).then(|| orcharness_kernel_core::engine::user_images(&images));
        Ok(())
    }

    fn next(&mut self, last: Option<ToolResult>) -> Result<EngineStep, EngineError> {
        self.next_guarded(last, &mut || Ok(()))
    }

    fn supports_steering(&self) -> bool {
        self.web_search.is_none()
    }

    /// `turn/steer` on the running turn: Codex gives the message to its model with its next
    /// request, after the result of the tool that runs.
    fn steering_line(&self) -> Option<SteeringLine> {
        if let Some(line) = self
            .pending_call
            .as_ref()
            .and_then(PendingCall::steering_override)
        {
            return Some(line);
        }
        let (thread, turn) = (self.thread_id.clone()?, self.turn_id.clone()?);
        let server = self.server.side_requests()?;
        let timeout = self.config.request_timeout.min(Duration::from_secs(5));
        Some(Box::new(move |text| {
            let request = steer_params(&thread, &turn, text);
            steer_reply(&turn, server.request("turn/steer", request, timeout))
        }))
    }

    fn next_with_steering(
        &mut self,
        last: Option<ToolResult>,
        poll: &mut SteeringPoll<'_>,
    ) -> Result<EngineStep, EngineError> {
        self.receive(last, &mut || Ok(()), poll)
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

    fn watch_stop(&mut self, stop: orcharness_kernel_core::engine::StopProbe) {
        self.stop_probe = stop;
    }

    /// Once its turn was started (`turn/start` answered), a stop of the turn is looked at
    /// every second the loop waits, and returned as an error with its reason: the turn then
    /// ends by its usual stop path (`stop_with_usage`). Before that, nothing changes.
    fn next_guarded(
        &mut self,
        last: Option<ToolResult>,
        guard: &mut dyn FnMut() -> Result<(), EngineError>,
    ) -> Result<EngineStep, EngineError> {
        self.receive(last, guard, &mut |_| Ok(()))
    }
}

impl CodexEngine {
    /// `turn/start` validates the overrides but its reply has no model. Once the turn
    /// starts, read the loaded thread's applied settings.
    /// These are the app-server's configuration, not provider execution telemetry.
    fn read_configured_model(&mut self, thread: &str) -> Option<ModelChoice> {
        let response = self
            .server
            .request(
                "thread/read",
                json!({"threadId": thread, "includeTurns": false}),
                self.config.request_timeout,
            )
            .ok()?;
        let current = &response["thread"];
        if current["id"] != thread {
            return None;
        }
        let model = current["model"]
            .as_str()
            .filter(|model| !model.is_empty())?;
        Some(ModelChoice {
            model_context: self.turn_model.model_context,
            model: Some(model.to_owned()),
            effort: current["reasoningEffort"].as_str().map(str::to_owned),
            // `serviceTier` is an explicit persistent override accepted by
            // `turn/start`, but is not part of the thread/read summary.
            fast: self.turn_model.fast.clone(),
        })
    }

    fn steer(&self, text: &str) -> SteeringResult {
        self.steering_line()
            .map_or(SteeringResult::Unavailable, |line| line(text))
    }

    fn receive(
        &mut self,
        last: Option<ToolResult>,
        guard: &mut dyn FnMut() -> Result<(), EngineError>,
        poll: &mut SteeringPoll<'_>,
    ) -> Result<EngineStep, EngineError> {
        guard()?;
        self.stopped_turn()?;
        if let Some(result) = last {
            let pending = self
                .pending_call
                .take()
                .ok_or_else(|| EngineError("tool result without a pending call".into()))?;
            // A sub-agent or a card can take minutes: the limit is on the engine's own time.
            self.last_activity = None;
            self.deadline = Some(Instant::now() + self.turn_timeout);
            match pending {
                PendingCall::Tool(id) => self.server.respond(&id, tool_response(&result)),
                PendingCall::AsyncQuestion(waiting) => {
                    let current = self.thread_id.as_deref().zip(self.turn_id.as_deref());
                    let text = waiting.answer(current, &result, &self.stop_probe)?;
                    async_input::delivered(self.steer(&text))?;
                    Ok(())
                }
                PendingCall::Question(id) => match result {
                    ToolResult::Completed { output, .. } => {
                        let answers: serde_json::Map<String, Value> = output["answers"]
                            .as_object()
                            .into_iter()
                            .flatten()
                            .map(|(key, values)| (key.clone(), json!({ "answers": values })))
                            .collect();
                        self.server.respond(&id, json!({ "answers": answers }))
                    }
                    ToolResult::Denied { reason, .. } => {
                        self.server.respond_error(&id, -32000, &reason)
                    }
                },
            }
            .map_err(err)?;
        }
        loop {
            guard()?;
            self.stopped_turn()?;
            if let Some(step) = self.queued.take() {
                return Ok(step);
            }
            let Some(deadline) = self.turn_deadline() else {
                return Ok(EngineStep::Done);
            };
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                self.interrupt();
                self.deadline = None;
                return Err(EngineError(format!(
                    "Codex turn longer than {} s: interrupted",
                    self.turn_timeout.as_secs()
                )));
            }
            poll(&mut |text| self.steer(text))?;
            let message = self
                .server
                .next_message(remaining.min(Duration::from_secs(1)))
                .map_err(err)?;
            // Classified before `handle`, which forgets the turn once it completes; recorded
            // after it, never once the deadline the message was waited for has passed.
            let fresh = message.as_ref().is_some_and(|m| self.model_activity(m));
            let step = message.map(|m| self.handle(m)).transpose()?.flatten();
            if fresh {
                if let Some(at) =
                    orcharness_kernel_core::engine::live_activity(deadline, Instant::now())
                {
                    self.last_activity = Some(at);
                }
            }
            if let Some(step) = step {
                return Ok(step);
            }
        }
    }
}

impl CodexEngine {
    /// Whether `message` is the model of the running turn producing ([`MODEL_ACTIVITY`]).
    fn model_activity(&self, message: &Message) -> bool {
        let Message::Notification { method, params } = message else {
            return false;
        };
        let ours = |key: &str, id: Option<&str>| {
            id.is_some() && params.get(key).and_then(Value::as_str) == id
        };
        MODEL_ACTIVITY.contains(&method.as_str())
            && ours("turnId", self.turn_id.as_deref())
            && ours("threadId", self.thread_id.as_deref())
            && params["delta"]
                .as_str()
                .is_some_and(|delta| !delta.is_empty())
    }

    /// When the running turn is cut: the turn timeout, or the activity window after the
    /// model's last new output, whichever is later, up to the ceiling. `None` between turns.
    /// A turn is accepted once `turn/start` was answered, which is when its deadline is set
    /// and its stop watched (`stopped_turn`). Only the receive loop waits for it.
    fn turn_deadline(&self) -> Option<Instant> {
        self.deadline.map(|deadline| {
            orcharness_kernel_core::engine::turn_deadline(
                deadline,
                self.turn_timeout,
                true,
                self.last_activity,
                self.activity_window,
            )
        })
    }

    /// The stop of a started turn, as an error with its reason; `Ok` before the turn
    /// started or once it ended.
    fn stopped_turn(&self) -> Result<(), EngineError> {
        match self.deadline {
            Some(_) => self.stop_probe.check(),
            None => Ok(()),
        }
    }

    /// The model of the running turn, as the budget prices it: a fast tier apart.
    fn turn_model_name(&self, params: &Value) -> Option<String> {
        let model = self
            .turn_model
            .model
            .as_ref()
            .or(self.thread_model.as_ref())?;
        Some(usage_model(model, self.turn_model.fast.as_deref(), params))
    }
}

/// A tier with no known price must stay apart even when only the notification
/// says it. Do not copy arbitrary tier strings into the journal's model name.
fn usage_model(model: &str, speed: Option<&str>, params: &Value) -> String {
    let tokens = &params["tokenUsage"];
    if !matches!(speed, None | Some("standard" | "default"))
        || ![params, tokens, &tokens["total"], &tokens["last"]]
            .into_iter()
            .all(usage::standard_service_tier)
    {
        format!("{model}{FAST_SUFFIX}")
    } else {
        model.to_owned()
    }
}

/// One request of a Codex turn (`tokenUsage.last`), for the budget: its input counts
/// cache reads and writes. Unspecified write durations use the long rate.
fn request_tokens(last: &Value, model: Option<String>) -> TokenUsage {
    let field = |key: &str| last.get(key).and_then(Value::as_u64).unwrap_or(0);
    let cached = field("cachedInputTokens");
    let written = field("cacheWriteInputTokens");
    TokenUsage {
        model,
        input: field("inputTokens")
            .saturating_sub(cached)
            .saturating_sub(written),
        cache_read: cached,
        cache_write_long: written,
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

    /// A server with `codemode: false`: its tools are dynamic tools of the thread, after
    /// `run_code`, and their calls are served.
    #[test]
    fn a_search_is_told_by_its_query_or_its_page() {
        for (item, told) in [
            (json!({ "query": "AI news" }), "AI news"),
            (
                json!({ "query": "", "action": { "queries": ["", "chips"] } }),
                "chips",
            ),
            (
                json!({ "query": "", "action": { "url": "https://a.test/" } }),
                "https://a.test/",
            ),
            (
                json!({ "query": "", "action": { "type": "other" } }),
                "a page of the results",
            ),
        ] {
            assert_eq!(searched(&item), told, "{item}");
        }
    }

    #[test]
    fn a_native_mcp_tool_is_a_dynamic_tool_of_the_thread() {
        let capabilities = Capabilities {
            mcp: true,
            mcp_tools: vec![orcharness_kernel_core::engine::ToolSpec {
                name: "gh_get-issue".into(),
                description: "Get one issue".into(),
                input_schema: json!({ "type": "object" }),
            }]
            .into(),
            ..Capabilities::default()
        };
        let specs = tool_specs(&capabilities);
        assert_eq!(specs[0]["name"], TOOL_NAME);
        assert_eq!(
            specs[1],
            json!({ "type": "function", "name": "gh_get-issue",
                    "description": "Get one issue", "inputSchema": { "type": "object" } })
        );
        assert!(capabilities.offers("gh_get-issue"));
        assert!(!Capabilities::default().offers("gh_get-issue"));
    }

    #[test]
    fn codex_plan_updates_use_todowrite_statuses_and_allow_an_empty_list() {
        let params = json!({"plan": [
            {"step":"Read","status":"completed"},
            {"step":"Edit","status":"inProgress"},
            {"step":"Test","status":"pending"},
        ]});
        let Some(EngineStep::Event { kind, payload }) = checklist(&params) else {
            panic!("no checklist");
        };
        assert_eq!(kind, "codex.todo");
        assert_eq!(
            payload,
            json!({"todos": [
                {"content":"Read","activeForm":"Read","status":"completed"},
                {"content":"Edit","activeForm":"Edit","status":"in_progress"},
                {"content":"Test","activeForm":"Test","status":"pending"},
            ]})
        );
        assert!(
            matches!(checklist(&json!({"plan": []})), Some(EngineStep::Event { payload, .. }) if payload == json!({"todos": []}))
        );
    }

    /// The search's profile denies the data directory whether its engine ran with no
    /// profile (`engine.sandbox` off) or with one, whose own denied folders it keeps: the
    /// one Codex is given, with a program installed elsewhere than the data.
    #[test]
    fn a_search_never_reads_the_data_directory_whatever_its_engine_had() {
        if orcharness_kernel_sandbox::testing::backend_or_skip().is_none()
            || orcharness_kernel_sandbox::unwrapped()
        {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("data");
        let private = dir.path().join("private");
        let search = WebSearchSandbox::new(dir.path(), &data).unwrap();
        // Its engine unconfined, then confined with a denied folder of its own.
        let parents = [
            None,
            Some(orcharness_kernel_sandbox::EngineSandbox {
                denied: vec![private.clone()],
                ..Default::default()
            }),
        ];
        for parent in parents {
            let kept = parent.is_some();
            let mut config = CodexConfig::isolated(&data);
            config.sandbox = parent;
            let config = web_search_config(config, &search).unwrap();
            let profile = config
                .sandbox
                .unwrap()
                .profile(&dir.path().join("install"), &[]);
            assert!(profile.denied.contains(&data), "{:?}", profile.denied);
            assert_eq!(
                profile.denied.contains(&private),
                kept,
                "{:?}",
                profile.denied
            );
            assert!(!profile.readable.contains(&data), "{:?}", profile.readable);
        }
    }

    #[test]
    fn a_native_command_or_patch_is_journaled_as_it_starts() {
        let started = |kind: &str| {
            started_action(&json!({ "turnId": "U1", "item": { "type": kind, "id": "c1",
                "command": "cat ../oracle.py", "changes": [{ "path": "a/b.py", "kind": "update" }] } }))
        };
        for kind in ["commandExecution", "fileChange"] {
            match started(kind) {
                Some(EngineStep::Event {
                    kind: event,
                    payload,
                }) => {
                    assert_eq!(event, "codex.item_started");
                    assert_eq!(payload["type"], kind);
                    // What it runs is journaled before a Stop can cut it short.
                    assert_eq!(payload["command"], "cat ../oracle.py");
                    assert_eq!(payload["paths"], json!(["a/b.py"]));
                }
                other => panic!("{kind}: {other:?}"),
            }
        }
        assert!(started("agentMessage").is_none());
        assert!(started_action(&json!({})).is_none());
    }

    #[cfg(unix)]
    #[test]
    fn web_search_falls_back_to_fake_codex_and_validates_the_result() {
        use orcharness_kernel_core::engine::ScriptedEngine;
        use orcharness_kernel_core::harness::AgentDeadline;
        use orcharness_kernel_core::permissions::{Decision, StaticApprover};
        use orcharness_kernel_core::{Harness, HarnessConfig, NullSink};
        use std::sync::Arc;

        fn fallback(
            data: &Path,
            worktree: &Path,
            deadline: &AgentDeadline,
            _: &orcharness_kernel_core::harness::Borrowable<'_>,
        ) -> Result<Box<dyn Engine>, EngineError> {
            let mode = std::fs::read_to_string(data.join("fixture-mode")).map_err(err)?;
            let mut config = CodexConfig::isolated(data);
            config.program = vec![
                "/usr/bin/env".into(),
                format!("FAKE_LOG={}", data.join("fake.log").display()).into(),
                format!("FAKE_SIGNED_IN={}", u8::from(mode != "signed-out")).into(),
                format!("FAKE_WEB_BAD={}", u8::from(mode == "malformed")).into(),
                format!(
                    "FAKE_WEB_TOOL={}",
                    if mode == "forbidden-tool" {
                        "exec_command"
                    } else {
                        ""
                    }
                )
                .into(),
                format!("FAKE_VERSION={}", CODEX_VERSION).into(),
                orcharness_kernel_python::find_python()
                    .expect("fixture needs Python")
                    .into(),
                concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fake_app_server.py").into(),
            ];
            let search = WebSearchSandbox::new(worktree, data)?;
            // The fake is deliberately unsandboxed. The production constructor
            // sets the engine profile before using this transport.
            let mut engine = CodexEngine::connect_session(
                config,
                Duration::from_secs(5),
                Some(deadline.clone()),
                Some(search),
            )?;
            engine.set_model(&ModelChoice {
                model: Some("gpt-6.1-sol".into()),
                ..ModelChoice::default()
            })?;
            Ok(Box::new(engine))
        }

        if orcharness_kernel_sandbox::testing::backend_or_skip().is_none()
            || orcharness_kernel_sandbox::unwrapped()
        {
            return;
        }
        let Some(python) = orcharness_kernel_python::find_python() else {
            orcharness_kernel_sandbox::testing::skip(
                "Python unavailable for the scripted transport",
            );
            return;
        };
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("project");
        std::fs::create_dir(&folder).unwrap();
        let data = dir.path().join("data");
        let mut config = HarnessConfig::new(&data);
        config.python = Some(python);
        config.web_search_fallback = Some(fallback);
        let harness = Harness::open(
            config,
            Arc::new(StaticApprover(Decision::Allow)),
            Arc::new(NullSink),
        )
        .unwrap();
        let mut task = harness
            .create_task_in_folder_with(&folder, "codex-search", PermissionMode::Full, None)
            .unwrap();
        for (mode, expected) in [
            ("valid", "Codex result"),
            ("malformed", "invalid JSON list"),
            ("signed-out", "no ChatGPT account signed in"),
            ("forbidden-tool", "functions.exec_command"),
        ] {
            std::fs::write(data.join("fixture-mode"), mode).unwrap();
            // The parent models a driver without native web search, such as ACP.
            let mut parent = ScriptedEngine::from_cells(&["orcharness.web_search('test search')"]);
            harness.run_turn(&mut task, "Search", &mut parent).unwrap();
            let events = harness.journal().task_events(&task.id).unwrap();
            let outcome = &events
                .iter()
                .rev()
                .find(|event| event.kind == "kernel.result")
                .unwrap()
                .payload["outcome"];
            let field = if mode == "valid" { "value" } else { "error" };
            assert!(
                outcome[field]
                    .as_str()
                    .is_some_and(|text| text.contains(expected)),
                "{outcome}"
            );
            if mode == "forbidden-tool" {
                let result = &events
                    .iter()
                    .rev()
                    .find(|event| event.kind == "host.result")
                    .unwrap()
                    .payload;
                assert_eq!(result["ok"], false);
                assert!(result["error"].as_str().unwrap().contains(expected));
            }
        }
        let events = harness.journal().task_events(&task.id).unwrap();
        let starts: Vec<_> = events
            .iter()
            .filter(|event| event.kind == "runtime.auxiliary_started")
            .collect();
        assert_eq!(starts.len(), 3);
        for start in starts {
            assert_eq!(start.payload["role"], "web_search");
            assert_eq!(start.payload["engine"], "codex");
            assert_eq!(start.payload["version"], CODEX_VERSION);
        }
        let usage: Vec<_> = events
            .iter()
            .filter(|event| event.kind == "budget.usage")
            .collect();
        assert_eq!(usage.len(), 2);
        assert!(usage
            .iter()
            .all(|event| event.payload["added"]["tokens"] == 15));
        let frames = std::fs::read_to_string(data.join("fake.log")).unwrap();
        let frames: Vec<Value> = frames
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        let argv = frames[0]["argv"].as_array().unwrap();
        assert!(argv.contains(&json!("web_search=\"live\"")));
        for name in ["code_mode_host", "standalone_web_search"] {
            assert!(argv
                .windows(2)
                .any(|args| args[0] == "--disable" && args[1] == name));
        }
        assert!(argv.windows(2).any(|args| {
            args[0] == "-c"
                && args[1]
                    .as_str()
                    .is_some_and(|arg| arg.starts_with("model_catalog_json="))
        }));
        let thread = frames
            .iter()
            .find(|frame| frame["received"]["method"] == "thread/start")
            .unwrap();
        let params = &thread["received"]["params"];
        assert_ne!(params["cwd"], json!(task.worktree.path));
        assert_eq!(params["sandbox"], "read-only");
        assert_eq!(params["approvalPolicy"], "never");
        assert_eq!(params["ephemeral"], true);
        assert_eq!(params["dynamicTools"], json!([]));
        assert_eq!(params["environments"], json!([]));
        let turn = frames
            .iter()
            .find(|frame| frame["received"]["method"] == "turn/start")
            .unwrap();
        let schema = &turn["received"]["params"]["outputSchema"];
        assert_eq!(schema["required"], json!(["results"]));
        let results = &schema["properties"]["results"];
        assert_eq!(results["type"], "array");
        assert_eq!(
            results["items"]["required"],
            json!(["title", "url", "snippet"])
        );
    }

    #[cfg(unix)]
    fn fake_search_with_mcp(
        keep: &str,
        extra_tool: &str,
        user_input: &str,
    ) -> Option<(Result<String, EngineError>, Vec<Value>)> {
        let (result, frames) = fake_isolated(keep, extra_tool, user_input, true)?;
        let observed = frames
            .into_iter()
            .filter_map(|frame| {
                if frame["received"]["method"] == "thread/start" {
                    return Some(json!("thread/start"));
                }
                frame.get("search_mcp_servers").map(|servers| {
                    json!([
                        servers["fixture"]["enabled"],
                        servers["two.words"]["enabled"]
                    ])
                })
            })
            .collect();
        Some((result, observed))
    }

    #[cfg(unix)]
    fn fake_isolated(
        keep: &str,
        extra_tool: &str,
        user_input: &str,
        allow_web_search: bool,
    ) -> Option<(Result<String, EngineError>, Vec<Value>)> {
        if orcharness_kernel_sandbox::testing::backend_or_skip().is_none()
            || orcharness_kernel_sandbox::unwrapped()
        {
            return None;
        }
        let Some(python) = orcharness_kernel_python::find_python() else {
            orcharness_kernel_sandbox::testing::skip(
                "Python unavailable for the scripted transport",
            );
            return None;
        };
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("fake.log");
        let mut config = CodexConfig::isolated(dir.path());
        config.program = vec![
            "/usr/bin/env".into(),
            format!("FAKE_LOG={}", log.display()).into(),
            "FAKE_SIGNED_IN=1".into(),
            format!("FAKE_WEB_MCP_KEEP={keep}").into(),
            format!("FAKE_WEB_TOOL={extra_tool}").into(),
            format!("FAKE_WEB_INPUT={user_input}").into(),
            format!("FAKE_VERSION={CODEX_VERSION}").into(),
            python.into(),
            concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fake_app_server.py").into(),
        ];
        std::fs::create_dir(&config.codex_home).unwrap();
        let config_file = config.codex_home.join("config.toml");
        let original = "[mcp_servers.fixture]\ncommand = 'unused'\n\
                        [mcp_servers.\"two.words\"]\ncommand = 'unused'\n";
        std::fs::write(&config_file, original).unwrap();
        let timeout = Duration::from_secs(5);
        let deadline = AgentDeadline::with_timeout(timeout, Default::default());
        let mut search = WebSearchSandbox::new(dir.path(), &dir.path().join("data")).unwrap();
        search.allow_web_search = allow_web_search;
        let mut engine =
            CodexEngine::connect_session(config, timeout, Some(deadline), Some(search)).unwrap();
        let result = engine.start_turn("test search").and_then(|()| {
            let mut answer = String::new();
            loop {
                match engine.next(None)? {
                    EngineStep::Say { text } => answer = text,
                    EngineStep::Done => break Ok(answer),
                    _ => {}
                }
            }
        });
        drop(engine);
        assert_eq!(std::fs::read_to_string(config_file).unwrap(), original);

        let frames = std::fs::read_to_string(log).unwrap();
        assert!(
            !frames.lines().any(|line| {
                let frame: Value = serde_json::from_str(line).unwrap();
                frame["received"]["id"] == "web-input"
            }),
            "the auxiliary must never answer a user input request"
        );
        let frames = frames
            .lines()
            .map(|line| serde_json::from_str::<Value>(line).unwrap())
            .collect();
        Some((result, frames))
    }

    #[cfg(unix)]
    #[test]
    fn a_codex_side_question_has_an_ephemeral_thread_with_no_project_or_tools() {
        let Some((answer, frames)) = fake_isolated("", "", "", false) else {
            return;
        };
        assert_eq!(answer.unwrap(), "Side answer fixture");
        let thread = frames
            .iter()
            .find(|frame| frame["received"]["method"] == "thread/start")
            .unwrap();
        let params = &thread["received"]["params"];
        assert_eq!(params["ephemeral"], true);
        assert_eq!(params["dynamicTools"], json!([]));
        assert_eq!(params["environments"], json!([]));
        assert_eq!(params["approvalPolicy"], "never");
        assert_eq!(params["sandbox"], "read-only");
        assert!(frames
            .iter()
            .all(|frame| frame["received"]["method"] != "thread/resume"));
        let turn = frames
            .iter()
            .find(|frame| frame["received"]["method"] == "turn/start")
            .unwrap();
        assert!(turn["received"]["params"]["outputSchema"].is_null());

        let (answer, _) = fake_isolated("", "run_code", "", false).unwrap();
        assert!(answer
            .unwrap_err()
            .0
            .contains("exposes a tool during the side question"));
    }

    #[cfg(unix)]
    #[test]
    fn web_search_disables_both_declared_servers_before_starting_a_thread() {
        let Some((result, observed)) = fake_search_with_mcp("", "", "") else {
            return;
        };
        assert!(result.unwrap().contains("Codex result"));
        assert_eq!(
            observed,
            [
                json!([true, true]),
                json!([false, false]),
                json!("thread/start")
            ]
        );
    }

    #[cfg(unix)]
    #[test]
    fn web_search_refuses_and_names_a_server_when_its_disable_is_unconfirmed() {
        let Some((result, observed)) = fake_search_with_mcp("two.words", "", "") else {
            return;
        };
        let error = result.unwrap_err().0;
        assert!(error.contains("MCP server \"two.words\""), "{error}");
        assert_eq!(observed, [json!([true, true]), json!([false, true])]);
    }

    #[cfg(unix)]
    #[test]
    fn web_search_refuses_and_names_an_executing_tool() {
        let Some((result, _)) = fake_search_with_mcp("", "exec_command", "") else {
            return;
        };
        assert_eq!(
            result.unwrap_err().0,
            "Codex exposes a tool forbidden during the web search: functions.exec_command"
        );
    }

    #[cfg(unix)]
    #[test]
    fn web_search_fails_if_codex_calls_a_user_input_tool() {
        for (mode, tool) in [
            ("sync", "functions.request_user_input"),
            ("async", "functions.request_user_input_async"),
        ] {
            let Some((result, _)) = fake_search_with_mcp("", "", mode) else {
                return;
            };
            assert_eq!(
                result.unwrap_err().0,
                format!("Codex called a tool forbidden during the web search: {tool}")
            );
        }
    }

    #[test]
    fn web_search_requires_an_explicitly_disabled_server_and_an_isolated_policy() {
        let mut config = json!({"config": {
            "web_search": "live", "sandbox_mode": "read-only", "approval_policy": "never",
            "mcp_servers": { "fixture": { "enabled": false } },
        }});
        assert!(verify_search_config(&config, &[], true).is_ok());
        config["config"]["mcp_servers"]["fixture"] = json!({});
        assert!(verify_search_config(&config, &[], true)
            .unwrap_err()
            .0
            .contains("fixture"));
        config["config"]["mcp_servers"] = json!({});
        assert!(verify_search_config(&config, &["fixture".into()], true)
            .unwrap_err()
            .0
            .contains("fixture"));
        config["config"]["sandbox_mode"] = json!("workspace-write");
        assert!(verify_search_config(&config, &[], true)
            .unwrap_err()
            .0
            .contains("isolated"));
    }

    #[test]
    fn reported_cache_writes_and_service_tiers_do_not_guess_a_cheaper_price() {
        use orcharness_kernel_core::harness::cost;
        let usage = json!({
            "inputTokens":1000, "cachedInputTokens":800, "cacheWriteInputTokens":50,
            "outputTokens":300, "reasoningOutputTokens":120,
        });
        let tokens = request_tokens(&usage, Some("gpt-6.3-astra".into()));
        assert_eq!(
            (tokens.input, tokens.cache_read, tokens.cache_write_long),
            (150, 800, 50)
        );
        assert_eq!(tokens.total(), 1300);
        assert!((cost(&tokens).unwrap() - 0.01452).abs() < 1e-12);
        assert_eq!(
            cost(&request_tokens(&usage, Some("gpt-6.1-sol".into()))),
            None
        );
        let model = "gpt-6.3-astra";
        for tier in [None, Some("standard"), Some("default")] {
            assert_eq!(usage_model(model, tier, &json!({})), model);
        }
        for (speed, report) in [
            (Some("priority"), json!({})),
            (None, json!({"serviceTier":"unknown"})),
            (None, json!({"tokenUsage":{"last":{"serviceTier":"fast"}}})),
            (None, json!({"tokenUsage":{"serviceTier":42}})),
        ] {
            let name = usage_model(model, speed, &report);
            assert_eq!(cost(&request_tokens(&usage, Some(name))), None);
        }
    }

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

    /// The rules block reaches `developerInstructions` as orcharness gave it, in orcharness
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
