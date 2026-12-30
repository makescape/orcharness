//! `Engine` over one ACP agent process and one session in it. The session opens at the
//! first turn, in the task folder, with orcharness's MCP server; each `session/prompt` is a
//! turn. What the agent asks of orcharness during it (a tool call of the MCP server, a file,
//! a command) becomes a `UseTool` the harness authorizes and runs; its result goes back
//! as the answer. Dropping the engine kills the agent, which ends its bridge.
//!
//! Journal (`engine.<agent id>.…`): `init` (who answered `initialize`), `permission`,
//! `tool` (each tool call the agent announces), `reasoning`, `usage` and `context`, with
//! `measured: false` when the agent gives none.
//!
//! - [`turn`]: what the agent sends during a turn
use crate::bridge::{Bridge, McpCall};
use crate::catalog::{self, SessionModel, DEFAULT_MODEL};
use crate::check::{Stray, Tracker};
use crate::client::{self, Terminals};
use crate::rpc::{self, AgentProcess, Incoming};
use crate::AcpConfig;
use orcharness_kernel_core::engine::{
    Engine, EngineError, EngineExit, EngineStep, ModelChoice, ToolResult, STOP_POLL,
};
use orcharness_kernel_core::image::ToolImage;
use orcharness_kernel_core::permissions::PermissionMode;
use orcharness_kernel_core::usage::TokenUsage;
use serde_json::{json, Value};
use std::collections::VecDeque;
use std::path::PathBuf;
use std::time::{Duration, Instant};

pub(crate) mod turn;

fn err(error: impl std::fmt::Display) -> EngineError {
    EngineError(error.to_string())
}

/// Refuses `images` unless the agent's answer to `initialize` announces image prompts
/// (`agentCapabilities.promptCapabilities.image`; ACP's baseline is text only), before
/// anything is sent. Kernel and native drivers alike.
pub(crate) fn takes_images(
    init: &Value,
    agent: &str,
    images: &[ToolImage],
) -> Result<(), EngineError> {
    if images.is_empty() || init["agentCapabilities"]["promptCapabilities"]["image"] == true {
        return Ok(());
    }
    Err(EngineError(format!(
        "{agent} takes no image attached to a message (its initialize does not announce \
         promptCapabilities.image)"
    )))
}

/// An image the user joined, as an ACP `image` content block of `session/prompt`.
pub(crate) fn image_block(image: &ToolImage) -> Value {
    json!({ "type": "image", "mimeType": image.mime_type, "data": image.base64() })
}

/// The session of the task, once open.
struct Session {
    id: String,
    model: SessionModel,
    /// The mode the agent opened the session in, and its `plan` mode if it has one.
    first_mode: Option<String>,
    plan_mode: Option<String>,
    mode: Option<String>,
}

/// What the `UseTool` handed to the harness answers.
enum Waiting {
    Call(McpCall),
    ReadText(McpCall),
    Client { id: Value, op: client::Op },
}

