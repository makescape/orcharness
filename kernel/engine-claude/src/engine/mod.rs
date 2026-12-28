//! `Engine` over one long-lived `claude -p` process (stream-json both ways).
//! One process per task: the conversation, like a Codex thread, spans turns.
//!
//! Orcharness mode: orcharness hosts the MCP server `kernel` on the control channel
//! (`mcp_message` requests) and exposes `run_code`, plus `delegate` when the task
//! can delegate. Each `tools/call`
//! becomes a harness `UseTool`; the answer goes back as the MCP result. Any
//! permission prompt (`can_use_tool`, ours aside in plan mode) or other host request is refused, and a
//! session that reports any other tool is stopped: fail closed.
//! Dropping the engine kills the process, which ends any request in flight.
//!
//! - [`mcp`]: what orcharness's MCP server answers outside a tool call
//! - [`control`]: the session check and the requests of Claude Code
//! - [`events`]: what Claude Code says during a turn
//! - [`usage`]: tokens of a turn and of a session
//! - [`catalog`]: the models it declares
//! - [`account`]: who is signed in and the quotas left, from `get_usage`
//! - [`adopt`]: a conversation of the machine's own Claude Code gone on with
mod account;
mod adopt;
mod catalog;
mod control;
mod events;
mod input;
mod mcp;
mod plan_preview;
mod refusal;
mod usage;

pub use account::{probe, AccountProbe};
pub use adopt::{conversation_account, OTHER_ACCOUNT};
pub use catalog::models;
pub use mcp::mcp_reply;

use crate::stream::{ClaudeProcess, StreamError};
use crate::{accounts, auth, context, ClaudeConfig, Mode, CLI_ACCOUNT_CHANGED, MCP_SERVER};
use catalog::DEFAULT_MODEL;
use mcp::{answer_during_interrupt, answer_outside_turn, tool_result, ABORTED};
use orcharness_kernel_core::engine::AutoCompact;
use orcharness_kernel_core::engine::{
    Engine, EngineError, EngineExit, EngineStep, ModelChoice, SessionTitleReply,
    SessionTitleRequest, SteeringLine, SteeringPoll, SteeringResult, StoppedUsage, TokenUsage,
    ToolResult,
};
use orcharness_kernel_core::permissions::PermissionMode;
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

/// Name announced for the Python cell tool on the harness MCP server.
pub const TOOL_NAME: &str = "run_code";
/// Name Claude Code gives the tool of orcharness's MCP server.
pub const TOOL_ID: &str = "mcp__kernel__run_code";
const ASK_USER_QUESTION: &str = "AskUserQuestion";
const PROPOSE_PLAN: &str = "propose_plan";
const PROPOSE_PLAN_ID: &str = "mcp__kernel__propose_plan";
const UNANSWERED: &str =
    "The user did not answer. Continue with your recommended options and record them as assumptions.";
const PLAN_INSTRUCTIONS: &str =
    "In Plan mode, read the relevant code first. Before presenting the plan, use AskUserQuestion for decisions that change the plan and that the repository cannot answer. \
    Ask in one call with up to 4 questions and 2 to 4 options each, the recommended option first. Record the answers as decisions and any unanswered choices as assumptions. \
    Omit an open-questions section and never ask the questions in prose. Call propose_plan once with only the complete Markdown plan, starting with its title, without a greeting or closing remark. \
    After the call, end the turn with at most one short sentence. Do not repeat or summarize the plan or its questions.";

/// Same, for `delegate`, present when the task can delegate.
pub const DELEGATE_ID: &str = "mcp__kernel__delegate";

/// Whether Claude Code's `id` is a tool of orcharness's server that this session offers:
/// `run_code`, and `delegate` or the worker tools when the task has them.
pub fn is_ours(capabilities: &orcharness_kernel_core::engine::Capabilities, id: &str) -> bool {
    id.strip_prefix(&format!("mcp__{}__", crate::MCP_SERVER))
        .is_some_and(|name| capabilities.offers(name))
}

/// `--allowedTools`: leave run_code for Claude's Auto classifier on every turn.
pub fn allowed_tools(capabilities: &orcharness_kernel_core::engine::Capabilities) -> String {
    capabilities
        .tools()
        .iter()
        .map(|tool| format!("mcp__{}__{}", crate::MCP_SERVER, tool.name))
        .collect::<Vec<_>>()
        .join(",")
}

const CONTEXT_TIMEOUT: Duration = Duration::from_secs(5);
/// How long a stop waits for the receipt of its interrupt, when no deadline bounds it.
const STOP_INTERRUPT: Duration = Duration::from_secs(10);
/// How long a failed renewal of the CLI's token stands for the checks that follow it
/// ([`Engine::exited`]): the host's two checks before one message come milliseconds apart and
/// share one attempt; the check after a failed turn and the next message's first one are
/// apart by the user, and the latter tries again.
const RENEWAL_RETRY: Duration = Duration::from_secs(5);

fn client_uuid() -> String {
    use std::sync::atomic::{AtomicU64, Ordering};
    static SERIAL: AtomicU64 = AtomicU64::new(0);
    let seed = format!(
        "{:?}:{}:{}",
        std::time::SystemTime::now(),
        std::process::id(),
        SERIAL.fetch_add(1, Ordering::Relaxed)
    );
    let key = orcharness_kernel_core::harness::runtime_session_key(&seed);
    // The hex digest after the key's prefix, whatever that prefix: slicing at a fixed offset broke
    // when `escape-task-` became `orcharness-task-` (0.2.0), and the SDK bridge refuses the result.
    let h = key.rsplit('-').next().unwrap_or_default();
    assert!(
        h.len() >= 32 && h.bytes().all(|b| b.is_ascii_hexdigit()),
        "runtime_session_key must end with a hex digest: {key}"
    );
    format!(
        "{}-{}-4{}-a{}-{}",
        &h[..8],
        &h[8..12],
        &h[13..16],
        &h[17..20],
        &h[20..32]
    )
}

const CLI_NOT_LOGGED_IN: &str =
    "the machine's Claude Code is no longer signed in: `claude auth login` in a terminal, or pick another account";
const NOT_LOGGED_IN: &str =
    "no Claude account signed in: sign Claude Code in on this machine (`claude auth login`), sign in under Plan and usage, or run `orcharness-kernel login --engine claude`";
/// The CLI's login was renewed on the machine while this process still ran on the access
/// token it was started with, which the renewal revoked: the login itself is fine. A
/// diagnostic only: the host says the restart that follows, the CLI command restarts nothing.
const CLI_TOKEN_STALE: &str =
    "the Claude Code sign-in was renewed on the machine while Claude still ran with the old one";

#[derive(Clone, Copy, PartialEq, Eq)]
enum ClaudePermissionMode {
    Default,
    Plan,
    /// The harness's own Plan: Claude Code stays in `default` and the kernel refuses every write.
    /// Claude Code's `plan` would tell the model to write a plan
    /// file and call `ExitPlanMode`. The SDK bridge exposes `AskUserQuestion` and `propose_plan`.
    KernelPlan,
    Auto,
}

impl ClaudePermissionMode {
    fn wire(self) -> &'static str {
        match self {
            Self::Default => "default",
            Self::Plan => "plan",
            Self::KernelPlan => "default",
            Self::Auto => "auto",
        }
    }
}

enum PendingCall {
    Tool {
        request_id: Value,
        rpc_id: Value,
    },
    Permission {
        request_id: Value,
        tool_use_id: String,
        input: Value,
    },
    Question {
        request_id: Value,
        tool_use_id: String,
        questions: Value,
    },
}

/// Its session loaded again ([`Engine::restore_session`]), at most once per engine.
#[derive(Default)]
struct NativeResume {
    /// A load was tried: a refused one is never tried again by this engine.
    tried: bool,
    /// Loaded: its first prompt says so ([`orcharness_kernel_core::engine::RESUMED_NOTE`]).
    pending_note: bool,
    /// Its first prompt says that the conversation comes from outside
    /// ([`orcharness_kernel_core::engine::ADOPTED_NOTE`]).
    adopted_note: bool,
    /// The notes of the session to load ([`Engine::set_loaded_notes`]), `Some` once given.
    notes: Option<Option<String>>,
    /// A refused load, journaled with the next turn (`engine.claude.resume`, `loaded: false`).
    said: Vec<EngineStep>,
}

