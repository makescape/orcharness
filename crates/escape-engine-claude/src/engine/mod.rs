//! `Engine` over one long-lived `claude -p` process (stream-json both ways).
//! One process per task: the conversation, like a Codex thread, spans turns.
//!
//! Escape mode: escape hosts the MCP server `kernel` on the control channel
//! (`mcp_message` requests) and exposes `run_code`, plus `delegate` when the task
//! can delegate. Each `tools/call`
//! becomes a harness `UseTool`; the answer goes back as the MCP result. Any
//! permission prompt (`can_use_tool`, ours aside in plan mode) or other host request is refused, and a
//! session that reports any other tool is stopped: fail closed.
//! Dropping the engine kills the process, which ends any request in flight.
//!
//! - [`mcp`]: what escape's MCP server answers outside a tool call
//! - [`control`]: the session check and the requests of Claude Code
//! - [`events`]: what Claude Code says during a turn
//! - [`usage`]: tokens of a turn and of a session
//! - [`catalog`]: the models it declares
//! - [`account`]: who is signed in and the quotas left, from `get_usage`
mod account;
mod catalog;
mod control;
mod events;
mod mcp;
mod usage;

pub use account::{probe, AccountProbe};
pub use catalog::models;
pub use mcp::mcp_reply;

use crate::stream::ClaudeProcess;
use crate::{auth, context, ClaudeConfig, Mode, MCP_SERVER};
use catalog::DEFAULT_MODEL;
use escape_core::engine::{
    Engine, EngineError, EngineExit, EngineStep, ModelChoice, StoppedUsage, TokenUsage, ToolResult,
};
use escape_core::permissions::PermissionMode;
use mcp::{answer_outside_turn, tool_result};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::time::{Duration, Instant};

pub const TOOL_NAME: &str = "run_code";
/// Name Claude Code gives the tool of escape's MCP server.
pub const TOOL_ID: &str = "mcp__kernel__run_code";
/// Same, for `delegate`, present when the task can delegate.
pub const DELEGATE_ID: &str = "mcp__kernel__delegate";

/// Whether Claude Code's `id` is a tool of escape's server that this session offers:
/// `run_code`, and `delegate` or the worker tools when the task has them.
pub fn is_ours(capabilities: escape_core::engine::Capabilities, id: &str) -> bool {
    id.strip_prefix(&format!("mcp__{}__", crate::MCP_SERVER))
        .is_some_and(|name| capabilities.offers(name))
}

/// `--allowedTools`: leave run_code for Claude's Auto classifier on every turn.
pub fn allowed_tools(capabilities: escape_core::engine::Capabilities) -> String {
    capabilities
        .tools()
        .iter()
        .map(|tool| format!("mcp__{}__{}", crate::MCP_SERVER, tool.name))
        .collect::<Vec<_>>()
        .join(",")
}

const CONTEXT_TIMEOUT: Duration = Duration::from_secs(5);

const CLI_NOT_LOGGED_IN: &str =
    "le Claude Code de la machine n’est plus connecté : `claude auth login` dans un terminal, ou choisis un autre compte";
const NOT_LOGGED_IN: &str =
    "aucun compte Claude connecté : se connecter dans Forfait et usage, ou lancer `escape-harness login --engine claude`";

#[derive(Clone, Copy, PartialEq, Eq)]
enum ClaudePermissionMode {
    Default,
    Plan,
    Auto,
}

