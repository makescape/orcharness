//! What a window reads: status, folders, journal, transcript, changes, models, activity.

use crate::engines::EngineChoice;
use crate::hub::TaskState;
use crate::session::Session;
use crate::{activity, api, changes, engines, explorer, files, hub, HarnessHost};
use codeharness_core::engine::{Engine, ModelInfo};
use codeharness_core::flags::Flag;
use codeharness_core::harness::placement as workspace;
use codeharness_core::harness::{AgentSource, FolderCatalog};
use codeharness_store::transcript;
use codeharness_store::transcript::Entry;
use std::path::Path;

/// Kinds of event one read of [`HarnessHost::journal_of_kinds`] takes.
const MAX_KINDS: usize = 16;
/// `reviewProtocol` of `harness_status`: 0 without the `orchestration` feature, as on an
/// older machine, so that a window sends no review configuration here.
const REVIEW_PROTOCOL: u32 = if cfg!(feature = "orchestration") {
    1
} else {
    0
};

impl HarnessHost {
    pub fn status(&self) -> api::StatusView {
        let ready = self.ready_ref().and_then(|ready| {
            codeharness_sandbox::require()
                .map(|_| ready)
                .map_err(|e| e.to_string())
        });
        match ready {
            Ok(ready) => {
                let status = ready.harness.status();
                api::StatusView {
                    runtime_protocol: 1,
                    review_protocol: REVIEW_PROTOCOL,
                    idempotency_protocol: Some(1),
                    plan_control_protocol: cfg!(feature = "orchestration").then_some(1),
                    systems_protocol: (cfg!(feature = "orchestration")
                        && ready.flags.on(Flag::OrchestrationSystems))
                    .then_some(1),
                    pool_protocol: ready.harness.pool_enabled().then_some(1),
                    worker_review_protocol: ready.harness.review_loop_enabled().then_some(1),
                    worker_projects_protocol: (cfg!(feature = "orchestration")
                        && ready.flags.on(Flag::CrossProjectWorkers))
                    .then_some(1),
                    goal_protocol: ready.harness.goal_enabled().then_some(1),
                    rpc_protocol: codeharness_rpc::PROTOCOL_VERSION,
                    available: true,
                    reason: None,
                    sandbox: status.sandbox,
                    sandbox_reason: codeharness_sandbox::host_reason(),
                    python: status.python,
                    data_dir: Some(status.data_dir),
                    engine_sandbox: codeharness_core::engine::engine_sandboxed(&ready.flags),
                    engine_sandbox_source: Some(ready.flags.source(Flag::EngineSandbox)),
                    version: codeharness_core::VERSION,
                }
            }
            Err(reason) => api::StatusView {
                runtime_protocol: 1,
                review_protocol: REVIEW_PROTOCOL,
                idempotency_protocol: None,
                plan_control_protocol: None,
                systems_protocol: None,
                pool_protocol: None,
                worker_review_protocol: None,
                worker_projects_protocol: None,
                goal_protocol: None,
                rpc_protocol: codeharness_rpc::PROTOCOL_VERSION,
                available: false,
                reason: Some(reason),
                sandbox: None,
                sandbox_reason: None,
                python: None,
                data_dir: None,
                engine_sandbox: false,
                engine_sandbox_source: None,
                version: codeharness_core::VERSION,
            },
        }
    }

    pub fn session_folder(&self, task_id: &str) -> Result<String, String> {
        let ready = self.ready_ref()?;
        let path = workspace::session_folder(&ready.data_dir, task_id)?;
        Ok(path.display().to_string())
    }