/// Claude Code engine that drives turns over the CLI stream or the Agent SDK bridge.
pub struct ClaudeEngine {
    config: ClaudeConfig,
    native: NativeResume,
    process: Option<ClaudeProcess>,
    cwd: Option<PathBuf>,
    web_search: Option<orcharness_kernel_core::engine::WebSearchSandbox>,
    web_search_version: Option<String>,
    turn_timeout: Duration,
    /// The turn timeout, counted from the prompt or the last tool result sent back.
    deadline: Option<Instant>,
    /// [`orcharness_kernel_core::engine::ACTIVITY_WINDOW`]; zero for a web search, bounded by its
    /// own deadline.
    activity_window: Duration,
    /// The last new text or reasoning of the current request once its prompt was accepted
    /// (`events::fresh_output`), since the prompt or the last tool result: what extends the
    /// turn timeout.
    last_activity: Option<Instant>,
    /// Foreground progress, or when orcharness last gave Claude Code a prompt or tool result.
    last_progress: Instant,
    /// A main-thread response in orcharness mode has started without a text or tool block.
    awaiting_answer: bool,
    /// That response hit the output limit before producing an answer: `next` interrupts
    /// Claude Code, which would otherwise retry with the reasoning dropped.
    reasoning_cut: bool,
    /// Reasoning cuts left to Claude Code in the current harness turn.
    thinking_resumptions: u8,
    /// The cut left the session usable and calls for the short continuation.
    output_cut_before_answer: bool,
    prompt_accepted: bool,
    pending_call: Option<PendingCall>,
    steps: VecDeque<EngineStep>,
    session_id: Option<String>,
    prompt_id: Option<String>,
    /// The messages added to the running turn that no result named yet, in their order.
    /// Shared with [`Engine::steering_line`], which adds one while the turn's thread runs a tool.
    steer_prompts: Arc<Mutex<Vec<String>>>,
    /// `total_cost_usd` of the last result: Claude Code reports the running
    /// total of the session, the journal gets each turn's share.
    session_cost_usd: Option<f64>,
    /// The turn's context breakdown was asked for: once per turn.
    context_read: bool,
    auth_failed: bool,
    /// The last between-turns renewal of the CLI's token that failed ([`Engine::exited`]):
    /// when, and its error, which a turn refused as signed out reports. Cleared by a check
    /// that finds a usable token.
    cli_renewal_failed: Option<(Instant, String)>,
    /// Model of the last assistant message: Claude Code can switch mid-session.
    model: Option<String>,
    catalog_models: BTreeMap<String, String>,
    foreground_model: Option<String>,
    init_choice: Option<ModelChoice>,
    result_model: Option<String>,
    model_refused: bool,
    last_model_mismatch: Option<(String, String)>,
    /// API requests already journaled: Claude Code repeats a request's id
    /// and usage on each of its content blocks.
    requests: HashSet<String>,
    /// The settled tokens of the turn, per model, for the task's budget.
    turn_tokens: Option<Vec<TokenUsage>>,
    /// Tokens settled before a queued steer began a new provider turn.
    steering_usage: Vec<TokenUsage>,
    /// Cumulative tokens announced by each request until the terminal usage is settled.
    request_usage: BTreeMap<String, TokenUsage>,
    streaming_request: Option<String>,
    plan_preview: Option<(u64, plan_preview::PlanPreview)>,
    /// The last thinking block of the response being read, until the next block says what it
    /// was ([`Self::thinking_update`]).
    pending_thinking: Vec<events::LastThinking>,
    /// When each streamed request's `message_start` came (Unix ms), and its model: the
    /// request is journaled once its stream ends, with its output (`end_streamed_request`).
    streamed_requests: BTreeMap<String, (i64, Value)>,
    /// Tool ids answered by the host or already reported as refused by Claude Code.
    handled_permissions: HashSet<String>,
    /// Error text for denials recorded in result.permission_denials without an advisory frame.
    tool_errors: BTreeMap<String, String>,
    /// Set once the process is stopped mid-turn: its late messages would leak into the next turn.
    stopped: Option<String>,
    /// How the process ended, once it has: a stop, or its own end (DEV-ESC-100).
    exit: Option<EngineExit>,
    /// Failed turn: returned once the events queued before it (usage, refusal) are journaled.
    failed: Option<String>,
    /// The failed turn left a session a new turn goes on from (`events::continuable`).
    continuable: bool,
    /// `rate_limit_info` of this turn's last `rejected` rate-limit event.
    rejected_window: Option<Value>,
    /// `error` of this turn's last assistant message that had one.
    assistant_error: Option<String>,
    /// Why the provider refused the failed turn ([`refusal::classify`]).
    refusal: Option<orcharness_kernel_core::refusal::Refusal>,
    /// With the refusal fallback on, the fallback model refused this turn too
    /// (`model_refusal_no_fallback`): [`Engine::refused_by_every_model`].
    refused_by_every_model: bool,
    permission_mode: ClaudePermissionMode,
    applied_permission_mode: Option<ClaudePermissionMode>,
    /// The running turn's stop ([`Engine::watch_stop`]), watched once the provider took
    /// the prompt.
    stop_probe: orcharness_kernel_core::engine::StopProbe,
    /// Joined by the user to the next prompt.
    input: input::UserInput,
    /// Latest Claude Code account status read for this engine.
    pub account: auth::Status,
}

/// A new id for a session Claude Code keeps (`--session-id`, the SDK's `sessionId`): known
/// before it starts, so the task journals it before anything of its first turn can fail.
fn reserve_session(config: &mut ClaudeConfig) -> Option<String> {
    if !config.keeps_sessions() || config.resume_session.is_some() {
        return config.resume_session.clone();
    }
    let id = config.requested_session.get_or_insert_with(client_uuid);
    Some(id.clone())
}

fn err(error: impl std::fmt::Display) -> EngineError {
    EngineError(error.to_string())
}

/// Who is signed in, as `claude auth status` says; refused when nobody is. The CLI's
/// login is read in its own configuration, on the host. The default account without a
/// login of its own runs on the CLI's when that one is signed in: `config` becomes it.
fn signed_in(config: &mut ClaudeConfig) -> Result<auth::Status, EngineError> {
    let account = if config.account.is_cli() {
        auth::cli_status(config)
    } else {
        auth::status(config)
    }
    .map_err(err)?;
    if account.logged_in {
        if config
            .cli_session_identity
            .as_ref()
            .is_some_and(|expected| account.session_identity().as_ref() != Some(expected))
        {
            return Err(EngineError(CLI_ACCOUNT_CHANGED.into()));
        }
        return Ok(account);
    }
    if let Some(cli) = config.on_cli_login() {
        if let Ok(status) = auth::cli_status(&cli) {
            if status.logged_in {
                *config = cli;
                return Ok(status);
            }
        }
    }
    Err(EngineError(if config.account.is_cli() {
        CLI_NOT_LOGGED_IN.into()
    } else {
        NOT_LOGGED_IN.into()
    }))
}

/// The account Claude Code says it runs on when it answers `initialize`, when it names one
/// signed in: a token source and an address. `None` leaves the question to
/// `claude auth status`: signed out (`tokenSource: none`, checked by the contract tests),
/// an API key, or an answer of another shape.
fn account_signed_in(initialized: &Value) -> Option<auth::Status> {
    let account = initialized.get("account")?;
    let text = |value: &Value| value.as_str().filter(|s| !s.is_empty()).map(str::to_owned);
    let source = text(&account["tokenSource"]).filter(|source| source != "none")?;
    let email = text(&account["email"])?;
    let organization = &account["organization"];
    Some(auth::Status {
        logged_in: true,
        auth_method: Some(source),
        email: Some(email),
        subscription: text(&account["subscriptionType"]),
        organization: text(organization)
            .or_else(|| text(&organization["name"]))
            .or_else(|| text(&organization["uuid"])),
        account_id: text(&account["accountUuid"]).or_else(|| text(&account["accountId"])),
        organization_id: text(&organization["uuid"]),
        config_dir: None,
    })
}

struct LaunchFailure {
    error: EngineError,
    exit: Option<EngineExit>,
    spawn_failed: bool,
    model_refused: bool,
}

impl LaunchFailure {
    fn setup(error: impl std::fmt::Display) -> Self {
        Self {
            error: err(error),
            exit: None,
            spawn_failed: false,
            model_refused: false,
        }
    }

    fn spawn(error: StreamError) -> Self {
        Self {
            spawn_failed: match &error {
                StreamError::Spawn(io) | StreamError::SpawnBridge(io) => {
                    io.kind() != std::io::ErrorKind::PermissionDenied
                }
                _ => false,
            },
            ..Self::setup(error)
        }
    }
}

/// Claude Code's process in `cwd` and its answer to `initialize`: no message is sent. A
/// failure of `initialize` comes with how the process ended. A stop of the turn (`stop`) seen
/// while it waits for that answer gives the start up: the process is dropped, which ends it.
///
/// The SDK bridge was chosen by its path ([`crate::sdk::program`]): replaced since by another
/// build, it no longer matches its `bridge.json`, answers another protocol, or ends before it
/// answers `initialize` (an older one refuses an argument it does not know). The launch then
/// falls back once to the bridge shipped with the application, and says so.
fn launch(
    config: &ClaudeConfig,
    cwd: &Path,
    web_search: Option<&orcharness_kernel_core::engine::WebSearchSandbox>,
    turn_timeout: Duration,
    stop: &orcharness_kernel_core::engine::StopProbe,
) -> Result<(ClaudeProcess, Value), LaunchFailure> {
    launch_or_shipped(
        config,
        cwd,
        web_search,
        turn_timeout,
        stop,
        crate::sdk::shipped,
    )
}

/// [`launch`], the shipped bridge given by `shipped`.
fn launch_or_shipped(
    config: &ClaudeConfig,
    cwd: &Path,
    web_search: Option<&orcharness_kernel_core::engine::WebSearchSandbox>,
    turn_timeout: Duration,
    stop: &orcharness_kernel_core::engine::StopProbe,
    shipped: impl FnOnce() -> Option<PathBuf>,
) -> Result<(ClaudeProcess, Value), LaunchFailure> {
    let refused = match launch_with(config, cwd, web_search, turn_timeout, stop) {
        Err(failure)
            if failure.error.0 == crate::sdk::MISMATCH
                || failure.error.0.starts_with(BRIDGE_ENDED) =>
        {
            failure
        }
        launched => return launched,
    };
    let Some(chosen) = &config.sdk_bridge else {
        return Err(refused);
    };
    let Some(shipped) = shipped().filter(|shipped| shipped != chosen) else {
        return Err(refused);
    };
    eprintln!("{}", fallback_note(chosen, &refused.error.0, &shipped));
    let mut config = config.clone();
    config.sdk_bridge = Some(shipped);
    launch_with(&config, cwd, web_search, turn_timeout, stop)
}

/// The log line of a fallback: the kind of refusal only, never the error's text, whose
/// stderr tail may hold a provider key.
fn fallback_note(chosen: &Path, refused: &str, shipped: &Path) -> String {
    let kind = if refused == crate::sdk::MISMATCH {
        crate::sdk::MISMATCH
    } else {
        BRIDGE_ENDED
    };
    format!(
        "[orcharness] Claude SDK bridge {} refused ({kind}): falling back to the shipped bridge {}",
        chosen.display(),
        shipped.display()
    )
}

/// An SDK bridge that ended before it answered: its output closed, or its input was closed
/// when the request was written (`EPIPE`), whichever came first.
fn ended_before_answer(error: &StreamError) -> bool {
    match error {
        StreamError::Closed(_) => true,
        StreamError::Write(error) => error.kind() == std::io::ErrorKind::BrokenPipe,
        _ => false,
    }
}

