//! Native ACP agents (`docs/agents/acp-native-agents.md`): an ACP agent that keeps its own
//! tools, an explicit exception to the isolated kernel granted 01/12/2026. Nothing of the
//! kernel driver is offered to it: no MCP server, no `fs/*` or `terminal/*` (it is told it has
//! none), no kernel instructions. What the harness holds instead:
//! - each `session/request_permission` is an [`EngineStep::NativePermission`], a card in the
//!   task's mode, answered `allow_once` or rejected, never always ([`permission`]);
//! - each tool call it reports is an [`EngineStep::NativeTool`] for the journal and taint, and
//!   one that changes the machine without a card stops the session ([`permission::Calls`]);
//! - its whole process tree dies with it ([`tree`]).
//!
//! Milestone 1 runs in Ask alone: the catalog offers no other mode, and [`Engine::set_mode`]
//! refuses them.
//!
//! - [`turn`]: what the agent sends during a turn
pub mod agy;
pub mod permission;
mod tree;
mod turn;

use crate::catalog::{session_models, ModelSlot, DEFAULT_MODEL};
use crate::rpc::{self, AgentProcess};
use crate::{AcpAgent, AcpConfig, PROTOCOL_VERSION};
use serde_json::{json, Value};
use std::collections::VecDeque;
use std::path::PathBuf;
use std::time::{Duration, Instant};
use termorcharness_core::engine::{
    Engine, EngineError, EngineExit, EngineStep, ModelChoice, ModelInfo, ToolResult,
};
use termorcharness_core::permissions::PermissionMode;

/// The native agents termorcharness can start, one registry entry each (`termorcharness-host`).
/// Never in [`crate::AGENTS`]: the kernel driver does not start them.
pub static NATIVE_AGENTS: &[&AcpAgent] = &[&agy::AGY];

/// The native agent of `id`.
pub fn agent(id: &str) -> Option<&'static AcpAgent> {
    NATIVE_AGENTS.iter().copied().find(|agent| agent.id == id)
}

/// The modes a native agent runs in, in milestone 1.
pub const MODES: &[PermissionMode] = &[PermissionMode::Ask];

/// How long a stopped prompt may take to answer its `session/cancel` before the tree dies.
const CANCEL_GRACE: Duration = Duration::from_secs(2);

fn err(error: impl std::fmt::Display) -> EngineError {
    EngineError(error.to_string())
}

/// The refusal of a mode milestone 1 does not run, in the user's language.
pub fn mode_refusal(agent: &str, mode: PermissionMode) -> Option<String> {
    let name = match mode {
        PermissionMode::Ask => return None,
        PermissionMode::Plan => "Plan",
        PermissionMode::Auto => "Auto",
        PermissionMode::Full => "Accès complet",
    };
    Some(format!(
        "{name} n’est pas encore pris en charge pour {agent} : seules les sessions en mode Demander \
         tournent pour l’instant."
    ))
}

/// `initialize` without any client capability, and its check: the agent of the registry, in
/// an accepted version, on protocol 1.
fn initialize(process: &mut AgentProcess, config: &AcpConfig) -> Result<Value, String> {
    let answer = process
        .request(
            "initialize",
            json!({
                "protocolVersion": PROTOCOL_VERSION,
                "clientCapabilities": {},
                "clientInfo": { "name": "termorcharness", "title": "termorcharness", "version": termorcharness_core::VERSION },
            }),
            config.request_timeout,
        )
        .map_err(|e| e.to_string())?;
    check(config.agent, &config.accepted_versions, &answer)?;
    Ok(answer)
}

/// Refuses an agent that is not the one of `agent`, in one of the `accepted` versions.
pub fn check(agent: &AcpAgent, accepted: &[String], answer: &Value) -> Result<(), String> {
    if answer["protocolVersion"].as_u64() != Some(PROTOCOL_VERSION) {
        return Err(format!(
            "{} parle le protocole ACP {}, termorcharness la version {PROTOCOL_VERSION}",
            agent.name, answer["protocolVersion"]
        ));
    }
    let info = &answer["agentInfo"];
    let (name, version) = (info["name"].as_str(), info["version"].as_str());
    let known = version.is_some_and(|version| accepted.iter().any(|v| v == version));
    if name != Some(agent.agent_name) || !known {
        return Err(format!(
            "agent {} {} refusé : termorcharness lance {} {}",
            name.unwrap_or("sans nom"),
            version.unwrap_or("sans version"),
            agent.agent_name,
            if accepted.is_empty() {
                "(aucune version)".to_owned()
            } else {
                accepted.join(", ")
            }
        ));
    }
    Ok(())
}