impl ClaudePermissionMode {
    fn wire(self) -> &'static str {
        match self {
            Self::Default => "default",
            Self::Plan => "plan",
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
}

pub struct ClaudeEngine {
    config: ClaudeConfig,
    process: Option<ClaudeProcess>,
    cwd: Option<PathBuf>,
    turn_timeout: Duration,
    deadline: Option<Instant>,
    /// The last message Claude Code sent, or the last thing escape sent it: the silence
    /// `ClaudeConfig::stall_timeout` measures.
    last_seen: Instant,
    /// The reasoning text of the main thread's request in flight (`--thinking-display
    /// summarized`), and whether that request has begun text or a tool call.
    reasoning: String,
    answered: bool,
    /// That request ended on the output limit while still reasoning: `next` interrupts
    /// Claude Code, which would otherwise retry with the reasoning dropped.
    reasoning_cut: bool,
    /// The reasoning handed to the continuation (`Engine::cut_reasoning`).
    cut_reasoning: Option<String>,
    prompt_accepted: bool,
    pending_call: Option<PendingCall>,
    steps: VecDeque<EngineStep>,
    session_id: Option<String>,
    /// `total_cost_usd` of the last result: Claude Code reports the running
    /// total of the session, the journal gets each turn's share.
    session_cost_usd: Option<f64>,
    /// The turn's context breakdown was asked for: once per turn.
    context_read: bool,
    auth_failed: bool,
    /// Model of the last assistant message: Claude Code can switch mid-session.
    model: Option<String>,
    /// API requests already journaled: Claude Code repeats a request's id
    /// and usage on each of its content blocks.
    requests: HashSet<String>,
    /// The tokens of the running turn, per model, for the task's budget.
    turn_tokens: Vec<TokenUsage>,
    /// Per request of the running turn: its model and the output announced so far, until the
    /// result counts it ([`usage::request_output`]).
    request_output: HashMap<String, (String, u64)>,
    /// Set once the process is stopped mid-turn: its late messages would leak into the next turn.
    stopped: Option<String>,
    /// How the process ended, once it has: a stop, or its own end (DEV-ESC-100).
    exit: Option<EngineExit>,
    /// Failed turn: returned once the events queued before it (usage, refusal) are journaled.
    failed: Option<String>,
    /// The failed turn left a session a new turn goes on from (`events::continuable`).
    continuable: bool,
    permission_mode: ClaudePermissionMode,
    applied_permission_mode: Option<ClaudePermissionMode>,
    pub account: auth::Status,
}

fn err(error: impl std::fmt::Display) -> EngineError {
    EngineError(error.to_string())
}

impl ClaudeEngine {
    /// Refuses to go on without a Claude sign-in. Call `set_cwd` with the
    /// task worktree before the first turn.
    /// Without escape's sandbox nothing is spawned, not even `claude auth status`.
    pub fn connect(config: ClaudeConfig, turn_timeout: Duration) -> Result<Self, EngineError> {
        escape_sandbox::require().map_err(err)?;
        let account = auth::status(&config).map_err(err)?;
        if !account.logged_in {
            return Err(EngineError(if config.account.is_cli() {
                CLI_NOT_LOGGED_IN.into()
            } else {
                NOT_LOGGED_IN.into()
            }));
        }
        Ok(Self {
            config,
            process: None,
            cwd: None,
            turn_timeout,
            deadline: None,
            last_seen: Instant::now(),
            reasoning: String::new(),
            answered: false,
            reasoning_cut: false,
            cut_reasoning: None,
            prompt_accepted: false,
            pending_call: None,
            steps: VecDeque::new(),
            session_id: None,
            session_cost_usd: None,
            context_read: false,
            auth_failed: false,
            model: None,
            requests: HashSet::new(),
            turn_tokens: Vec::new(),
            request_output: HashMap::new(),
            stopped: None,
            exit: None,
            failed: None,
            continuable: false,
            permission_mode: ClaudePermissionMode::Default,
            applied_permission_mode: Some(ClaudePermissionMode::Default),
            account,
        })
    }

    /// Working directory of the Claude process: the task worktree. Fixed once it runs.
    pub fn set_cwd(&mut self, cwd: PathBuf) {
        if self.process.is_none() {
            self.cwd = Some(cwd);
        }
    }

    pub fn session_id(&self) -> Option<&str> {
        self.session_id.as_deref()
    }

    fn ensure_process(&mut self) -> Result<&mut ClaudeProcess, EngineError> {
        if self.process.is_none() {
            let cwd = self
                .cwd
                .clone()
                .ok_or_else(|| EngineError("dossier de travail non défini (set_cwd)".into()))?;
            let command = self
                .config
                .agent_command(&cwd, self.turn_timeout)
                .map_err(err)?;
            let mut process = ClaudeProcess::spawn(command).map_err(err)?;
            let mut request = json!({ "subtype": "initialize" });
            if self.config.mode == Mode::Escape {
                request["sdkMcpServers"] = json!([MCP_SERVER]);
            }
            let initialized = process.control(
                request,
                self.config.request_timeout,
                &mut answer_outside_turn(self.config.capabilities),
            );
            if let Err(error) = initialized {
                // Said like any end of the process: the host starts another one.
                let error = error.to_string();
                self.exit = Some(
                    process
                        .exit()
                        .unwrap_or_else(|| EngineExit::stopped(&error, false)),
                );
                return Err(EngineError(error));
            }
            if self.config.sdk_bridge.is_some() {
                let initialized = initialized.map_err(err)?;
                if initialized["bridgeVersion"].as_u64() != Some(crate::sdk::PROTOCOL_VERSION)
                    || initialized["sdkVersion"] != crate::sdk::version().map_err(err)?
                {
                    return Err(EngineError(
                        "protocole ou version du SDK Claude incompatible".into(),
                    ));
                }
            }
            self.process = Some(process);
        }
        Ok(self.process.as_mut().expect("process just set"))
    }