/// Heads the error of an SDK bridge whose output closed before it answered `initialize`.
const BRIDGE_ENDED: &str = "the Claude SDK bridge stopped before answering initialize";

/// applyFlagSettings merges into the running session. Null removes an override,
/// including an earlier Off choice, without writing the user's settings file.
fn compact_settings(policy: AutoCompact) -> Result<Value, EngineError> {
    let disabled = (policy == AutoCompact::Off).then_some(false);
    let window = match policy {
        AutoCompact::Auto | AutoCompact::Off => None,
        AutoCompact::Tokens(n @ 100_000..=1_000_000) => Some(n),
        _ => {
            return Err(EngineError(
                "Claude auto-compaction expects auto, off or 100000 to 1000000 tokens".into(),
            ))
        }
    };
    Ok(json!({"subtype":"apply_flag_settings", "settings":{
        "autoCompactWindow": window, "autoCompactEnabled": disabled,
        "precomputeCompactionEnabled": disabled, "idleCompaction": disabled
    }}))
}

fn launch_with(
    config: &ClaudeConfig,
    cwd: &Path,
    web_search: Option<&orcharness_kernel_core::engine::WebSearchSandbox>,
    turn_timeout: Duration,
    stop: &orcharness_kernel_core::engine::StopProbe,
) -> Result<(ClaudeProcess, Value), LaunchFailure> {
    if let Some(bridge) = &config.sdk_bridge {
        if !crate::sdk::still_speaks(bridge) {
            return Err(LaunchFailure::setup(crate::sdk::MISMATCH));
        }
    }
    let command = if let Some(search) = web_search {
        config.one_shot_command(cwd, search)
    } else {
        config.agent_command(cwd, turn_timeout)
    }
    .map_err(LaunchFailure::setup)?;
    let mut process = ClaudeProcess::spawn(command).map_err(LaunchFailure::spawn)?;
    let mut request = json!({ "subtype": "initialize" });
    if config.mode == Mode::Orcharness && web_search.is_none() {
        request["sdkMcpServers"] = json!([MCP_SERVER]);
    }
    let initialized = process.control_watched(
        request,
        config.request_timeout,
        &mut answer_outside_turn(config.capabilities.clone()),
        &mut || stop.check().map_err(|error| error.0),
    );
    let initialized = match initialized {
        Ok(initialized) => initialized,
        Err(StreamError::Stopped(reason)) => return Err(LaunchFailure::setup(reason)),
        Err(error) => {
            let model_refused = matches!(error, StreamError::ModelSelection { .. });
            let error = match &config.sdk_bridge {
                Some(_) if ended_before_answer(&error) => format!("{BRIDGE_ENDED}: {error}"),
                _ => error.to_string(),
            };
            let exit = process
                .exit()
                .unwrap_or_else(|| EngineExit::stopped(&error, false));
            return Err(LaunchFailure {
                error: EngineError(error),
                exit: Some(exit),
                spawn_failed: false,
                model_refused,
            });
        }
    };
    if config.sdk_bridge.is_some()
        && (initialized["bridgeVersion"].as_u64() != Some(crate::sdk::PROTOCOL_VERSION)
            || initialized["sdkVersion"] != crate::sdk::version().map_err(LaunchFailure::setup)?)
    {
        return Err(LaunchFailure::setup(crate::sdk::MISMATCH));
    }
    if config.sdk_bridge.is_some()
        && web_search.is_none()
        && !config.harness_compaction
        && config.auto_compact != AutoCompact::Auto
    {
        process
            .control_watched(
                compact_settings(config.auto_compact).map_err(LaunchFailure::setup)?,
                config.request_timeout,
                &mut answer_outside_turn(config.capabilities.clone()),
                &mut || stop.check().map_err(|error| error.0),
            )
            .map_err(LaunchFailure::setup)?;
    }
    Ok((process, initialized))
}

impl ClaudeEngine {
    fn send_turn(
        &mut self,
        consigne: &str,
        before_send: &mut dyn FnMut() -> Result<(), EngineError>,
    ) -> Result<(), EngineError> {
        // Taken before anything can fail: a prompt that never left keeps none for the next.
        let images = std::mem::take(&mut self.input.images);
        self.prompt_accepted = false;
        self.model_refused = false;
        self.init_choice = None;
        self.result_model = None;
        self.continuable = false;
        self.rejected_window = None;
        self.assistant_error = None;
        self.refusal = None;
        self.refused_by_every_model = false;
        self.awaiting_answer = false;
        self.reasoning_cut = false;
        self.output_cut_before_answer = false;
        self.auth_failed = false;
        if let Some(reason) = &self.stopped {
            return Err(EngineError(format!("Claude session stopped: {reason}")));
        }
        let session = self.session_id.clone().unwrap_or_default();
        let (mode, applied) = (self.permission_mode, self.applied_permission_mode);
        let (timeout, capabilities) = (
            self.config.request_timeout,
            self.config.capabilities.clone(),
        );
        let stop = self.stop_probe.clone();
        let kernel_plan = self.sdk_kernel_plan();
        let consigne = if kernel_plan {
            std::borrow::Cow::Owned(format!("{PLAN_INSTRUCTIONS}\n\n{consigne}"))
        } else {
            std::borrow::Cow::Borrowed(consigne)
        };
        self.ensure_process()?;
        if Some(mode) != applied {
            // Unknown until its answer: Claude Code applies a mode before it confirms it, so
            // a wait cut short (a stop, a timeout) leaves the next prompt to send it again.
            self.applied_permission_mode = None;
            let mut request = json!({ "subtype": "set_permission_mode", "mode": mode.wire() });
            if self.config.sdk_bridge.is_some() {
                request["kernelPlan"] = json!(kernel_plan);
            }
            let process = self.ensure_process()?;
            process
                .control_watched(
                    request,
                    timeout,
                    &mut answer_outside_turn(capabilities.clone()),
                    &mut || stop.check().map_err(|error| error.0),
                )
                .map_err(err)?;
            self.applied_permission_mode = Some(mode);
        }
        // A stop raised while a control wait above got its answer in the same `STOP_POLL`
        // slice: looked at once more, so the prompt is never sent after it.
        self.stop_probe.check()?;
        let prompt_id = client_uuid();
        let process = self.ensure_process()?;
        before_send()?;
        process
            .send(&json!({
                "type": "user",
                "message": { "role": "user", "content": input::content(&consigne, &images) },
                "parent_tool_use_id": null,
                "session_id": session,
                "uuid": prompt_id,
            }))
            .map_err(err)?;
        self.steps.clear();
        if !images.is_empty() {
            self.steps
                .push_back(orcharness_kernel_core::engine::user_images(&images));
        }
        self.prompt_id = Some(prompt_id);
        self.steers().clear();
        self.turn_tokens = None;
        self.steering_usage.clear();
        self.foreground_model = None;
        self.request_usage.clear();
        self.streaming_request = None;
        self.pending_thinking.clear();
        self.plan_preview = None;
        self.streamed_requests.clear();
        self.handled_permissions.clear();
        self.tool_errors.clear();
        self.context_read = false;
        self.last_progress = Instant::now();
        self.last_activity = None;
        self.deadline = Some(self.last_progress + self.turn_timeout);
        Ok(())
    }

    /// Account selected at connection, including the fallback to Claude Code's login.
    pub fn account_id(&self) -> &str {
        self.config.account.as_str()
    }

    /// Refuses to go on without a Claude sign-in. Call `set_cwd` with the
    /// task worktree before the first turn.
    /// Without orcharness's sandbox nothing is spawned, not even `claude auth status`.
    pub fn connect(mut config: ClaudeConfig, turn_timeout: Duration) -> Result<Self, EngineError> {
        orcharness_kernel_sandbox::require().map_err(err)?;
        let account = signed_in(&mut config)?;
        Ok(Self::new(config, turn_timeout, account))
    }

    /// [`Self::connect`] for a session prepared ahead of its first message, in `cwd`, with
    /// what [`Engine::warm`] starts: Claude Code's process and its `initialize`, whose
    /// answer names the account signed in (`account`, as `engine::probe` reads it). When it
    /// does, that is the sign-in check, and `claude auth status` is not run: one start of
    /// Claude Code instead of two, which an AppContainer makes wait one after the other
    /// (`docs/agents/prepared-sessions.md`). When it names none (signed out, an API key, a
    /// version that says otherwise), `claude auth status` decides as in `connect`: refused,
    /// the process started is stopped. A process that did not start leaves everything to
    /// `connect`, then to `warm` and the first turn, which say why. No message is sent, so
    /// no model is asked.
    pub fn connect_started(
        mut config: ClaudeConfig,
        turn_timeout: Duration,
        cwd: PathBuf,
    ) -> Result<Self, EngineError> {
        orcharness_kernel_sandbox::require().map_err(err)?;
        if config.cli_token_only() {
            let mut engine = Self::connect(config, turn_timeout)?;
            engine.set_cwd(cwd);
            return Ok(engine);
        }
        reserve_session(&mut config);
        let started = launch(&config, &cwd, None, turn_timeout, &Default::default()).ok();
        let Some((process, initialized)) = started else {
            let mut engine = Self::connect(config, turn_timeout)?;
            engine.set_cwd(cwd);
            return Ok(engine);
        };
        // Refused: `process` is dropped, which stops it.
        let was_cli = config.account.is_cli();
        let account = match account_signed_in(&initialized) {
            Some(account) => account,
            None => signed_in(&mut config)?,
        };
        // Moved to the CLI's login: the process started on the default account's folder
        // is dropped, the first turn starts one on the CLI's.
        let process = (was_cli || !config.account.is_cli()).then_some(process);
        let mut engine = Self::new(config, turn_timeout, account);
        engine.catalog_models = catalog::model_resolutions(&initialized);
        engine.cwd = Some(cwd);
        engine.process = process;
        Ok(engine)
    }