/// The agent started, its tree held, `initialize` checked. Started one at a time.
fn start(
    config: &AcpConfig,
    mut command: std::process::Command,
) -> Result<(AgentProcess, tree::Tree, Value), String> {
    tree::prepare(&mut command);
    let (sender, receiver) = rpc::channel();
    let _one_at_a_time = crate::starting();
    let mut process = AgentProcess::spawn(command, sender, receiver).map_err(|e| e.to_string())?;
    let tree = tree::Tree::adopt(process.child()).map_err(|e| e.to_string())?;
    let init = initialize(&mut process, config)?;
    Ok((process, tree, init))
}

/// The configuration of a native agent: never under the engine sandbox, on its user's own
/// profile and login.
fn native(mut config: AcpConfig) -> AcpConfig {
    config.sandbox = None;
    config
}

/// The models the agent offers, from a session opened in an empty folder; each in Ask alone.
pub fn models(config: &AcpConfig) -> Result<Vec<ModelInfo>, String> {
    let config = native(config.clone());
    let cwd = config.work_dir.join("catalog");
    std::fs::create_dir_all(&cwd).map_err(|e| e.to_string())?;
    let command = config.command().map_err(|e| e.to_string())?;
    let (mut process, _tree, _) = start(&config, command)?;
    let answer = process
        .request(
            "session/new",
            json!({ "cwd": cwd, "mcpServers": [] }),
            config.request_timeout,
        )
        .map_err(|e| e.to_string())?;
    let (_, models) = session_models(&answer);
    let info = |id: String, name: String, description: String| ModelInfo {
        name: if name.is_empty() { id.clone() } else { name },
        id,
        description,
        efforts: Vec::new(),
        default_effort: None,
        fast: None,
        modes: MODES.to_vec(),
    };
    if models.is_empty() {
        let name = config.agent.name.to_owned();
        let description = format!("Le modèle que {name} choisit lui-même");
        return Ok(vec![info(DEFAULT_MODEL.into(), name, description)]);
    }
    Ok(models
        .into_iter()
        .map(|(id, name, description)| info(id, name, description))
        .collect())
}

/// The session of the task, once open.
struct Session {
    id: String,
    models: ModelSlot,
    /// Model set in the session, `None` for the agent's own.
    model: Option<String>,
}

pub struct NativeAcpEngine {
    config: AcpConfig,
    withheld_env: Vec<String>,
    name: String,
    tree: tree::Tree,
    process: Option<AgentProcess>,
    init: Value,
    cwd: Option<PathBuf>,
    session: Option<Session>,
    /// The operator note (a reopened task's recap), sent with the first prompt.
    notes: Option<String>,
    mode: PermissionMode,
    turn_timeout: Duration,
    deadline: Option<Instant>,
    activity_window: Duration,
    last_activity: Option<Instant>,
    prompt_accepted: bool,
    /// The last `start_turn` failed on the model set ([`Engine::model_refused`]).
    model_refused: bool,
    /// Id of the running `session/prompt`.
    prompt: Option<Value>,
    steps: VecDeque<EngineStep>,
    /// The permission request the harness is deciding.
    waiting: Option<permission::Pending>,
    /// Requests that came while another was with the harness, in order.
    backlog: VecDeque<Value>,
    calls: permission::Calls,
    text: String,
    thought: String,
    message_id: Option<String>,
    next_tool: u64,
    /// The agent is stopped: later turns fail with this reason.
    stopped: Option<String>,
    exit: Option<EngineExit>,
    failed: Option<String>,
    refusal: Option<termorcharness_core::refusal::Refusal>,
    stop_probe: termorcharness_core::engine::StopProbe,
    /// The images the user joined to the next prompt, when the agent takes them.
    images: Vec<termorcharness_core::image::ToolImage>,
}