    /// Interrupts the running turn, then stops the process: the conversation
    /// cannot go on cleanly, later turns fail with `reason`. `cap`: stopped for a cap
    /// (budget, time limit), which is not a crash.
    fn stop(&mut self, reason: &str, cap: bool) {
        if let Some(mut process) = self.process.take() {
            // Ended on its own: that is the cause. Otherwise escape stops it now.
            self.exit = process.exit();
            if self.exit.is_none() {
                let _ = process.control(
                    json!({ "subtype": "interrupt" }),
                    Duration::from_secs(10),
                    &mut answer_outside_turn(self.config.capabilities),
                );
            }
        }
        if self.exit.is_none() {
            self.exit = Some(EngineExit::stopped(reason, cap));
        }
        self.deadline = None;
        self.pending_call = None;
        self.stopped = Some(reason.to_owned());
    }
}

impl ClaudeEngine {
    /// Interrupts a request that stalled and reads its end (its result, usage included), so
    /// that the same session takes the next turn. False when Claude Code does not confirm
    /// the interrupt or never ends the request: the caller then stops the process.
    fn interrupt_stalled(&mut self) -> bool {
        let (timeout, capabilities) = (self.config.request_timeout, self.config.capabilities);
        let Some(process) = self.process.as_mut() else {
            return false;
        };
        if process
            .control(
                json!({ "subtype": "interrupt" }),
                timeout,
                &mut answer_outside_turn(capabilities),
            )
            .is_err()
        {
            return false;
        }
        let until = Instant::now() + timeout;
        while Instant::now() < until {
            let Some(process) = self.process.as_mut() else {
                return false;
            };
            let message = match process.next(Duration::from_secs(1)) {
                Ok(Some(message)) => message,
                Ok(None) => continue,
                Err(_) => return false,
            };
            let ended = message["type"] == "result";
            // What the interrupted request used still counts; its failure is not the turn's.
            let _ = self.handle(message);
            if ended {
                self.failed = None;
                self.pending_call = None;
                self.deadline = None;
                return true;
            }
        }
        false
    }

    /// Between two turns Claude Code is idle, so this costs a few milliseconds.
    /// The turn is over: a failure here only leaves the breakdown out.
    fn read_context(&mut self) -> Option<EngineStep> {
        if std::mem::replace(&mut self.context_read, true) {
            return None;
        }
        let capabilities = self.config.capabilities;
        let report = self
            .process
            .as_mut()?
            .control(
                json!({ "subtype": "get_context_usage" }),
                CONTEXT_TIMEOUT,
                &mut answer_outside_turn(capabilities),
            )
            .ok()?;
        Some(EngineStep::Event {
            kind: "claude.context".into(),
            payload: context::snapshot(report)?,
        })
    }
}

impl Engine for ClaudeEngine {
    fn auxiliary(&self, instructions: &str) -> Result<Box<dyn Engine>, EngineError> {
        let mut config = self.config.clone();
        config.capabilities.agents = false;
        config.capabilities.workers = false;
        config.extra_instructions = Some(instructions.to_owned());
        config.resume_session = None;
        config.requested_session = None;
        config.persist_session = false;
        let mut engine = Self::connect(config, self.turn_timeout)?;
        engine.set_cwd(
            self.cwd
                .clone()
                .ok_or_else(|| EngineError("dossier absent".into()))?,
        );
        Ok(Box::new(engine))
    }
    fn supports_runtime(&self) -> bool {
        self.config.sdk_bridge.is_some()
    }
    fn runtime_identity(&self) -> String {
        format!(
            "claude:{:?}:{:?}",
            self.config.config_dir, self.config.program
        )
    }
    fn enable_runtime(&mut self, task_id: &str) -> Result<(), EngineError> {
        self.config.persist_session = true;
        let _ = task_id;
        Ok(())
    }
    fn reserve_runtime_session(&mut self) -> Result<(), EngineError> {
        if !self.config.persist_session || self.session_id.is_some() {
            return Ok(());
        }
        if let Some(id) = &self.config.resume_session {
            self.session_id = Some(id.clone());
            return Ok(());
        }
        static SERIAL: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let seed = format!(
            "{:?}:{}:{}",
            std::time::SystemTime::now(),
            std::process::id(),
            SERIAL.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        );
        let hash = escape_core::harness::runtime_session_key(&seed);
        let h = &hash[12..];
        let id = format!(
            "{}-{}-4{}-a{}-{}",
            &h[..8],
            &h[8..12],
            &h[13..16],
            &h[17..20],
            &h[20..32]
        );
        self.config.requested_session = Some(id.clone());
        self.session_id = Some(id);
        Ok(())
    }
    fn runtime_cache_paths(&self) -> Vec<PathBuf> {
        // Register the provider root plus the task's exact session id even
        // before Claude flushes its first transcript. Do not guess its cwd key.
        vec![self.config.config_dir.join("projects")]
    }
    fn runtime_session(&self) -> Option<String> {
        self.session_id.clone()
    }
    fn restore_session(&mut self, session: &str) -> Result<(), EngineError> {
        if self.process.is_some() {
            return Err(EngineError("Claude est déjà démarré".into()));
        }
        self.config.resume_session = Some(session.to_owned());
        Ok(())
    }
    fn reset_context(&mut self) -> Result<(), EngineError> {
        if self.pending_call.is_some() {
            return Err(EngineError("appel d'outil encore en attente".into()));
        }
        self.process = None;
        self.applied_permission_mode = Some(ClaudePermissionMode::Default);
        self.session_id = None;
        self.config.resume_session = None;
        self.config.requested_session = None;
        self.requests.clear();
        self.session_cost_usd = None;
        self.steps.clear();
        Ok(())
    }
    fn takes_rules(&self) -> bool {
        self.config.mode == Mode::Escape
    }