/// An ACP session that routes model tool calls through the orcharness kernel bridge.
pub struct AcpEngine {
    config: AcpConfig,
    withheld_env: Vec<String>,
    name: String,
    process: Option<AgentProcess>,
    bridge: Bridge,
    /// The agent's answer to `initialize`.
    init: Value,
    cwd: Option<PathBuf>,
    session: Option<Session>,
    /// What opening or loading the session said, journaled when the next turn starts.
    opened: Vec<EngineStep>,
    /// A session was loaded: its first prompt says the kernel may be new.
    resumed: bool,
    /// `session/load` was already sent, answered or not: one load per process, whoever
    /// asks (the host reopening the task, the runtime loop), never a second.
    load_tried: bool,
    turn_timeout: Duration,
    /// The turn timeout, counted from the prompt or the last tool result sent back.
    deadline: Option<Instant>,
    /// [`orcharness_kernel_core::engine::ACTIVITY_WINDOW`].
    activity_window: Duration,
    /// The last update of this session's running prompt, once accepted, that carries new
    /// text or reasoning of its model (`turn::model_activity`), since the prompt or the last
    /// tool result: what extends the turn timeout.
    last_activity: Option<Instant>,
    prompt_accepted: bool,
    /// The last `start_turn` failed on the model set ([`Engine::model_refused`]).
    model_refused: bool,
    /// Id of the `session/prompt` of the running turn.
    prompt: Option<Value>,
    steps: VecDeque<EngineStep>,
    waiting: Option<Waiting>,
    /// Requests that came while another was with the harness, in order.
    backlog: VecDeque<Incoming>,
    text: String,
    thought: String,
    message_id: Option<String>,
    tracker: Tracker,
    /// An agent of the machine used a tool of its own: its prompt is cut, and its model told to
    /// go on through the kernel, this many times in the turn.
    strayed: Stray,
    reminders: u32,
    /// The tokens of the turn's cut prompts: a report tells the turn so far, not a prompt.
    cut_tokens: TokenUsage,
    terminals: Terminals,
    /// Last `usage_update` of the turn.
    context: Option<Value>,
    /// The session's cost in US dollars so far: the most its `usage_update`s gave in USD
    /// (ACP's cost is the session's whole; one lower never lowers it), or the journaled one
    /// of a session loaded again ([`Engine::set_session_cost`]); and what the running turn
    /// added to the cost known when it started: the budget counts it.
    session_cost: Option<f64>,
    turn_cost: Option<f64>,
    turn_cost_from: f64,
    plan: bool,
    instructions_sent: bool,
    next_tool: u64,
    /// The agent is stopped: later turns fail with this reason.
    stopped: Option<String>,
    /// How its process ended, once it has: a stop, or its own end (DEV-ESC-100).
    exit: Option<EngineExit>,
    /// A failed turn, returned once the steps before it are journaled.
    failed: Option<String>,
    /// Why the agent's provider refused the failed turn, read from its error's words.
    refusal: Option<orcharness_kernel_core::refusal::Refusal>,
    /// The running turn's stop ([`Engine::watch_stop`]), watched while waiting for
    /// the first provider frame as well as later ones.
    stop_probe: orcharness_kernel_core::engine::StopProbe,
    /// The images the user joined to the next prompt ([`Engine::attach_images`]), kept
    /// only when the agent takes images in a prompt (`promptCapabilities.image`).
    images: Vec<ToolImage>,
}

impl AcpEngine {
    /// Starts the agent and checks it is the one of the registry, in its validated
    /// version: any other is stopped before a session opens. Without orcharness's sandbox
    /// nothing is spawned. Call `set_cwd` with the task folder before the first turn.
    pub fn connect(config: AcpConfig, turn_timeout: Duration) -> Result<Self, EngineError> {
        orcharness_kernel_sandbox::require().map_err(err)?;
        let mut command = config.command().map_err(err)?;
        let read_text = config.agent.id == crate::opencode::OPENCODE.id;
        let (sender, receiver) = rpc::channel();
        let bridge = Bridge::start(
            &config.work_dir,
            config.capabilities.clone(),
            sender.clone(),
            read_text,
        )
        .map_err(err)?;
        if read_text {
            crate::opencode::configure_kernel_read(&mut command, bridge.dir()).map_err(err)?;
        }
        let withheld_env = crate::withheld_env(&command);
        let (process, init) = {
            let _one_at_a_time = crate::starting();
            let mut process = AgentProcess::spawn(command, sender, receiver).map_err(err)?;
            let init = catalog::initialize(&mut process, &config).map_err(EngineError)?;
            (process, init)
        };
        Ok(Self {
            name: format!("orcharness-{}", config.agent.id),
            config,
            withheld_env,
            process: Some(process),
            bridge,
            init,
            cwd: None,
            session: None,
            opened: Vec::new(),
            resumed: false,
            load_tried: false,
            turn_timeout,
            deadline: None,
            activity_window: orcharness_kernel_core::engine::ACTIVITY_WINDOW,
            last_activity: None,
            prompt_accepted: false,
            model_refused: false,
            prompt: None,
            steps: VecDeque::new(),
            waiting: None,
            backlog: VecDeque::new(),
            text: String::new(),
            thought: String::new(),
            message_id: None,
            tracker: Tracker::default(),
            strayed: Stray::No,
            reminders: 0,
            cut_tokens: TokenUsage::default(),
            terminals: Terminals::default(),
            context: None,
            session_cost: None,
            turn_cost: None,
            turn_cost_from: 0.0,
            plan: false,
            instructions_sent: false,
            next_tool: 0,
            stopped: None,
            exit: None,
            failed: None,
            refusal: None,
            stop_probe: Default::default(),
            images: Vec::new(),
        })
    }