    fn new(mut config: ClaudeConfig, turn_timeout: Duration, account: auth::Status) -> Self {
        let newly_bound = config.cli_token_only() && config.cli_session_identity.is_none();
        if newly_bound {
            let identity = account.session_identity();
            config.work_dir = config
                .work_dir
                .join(identity.as_deref().unwrap_or("unverified"));
            config.cli_session_identity = identity;
        }
        let session_id = reserve_session(&mut config);
        Self {
            config,
            native: NativeResume::default(),
            process: None,
            cwd: None,
            web_search: None,
            web_search_version: None,
            turn_timeout,
            deadline: None,
            activity_window: orcharness_kernel_core::engine::ACTIVITY_WINDOW,
            last_activity: None,
            last_progress: Instant::now(),
            awaiting_answer: false,
            reasoning_cut: false,
            thinking_resumptions: 0,
            output_cut_before_answer: false,
            prompt_accepted: false,
            pending_call: None,
            steps: VecDeque::new(),
            session_id,
            prompt_id: None,
            steer_prompts: Arc::default(),
            session_cost_usd: None,
            context_read: false,
            auth_failed: false,
            cli_renewal_failed: None,
            model: None,
            catalog_models: BTreeMap::new(),
            foreground_model: None,
            init_choice: None,
            result_model: None,
            model_refused: false,
            last_model_mismatch: None,
            requests: HashSet::new(),
            turn_tokens: None,
            steering_usage: Vec::new(),
            request_usage: BTreeMap::new(),
            streaming_request: None,
            plan_preview: None,
            pending_thinking: Vec::new(),
            streamed_requests: BTreeMap::new(),
            handled_permissions: HashSet::new(),
            tool_errors: BTreeMap::new(),
            stopped: None,
            exit: None,
            failed: None,
            continuable: false,
            rejected_window: None,
            assistant_error: None,
            refusal: None,
            refused_by_every_model: false,
            permission_mode: ClaudePermissionMode::Default,
            applied_permission_mode: Some(ClaudePermissionMode::Default),
            stop_probe: Default::default(),
            input: Default::default(),
            account,
        }
    }

    /// Claude Code as a one-shot search runs it: on the search's own profile, which
    /// denies the data directory whatever profile `config` had (none when its engine
    /// ran unconfined).
    pub(crate) fn web_search_config(
        mut config: ClaudeConfig,
        search: &orcharness_kernel_core::engine::WebSearchSandbox,
    ) -> Result<ClaudeConfig, EngineError> {
        if search.allow_web_search && config.gateway.is_some() {
            return Err(EngineError(
                "this Claude provider offers no native search".into(),
            ));
        }
        // One search, never kept: its command line says `--no-session-persistence`.
        config.persist_session = false;
        config.requested_session = None;
        config.resume_session = None;
        // The parent's denied roots stay (a private folder it was kept out of), the data's added.
        let parent = config.sandbox.take().map(|s| s.denied).unwrap_or_default();
        let mut sandbox = search.profile_paths();
        sandbox.denied.extend(parent);
        config.sandbox = Some(sandbox);
        config.mode = Mode::Orcharness;
        config.sdk_bridge = None;
        Ok(config)
    }

    /// Connect a fresh read-only session with no tools or persisted history for one side question.
    pub fn connect_side_question(
        config: ClaudeConfig,
        worktree: &Path,
        data_dir: &Path,
        deadline: &orcharness_kernel_core::harness::AgentDeadline,
    ) -> Result<Self, EngineError> {
        let scope = orcharness_kernel_core::engine::WebSearchSandbox::for_side_question(
            worktree, data_dir,
        )?;
        let mut config = Self::web_search_config(config, &scope)?;
        config.request_timeout = Duration::from_secs(5).min(deadline.remaining().map_err(err)?);
        config.refusal_fallback = false;
        let mut engine = Self::connect(config, deadline.remaining().map_err(err)?)?;
        engine.cwd = Some(scope.cwd.clone());
        engine.web_search = Some(scope);
        engine.activity_window = Duration::ZERO;
        Ok(engine)
    }

    /// Starts a dedicated, sandboxed web-search session under the provided deadline.
    pub fn connect_web_search(
        config: ClaudeConfig,
        worktree: &Path,
        data_dir: &Path,
        deadline: &orcharness_kernel_core::harness::AgentDeadline,
    ) -> Result<Self, EngineError> {
        let search = orcharness_kernel_core::engine::WebSearchSandbox::new(worktree, data_dir)?;
        let mut config = Self::web_search_config(config, &search)?;
        config.request_timeout = config
            .request_timeout
            .min(deadline.remaining().map_err(err)?);
        let mut engine = Self::connect(config, deadline.remaining().map_err(err)?)?;
        let mut probe = engine.config.clone();
        probe.request_timeout = Duration::from_secs(5).min(deadline.remaining().map_err(err)?);
        engine.web_search_version = auth::installed_version(&probe).ok().flatten();
        engine.config.request_timeout = engine
            .config
            .request_timeout
            .min(deadline.remaining().map_err(err)?);
        engine.cwd = Some(search.cwd.clone());
        engine.web_search = Some(search);
        // Its turn timeout is the search's own deadline: activity never extends it.
        engine.activity_window = Duration::ZERO;
        Ok(engine)
    }

    /// How long the spent turn timeout still waits after the model's last new output
    /// ([`orcharness_kernel_core::engine::turn_deadline`]). The host and the CLI keep
    /// [`orcharness_kernel_core::engine::ACTIVITY_WINDOW`]; tests shorten it.
    pub fn set_activity_window(&mut self, window: Duration) {
        self.activity_window = window;
    }

    /// Working directory of the Claude process: the task worktree. Fixed once it runs.
    pub fn set_cwd(&mut self, cwd: PathBuf) {
        if self.process.is_none() {
            self.cwd = Some(cwd);
        }
    }

    /// Reserved or restored Claude Code session ID, when session persistence is enabled.
    pub fn session_id(&self) -> Option<&str> {
        self.session_id.as_deref()
    }

    fn ensure_process(&mut self) -> Result<&mut ClaudeProcess, EngineError> {
        if self.process.is_none() {
            let cwd = self
                .cwd
                .clone()
                .ok_or_else(|| EngineError("working folder not set (set_cwd)".into()))?;
            let started = launch(
                &self.config,
                &cwd,
                self.web_search.as_ref(),
                self.turn_timeout,
                &self.stop_probe,
            );
            match started {
                Ok((process, initialized)) => {
                    self.catalog_models = catalog::model_resolutions(&initialized);
                    self.process = Some(process);
                }
                Err(failure) => {
                    // Said like any end of the process: the host starts another one.
                    if failure.exit.is_some() {
                        self.exit = failure.exit;
                    }
                    self.model_refused = failure.model_refused;
                    return Err(failure.error);
                }
            }
        }
        Ok(self.process.as_mut().expect("process just set"))
    }

    /// Interrupts the running turn, then stops the process: the conversation
    /// cannot go on cleanly, later turns fail with `reason`. `cap`: stopped for a cap
    /// (budget, time limit), which is not a crash.
    fn stop(&mut self, reason: &str, cap: bool) {
        self.stop_until(reason, cap, None);
    }

    /// [`Self::stop`] within `until`, when one is given: reading how a bridge ended, its
    /// interrupt (written without blocking past it) and its close get only what is left of
    /// it, never their own 2 s, 10 s and 2 s.
    fn stop_until(&mut self, reason: &str, cap: bool, until: Option<Instant>) {
        if let Some(mut process) = self.process.take() {
            let left = |until: Instant| until.saturating_duration_since(Instant::now());
            // Ended on its own: that is the cause. Otherwise orcharness stops it now.
            self.exit = match until {
                Some(until) => process.exit_within(left(until)),
                None => process.exit(),
            };
            if self.exit.is_none() {
                let wait = until.map_or(STOP_INTERRUPT, |until| left(until).min(STOP_INTERRUPT));
                if !wait.is_zero() {
                    let interrupt_deadline = Instant::now() + wait;
                    let _ = process.control(
                        json!({ "subtype": "interrupt", "cancel_queued": true }),
                        wait,
                        &mut answer_during_interrupt(
                            self.config.capabilities.clone(),
                            interrupt_deadline,
                        ),
                    );
                }
            }
            if let Some(until) = until {
                process.close_within(left(until));
            }
        }
        if self.exit.is_none() {
            self.exit = Some(EngineExit::stopped(reason, cap));
        }
        self.deadline = None;
        self.pending_call = None;
        self.stopped = Some(reason.to_owned());
    }

    /// On the CLI's login under the engine sandbox ([`ClaudeConfig::cli_token_only`]): whether
    /// the running process carries an access token that is no longer the CLI's current one,
    /// read again from the CLI's file, a token about to expire renewed by the CLI first
    /// ([`accounts::cli_access_token`], a wait of up to the request timeout). `Err`: the CLI's
    /// login is not usable, said as `cli_access_token` says it. Never the refresh token; the
    /// tokens are never shown.
    fn cli_token_stale(&self) -> Result<bool, String> {
        let Some(process) = self
            .process
            .as_ref()
            .filter(|_| self.config.cli_token_only())
        else {
            return Ok(false);
        };
        let login = accounts::cli_access_token(&accounts::cli_credentials_file(), || {
            auth::renew_cli_login(&self.config).map_err(|e| e.to_string())
        })?;
        Ok(!process.carries(&login.token))
    }