    fn name(&self) -> &str {
        self.config.mode.name()
    }

    fn id(&self) -> &str {
        "claude"
    }

    fn withheld_env(&self) -> Vec<String> {
        escape_core::engine_env::withheld()
    }

    /// Claude Code cannot be told to drop a turn and go on: its process stops, and
    /// the session must be reopened.
    fn abandon_turn(&mut self, reason: &str) {
        self.stop(reason, true);
    }

    /// Claude Code counts a turn's output only in its result, which a stopped turn never
    /// sends: the report adds what each request announced, a lower bound, and stays
    /// incomplete. Without it a reviewer stopped by the harness cost only its input.
    fn stop_with_usage(&mut self, reason: &str) -> StoppedUsage {
        let mut report = self.turn_tokens.clone();
        for (model, output) in self.request_output.values() {
            let announced = TokenUsage {
                model: Some(model.clone()),
                output: *output,
                ..Default::default()
            };
            escape_core::usage::add_to(&mut report, &announced);
        }
        report.retain(|u| u.total() > 0);
        self.request_output.clear();
        self.abandon_turn(reason);
        StoppedUsage {
            report,
            complete: false,
        }
    }

    fn exited(&mut self) -> Option<EngineExit> {
        if self.exit.is_none() {
            self.exit = self.process.as_mut().and_then(ClaudeProcess::exit);
        }
        self.exit.clone()
    }

    /// Before the first turn it only sets the command line. Afterwards the
    /// conversation lives in the process: it changes through the control protocol.
    fn set_model(&mut self, choice: &ModelChoice) -> Result<(), EngineError> {
        let model = choice.model.clone().filter(|name| name != DEFAULT_MODEL);
        let fast = choice.fast.is_some();
        let (timeout, capabilities) = (self.config.request_timeout, self.config.capabilities);
        if let Some(process) = self.process.as_mut() {
            if model != self.config.model {
                let name = model.as_deref().unwrap_or(DEFAULT_MODEL);
                let request = json!({ "subtype": "set_model", "model": name });
                process
                    .control(request, timeout, &mut answer_outside_turn(capabilities))
                    .map_err(err)?;
                // Claude can leave Auto when the selected model changes.
                if self.applied_permission_mode == Some(ClaudePermissionMode::Auto) {
                    self.applied_permission_mode = None;
                }
            }
            if choice.effort != self.config.effort {
                let settings = json!({ "effortLevel": choice.effort });
                let request = json!({ "subtype": "apply_flag_settings", "settings": settings });
                process
                    .control(request, timeout, &mut answer_outside_turn(capabilities))
                    .map_err(err)?;
            }
            if fast != self.config.fast {
                let settings = json!({ "fastMode": fast.then_some(true) });
                let request = json!({ "subtype": "apply_flag_settings", "settings": settings });
                process
                    .control(request, timeout, &mut answer_outside_turn(capabilities))
                    .map_err(err)?;
            }
        }
        self.config.model = model;
        self.config.effort = choice.effort.clone();
        self.config.fast = fast;
        Ok(())
    }

    fn set_mode(&mut self, mode: PermissionMode) -> Result<(), EngineError> {
        self.permission_mode = match mode {
            PermissionMode::Plan => ClaudePermissionMode::Plan,
            PermissionMode::Auto if self.config.mode == Mode::Escape => ClaudePermissionMode::Auto,
            _ => ClaudePermissionMode::Default,
        };
        Ok(())
    }

