//! Native OpenCode tools and permissions, not the ACP kernel adapter.
mod events;
use super::{
    server::Server,
    settings::{self, Settings},
    stream::{Event, Events},
};
use serde_json::{json, Value};
use std::{
    collections::{HashSet, VecDeque},
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant},
};
use termorcharness_core::{
    engine::{
        DeltaKind, Engine, EngineError, EngineExit, EngineStep, ModelChoice, NativeToolFacts,
        TokenUsage, ToolResult,
    },
    permissions::PermissionMode,
};
/// The engine's own time for a turn, as for Codex, Claude and ACP: a card's wait
/// does not count, the time after each answer starts again.
const TURN_TIMEOUT: Duration = Duration::from_secs(900);
pub struct Native {
    turn_timeout: Duration,
    deadline: Option<Instant>,
    stop_flag: Arc<std::sync::atomic::AtomicBool>,
    inbox: Option<String>,
    delivered: bool,
    permission_ids: HashSet<String>,
    partial_text: String,
    partial_reasoning: String,
    uncertain: bool,
    pending_error: Option<String>,
    task_id: Option<String>,
    active_flag: Arc<std::sync::atomic::AtomicBool>,
    data: PathBuf,
    settings: Settings,
    server: Arc<Server>,
    session: String,
    stream: Option<Events>,
    ready: VecDeque<EngineStep>,
    awaiting: Option<String>,
    active: bool,
    started: bool,
    failed: Option<EngineExit>,
    usage: TokenUsage,
    model: Option<Value>,
    mode: PermissionMode,
    steps: HashSet<String>,
    names: std::collections::HashMap<String, String>,
}
impl Native {
    pub fn new(data: &Path, cwd: &Path, notes: Option<&str>) -> Result<Self, String> {
        let settings = settings::load(data)?;
        let server = Server::acquire(data, &settings)?;
        let created=server.call(reqwest::Method::POST,"/api/session",Some(json!({"title":"termorcharness","location":{"directory":cwd},"permissions":permissions(PermissionMode::Ask)})))?;
        let session = created["data"]["id"]
            .as_str()
            .filter(|s| super::forms::valid_id(s, "ses"))
            .ok_or("réponse OpenCode sans session")?
            .to_owned();
        let mut ready = VecDeque::new();
        ready.push_back(EngineStep::Event{kind:"opencode.native".into(),payload:json!({"sessionId":session,"nativeTools":true,"engineSandboxed":false,"external":!settings.server_url.is_empty()})});
        if let Some(notes) = notes {
            server.call(
                reqwest::Method::PUT,
                &format!("/api/experimental/session/{session}/instructions/entries/termorcharness"),
                Some(json!({"value":notes})),
            )?;
        }
        Ok(Self {
            turn_timeout: TURN_TIMEOUT,
            deadline: None,
            stop_flag: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            inbox: None,
            delivered: false,
            permission_ids: HashSet::new(),
            partial_text: String::new(),
            partial_reasoning: String::new(),
            uncertain: false,
            pending_error: None,
            task_id: None,
            active_flag: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            data: data.into(),
            settings,
            server,
            session,
            stream: None,
            ready,
            awaiting: None,
            active: false,
            started: false,
            failed: None,
            usage: TokenUsage::default(),
            model: None,
            mode: PermissionMode::Ask,
            steps: HashSet::new(),
            names: std::collections::HashMap::new(),
        })
    }
    fn path(&self, suffix: &str) -> String {
        format!("/api/session/{}{suffix}", self.session)
    }
    fn finish_confirmed(&mut self) -> Result<(), EngineError> {
        self.active = false;
        self.active_flag
            .store(false, std::sync::atomic::Ordering::Release);
        self.stream.take();
        if !self.settings.server_url.is_empty() {
            super::pending::clear(&self.data, &self.session).map_err(EngineError)?;
        }
        Ok(())
    }