impl NativeAcpEngine {
    /// Starts the agent, outside the engine sandbox, and checks it is the one of the registry
    /// in an accepted version. Call `set_cwd` with the task folder before the first turn.
    pub fn connect(
        config: AcpConfig,
        notes: Option<String>,
        turn_timeout: Duration,
    ) -> Result<Self, EngineError> {
        let config = native(config);
        let command = config.command().map_err(err)?;
        let withheld_env = crate::withheld_env(&command);
        let (process, tree, init) = start(&config, command).map_err(EngineError)?;
        Ok(Self {
            name: format!("termorcharness-{}", config.agent.id),
            config,
            withheld_env,
            tree,
            process: Some(process),
            init,
            cwd: None,
            session: None,
            notes: notes.filter(|n| !n.trim().is_empty()),
            mode: PermissionMode::Ask,
            turn_timeout,
            deadline: None,
            activity_window: termorcharness_core::engine::ACTIVITY_WINDOW,
            last_activity: None,
            prompt_accepted: false,
            model_refused: false,
            prompt: None,
            steps: VecDeque::new(),
            waiting: None,
            backlog: VecDeque::new(),
            calls: permission::Calls::default(),
            text: String::new(),
            thought: String::new(),
            message_id: None,
            next_tool: 0,
            stopped: None,
            exit: None,
            failed: None,
            refusal: None,
            stop_probe: Default::default(),
            images: Vec::new(),
        })
    }

    /// See [`crate::engine::AcpEngine::set_activity_window`].
    pub fn set_activity_window(&mut self, window: Duration) {
        self.activity_window = window;
    }

    /// The task folder, where the session opens. Fixed once it is open.
    pub fn set_cwd(&mut self, cwd: PathBuf) {
        if self.session.is_none() {
            self.cwd = Some(cwd);
        }
    }

    pub fn session_id(&self) -> Option<&str> {
        self.session.as_ref().map(|s| s.id.as_str())
    }

    fn kind(&self, what: &str) -> String {
        format!("{}.{what}", self.config.agent.id)
    }

    fn process(&mut self) -> Result<&mut AgentProcess, EngineError> {
        let reason = self.stopped.clone();
        self.process.as_mut().ok_or_else(|| {
            EngineError(format!(
                "agent ACP arrêté : {}",
                reason.as_deref().unwrap_or("?")
            ))
        })
    }

    fn open_session(&mut self) -> Result<(), EngineError> {
        if self.session.is_some() {
            return Ok(());
        }
        let cwd = self
            .cwd
            .clone()
            .ok_or_else(|| EngineError("dossier de travail non défini (set_cwd)".into()))?;
        let timeout = self.config.request_timeout;
        let answer = self
            .process()?
            .request(
                "session/new",
                json!({ "cwd": cwd, "mcpServers": [] }),
                timeout,
            )
            .map_err(err)?;
        let id = answer["sessionId"]
            .as_str()
            .ok_or_else(|| EngineError("session/new : sessionId absent".into()))?;
        let (models, _) = session_models(&answer);
        self.session = Some(Session {
            id: id.to_owned(),
            models,
            model: None,
        });
        self.steps.push_back(EngineStep::Event {
            kind: self.kind("init"),
            payload: json!({
                "agentInfo": self.init["agentInfo"],
                "protocolVersion": self.init["protocolVersion"],
                "agentCapabilities": self.init["agentCapabilities"],
                "sessionId": id,
                "isolation": "native",
            }),
        });
        Ok(())
    }

    /// The model of the composer, in the open session.
    fn apply_model(&mut self) -> Result<(), EngineError> {
        let timeout = self.config.request_timeout;
        let (Some(session), Some(model)) = (self.session.as_ref(), self.config.model.clone())
        else {
            return Ok(());
        };
        if session.model.as_deref() == Some(model.as_str()) {
            return Ok(());
        }
        let (method, params) = match &session.models {
            ModelSlot::Option(config) => (
                "session/set_config_option",
                json!({ "sessionId": session.id, "configId": config, "value": model }),
            ),
            ModelSlot::Model => (
                "session/set_model",
                json!({ "sessionId": session.id, "modelId": model }),
            ),
            ModelSlot::None => {
                return Err(EngineError(format!(
                    "{} ne propose pas de choix de modèle",
                    self.config.agent.name
                )))
            }
        };
        self.process()?
            .request(method, params, timeout)
            .map_err(err)?;
        if let Some(session) = self.session.as_mut() {
            session.model = Some(model);
        }
        Ok(())
    }