    /// Why a turn Claude Code refused as signed out failed: an access token the CLI renewed
    /// since this process started, the renewal that failed before it, a CLI login that is not
    /// usable, or really no login. The CLI's file is only read ([`accounts::cli_current_token`]):
    /// this runs while a result is handled, an interrupt's drain included, and never waits for
    /// a renewal. A failed renewal kept from before ([`Engine::exited`]) is said only while it
    /// still holds: not once the file has another usable token, which the next check reads.
    fn auth_failure(&self, detail: &str) -> String {
        let now = self
            .process
            .as_ref()
            .filter(|_| self.config.cli_token_only())
            .map(|process| {
                accounts::cli_current_token(&accounts::cli_credentials_file())
                    .map(|(login, usable)| (!process.carries(&login.token), usable))
            });
        let kept = self.cli_renewal_failed.as_ref().map(|(_, error)| error);
        match (now, kept) {
            (Some(Ok((true, usable))), kept) if usable || kept.is_none() => {
                format!("{CLI_TOKEN_STALE} ({detail})")
            }
            (_, Some(renewal)) => format!("{renewal} ({detail})"),
            (Some(Err(unusable)), None) => format!("{unusable} ({detail})"),
            _ if self.config.account.is_cli() => format!("{CLI_NOT_LOGGED_IN} ({detail})"),
            _ => format!("{NOT_LOGGED_IN} ({detail})"),
        }
    }

    /// When the running request is cut: the turn timeout, or, once the prompt was accepted,
    /// the activity window after the model's last new output, whichever is later, up to the
    /// ceiling. `None` between turns. Only the receive loop waits for it: a recovery keeps the
    /// turn timeout.
    fn turn_deadline(&self) -> Option<Instant> {
        self.deadline.map(|deadline| {
            orcharness_kernel_core::engine::turn_deadline(
                deadline,
                self.turn_timeout,
                self.prompt_accepted,
                self.last_activity,
                self.activity_window,
            )
        })
    }
}

impl ClaudeEngine {
    fn recover_request(&mut self, reason: &str) -> Result<(), EngineError> {
        // The turn timeout, never the deadline activity extended, bounds the receipt of new
        // frames, as before: a recovery that has not ended by then fails as a cap. A terminal
        // result already buffered can still be settled after it when the receipt never came
        // (`interrupt_request`), then the engine is torn down.
        let until = (Instant::now() + self.config.request_timeout)
            .min(self.deadline.expect("active request"));
        match self.interrupt_request(reason, until) {
            Ok(true) => Ok(()),
            Ok(false) => {
                self.stop(reason, true);
                Err(EngineError(reason.to_owned()))
            }
            Err(error) => {
                self.stop(&error.0, false);
                Err(error)
            }
        }
    }

    /// A receipt acknowledges the command. Only the active prompt's terminal result settles it.
    /// New frames are read until `until`; past it, only a result already buffered.
    fn interrupt_request(&mut self, reason: &str, until: Instant) -> Result<bool, EngineError> {
        let mut answer = answer_during_interrupt(self.config.capabilities.clone(), until);
        let receipt = self.process.as_mut().expect("active process").control(
            json!({ "subtype": "interrupt", "cancel_queued": true }),
            until.saturating_duration_since(Instant::now()),
            &mut answer,
        );
        if let Ok(receipt) = &receipt {
            let contains = |field: &str, id: Option<&str>| {
                id.is_some_and(|id| {
                    receipt[field]
                        .as_array()
                        .is_some_and(|ids| ids.iter().any(|value| value == id))
                })
            };
            if contains("still_queued", self.prompt_id.as_deref())
                || self
                    .steers()
                    .iter()
                    .any(|id| contains("still_queued", Some(id)))
            {
                // An older bridge may pass a receipt without supporting queue cancellation.
                // Do not feed another prompt to this process while stopped work can still run.
                if let Some(process) = self.process.take() {
                    process.close_within(Duration::ZERO);
                }
                return Ok(false);
            }
            if contains("cancelled", self.prompt_id.as_deref()) {
                // No result follows a prompt cancelled before the provider received it.
                return Ok(true);
            }
        }
        loop {
            let process = self.process.as_mut().expect("active process");
            let wait = until.saturating_duration_since(Instant::now());
            // Read until the deadline even when the interrupt was refused (the bridge's
            // `session.interrupt()` can throw while the request still ends on its own); past
            // it, a result already buffered is still settled.
            let message = if !wait.is_zero() {
                process.next(wait).ok().flatten()
            } else {
                process.next_queued()
            };
            let Some(message) = message else {
                return Ok(false);
            };
            if message["type"] == "control_request" {
                answer(process, &message).map_err(err)?;
                continue;
            }
            if !self.matches_active_turn(&message) {
                continue;
            }
            let ended = message["type"] == "result";
            let aborted = ended && events::was_interrupted(&message);
            self.handle(message, true)?;
            if ended {
                if aborted && receipt.is_ok() && !self.auth_failed {
                    self.continuable = true;
                    self.failed = Some(reason.to_owned());
                }
                return Ok(true);
            }
        }
    }

    /// Ends the running request and keeps the session, as Claude Code's own Esc does: the
    /// call or permission request still open is answered with an error ([`ABORTED`]), then
    /// the request is interrupted and drained until its own `result`, which Claude Code always
    /// sends for an interrupted request. Only then can a next prompt be sent: the turn is
    /// sequential, so every frame after that result is the next prompt's. That result
    /// settles the request's usage, once. Not read within the request timeout, the process is
    /// stopped as a cap, as before this rule, and the host starts a new one from a summary.
    /// Between two requests only the open call is answered.
    fn abandon_request(&mut self, reason: &str) {
        if self.stopped.is_some() || self.process.is_none() {
            self.deadline = None;
            self.pending_call = None;
            return;
        }
        let until = Instant::now() + self.config.request_timeout;
        if let Some(pending) = self.pending_call.take() {
            let process = self.process.as_mut().expect("process checked above");
            let answered = match pending {
                PendingCall::Tool { request_id, rpc_id } => {
                    let reply = json!({ "jsonrpc": "2.0", "id": rpc_id, "result": {
                        "isError": true, "content": [{ "type": "text", "text": ABORTED }],
                    } });
                    process.respond_before(&request_id, json!({ "mcp_response": reply }), until)
                }
                PendingCall::Permission {
                    request_id,
                    tool_use_id,
                    ..
                }
                | PendingCall::Question {
                    request_id,
                    tool_use_id,
                    ..
                } => process.respond_before(
                    &request_id,
                    json!({ "behavior": "deny", "message": ABORTED, "toolUseID": tool_use_id }),
                    until,
                ),
            };
            if let Err(error) = answered {
                self.stop_until(&error.to_string(), false, Some(until));
                return;
            }
        }
        if self.deadline.is_none() {
            return;
        }
        match self.interrupt_request(reason, until) {
            Ok(true) => {
                // The turn ends here: what the drained result says (a failure, a 503 or a
                // used-up window) is not a failure to continue from nor a refusal to wait out.
                self.deadline = None;
                self.failed = None;
                self.continuable = false;
                self.refusal = None;
                self.refused_by_every_model = false;
                self.rejected_window = None;
                self.assistant_error = None;
                // Tokens counted for it prove the provider took the prompt, even with no
                // frame of the model before the cut: the harness then settles them.
                if self
                    .turn_tokens
                    .as_ref()
                    .is_some_and(|usage| usage.iter().any(|u| u.total() > 0))
                {
                    self.prompt_accepted = true;
                }
            }
            // Everything after the Stop comes out of the one deadline: the drain above, then
            // the second interrupt and the close.
            Ok(false) => self.stop_until(reason, true, Some(until)),
            Err(error) => self.stop_until(&error.0, false, Some(until)),
        }
    }

    /// The running turn's stop, once a request runs. Before the provider took the prompt,
    /// the harness settles nothing ([`Engine::stop_with_usage`] is not called), so the
    /// request is ended here.
    fn check_stop(&mut self) -> Result<(), EngineError> {
        if self.deadline.is_none() {
            return Ok(());
        }
        let seen = self.stop_probe.check();
        if let Err(error) = &seen {
            if !self.prompt_accepted {
                self.abandon_request(&error.0);
            }
        }
        seen
    }

    fn matches_active_turn(&self, message: &Value) -> bool {
        if message["type"] == "result" && !message["parent_tool_use_id"].is_null() {
            return false;
        }
        // A frame that names another session than the one `system/init` announced is not this
        // turn's, whatever its echo. A frame that names none (control requests) is still
        // matched below: without an echo, orcharness relies on running one prompt at a time.
        let init = message["type"] == "system" && message["subtype"] == "init";
        if let (false, Some(active), Some(reported)) = (
            init,
            self.session_id.as_deref(),
            message["session_id"].as_str(),
        ) {
            if active != reported {
                return false;
            }
        }
        if self
            .steers()
            .iter()
            .any(|id| names_prompt(message, id) == Some(true))
        {
            return true;
        }
        if let Some(id) = self.prompt_id.as_deref() {
            if let Some(ids) = message["user_message_uuids"]
                .as_array()
                .filter(|ids| !ids.is_empty())
            {
                return ids.iter().any(|value| value == id);
            }
            if let Some(echo) = message["user_message_uuid"].as_str() {
                return echo == id;
            }
        }
        // Older CLIs omit the prompt echo. Orcharness submits only one prompt at a time.
        message["type"] != "result"
            || (matches!(message["origin"]["kind"].as_str(), None | Some("human"))
                && self
                    .session_id
                    .as_deref()
                    .zip(message["session_id"].as_str())
                    .is_none_or(|(active, reported)| active == reported))
    }

    /// Between two turns Claude Code is idle, so this costs a few milliseconds.
    /// The turn is over: a failure here only leaves the breakdown out.
    fn read_context(&mut self) -> Option<EngineStep> {
        if std::mem::replace(&mut self.context_read, true) {
            return None;
        }
        let capabilities = self.config.capabilities.clone();
        let report = self
            .process
            .as_mut()?
            .control(
                json!({ "subtype": "get_context_usage" }),
                CONTEXT_TIMEOUT,
                &mut answer_outside_turn(capabilities.clone()),
            )
            .ok()?;
        Some(EngineStep::Event {
            kind: "claude.context".into(),
            payload: context::snapshot(report)?,
        })
    }