    fn start_turn(&mut self, consigne: &str) -> Result<(), EngineError> {
        self.prompt_accepted = false;
        self.continuable = false;
        self.cut_reasoning = None;
        self.reasoning_cut = false;
        if let Some(reason) = &self.stopped {
            return Err(EngineError(format!("session Claude arrêtée : {reason}")));
        }
        let session = self.session_id.clone().unwrap_or_default();
        let (mode, applied) = (self.permission_mode, self.applied_permission_mode);
        let (timeout, capabilities) = (self.config.request_timeout, self.config.capabilities);
        let process = self.ensure_process()?;
        if Some(mode) != applied {
            process
                .control(
                    json!({ "subtype": "set_permission_mode", "mode": mode.wire() }),
                    timeout,
                    &mut answer_outside_turn(capabilities),
                )
                .map_err(err)?;
            self.applied_permission_mode = Some(mode);
        }
        let process = self.ensure_process()?;
        process
            .send(&json!({
                "type": "user",
                "message": { "role": "user", "content": consigne },
                "parent_tool_use_id": null,
                "session_id": session,
            }))
            .map_err(err)?;
        self.steps.clear();
        self.turn_tokens.clear();
        self.request_output.clear();
        self.context_read = false;
        self.deadline = Some(Instant::now() + self.turn_timeout);
        self.last_seen = Instant::now();
        Ok(())
    }

    fn prompt_accepted(&self) -> bool {
        self.prompt_accepted
    }

    fn continuable_failure(&self) -> bool {
        self.continuable
    }

    fn cut_reasoning(&self) -> Option<String> {
        self.cut_reasoning.clone().filter(|_| self.continuable)
    }

    fn next(&mut self, last: Option<ToolResult>) -> Result<EngineStep, EngineError> {
        if let Some(result) = last {
            let pending = self
                .pending_call
                .take()
                .ok_or_else(|| EngineError("résultat d'outil sans appel en attente".into()))?;
            // A sub-agent or a card can take minutes: the limit is on the engine's own time.
            self.deadline = Some(Instant::now() + self.turn_timeout);
            self.last_seen = Instant::now();
            let process = self
                .process
                .as_mut()
                .ok_or_else(|| EngineError("Claude Code non démarré".into()))?;
            match pending {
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
                                "réponse à une autre demande d’autorisation Claude".into(),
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
            let Some(deadline) = self.deadline else {
                return Ok(EngineStep::Done);
            };
            let remaining = deadline.saturating_duration_since(Instant::now());
            // Escape mode runs every tool in the harness: a Claude Code that says nothing
            // for this long is waiting on a request that will not answer.
            if self.config.mode == Mode::Escape
                && self.pending_call.is_none()
                && self.last_seen.elapsed() >= self.config.stall_timeout
            {
                let reason = format!(
                    "requête Claude figée : rien reçu de Claude Code depuis {} min",
                    self.config.stall_timeout.as_secs() / 60
                );
                // The session survives an interrupt: the harness continues the turn.
                self.continuable = self.interrupt_stalled();
                if !self.continuable {
                    self.stop(&reason, true);
                }
                return Err(EngineError(reason));
            }
            if remaining.is_zero() {
                let reason = format!(
                    "tour Claude de plus de {} s : interrompu",
                    self.turn_timeout.as_secs()
                );
                self.stop(&reason, true);
                return Err(EngineError(reason));
            }
            let message = self
                .process
                .as_mut()
                .ok_or_else(|| EngineError("Claude Code non démarré".into()))?
                .next(remaining.min(Duration::from_secs(1)))
                .map_err(err)?;
            if let Some(message) = message {
                self.last_seen = Instant::now();
                if let Err(error) = self.handle(message) {
                    // A refused session must not keep running.
                    if self.deadline.is_some() {
                        self.stop(&error.0, false);
                    }
                    return Err(error);
                }
                if std::mem::take(&mut self.reasoning_cut) {
                    // Claude Code drops a reasoning cut at the output limit and retries from
                    // scratch; the model then reasons the same ground again. Stop it here and let
                    // the harness continue the turn with that reasoning.
                    let reasoning = std::mem::take(&mut self.reasoning);
                    let reason = "réflexion coupée par la limite de sortie : reprise avec elle";
                    self.continuable = self.interrupt_stalled();
                    if self.continuable {
                        self.cut_reasoning = Some(reasoning);
                    } else {
                        self.stop(reason, true);
                    }
                    return Err(EngineError(reason.into()));
                }
            }
        }
    }
}

#[cfg(all(test, unix))]
mod tests;