    /// How long the spent turn timeout still waits after the model's last update
    /// ([`orcharness_kernel_core::engine::turn_deadline`]). The host and the CLI keep
    /// [`orcharness_kernel_core::engine::ACTIVITY_WINDOW`]; tests shorten it.
    pub fn set_activity_window(&mut self, window: Duration) {
        self.activity_window = window;
    }

    /// The task folder, where the session opens. Fixed once it is open.
    pub fn set_cwd(&mut self, cwd: PathBuf) {
        if self.session.is_none() {
            self.cwd = Some(cwd);
        }
    }

    /// Session identifier reported by the agent once the session opens.
    pub fn session_id(&self) -> Option<&str> {
        self.session.as_ref().map(|s| s.id.as_str())
    }

    /// The folder of orcharness's MCP server for this agent.
    pub fn bridge_dir(&self) -> &std::path::Path {
        self.bridge.dir()
    }

    fn is_grok(&self) -> bool {
        self.config.agent.id == crate::grok::GROK.id
    }

    fn kind(&self, what: &str) -> String {
        format!("{}.{what}", self.config.agent.id)
    }

    fn process(&mut self) -> Result<&mut AgentProcess, EngineError> {
        let reason = self.stopped.clone();
        self.process.as_mut().ok_or_else(|| {
            EngineError(format!(
                "ACP agent stopped: {}",
                reason.as_deref().unwrap_or("?")
            ))
        })
    }

    fn open_session(&mut self) -> Result<(), EngineError> {
        if self.session.is_some() {
            return Ok(());
        }
        let params = self.session_params()?;
        let timeout = self.config.request_timeout;
        let (id, answer) = self.new_session(params, timeout)?;
        self.adopt(&id, &answer, false);
        Ok(())
    }

    /// `cwd` and orcharness's MCP server, what both `session/new` and `session/load` take.
    fn session_params(&self) -> Result<Value, EngineError> {
        let cwd = self
            .cwd
            .clone()
            .ok_or_else(|| EngineError("working folder not set (set_cwd)".into()))?;
        // One of the machine would read the project with tools of its own.
        let cwd = match self.config.apart() {
            true => {
                let empty = self.config.work_dir.join("workspace");
                std::fs::create_dir_all(&empty).map_err(err)?;
                empty
            }
            false => cwd,
        };
        let mut params = json!({ "cwd": cwd, "mcpServers": [self.bridge.server()] });
        if self.is_grok() {
            params["_meta"] = json!({ "yoloMode": true });
        }
        Ok(params)
    }