    fn restore_with(
        &mut self,
        session: &str,
        start: impl FnMut(
            &ClaudeConfig,
            &Path,
            Duration,
            &orcharness_kernel_core::engine::StopProbe,
        ) -> Result<(ClaudeProcess, Value), LaunchFailure>,
    ) -> Result<(), EngineError> {
        let mut config = self.config.clone();
        config.resume_session = Some(session.to_owned());
        config.requested_session = None;
        if let Some(notes) = &self.native.notes {
            config.extra_instructions.clone_from(notes);
        }
        self.load_with(config, session, start)
    }

    /// Starts Claude Code on `config`, which names the conversation it loads: `session` then.
    fn load_with(
        &mut self,
        config: ClaudeConfig,
        session: &str,
        mut start: impl FnMut(
            &ClaudeConfig,
            &Path,
            Duration,
            &orcharness_kernel_core::engine::StopProbe,
        ) -> Result<(ClaudeProcess, Value), LaunchFailure>,
    ) -> Result<(), EngineError> {
        if self.process.is_some() {
            return Err(EngineError("Claude is already started".into()));
        }
        if !self.loads_sessions() {
            return Err(EngineError("native resume unavailable".into()));
        }
        if self.native.tried {
            return Err(EngineError(
                "Claude: session resume already tried for this task".into(),
            ));
        }
        let cwd = self
            .cwd
            .as_deref()
            .ok_or_else(|| EngineError("working folder not set (set_cwd)".into()))?;
        let mut launched = start(&config, cwd, self.turn_timeout, &self.stop_probe);
        if launched.as_ref().is_err_and(|failure| failure.spawn_failed) {
            // The executable may be changing during an update. Retry the same native
            // session once, before the host falls back to a recap.
            self.stop_probe.check()?;
            std::thread::sleep(Duration::from_millis(100));
            self.stop_probe.check()?;
            launched = start(&config, cwd, self.turn_timeout, &self.stop_probe);
        }
        match launched {
            Ok((process, initialized)) => {
                self.catalog_models = catalog::model_resolutions(&initialized);
                self.native.notes = None;
                self.config = config;
                self.process = Some(process);
                self.session_id = Some(session.to_owned());
                self.native.pending_note = true;
                Ok(())
            }
            Err(failure) => {
                let error = failure.error;
                self.native.tried = error.0.contains("No conversation found")
                    || error.0.contains("resume_target_not_found");
                self.session_cost_usd = None;
                self.native.said.push(EngineStep::Event {
                    kind: "claude.resume".into(),
                    payload: json!({ "sessionId": session, "loaded": false, "error": error.0 }),
                });
                Err(error)
            }
        }
    }

    fn provider_usage(&self) -> Vec<TokenUsage> {
        let mut report = Vec::new();
        for usage in self
            .request_usage
            .values()
            .filter(|usage| usage.total() > 0)
        {
            orcharness_kernel_core::usage::add_to(&mut report, usage);
        }
        report
    }

    fn cumulative_usage(&self, provider: Vec<TokenUsage>) -> Vec<TokenUsage> {
        let mut report = self.steering_usage.clone();
        for usage in provider {
            orcharness_kernel_core::usage::add_to(&mut report, &usage);
        }
        report
    }

    fn announced_usage(&self) -> Vec<TokenUsage> {
        self.cumulative_usage(self.provider_usage())
    }

    #[doc(hidden)]
    pub fn exited_with_clock(&mut self, now: impl Fn() -> Instant) -> Option<EngineExit> {
        if self.exit.is_none() {
            self.exit = self.process.as_mut().and_then(ClaudeProcess::exit);
        }
        let just_failed = self
            .cli_renewal_failed
            .as_ref()
            .is_some_and(|(at, _)| now().saturating_duration_since(*at) < RENEWAL_RETRY);
        if self.exit.is_none()
            && self.deadline.is_none()
            && self.pending_call.is_none()
            && !just_failed
        {
            match self.cli_token_stale() {
                Ok(true) => {
                    self.cli_renewal_failed = None;
                    // Dropped: Claude Code gets its own graceful stop.
                    self.process = None;
                    self.stopped = Some(CLI_TOKEN_STALE.into());
                    self.exit = Some(EngineExit::stopped(CLI_TOKEN_STALE, true));
                }
                Ok(false) => self.cli_renewal_failed = None,
                Err(error) => self.cli_renewal_failed = Some((now(), error)),
            }
        }
        self.exit.clone()
    }
}

impl Engine for ClaudeEngine {
    fn session_title_request(&self) -> Option<SessionTitleRequest> {
        let mut config = self.config.clone();
        Some(Box::new(move |prompt, cancelled| {
            use crate::claude_title;
            let reply = claude_title::request(
                &prompt,
                cancelled,
                |cwd| {
                    if let Some(sandbox) = &mut config.sandbox {
                        // Nothing of the session's folders: it has no tool to read them.
                        sandbox.readable.clear();
                        sandbox.writable = vec![orcharness_kernel_platform::canonicalize(cwd)?];
                    }
                    // Use the CLI itself with the same login and containment, even if the
                    // main turn uses the SDK transport.
                    config.program = crate::sdk::claude_program(&config.program);
                    config.request_timeout = config.request_timeout.min(Duration::from_secs(2));
                    let mut command = config.base_command_for(None, true)?;
                    #[cfg(unix)]
                    {
                        use std::os::unix::process::CommandExt;
                        command.process_group(0);
                    }
                    #[cfg(any(target_os = "linux", target_os = "macos"))]
                    crate::process_watch::watch_process_group(&mut command);
                    Ok(command)
                },
                |child| {
                    #[cfg(unix)]
                    crate::stream::kill_process_tree(child);
                    #[cfg(windows)]
                    // The launcher owns a kill-on-close job for the CLI and its descendants.
                    let _ = child.kill();
                },
            );
            SessionTitleReply {
                title: reply.title,
                usage: reply.usage.map(|usage| TokenUsage {
                    model: Some(claude_title::MODEL.into()),
                    input: usage.input,
                    output: usage.output,
                    cache_read: usage.cache_read,
                    cache_write: usage.cache_write,
                    cache_write_long: usage.cache_write_long,
                    cost_usd: usage.usd,
                }),
            }
        }))
    }

    fn cli_version(&self) -> Option<&str> {
        self.web_search_version.as_deref()
    }