    fn turn_deadline(&self) -> Option<Instant> {
        self.deadline.map(|deadline| {
            termorcharness_core::engine::turn_deadline(
                deadline,
                self.turn_timeout,
                self.prompt_accepted,
                self.last_activity,
                self.activity_window,
            )
        })
    }

    /// Cancels the running prompt, waits briefly for its answer, then kills the whole tree:
    /// later turns fail with `reason`.
    fn stop(&mut self, reason: &str, cap: bool) {
        let session = self.session.as_ref().map(|s| s.id.clone());
        if let Some(mut process) = self.process.take() {
            self.exit = process.exit();
            if let (None, Some(session), Some(prompt)) = (&self.exit, session, self.prompt.clone())
            {
                if process
                    .notify("session/cancel", json!({ "sessionId": session }))
                    .is_ok()
                {
                    let until = Instant::now() + CANCEL_GRACE;
                    while let Some(wait) = until.checked_duration_since(Instant::now()) {
                        match process.next(wait) {
                            Ok(Some(rpc::Incoming::Line(message)))
                                if rpc::is_response(&message) && message["id"] == prompt =>
                            {
                                break
                            }
                            Ok(Some(_)) => {}
                            Ok(None) | Err(_) => break,
                        }
                    }
                }
            }
            self.tree.kill();
            drop(process);
        }
        self.tree.kill();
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
        format!("acp-native-{}", self.next_tool)
    }
}

impl Engine for NativeAcpEngine {
    fn name(&self) -> &str {
        &self.name
    }

    fn id(&self) -> &str {
        self.config.agent.id
    }

    fn withheld_env(&self) -> Vec<String> {
        self.withheld_env.clone()
    }

    fn uses_native_tools(&self) -> bool {
        true
    }

    fn takes_rules(&self) -> bool {
        false
    }

    /// Its tools stopped: no prompt runs, or its tree was killed.
    fn execution_confirmed_stopped(&self) -> bool {
        self.prompt.is_none() || self.process.is_none()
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

    fn set_model(&mut self, choice: &ModelChoice) -> Result<(), EngineError> {
        self.config.model = choice.model.clone().filter(|m| m != DEFAULT_MODEL);
        Ok(())
    }

    fn warm(&mut self) -> Result<(), EngineError> {
        if self.stopped.is_some() {
            return Ok(());
        }
        self.open_session()
    }

    fn set_mode(&mut self, mode: PermissionMode) -> Result<(), EngineError> {
        if let Some(refusal) = mode_refusal(self.config.agent.name, mode) {
            return Err(EngineError(refusal));
        }
        self.mode = mode;
        Ok(())
    }

    /// As the kernel driver: kept when the agent announces `promptCapabilities.image`,
    /// refused before anything is sent otherwise.
    fn attach_images(
        &mut self,
        images: Vec<termorcharness_core::image::ToolImage>,
    ) -> Result<(), EngineError> {
        crate::engine::takes_images(&self.init, self.config.agent.name, &images)?;
        self.images = images;
        Ok(())
    }

    fn start_turn(&mut self, consigne: &str) -> Result<(), EngineError> {
        // Taken before anything can fail: a prompt that never left keeps none for the next.
        let images = std::mem::take(&mut self.images);
        self.prompt_accepted = false;
        self.model_refused = false;
        if let Some(reason) = &self.stopped {
            return Err(EngineError(format!("agent ACP arrêté : {reason}")));
        }
        if let Some(refusal) = mode_refusal(self.config.agent.name, self.mode) {
            return Err(EngineError(refusal));
        }
        self.steps.clear();
        self.open_session()?;
        if let Err(error) = self.apply_model() {
            self.model_refused = true;
            return Err(error);
        }
        let mut prompt = Vec::new();
        if let Some(notes) = self.notes.take() {
            prompt.push(json!({ "type": "text", "text": notes }));
        }
        prompt.push(json!({ "type": "text", "text": consigne }));
        prompt.extend(images.iter().map(crate::engine::image_block));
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
                .push_back(termorcharness_core::engine::user_images(&images));
        }
        self.text.clear();
        self.thought.clear();
        self.message_id = None;
        self.calls.clear();
        self.failed = None;
        self.refusal = None;
        self.last_activity = None;
        self.deadline = Some(Instant::now() + self.turn_timeout);
        Ok(())
    }