    fn advance(&mut self, mut last: Option<ToolResult>) -> Result<EngineStep, EngineError> {
        if self
            .stop_flag
            .swap(false, std::sync::atomic::Ordering::AcqRel)
        {
            self.finish_confirmed()?;
            self.awaiting = None;
            last = None;
            self.ready
                .retain(|step| !matches!(step, EngineStep::NativePermission { .. }));
            if !self.partial_text.is_empty() {
                self.ready.push_back(EngineStep::Say {
                    text: std::mem::take(&mut self.partial_text),
                });
            }
            if !self.partial_reasoning.is_empty() {
                self.ready.push_back(EngineStep::Event {
                    kind: "opencode.reasoning".into(),
                    payload: json!({"text":std::mem::take(&mut self.partial_reasoning)}),
                });
            }
            self.ready.push_back(EngineStep::Event {
                kind: "opencode.interrupted".into(),
                payload: json!({"native":true}),
            });
        }
        if let Some(result) = last {
            let (id, decision, message) = match result {
                ToolResult::Denied { id, reason } => (id, "reject", Some(reason)),
                ToolResult::Completed { id, .. } => (id, "once", None),
            };
            if self.awaiting.as_deref() != Some(&id) {
                return Err(EngineError(
                    "réponse de permission OpenCode inattendue".into(),
                ));
            }
            self.server
                .call(
                    reqwest::Method::POST,
                    &self.path(&format!("/permission/{id}/reply")),
                    Some(json!({"decision":decision,"message":message})),
                )
                .map_err(EngineError)?;
            self.awaiting = None;
            self.deadline = Some(Instant::now() + self.turn_timeout);
        } else if self.awaiting.is_some() {
            return Err(EngineError(
                "réponse de permission OpenCode manquante".into(),
            ));
        }
        loop {
            if let Some(step) = self.ready.pop_front() {
                if let EngineStep::NativePermission { id, .. } = &step {
                    self.awaiting = Some(id.clone());
                }
                return Ok(step);
            }
            if let Some(error) = self.pending_error.take() {
                return Err(EngineError(error));
            }
            if !self.active {
                return Ok(EngineStep::Done);
            }
            if self
                .deadline
                .is_some_and(|deadline| Instant::now() >= deadline)
            {
                return Err(EngineError(format!(
                    "tour OpenCode de plus de {} s : interrompu",
                    self.turn_timeout.as_secs()
                )));
            }
            match self
                .stream
                .as_ref()
                .ok_or_else(|| EngineError("flux OpenCode absent".into()))?
                .receiver
                .recv_timeout(Duration::from_millis(200))
            {
                Ok(Event::Data(event)) => self.event(event)?,
                Ok(Event::Failed(error)) => return Err(EngineError(error)),
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                    return Ok(EngineStep::Delta {
                        kind: DeltaKind::Text,
                        text: String::new(),
                    })
                }
                Err(_) => return Err(EngineError("flux OpenCode fermé".into())),
            }
        }
    }
}
impl Engine for Native {
    fn bind_task(&mut self, task: &str) -> Result<(), EngineError> {
        self.session = super::continuation::bind(
            &self.data,
            task,
            &self.session,
            &self.server,
            &self.settings,
        )
        .map_err(EngineError)?;
        for step in &mut self.ready {
            if let EngineStep::Event { kind, payload } = step {
                if kind == "opencode.native" {
                    payload["sessionId"] = json!(self.session);
                }
            }
        }
        self.task_id = Some(task.into());
        super::forms::bind(
            &self.data,
            task,
            &self.session,
            &self.server,
            self.active_flag.clone(),
            self.stop_flag.clone(),
        );
        Ok(())
    }
    fn name(&self) -> &str {
        "opencode"
    }
    fn id(&self) -> &str {
        "opencode"
    }
    fn execution_confirmed_stopped(&self) -> bool {
        !self.uncertain
    }
    fn known_secrets(&self) -> Vec<termorcharness_core::engine_env::SecretValue> {
        vec![self.server.password.clone()]
    }
    fn takes_rules(&self) -> bool {
        false
    }
    fn uses_native_tools(&self) -> bool {
        true
    }
    fn set_model(&mut self, choice: &ModelChoice) -> Result<(), EngineError> {
        if choice.fast.is_some() {
            return Err(EngineError("mode rapide non annoncé pour OpenCode".into()));
        }
        self.model = match choice.model.as_deref().filter(|m| *m != "default") {
            Some(id) => {
                let (provider, model) = id.split_once('/').ok_or_else(|| {
                    EngineError("modèle OpenCode attendu sous fournisseur/modèle".into())
                })?;
                {
                    let mut reference = json!({"providerID":provider,"id":model});
                    if let Some(effort) = &choice.effort {
                        reference["variant"] = json!(effort);
                    }
                    Some(reference)
                }
            }
            None => None,
        };
        Ok(())
    }
    fn set_mode(&mut self, mode: PermissionMode) -> Result<(), EngineError> {
        self.mode = mode;
        Ok(())
    }
    fn start_turn(&mut self, prompt: &str) -> Result<(), EngineError> {
        if self.active || self.failed.is_some() {
            return Err(EngineError(
                "tour OpenCode précédent encore actif ou interrompu".into(),
            ));
        }
        if !self.settings.server_url.is_empty() {
            super::pending::settle_previous(
                &self.data,
                &self.server,
                &self.session,
                Instant::now() + Duration::from_secs(20),
            )
            .map_err(EngineError)?;
        }
        if let Some(model) = &self.model {
            self.server
                .call(
                    reqwest::Method::POST,
                    &self.path("/model"),
                    Some(json!({"model":model})),
                )
                .map_err(EngineError)?;
        }
        self.server
            .call(
                reqwest::Method::POST,
                &self.path("/agent"),
                Some(json!({"agent":if self.mode==PermissionMode::Plan{"plan"}else{"build"}})),
            )
            .map_err(EngineError)?;
        self.server
            .call(
                reqwest::Method::PATCH,
                &self.path(""),
                Some(json!({"permissions":permissions(self.mode)})),
            )
            .map_err(EngineError)?;
        self.stream =
            Some(Events::start(self.server.clone(), self.session.clone()).map_err(EngineError)?);
        self.usage = TokenUsage::default();
        self.steps.clear();
        self.names.clear();
        self.permission_ids.clear();
        self.partial_text.clear();
        self.partial_reasoning.clear();
        self.stop_flag
            .store(false, std::sync::atomic::Ordering::Release);
        self.inbox = None;
        self.delivered = false;
        self.started = false;
        self.active = true;
        self.deadline = Some(Instant::now() + self.turn_timeout);
        self.active_flag
            .store(true, std::sync::atomic::Ordering::Release);
        let pending = self
            .server
            .call(reqwest::Method::GET, &self.path("/permission"), None)
            .map_err(EngineError)?;
        for permission in pending["data"]
            .as_array()
            .ok_or_else(|| EngineError("permissions natives illisibles".into()))?
        {
            self.event(json!({"type":"permission.asked","data":permission}))?;
        }
        let forms = self
            .server
            .call(reqwest::Method::GET, &self.path("/form"), None)
            .map_err(EngineError)?;
        for form in forms["data"]
            .as_array()
            .ok_or_else(|| EngineError("questions natives illisibles".into()))?
        {
            self.event(json!({"type":"form.created","data":{"form":form}}))?;
        }
        let active = self
            .server
            .call(reqwest::Method::GET, "/api/session/active", None)
            .map_err(EngineError)?;
        let steering = active["data"].get(&self.session).is_some();
        self.started = steering;
        settings::record_pending(&self.data, &self.settings, &self.session).map_err(EngineError)?;
        let admitted = match self.server.call(
            reqwest::Method::POST,
            &self.path("/prompt"),
            Some(json!({"text":prompt,"delivery":if steering{"steer"}else{"queue"}})),
        ) {
            Ok(value) => value,
            Err(error) => {
                self.abandon_turn("échec d’envoi");
                return Err(EngineError(error));
            }
        };
        let id = admitted["data"]["id"]
            .as_str()
            .filter(|id| super::forms::valid_id(id, "msg"))
            .ok_or_else(|| EngineError("message natif admis sans identifiant".into()))?
            .to_owned();
        self.inbox = Some(id.clone());
        super::pending::record(
            &self.data,
            &self.settings.server_url,
            &self.session,
            Some(&id),
        )
        .map_err(EngineError)?;
        if let Some(task) = &self.task_id {
            super::forms::admitted(&self.data, task, &id);
            if self.stop_flag.load(std::sync::atomic::Ordering::Acquire) {
                super::forms::interrupt(&self.data, task).map_err(EngineError)?;
            }
        }
        Ok(())
    }
    fn next(&mut self, last: Option<ToolResult>) -> Result<EngineStep, EngineError> {
        let result = self.advance(last);
        if result.is_err() {
            self.abandon_turn("flux interrompu");
            if let Some(exit) = &mut self.failed {
                exit.cap = false;
                if !self.uncertain {
                    exit.reason = Some("tour natif OpenCode interrompu".into());
                }
            }
        }
        result
    }
    fn abandon_turn(&mut self, reason: &str) {
        if self.failed.is_some() {
            return;
        }
        let mut stopped = reason.to_owned();
        if self.active {
            let interrupted = self.server.stop_session(
                &self.session,
                self.inbox.as_deref(),
                Instant::now() + Duration::from_secs(20),
            );
            if let Err(error) = interrupted {
                self.uncertain = true;
                stopped=format!("Interruption du serveur OpenCode non confirmée : {error}. Vérifie le serveur avant de reprendre.");
            } else if self.inbox.is_some() {
                if let Err(error) = self.finish_confirmed() {
                    stopped = format!("Arrêt OpenCode confirmé, registre non nettoyé : {error}");
                }
            }
        }
        self.stream.take();
        self.active = false;
        self.active_flag
            .store(false, std::sync::atomic::Ordering::Release);
        self.failed = Some(EngineExit::stopped(&stopped, true));
    }
    fn exited(&mut self) -> Option<EngineExit> {
        self.failed
            .clone()
            .or_else(|| {
                (!self.server.running())
                    .then(|| EngineExit::stopped("serveur OpenCode arrêté", false))
            })
            .or_else(|| match settings::load(&self.data) {
                Ok(settings)
                    if serde_json::to_string(&settings).ok()
                        != serde_json::to_string(&self.settings).ok() =>
                {
                    Some(EngineExit::stopped("configuration OpenCode modifiée", true))
                }
                Err(_) => Some(EngineExit::stopped(
                    "configuration OpenCode illisible",
                    false,
                )),
                _ => None,
            })
    }
}
#[cfg(test)]
impl Native {
    pub(crate) fn set_turn_timeout(&mut self, timeout: Duration) {
        self.turn_timeout = timeout;
    }
}
impl Drop for Native {
    fn drop(&mut self) {
        if self.active {
            self.abandon_turn("fermeture de session");
        }
        if let Some(task) = &self.task_id {
            super::forms::unbind(&self.data, task, &self.session);
        }
    }
}
/// Native actions that stay on the machine: reading, searching and editing files,
/// paths outside the folder, asking the user. Any other (`shell`, `execute`,
/// `webfetch`, `websearch`, `browser`, `subagent`, `doom_loop`, an MCP server's tool, an
/// action a later OpenCode adds) may carry data off it: an exit for a tainted task.
const LOCAL_ACTIONS: &[&str] = &[
    "read",
    "glob",
    "grep",
    "list",
    "lsp",
    "skill",
    "edit",
    "write",
    "patch",
    "external_directory",
    "question",
    "todoread",
    "todowrite",
];