    fn auxiliary(&self, instructions: &str) -> Result<Box<dyn Engine>, EngineError> {
        let mut config = self.config.clone();
        config.capabilities.agents = false;
        config.capabilities.workers = false;
        // Its kernel serves no guide.
        config.capabilities.short = false;
        config.extra_instructions = Some(instructions.to_owned());
        config.resume_session = None;
        config.requested_session = None;
        config.persist_session = false;
        let mut engine = Self::connect(config, self.turn_timeout)?;
        engine.activity_window = self.activity_window;
        engine.set_cwd(
            self.cwd
                .clone()
                .ok_or_else(|| EngineError("folder missing".into()))?,
        );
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
            if let Some(model) = &self.model {
                config.model = Some(model.clone());
            }
            Self::connect_web_search(config, worktree, data_dir, deadline)
                .map(|engine| Box::new(engine) as Box<dyn Engine>)
        })
    }

    fn searches_natively(&self) -> bool {
        self.config.native_search()
    }

    fn supports_runtime(&self) -> bool {
        self.config.sdk_bridge.is_some()
    }
    fn auto_compact(&self) -> AutoCompact {
        self.config.auto_compact
    }
    fn runtime_identity(&self) -> String {
        format!(
            "claude:{:?}:{:?}",
            self.config.config_dir, self.config.program
        )
    }
    fn enable_runtime(&mut self, task_id: &str) -> Result<(), EngineError> {
        self.config.persist_session = true;
        self.config.harness_compaction = true;
        let _ = task_id;
        Ok(())
    }
    fn reserve_runtime_session(&mut self) -> Result<(), EngineError> {
        if self.session_id.is_none() {
            self.session_id = reserve_session(&mut self.config);
        }
        Ok(())
    }
    fn runtime_cache_paths(&self) -> Vec<PathBuf> {
        // Register the provider root plus the task's exact session id even
        // before Claude flushes its first transcript. Do not guess its cwd key.
        vec![self.config.claude_dir().join("projects")]
    }
    fn runtime_session(&self) -> Option<String> {
        self.session_id.clone()
    }
    /// Reopen the conversation, with the notes the original process received.
    fn restore_session(&mut self, session: &str) -> Result<(), EngineError> {
        self.restore_with(session, |config, cwd, timeout, stop| {
            launch(config, cwd, None, timeout, stop)
        })
    }
    fn adopt_conversation(
        &mut self,
        adopted: orcharness_kernel_core::engine::AdoptedConversation<'_>,
    ) -> Result<(), EngineError> {
        self.adopt(adopted)
    }
    fn native_session_identity(&self) -> Option<&str> {
        self.config.cli_session_identity.as_deref()
    }
    /// Web search has no persistent model session.
    fn loads_sessions(&self) -> bool {
        self.config.keeps_sessions() && self.web_search.is_none()
    }
    fn session_cost(&self) -> Option<f64> {
        self.session_cost_usd
    }
    fn set_session_cost(&mut self, usd: f64) {
        if usd.is_finite() && usd >= 0.0 {
            self.session_cost_usd = Some(self.session_cost_usd.map_or(usd, |known| known.max(usd)));
        }
    }
    fn session_notes(&self) -> Option<String> {
        self.config.extra_instructions.clone()
    }
    fn set_loaded_notes(&mut self, notes: Option<String>) {
        self.native.notes = Some(notes);
    }
    fn reset_context(&mut self) -> Result<(), EngineError> {
        if self.pending_call.is_some() {
            return Err(EngineError("tool call still pending".into()));
        }
        self.process = None;
        self.applied_permission_mode = Some(ClaudePermissionMode::Default);
        self.config.resume_session = None;
        self.config.requested_session = None;
        self.session_id = None;
        self.native.pending_note = false;
        self.native.adopted_note = false;
        self.requests.clear();
        self.session_cost_usd = None;
        self.steps.clear();
        Ok(())
    }
    fn takes_rules(&self) -> bool {
        self.config.mode == Mode::Orcharness
    }

    fn name(&self) -> &str {
        self.config.mode.name()
    }

    fn id(&self) -> &str {
        "claude"
    }

    fn withheld_env(&self) -> Vec<String> {
        orcharness_kernel_core::engine_env::withheld()
    }

    /// A user's Stop, the per-turn tool-call limit, a spent budget: the request is
    /// interrupted and the session kept when Claude Code confirms it (`abandon_request`).
    fn abandon_turn(&mut self, reason: &str) {
        self.abandon_request(reason);
    }

    /// The turn is abandoned first: the interrupted request's own result, drained there,
    /// settles its usage (`turn_tokens`). A turn whose result never came reports at least what
    /// its requests announced.
    fn stop_with_usage(&mut self, reason: &str) -> StoppedUsage {
        self.abandon_turn(reason);
        let complete = self
            .turn_tokens
            .as_ref()
            .is_some_and(|usage| !usage.is_empty());
        let report = self
            .turn_tokens
            .clone()
            .unwrap_or_else(|| self.announced_usage());
        self.request_usage.clear();
        StoppedUsage { report, complete }
    }

    /// Asked by the host before each turn (twice: `ready`, then `run_turn`) and after a failed
    /// one. Between turns, a process on the CLI's login whose access token is no longer the
    /// CLI's current one (renewed on the machine, which revokes the former, or about to expire
    /// and renewed now) is stopped as a cap: the host starts a new one on the current token,
    /// loading the same managed session when the account still matches
    /// ([`ClaudeConfig::keeps_sessions`]). A renewal that failed less than [`RENEWAL_RETRY`]
    /// ago is not tried again, and nothing is restarted on the strength of it: the restart
    /// would try once more. Its error stands until a later check finds a usable token.
    fn exited(&mut self) -> Option<EngineExit> {
        self.exited_with_clock(Instant::now)
    }

    /// Before the first turn it only sets the command line. Afterwards the
    /// conversation lives in the process: it changes through the control protocol, and
    /// each part the process accepts is kept even when a later one is refused, so a
    /// choice set next changes what the process really runs on.
    fn set_model(&mut self, choice: &ModelChoice) -> Result<(), EngineError> {
        let context = choice.model_context;
        if context.window.is_some() || (!context.is_default() && self.config.sdk_bridge.is_none()) {
            return Err(EngineError(
                "this Claude session does not offer that context setting".into(),
            ));
        }
        let compact = (context.auto_compact != self.config.auto_compact
            && !self.config.harness_compaction)
            .then(|| compact_settings(context.auto_compact))
            .transpose()?;
        let model = choice.model.clone().filter(|name| name != DEFAULT_MODEL);
        let fast = choice.fast.is_some();
        let (timeout, capabilities) = (
            self.config.request_timeout,
            self.config.capabilities.clone(),
        );
        if let Some(process) = self.process.as_mut() {
            if model != self.config.model {
                let name = model.as_deref().unwrap_or(DEFAULT_MODEL);
                let request = json!({ "subtype": "set_model", "model": name });
                process
                    .control(
                        request,
                        timeout,
                        &mut answer_outside_turn(capabilities.clone()),
                    )
                    .map_err(err)?;
                self.config.model = model.clone();
                // Claude can leave Auto when the selected model changes.
                if self.applied_permission_mode == Some(ClaudePermissionMode::Auto) {
                    self.applied_permission_mode = None;
                }
            }
            if choice.effort != self.config.effort {
                let settings = json!({ "effortLevel": choice.effort });
                let request = json!({ "subtype": "apply_flag_settings", "settings": settings });
                process
                    .control(
                        request,
                        timeout,
                        &mut answer_outside_turn(capabilities.clone()),
                    )
                    .map_err(err)?;
                self.config.effort = choice.effort.clone();
            }
            if let Some(request) = compact {
                process
                    .control(
                        request,
                        timeout,
                        &mut answer_outside_turn(capabilities.clone()),
                    )
                    .map_err(err)?;
                self.config.auto_compact = context.auto_compact;
            }
            if fast != self.config.fast {
                let settings = json!({ "fastMode": fast.then_some(true) });
                let request = json!({ "subtype": "apply_flag_settings", "settings": settings });
                process
                    .control(
                        request,
                        timeout,
                        &mut answer_outside_turn(capabilities.clone()),
                    )
                    .map_err(err)?;
            }
        }
        self.config.model = model;
        self.config.effort = choice.effort.clone();
        self.config.auto_compact = context.auto_compact;
        self.config.fast = fast;
        Ok(())
    }

    /// Claude Code's process and its `initialize` exchange, which the first turn otherwise
    /// pays: several seconds on a cold machine. No message is sent, so no model is asked.
    fn warm(&mut self) -> Result<(), EngineError> {
        self.model_refused = false;
        if self.stopped.is_some() || self.web_search.is_some() {
            return Ok(());
        }
        self.ensure_process().map(drop)
    }

    fn short_instructions(&self) -> bool {
        self.config.mode == Mode::Orcharness && self.config.capabilities.is_short()
    }

    /// Claude Code's `auto` mode judges each call before it reaches the harness: allowed, it
    /// arrives; asked, it comes as a card (`EngineStep::ToolPermission`); refused, it never
    /// does (`ToolRefused`). Only once Claude Code applied that mode and said nothing else since.
    fn judges_cells(&self) -> bool {
        self.config.mode == Mode::Orcharness
            && self.permission_mode == ClaudePermissionMode::Auto
            && self.applied_permission_mode == Some(ClaudePermissionMode::Auto)
    }

    fn set_mode(&mut self, mode: PermissionMode) -> Result<(), EngineError> {
        self.permission_mode = match mode {
            PermissionMode::Plan if self.config.mode == Mode::Orcharness => {
                ClaudePermissionMode::KernelPlan
            }
            PermissionMode::Plan => ClaudePermissionMode::Plan,
            PermissionMode::Auto if self.config.mode == Mode::Orcharness => {
                if self.config.sdk_bridge.is_some() && self.config.auto_may_skip_classifier {
                    ClaudePermissionMode::Default
                } else {
                    ClaudePermissionMode::Auto
                }
            }
            _ => ClaudePermissionMode::Default,
        };
        Ok(())
    }

    fn attach_images(
        &mut self,
        images: Vec<orcharness_kernel_core::image::ToolImage>,
    ) -> Result<(), EngineError> {
        self.input.images = images;
        Ok(())
    }

    fn start_turn(&mut self, consigne: &str) -> Result<(), EngineError> {
        self.dispatch_turn(consigne, &mut || Ok(()))
    }

    fn dispatch_turn(
        &mut self,
        consigne: &str,
        before_send: &mut dyn FnMut() -> Result<(), EngineError>,
    ) -> Result<(), EngineError> {
        self.thinking_resumptions = 0;
        // A session loaded again goes on with its history; only the kernel may be new.
        let loaded = std::mem::take(&mut self.native.pending_note)
            .then_some(orcharness_kernel_core::engine::RESUMED_NOTE);
        let note = std::mem::take(&mut self.native.adopted_note)
            .then_some(orcharness_kernel_core::engine::ADOPTED_NOTE)
            .or(loaded);
        let resumed = note.map(|note| format!("{note}\n\n{consigne}"));
        self.send_turn(resumed.as_deref().unwrap_or(consigne), before_send)?;
        self.steps.extend(self.native.said.drain(..));
        Ok(())
    }

    fn continue_turn(&mut self, consigne: &str) -> Result<(), EngineError> {
        self.send_turn(consigne, &mut || Ok(()))
    }

    fn prompt_accepted(&self) -> bool {
        self.prompt_accepted
    }

    fn model_refused(&self) -> bool {
        self.model_refused
    }

    fn resolved_model(&self, choice: &ModelChoice) -> Option<String> {
        catalog::resolved_model(&self.catalog_models, choice.model.as_deref())
    }

    fn confirms_model_in_turn(&self) -> bool {
        true
    }

    fn confirmed_model_for_turn(&self) -> Option<ModelChoice> {
        if !self.prompt_accepted {
            return None;
        }
        let initialized = self.init_choice.as_ref();
        let model = self
            .foreground_model
            .as_deref()
            .or(self.result_model.as_deref())
            .or_else(|| initialized?.model.as_deref())?;
        let settings = initialized.filter(|choice| choice.model.as_deref() == Some(model));
        Some(ModelChoice {
            model_context: orcharness_kernel_core::engine::ModelContext {
                auto_compact: self.config.auto_compact,
                window: None,
            },
            model: Some(model.to_owned()),
            effort: settings.and_then(|choice| choice.effort.clone()),
            fast: settings.and_then(|choice| choice.fast.clone()),
        })
    }

    fn continuable_failure(&self) -> bool {
        self.continuable
    }

    fn output_cut_before_answer(&self) -> bool {
        self.output_cut_before_answer
    }

    fn refusal(&self) -> Option<orcharness_kernel_core::refusal::Refusal> {
        self.refusal.clone()
    }

    fn refused_by_every_model(&self) -> bool {
        self.refused_by_every_model
    }

    fn watch_stop(&mut self, stop: orcharness_kernel_core::engine::StopProbe) {
        self.stop_probe = stop;
    }

    fn supports_steering(&self) -> bool {
        self.config.sdk_bridge.is_some()
    }

    /// One more prompt on Claude Code's input: it reads it with its next request, after the
    /// result of the tool that runs, or answers it in a turn of its own right after this one.
    fn steering_line(&self) -> Option<SteeringLine> {
        if !self.supports_steering() || self.deadline.is_none() {
            return None;
        }
        let input = self.process.as_ref()?.input();
        let steers = Arc::clone(&self.steer_prompts);
        Some(Box::new(move |text| {
            let id = client_uuid();
            let frame = json!({
                "type": "user", "message": { "role": "user", "content": text },
                "uuid": id, "steer": true,
            });
            match input.send_until(&frame, Instant::now() + Duration::from_secs(2)) {
                Ok(true) => {
                    locked(&steers).push(id);
                    SteeringResult::Steered
                }
                _ => SteeringResult::Uncertain,
            }
        }))
    }

    fn next_with_steering(
        &mut self,
        last: Option<ToolResult>,
        poll: &mut SteeringPoll<'_>,
    ) -> Result<EngineStep, EngineError> {
        self.receive(last, poll)
    }

    fn next(&mut self, last: Option<ToolResult>) -> Result<EngineStep, EngineError> {
        self.receive(last, &mut |_| Ok(()))
    }
}