    /// Refuses early what the task would refuse at its start.
    /// A folder that is gone is an answer, not an error: the app offers another
    /// one. Starting there is refused all the same (`workspace::placement`).
    pub fn folder_kind(&self, folder: &Path) -> Result<workspace::FolderInfo, String> {
        let ready = self.ready_ref()?;
        if !workspace::exists(folder)? {
            return Ok(workspace::FolderInfo {
                kind: workspace::Placement::Folder,
                branch: None,
                reason: Some(workspace::FolderReason::Missing),
            });
        }
        let (kind, reason) = workspace::placement_and_reason(&ready.data_dir, folder)?;
        let branch = if kind == workspace::Placement::Folder {
            ready
                .harness
                .check_folder(folder)
                .map_err(|e| e.to_string())?;
            workspace::check_size(folder)?;
            None
        } else {
            workspace::current_branch(folder)?
        };
        Ok(workspace::FolderInfo {
            kind,
            branch,
            reason,
        })
    }

    /// The skills and declared agents a task started in `folder` on `engine` would get
    /// (`harness_catalog`), resolved by the core as for that task: the project's only once
    /// trusted. Without `engine`, an agent is not checked against the engines the task's
    /// own would offer, and one on the task's engine names none. Nothing is started: no
    /// engine is asked for its models.
    pub fn catalog(
        &self,
        folder: &Path,
        engine: Option<EngineChoice>,
    ) -> Result<FolderCatalog, String> {
        let ready = self.ready_ref()?;
        let source = Listing(engine);
        // As a session: a sub-agent's kernel is read-only, which a host left without
        // sandbox cannot enforce, so no `delegate` there, and no agent.
        let delegates = codeharness_sandbox::host_reason().is_none();
        let agents = delegates.then_some(&source as &dyn AgentSource);
        ready
            .harness
            .folder_catalog(folder, agents)
            .map_err(|e| e.to_string())
    }

    /// Tasks with a Python process running now, not merely open.
    pub fn kernels(&self) -> Result<Vec<String>, String> {
        Ok(self
            .sessions()?
            .iter()
            .filter(|(_, session)| session.kernel_alive())
            .map(|(task_id, _)| task_id.clone())
            .collect())
    }

    /// Whether stopping this host now would cut an agent at work.
    pub fn has_running_tasks(&self) -> Result<bool, String> {
        Ok(self.sessions()?.values().any(|session| {
            matches!(
                session.view().state,
                TaskState::Starting | TaskState::Running
            )
        }))
    }

    pub fn subscribe(
        &self,
        channel: impl Fn(hub::Update) -> bool + Send + 'static,
    ) -> Result<api::Snapshot, String> {
        let ready = self.ready_ref()?;
        ready.hub.subscribe(channel);
        let tasks = self.sessions()?.values().map(Session::view).collect();
        let mut cards = ready.approver.waiting();
        cards.extend(
            ready
                .harness
                .pending_plan_revision_cards()
                .map_err(|error| error.to_string())?,
        );
        Ok(api::Snapshot { tasks, cards })
    }

    /// The models `engine` offers now, in its own order.
    pub fn models(
        &self,
        engine: EngineChoice,
        account: &crate::engines::AccountId,
    ) -> Result<Vec<ModelInfo>, String> {
        let identity = engines::EngineIdentity::account(account.clone());
        engines::models(engine, &identity, &self.ready_ref()?.data_dir)
    }

    /// The journal's work since `since_ms`, on the viewer's days.
    pub fn activity(
        &self,
        since_ms: i64,
        utc_offset_minutes: i32,
    ) -> Result<Vec<activity::ProviderActivity>, String> {
        let events = self
            .ready_ref()?
            .harness
            .journal()
            .kinds_since(since_ms, &activity::kinds())
            .map_err(|e| e.to_string())?;
        Ok(activity::summarize(&events, utc_offset_minutes))
    }

    pub fn changes(&self, task_id: &str) -> Result<changes::Changes, String> {
        changes::task_changes(self.ready_ref()?.harness.journal(), task_id)
    }

    pub fn read_file(&self, task_id: &str, path: &str) -> Result<files::TaskFile, String> {
        files::read_task_file(self.ready_ref()?.harness.journal(), task_id, path)
    }

    pub fn list_dir(&self, task_id: &str, path: &str) -> Result<explorer::TaskDir, String> {
        explorer::list_task_dir(self.ready_ref()?.harness.journal(), task_id, path)
    }