/// Whether the native `action` may carry data off the machine
/// ([`termorcharness_core::engine::EngineStep::NativePermission`]'s `exit`).
pub(crate) fn can_leave(action: &str) -> bool {
    !LOCAL_ACTIONS.contains(&action)
}

/// Tools whose input names the files they act on (`path`; `filePath` before 2.x).
const FILE_TOOLS: &[&str] = &["read", "edit", "write", "patch", "grep", "glob", "list"];
/// Tools whose input is a command line or code to run.
const COMMAND_TOOLS: &[&str] = &["shell", "bash", "execute"];

/// What an event `kind` (`session.tool.*`) of the tool `name` says, in the terms the
/// harness judges ([`termorcharness_core::taint`]): the call (`called`, its input final), the
/// files its input names, the command or code it runs, the matches a search
/// returned, and whether it may leave the machine (by its permission action:
/// OpenCode 2.2.6 names both alike).
pub(crate) fn tool_facts(kind: &str, id: &str, name: &str, data: &Value) -> NativeToolFacts {
    let called = kind == "session.tool.called";
    let input = &data["input"];
    let field = |key: &str| input[key].as_str().map(str::to_owned);
    let mut facts = NativeToolFacts {
        id: id.into(),
        name: name.into(),
        called,
        exit: can_leave(name),
        ..Default::default()
    };
    if called && FILE_TOOLS.contains(&name) {
        facts
            .paths
            .extend(field("path").into_iter().chain(field("filePath")));
    }
    if called && COMMAND_TOOLS.contains(&name) {
        facts
            .texts
            .extend(field("command").into_iter().chain(field("code")));
    }
    // A search returns the files its lines come from, as `termorcharness.grep` does.
    if kind == "session.tool.success" && name == "grep" {
        let lines = data["content"].as_array().into_iter().flatten();
        facts.texts.extend(
            lines
                .filter_map(|part| part["text"].as_str())
                .map(str::to_owned),
        );
    }
    facts
}

fn permissions(mode: PermissionMode) -> Value {
    if mode == PermissionMode::Full {
        return json!([{"action":"*","resource":"*","effect":"allow"}]);
    }
    let mut rules = vec![
        json!({"action":"*","resource":"*","effect":if mode==PermissionMode::Plan{"deny"}else{"ask"}}),
    ];
    for action in ["read", "glob", "grep", "list", "lsp", "skill"] {
        rules.push(json!({"action":action,"resource":"*","effect":"allow"}));
    }
    for resource in [".env", ".env.*", "**/.env", "**/.env.*"] {
        rules.push(json!({"action":"read","resource":resource,"effect":"ask"}));
    }
    json!(rules)
}