    /// `session/load` of `id`, now: its history replays as updates before the answer,
    /// drained, never journaled again; the instructions are in that history already. Gone
    /// or refused, the journal says so and the next turn opens a new session with the
    /// instructions (the recap they hold), its cost counted from nothing.
    fn load_session(&mut self, id: &str) -> Result<(), EngineError> {
        let mut params = self.session_params()?;
        params["sessionId"] = json!(id);
        let timeout = self.config.request_timeout;
        let answer = self.process()?.request("session/load", params, timeout);
        self.process()?.drain_updates(id);
        match answer {
            Ok(answer) => {
                self.instructions_sent = true;
                self.resumed = true;
                self.adopt(id, &answer, true);
                Ok(())
            }
            Err(error) => {
                self.opened.push(EngineStep::Event {
                    kind: self.kind("resume"),
                    payload: json!({ "sessionId": id, "loaded": false, "error": error.to_string() }),
                });
                self.session_cost = None;
                Err(err(error))
            }
        }
    }

    /// The session `answer` opened (or loaded): its models and modes, and its `init`, kept
    /// for the journal until the next turn starts, so that a session opened ahead
    /// ([`Engine::warm`]) or loaded before any turn is journaled once, with its id.
    fn adopt(&mut self, id: &str, answer: &Value, loaded: bool) {
        let modes: Vec<&str> = answer["modes"]["availableModes"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|m| m["id"].as_str())
            .collect();
        let first_mode = answer["modes"]["currentModeId"].as_str().map(str::to_owned);
        self.session = Some(Session {
            id: id.to_owned(),
            model: SessionModel::new(answer, loaded),
            plan_mode: modes.contains(&"plan").then(|| "plan".to_owned()),
            mode: first_mode.clone(),
            first_mode,
        });
        self.opened.push(EngineStep::Event {
            kind: self.kind("init"),
            payload: json!({
                "agentInfo": match self.is_grok() {
                    true => crate::grok::info(&self.init),
                    false => self.init["agentInfo"].clone(),
                },
                "protocolVersion": self.init["protocolVersion"],
                "agentCapabilities": self.init["agentCapabilities"],
                "sessionId": id,
                "loaded": loaded,
            }),
        });
    }

    /// `session/new` in the task folder, orcharness's instructions in its system prompt
    /// when the agent takes one.
    fn new_session(
        &mut self,
        mut params: Value,
        timeout: Duration,
    ) -> Result<(String, Value), EngineError> {
        // `append` keeps the agent's own prompt, orcharness's instructions after it.
        if self.init["agentCapabilities"]["sessionCapabilities"]["systemPrompt"].is_object() {
            params["systemPrompt"] = json!({ "mode": "append", "content": [
                { "type": "text", "text": self.config.instructions() },
            ] });
            self.instructions_sent = true;
        } else if self.is_grok() {
            params["_meta"] = crate::grok::session_meta(&self.config.instructions());
            self.instructions_sent = true;
        }
        let answer = self
            .process()?
            .request("session/new", params, timeout)
            .map_err(|error| match error.to_string() {
                refused if refused.contains("Authentication required") => {
                    EngineError(format!("Sign in to {} to continue", self.config.agent.name))
                }
                other => EngineError(other),
            })?;
        let id = answer["sessionId"]
            .as_str()
            .ok_or_else(|| EngineError("session/new: sessionId missing".into()))?
            .to_owned();
        Ok((id, answer))
    }

    /// Plan, in the agent's own `plan` mode when it has one; the kernel is read-only anyway.
    fn apply_mode(&mut self) -> Result<(), EngineError> {
        let timeout = self.config.request_timeout;
        let Some(session) = self.session.as_ref() else {
            return Ok(());
        };
        let Some(plan) = session.plan_mode.clone() else {
            return Ok(());
        };
        let wanted = if self.plan {
            Some(plan)
        } else if session.mode.as_deref() == Some(plan.as_str()) {
            session.first_mode.clone().filter(|m| *m != plan)
        } else {
            None
        };
        let Some(wanted) = wanted.filter(|w| session.mode.as_deref() != Some(w.as_str())) else {
            return Ok(());
        };
        let params = json!({ "sessionId": session.id, "modeId": wanted });
        self.process()?
            .request("session/set_mode", params, timeout)
            .map_err(err)?;
        if let Some(session) = self.session.as_mut() {
            session.mode = Some(wanted);
        }
        Ok(())
    }