    /// Latest journal events, newest first; one task's, or one kind's, when given.
    pub fn journal(
        &self,
        limit: u32,
        before_seq: Option<i64>,
        task_id: Option<&str>,
        kind: Option<&str>,
    ) -> Result<Vec<codeharness_store::journal::Event>, String> {
        let journal = self.ready_ref()?.harness.journal();
        // One task's events of one kind: all of them, however old (`skills.loaded`).
        if let (Some(task), Some(kind)) = (task_id, kind) {
            let mut events = journal.task_events(task).map_err(|e| e.to_string())?;
            events.retain(|e| e.kind == kind && before_seq.is_none_or(|before| e.seq < before));
            events.reverse();
            events.truncate(limit as usize);
            return Ok(events);
        }
        if let Some(kind) = kind {
            let mut events = journal
                .latest_of_kind(kind, limit.saturating_mul(4))
                .map_err(|e| e.to_string())?;
            events.retain(|e| {
                task_id.is_none_or(|task| e.task_id == task)
                    && before_seq.is_none_or(|before| e.seq < before)
            });
            events.truncate(limit as usize);
            return Ok(events);
        }
        match task_id {
            Some(task) => {
                let mut events = journal.task_events(task).map_err(|e| e.to_string())?;
                events.retain(|e| before_seq.is_none_or(|before| e.seq < before));
                events.reverse();
                events.truncate(limit as usize);
                Ok(events)
            }
            None => journal.recent(limit, before_seq).map_err(|e| e.to_string()),
        }
    }

    /// All the events of one task of these kinds, however old, newest first, at most
    /// `limit`: what a reader of the journal needs of a task, in one read (the plan of
    /// an orchestration and its workers, DEV-ESC-72).
    pub fn journal_of_kinds(
        &self,
        task_id: &str,
        kinds: &[String],
        limit: u32,
    ) -> Result<Vec<codeharness_store::journal::Event>, String> {
        if kinds.is_empty() || kinds.len() > MAX_KINDS {
            return Err(format!("de 1 à {MAX_KINDS} types d'événement"));
        }
        if let Some(kind) = kinds.iter().find(|k| k.is_empty() || k.len() > 64) {
            return Err(format!("type d'événement invalide : {kind:?}"));
        }
        let journal = self.ready_ref()?.harness.journal();
        let mut events = journal.task_events(task_id).map_err(|e| e.to_string())?;
        events.retain(|e| kinds.contains(&e.kind));
        events.reverse();
        events.truncate(limit as usize);
        Ok(events)
    }

    /// The task as a conversation, rebuilt from the journal (source of truth).
    pub fn transcript(&self, task_id: &str) -> Result<Vec<Entry>, String> {
        let events = self
            .ready_ref()?
            .harness
            .journal()
            .task_events(task_id)
            .map_err(|e| e.to_string())?;
        Ok(transcript::project(&events))
    }
}

/// The sub-agents a session on an engine would offer, for a listing: which engines, and
/// none started. A catalog of models is never read, so a declared model stays unchecked.
struct Listing(Option<EngineChoice>);

impl AgentSource for Listing {
    fn connect(
        &self,
        _: &str,
        _: &Path,
        _: &str,
        _: Option<&str>,
    ) -> Result<Box<dyn Engine>, String> {
        Err("un catalogue ne lance aucun sous-agent".into())
    }

    /// Empty without an engine: the catalog then says none for an agent on it.
    fn home_engine(&self) -> &str {
        self.0.map_or("", EngineChoice::id)
    }

    fn engines(&self) -> Vec<String> {
        self.0.map_or_else(Vec::new, |engine| {
            engine
                .agent_engines()
                .iter()
                .map(|id| (*id).to_owned())
                .collect()
        })
    }

    fn withheld(&self) -> Vec<String> {
        self.0.map_or_else(Vec::new, EngineChoice::withheld_engines)
    }
}