    fn refusal(&self) -> Option<termorcharness_core::refusal::Refusal> {
        self.refusal.clone()
    }

    fn prompt_accepted(&self) -> bool {
        self.prompt_accepted
    }

    fn model_refused(&self) -> bool {
        self.model_refused
    }

    fn watch_stop(&mut self, stop: termorcharness_core::engine::StopProbe) {
        self.stop_probe = stop;
    }

    fn next(&mut self, last: Option<ToolResult>) -> Result<EngineStep, EngineError> {
        if self.prompt_accepted && self.deadline.is_some() {
            self.stop_probe.check()?;
        }
        if let Some(result) = last {
            let pending = self
                .waiting
                .take()
                .ok_or_else(|| EngineError("décision sans demande en attente".into()))?;
            // A card can take minutes: the limit is on the agent's own time.
            self.last_activity = None;
            self.deadline = Some(Instant::now() + self.turn_timeout);
            let allowed = matches!(result, ToolResult::Completed { .. });
            if allowed {
                self.calls.allow(&pending.call);
            }
            let (answer, chosen) = pending.answer(allowed);
            self.process()?.respond(&pending.rpc, answer).map_err(err)?;
            self.steps.push_back(EngineStep::Event {
                kind: self.kind("permission"),
                payload: json!({ "toolCallId": pending.call, "kind": pending.kind, "answer": chosen }),
            });
        }
        loop {
            if let Some(step) = self.steps.pop_front() {
                return Ok(step);
            }
            if let Some(text) = self.failed.take() {
                return Err(EngineError(text));
            }
            if self.waiting.is_none() {
                if let Some(message) = self.backlog.pop_front() {
                    self.handle_or_stop(rpc::Incoming::Line(message))?;
                    continue;
                }
            }
            let Some(deadline) = self.turn_deadline() else {
                return Ok(EngineStep::Done);
            };
            if self.prompt_accepted {
                self.stop_probe.check()?;
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                let reason = format!(
                    "tour de {} de plus de {} s : interrompu",
                    self.config.agent.name,
                    self.turn_timeout.as_secs()
                );
                self.stop(&reason, true);
                return Err(EngineError(reason));
            }
            let incoming = self.process()?.next(remaining.min(Duration::from_secs(1)));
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_ask_runs_in_milestone_one() {
        assert_eq!(mode_refusal("Antigravity", PermissionMode::Ask), None);
        for mode in [
            PermissionMode::Plan,
            PermissionMode::Auto,
            PermissionMode::Full,
        ] {
            let refusal = mode_refusal("Antigravity", mode).unwrap();
            assert!(refusal.contains("Antigravity"), "{refusal}");
        }
    }

    #[test]
    fn a_native_agent_is_never_one_the_kernel_driver_starts() {
        assert!(agent("agy").is_some());
        assert!(crate::agent("agy").is_none());
        for native in NATIVE_AGENTS {
            assert!(!native.id.contains("codex") && !native.id.contains("claude"));
        }
    }

    #[test]
    fn another_agent_or_version_is_refused_at_initialize() {
        let accepted = vec![agy::AGY_VERSION.to_owned()];
        let answer = |name: &str, version: &str| json!({ "protocolVersion": 1, "agentInfo": { "name": name, "version": version } });
        check(
            &agy::AGY,
            &accepted,
            &answer("Antigravity ACP Server", agy::AGY_VERSION),
        )
        .unwrap();
        assert!(check(&agy::AGY, &accepted, &answer("Other", agy::AGY_VERSION)).is_err());
        assert!(check(
            &agy::AGY,
            &accepted,
            &answer("Antigravity ACP Server", "0.1")
        )
        .is_err());
        let old = json!({ "protocolVersion": 0, "agentInfo": { "name": "Antigravity ACP Server", "version": agy::AGY_VERSION } });
        assert!(check(&agy::AGY, &accepted, &old).is_err());
    }
}