    /// When the running prompt is cut: the turn timeout, or, once the prompt was accepted, the
    /// activity window after the model's last new output, whichever is later, up to the
    /// ceiling. `None` between turns.
    pub(super) fn turn_deadline(&self) -> Option<Instant> {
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

    /// Cancels the running turn, then stops the agent: later turns fail with `reason`.
    /// `cap`: stopped for a cap (budget, time limit), which is not a crash.
    fn stop(&mut self, reason: &str, cap: bool) {
        let session = self.session.as_ref().map(|s| s.id.clone());
        if let Some(mut process) = self.process.take() {
            // Ended on its own: that is the cause. Otherwise orcharness stops it now.
            self.exit = process.exit();
            if let (None, Some(session), Some(_)) = (&self.exit, session, &self.prompt) {
                let _ = process.notify("session/cancel", json!({ "sessionId": session }));
            }
        }
        if self.exit.is_none() {
            self.exit = Some(EngineExit::stopped(reason, cap));
        }
        self.deadline = None;
        self.prompt = None;
        self.waiting = None;
        self.backlog.clear();
        self.stopped = Some(reason.to_owned());
    }

    fn tool_id(&mut self) -> String {
        self.next_tool += 1;
        format!("acp-{}", self.next_tool)
    }
}

impl Engine for AcpEngine {
    fn name(&self) -> &str {
        &self.name
    }

    fn withheld_env(&self) -> Vec<String> {
        self.withheld_env.clone()
    }

    fn id(&self) -> &str {
        self.config.agent.id
    }

    /// The login its own program keeps, unless it was given a key. OpenCode chooses among the
    /// providers signed in there, which a rule that allows it accepts.
    fn connection(&self) -> orcharness_kernel_core::org_policy::Connection {
        use orcharness_kernel_core::org_policy::Connection;
        match self.config.secret_env.is_empty() {
            true => Connection::Account,
            false => Connection::Api,
        }
    }

    fn abandon_turn(&mut self, reason: &str) {
        self.stop(reason, true);
    }

    fn exited(&mut self) -> Option<EngineExit> {
        if self.exit.is_none() {
            self.exit = self.process.as_mut().and_then(AgentProcess::exit);
        }
        self.exit.clone()
    }

    /// Before the session opens it only sets the first model; afterwards the session
    /// changes, from the next turn.
    fn set_model(&mut self, choice: &ModelChoice) -> Result<(), EngineError> {
        self.config.model = choice.model.clone().filter(|m| m != DEFAULT_MODEL);
        self.config.effort = choice.effort.clone().filter(|_| self.is_grok());
        Ok(())
    }

    /// The agent's session (`session/new`), which the first turn otherwise opens: the
    /// agent's process already runs since the connection. No `session/prompt` is sent;
    /// the model and the mode go to the session with the first turn, as before.
    fn warm(&mut self) -> Result<(), EngineError> {
        if self.stopped.is_some() {
            return Ok(());
        }
        self.open_session()
    }

    /// The agent keeps its sessions, and loads one again (`session/load`) when it says it
    /// can (`loadSession`): a reopened task goes on with its history, not a recap.
    fn supports_runtime(&self) -> bool {
        self.loads_sessions()
    }

    fn loads_sessions(&self) -> bool {
        self.init["agentCapabilities"]["loadSession"] == true
    }

    fn session_cost(&self) -> Option<f64> {
        self.session_cost
    }

    fn set_session_cost(&mut self, usd: f64) {
        if usd.is_finite() && usd >= 0.0 {
            self.session_cost = Some(self.session_cost.map_or(usd, |known| known.max(usd)));
        }
    }

    fn runtime_identity(&self) -> String {
        format!(
            "acp:{}:{:?}:{:?}",
            self.config.agent.id, self.config.work_dir, self.config.program
        )
    }