fn locked<T>(shared: &Mutex<T>) -> MutexGuard<'_, T> {
    shared
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn names_prompt(message: &Value, id: &str) -> Option<bool> {
    if let Some(ids) = message["user_message_uuids"]
        .as_array()
        .filter(|ids| !ids.is_empty())
    {
        Some(ids.iter().any(|value| value == id))
    } else {
        message["user_message_uuid"].as_str().map(|echo| echo == id)
    }
}

impl ClaudeEngine {
    fn steer(&mut self, text: &str) -> SteeringResult {
        if !self.supports_steering() {
            return SteeringResult::Unsupported;
        }
        self.steering_line()
            .map_or(SteeringResult::Unavailable, |line| line(text))
    }

    fn steers(&self) -> MutexGuard<'_, Vec<String>> {
        locked(&self.steer_prompts)
    }

    /// What a successful `result` says of the messages added to the turn: whether Claude Code
    /// goes on with some of them. `Err` when it says nothing of one that is left.
    fn steers_read(&mut self, result: &Value) -> Result<bool, EngineError> {
        let (left, last) = {
            let mut steers = self.steers();
            let mut last = None;
            steers.retain(|id| {
                let read = names_prompt(result, id) == Some(true);
                if read {
                    last = Some(id.clone());
                }
                !read
            });
            (steers.first().cloned(), last)
        };
        let named = last.is_some()
            || names_prompt(result, self.prompt_id.as_deref().unwrap_or_default()) == Some(true);
        if last.is_some() {
            self.prompt_id = last;
        }
        match left {
            None => Ok(false),
            Some(_) if named || result["queued_turn_count"].as_u64().unwrap_or(0) > 0 => Ok(true),
            Some(_) => Err(EngineError(
                "Claude Code did not confirm the steering message".into(),
            )),
        }
    }

    /// While a request runs, a stop of the turn is looked at every `STOP_POLL` while Claude
    /// Code is silent (`StopProbe::check`), and returned as an error with its reason: the
    /// turn then ends by its usual stop path. Before the provider took the prompt too (a
    /// slow start, the API's own retries): that request is then interrupted here
    /// (`check_stop`). Not while a request cut by the output limit or the stall watchdog
    /// recovers (`recover_request`: its interrupt receipt and result, up to the request
    /// timeout).
    fn receive(
        &mut self,
        last: Option<ToolResult>,
        poll: &mut SteeringPoll<'_>,
    ) -> Result<EngineStep, EngineError> {
        // As a stop seen between two steps: the last tool's result is not sent.
        self.check_stop()?;
        if let Some(result) = last {
            let pending = self
                .pending_call
                .take()
                .ok_or_else(|| EngineError("tool result without a pending call".into()))?;
            // A sub-agent or a card can take minutes: the limit is on the engine's own time.
            self.last_progress = Instant::now();
            self.last_activity = None;
            self.deadline = Some(self.last_progress + self.turn_timeout);
            let process = self
                .process
                .as_mut()
                .ok_or_else(|| EngineError("Claude Code not started".into()))?;
            match pending {
                PendingCall::Question {
                    request_id,
                    tool_use_id,
                    questions,
                } => {
                    let mut answers = BTreeMap::new();
                    if let ToolResult::Completed { output, .. } = result {
                        let given: orcharness_kernel_core::questions::QuestionAnswers =
                            serde_json::from_value(output["answers"].clone()).unwrap_or_default();
                        for (index, question) in
                            questions.as_array().into_iter().flatten().enumerate()
                        {
                            if let Some(values) = given.get(&index.to_string()) {
                                let text = question["question"].as_str().expect("checked question");
                                answers.insert(text, values.join(", "));
                            }
                        }
                    }
                    let reply = if answers.is_empty() {
                        json!({"behavior": "deny", "message": UNANSWERED, "toolUseID": tool_use_id})
                    } else {
                        json!({"behavior": "allow", "updatedInput": {
                            "questions": questions, "answers": answers
                        }, "toolUseID": tool_use_id})
                    };
                    process.respond(&request_id, reply).map_err(err)?;
                }
                PendingCall::Tool { request_id, rpc_id } => {
                    let reply =
                        json!({ "jsonrpc": "2.0", "id": rpc_id, "result": tool_result(&result) });
                    process
                        .respond(&request_id, json!({ "mcp_response": reply }))
                        .map_err(err)?;
                }
                PendingCall::Permission {
                    request_id,
                    tool_use_id,
                    input,
                } => {
                    let reply = match result {
                        ToolResult::Completed { id, .. } if id == tool_use_id => json!({
                            "behavior": "allow", "updatedInput": input, "toolUseID": tool_use_id,
                        }),
                        ToolResult::Denied { id, reason } if id == tool_use_id => json!({
                            "behavior": "deny", "message": reason, "toolUseID": tool_use_id,
                        }),
                        _ => {
                            return Err(EngineError(
                                "answer to another Claude permission request".into(),
                            ))
                        }
                    };
                    process.respond(&request_id, reply).map_err(err)?;
                }
            }
        }
        loop {
            if let Some(step) = self.steps.pop_front() {
                if matches!(step, EngineStep::Done) {
                    if let Some(context) = self.read_context() {
                        self.steps.push_front(step);
                        return Ok(context);
                    }
                }
                return Ok(step);
            }
            if let Some(text) = self.failed.take() {
                // A failed turn filled the context too: a prompt too long is the
                // case where its breakdown matters most.
                if let Some(context) = self.read_context() {
                    self.failed = Some(text);
                    return Ok(context);
                }
                return Err(EngineError(text));
            }
            let Some(deadline) = self.turn_deadline() else {
                return Ok(EngineStep::Done);
            };
            self.check_stop()?;
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                let reason = format!(
                    "Claude turn longer than {} s: interrupted",
                    self.turn_timeout.as_secs()
                );
                self.abandon_request(&reason);
                return Err(EngineError(reason));
            }
            // Only before the turn timeout, where it may act: past it, a turn its activity extended
            // waits for its frames, never a zero wait on a silence the watchdog no longer judges.
            let watch_stall = self.config.mode == Mode::Orcharness
                && self.pending_call.is_none()
                && self.deadline.is_some_and(|base| Instant::now() < base);
            let wait = if watch_stall {
                remaining.min(
                    self.config
                        .stall_timeout
                        .saturating_sub(self.last_progress.elapsed()),
                )
            } else {
                remaining
            };
            // Sliced only once a stop is watched, so it is seen within `STOP_POLL`.
            let wait = match self.stop_probe.armed() {
                true => wait.min(orcharness_kernel_core::engine::STOP_POLL),
                false => wait,
            };
            poll(&mut |text| self.steer(text))?;
            let message = self
                .process
                .as_mut()
                .ok_or_else(|| EngineError("Claude Code not started".into()))?
                .next(wait)
                .map_err(err)?;
            if let Some(message) = message.filter(|message| self.matches_active_turn(message)) {
                if events::foreground_progress(&message) {
                    self.last_progress = Instant::now();
                }
                let fresh = events::fresh_output(&message);
                let mut queued_steer = false;
                if message["type"] == "result" && !self.steers().is_empty() {
                    if message["is_error"] == true {
                        let lost = std::mem::take(&mut *self.steers());
                        self.steps
                            .extend(lost.into_iter().map(|prompt| EngineStep::Event {
                                kind: "claude.steering_undelivered".into(),
                                payload: json!({ "promptId": prompt }),
                            }));
                    } else {
                        queued_steer = match self.steers_read(&message) {
                            Ok(goes_on) => goes_on,
                            Err(error) => {
                                self.stop(&error.0, false);
                                return Err(error);
                            }
                        };
                    }
                }
                if let Err(error) = self.handle(message, false) {
                    // A refused session must not keep running.
                    if self.deadline.is_some() {
                        self.stop(&error.0, false);
                    }
                    return Err(error);
                }
                if queued_steer {
                    // The SDK may consume the queued send in a second provider turn.
                    // Keep the harness turn active and retain usage from the first result.
                    self.steps.retain(|step| !matches!(step, EngineStep::Done));
                    self.steering_usage = self.turn_tokens.take().unwrap_or_default();
                    let next = self.steers().first().cloned();
                    self.prompt_id = next;
                    self.last_progress = Instant::now();
                    self.last_activity = None;
                    self.deadline = Some(self.last_progress + self.turn_timeout);
                }
                // Read after `handle`, which marks the acceptance this frame may bring; never
                // once the deadline the frame was waited for has passed.
                if fresh && self.prompt_accepted {
                    if let Some(at) =
                        orcharness_kernel_core::engine::live_activity(deadline, Instant::now())
                    {
                        self.last_activity = Some(at);
                    }
                }
                if std::mem::take(&mut self.reasoning_cut) {
                    // Interrupt Claude Code's retry and settle usage before the harness continues.
                    self.recover_request("reasoning cut by the output limit")?;
                    self.output_cut_before_answer = self.continuable;
                    continue;
                }
            }
            // Give ready progress a chance to reset the timer, and the hard deadline priority.
            if watch_stall
                && self.deadline.is_some()
                && self.pending_call.is_none()
                && self.deadline.is_some_and(|base| Instant::now() < base)
                && self.last_progress.elapsed() >= self.config.stall_timeout
            {
                let reason = format!(
                    "Claude request stalled: no progress for {} min",
                    self.config.stall_timeout.as_secs() / 60
                );
                self.recover_request(&reason)?;
            }
        }
    }
}

#[cfg(all(test, unix))]
mod tests;