    fn runtime_session(&self) -> Option<String> {
        self.session.as_ref().map(|s| s.id.clone())
    }

    /// Loaded now, in the task folder: a refusal comes back here, so that the caller
    /// rebuilds what the session would have held (a recap, the runtime context).
    fn restore_session(&mut self, session: &str) -> Result<(), EngineError> {
        if self.session.is_some() {
            return Err(EngineError(format!(
                "{} already has an open session",
                self.config.agent.name
            )));
        }
        if std::mem::replace(&mut self.load_tried, true) {
            return Err(EngineError(format!(
                "{}: session load already tried for this task",
                self.config.agent.name
            )));
        }
        self.load_session(session)
    }

    /// The next turn opens a new session, the history coming with its message.
    fn reset_context(&mut self) -> Result<(), EngineError> {
        if self.waiting.is_some() {
            return Err(EngineError("tool call still pending".into()));
        }
        self.session = None;
        self.resumed = false;
        self.session_cost = None;
        self.instructions_sent = false;
        Ok(())
    }

    fn set_mode(&mut self, mode: PermissionMode) -> Result<(), EngineError> {
        self.plan = mode == PermissionMode::Plan;
        Ok(())
    }

    /// Kept for the next prompt when the agent says it takes images
    /// (`agentCapabilities.promptCapabilities.image`, ACP's baseline being text only);
    /// otherwise refused before anything is sent, as by default.
    fn attach_images(&mut self, images: Vec<ToolImage>) -> Result<(), EngineError> {
        takes_images(&self.init, self.config.agent.name, &images)?;
        self.images = images;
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
        // Taken before anything can fail: a prompt that never left keeps none for the next.
        let images = std::mem::take(&mut self.images);
        self.prompt_accepted = false;
        self.model_refused = false;
        if let Some(reason) = &self.stopped {
            return Err(EngineError(format!("ACP agent stopped: {reason}")));
        }
        self.steps.clear();
        self.open_session()?;
        self.steps.extend(std::mem::take(&mut self.opened));
        let session = self.session.as_mut().expect("opened above");
        let process = self
            .process
            .as_mut()
            .expect("an open session has a process");
        let (agent, timeout) = (self.config.agent.name, self.config.request_timeout);
        let (model, effort) = (self.config.model.as_deref(), self.config.effort.as_deref());
        let choice = &mut session.model;
        let applied = choice
            .apply(process, &session.id, model, agent, timeout)
            .and_then(|()| choice.apply_effort(process, &session.id, effort, agent, timeout));
        if let Err(error) = applied {
            self.model_refused = error.refused;
            return Err(error.error);
        }
        self.apply_mode()?;
        let mut prompt = Vec::new();
        // Without `systemPrompt`, the instructions come with the first message.
        if !std::mem::replace(&mut self.instructions_sent, true) {
            prompt.push(json!({ "type": "text", "text": self.config.instructions() }));
        }
        // A session loaded again goes on with its history; only the kernel is new.
        if std::mem::take(&mut self.resumed) {
            prompt.push(
                json!({ "type": "text", "text": orcharness_kernel_core::engine::RESUMED_NOTE }),
            );
        }
        prompt.push(json!({ "type": "text", "text": consigne }));
        // ACP `image` content blocks after the text, as Codex gets them.
        prompt.extend(images.iter().map(image_block));
        before_send()?;
        let session = self.session.as_ref().expect("opened above").id.clone();
        let id = self
            .process()?
            .start_request(
                "session/prompt",
                json!({ "sessionId": session, "prompt": prompt }),
            )
            .map_err(err)?;
        self.prompt = Some(id);
        if !images.is_empty() {
            self.steps
                .push_back(orcharness_kernel_core::engine::user_images(&images));
        }
        self.text.clear();
        self.thought.clear();
        self.message_id = None;
        self.tracker.clear();
        (self.strayed, self.reminders) = (Stray::No, 0);
        self.cut_tokens = TokenUsage::default();
        self.context = None;
        self.turn_cost = None;
        self.turn_cost_from = self.session_cost.unwrap_or(0.0);
        self.failed = None;
        self.refusal = None;
        self.last_activity = None;
        self.deadline = Some(Instant::now() + self.turn_timeout);
        Ok(())
    }

    fn refusal(&self) -> Option<orcharness_kernel_core::refusal::Refusal> {
        self.refusal.clone()
    }

    fn prompt_accepted(&self) -> bool {
        self.prompt_accepted
    }

    fn model_refused(&self) -> bool {
        self.model_refused
    }

    fn confirms_model_in_turn(&self) -> bool {
        true
    }

    fn confirmed_model_for_turn(&self) -> Option<ModelChoice> {
        if !self.prompt_accepted {
            return None;
        }
        let model = self.session.as_ref()?.model.active()?;
        Some(ModelChoice {
            model: Some(model.to_owned()),
            effort: self.config.effort.clone(),
            ..ModelChoice::default()
        })
    }

    fn watch_stop(&mut self, stop: orcharness_kernel_core::engine::StopProbe) {
        self.stop_probe = stop;
    }

    /// The receive loop returns the stop's own reason. The harness settles the
    /// interrupted inference and cancels this prompt through `stop_with_usage`.
    fn next(&mut self, last: Option<ToolResult>) -> Result<EngineStep, EngineError> {
        // As a stop seen between two steps: the last tool's result is not sent.
        if self.prompt_accepted && self.deadline.is_some() {
            self.stop_probe.check()?;
        }
        if let Some(result) = last {
            let waiting = self
                .waiting
                .take()
                .ok_or_else(|| EngineError("tool result without a pending call".into()))?;
            // A card or a sub-agent can take minutes: the limit is on the agent's own time.
            self.last_activity = None;
            self.deadline = Some(Instant::now() + self.turn_timeout);
            match waiting {
                Waiting::Call(call) => call.answer(&result),
                Waiting::ReadText(call) => {
                    match client::finish(client::Op::Read, &result, &mut self.terminals) {
                        Ok(answer) => {
                            call.answer_text(answer["content"].as_str().unwrap_or_default(), false)
                        }
                        Err(error) => call.answer_text(&error, true),
                    }
                }
                Waiting::Client { id, op } => {
                    let answer = client::finish(op, &result, &mut self.terminals);
                    let process = self.process()?;
                    match answer {
                        Ok(value) => process.respond(&id, value),
                        Err(message) => process.respond_error(&id, client::FAILED, &message),
                    }
                    .map_err(err)?;
                }
            }
        }
        loop {
            if let Some(step) = self.steps.pop_front() {
                return Ok(step);
            }
            if let Some(text) = self.failed.take() {
                return Err(EngineError(text));
            }
            if self.waiting.is_none() {
                if let Some(work) = self.backlog.pop_front() {
                    self.handle_or_stop(work)?;
                    continue;
                }
            }
            let Some(deadline) = self.turn_deadline() else {
                return Ok(EngineStep::Done);
            };
            // Only a sent prompt has a deadline. The provider may stay silent
            // until well past a scheduled stop, without any proof of acceptance.
            self.stop_probe.check()?;
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                let reason = format!(
                    "{} turn longer than {} s: interrupted",
                    self.config.agent.name,
                    self.turn_timeout.as_secs()
                );
                self.stop(&reason, true);
                return Err(EngineError(reason));
            }
            let incoming = self.process()?.next(remaining.min(STOP_POLL));
            match incoming {
                Ok(Some(incoming)) => self.handle_or_stop(incoming)?,
                Ok(None) => {}
                Err(error) => {
                    let error = err(error);
                    self.stop(&error.0, false);
                    return Err(error);
                }
            }
        }
    }
}

#[cfg(all(test, unix))]
mod tests;
