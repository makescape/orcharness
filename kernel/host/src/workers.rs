//! The sessions of workers (DEV-ESC-71): the harness creates a worker's task for its
//! coordinator, and this machine runs it as a session like any other, which the window
//! lists, opens and answers. Its cards go to the user through the same approver.
use crate::approver::UiApprover;
use crate::attachments::Turn;
use crate::engines::{EngineChoice, ENGINE_IDS};
use crate::hub::{Hub, TaskState};
use crate::providers::Bound;
use crate::session::{Origin, Session, Spec, Worker};
use orcharness_kernel_core::flags::Flags;
use orcharness_kernel_core::harness::{placement, WorkerSource, WorkerStart, WorkerState};
use orcharness_kernel_core::{Harness, Task};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

pub(crate) type Sessions = Arc<Mutex<HashMap<String, Session>>>;

/// What the workers of one coordinator run with: the machine's harness and sessions,
/// and the coordinator's engine and account, which a worker takes by default.
pub struct HostWorkers {
    pub(crate) harness: Arc<Harness>,
    pub(crate) hub: Arc<Hub>,
    pub(crate) approver: Arc<UiApprover>,
    pub(crate) sessions: Sessions,
    pub(crate) data_dir: PathBuf,
    pub(crate) flags: Flags,
    pub(crate) postman: Arc<crate::mail::Postman>,
    /// `None` when only stopping workers: no worker starts then.
    pub(crate) home: Option<(EngineChoice, Bound)>,
    /// The engines' programs being updated: a worker's turn waits for them.
    pub(crate) updates: Arc<crate::maintenance::Updates>,
}

impl HostWorkers {
    /// The instance a worker on `choice` runs on: the coordinator's on the same engine,
    /// the default one of any other, refused when it is not ready (never another).
    fn bound_for(&self, choice: EngineChoice) -> Result<Bound, String> {
        match &self.home {
            Some((engine, bound)) if *engine == choice => Ok(bound.clone()),
            _ => crate::providers::bind_default(&self.data_dir, choice),
        }
    }

    fn sessions(&self) -> std::sync::MutexGuard<'_, HashMap<String, Session>> {
        self.sessions.lock().unwrap_or_else(|p| p.into_inner())
    }
}

impl WorkerSource for HostWorkers {
    fn home_engine(&self) -> String {
        self.home
            .as_ref()
            .map(|(engine, _)| engine.id().to_owned())
            .unwrap_or_default()
    }

    /// A kernel-isolated coordinator never starts a native worker.
    fn engines(&self) -> Vec<String> {
        let offered = match &self.home {
            Some((engine, _)) => engine.agent_engines(),
            None => ENGINE_IDS.as_slice(),
        };
        offered.iter().map(|id| (*id).to_owned()).collect()
    }

    fn withheld(&self) -> Vec<String> {
        self.home
            .as_ref()
            .map(|(engine, _)| engine.withheld_engines())
            .unwrap_or_default()
    }

    fn account(&self, engine: &str) -> Result<Option<String>, String> {
        let choice = EngineChoice::parse_on(engine, &self.data_dir)?;
        let bound = self.bound_for(choice)?;
        Ok(choice.has_accounts().then(|| bound.account.to_string()))
    }

    fn instance(&self, engine: &str) -> Result<Option<String>, String> {
        let choice = EngineChoice::parse_on(engine, &self.data_dir)?;
        Ok(Some(self.bound_for(choice)?.id.to_string()))
    }

    fn start(&self, task: Task, start: WorkerStart) -> Result<(), String> {
        let _work = crate::reset::gate::machine(&self.data_dir).enter()?;
        let choice = EngineChoice::parse_on(&start.engine, &self.data_dir)?;
        let bound = self.bound_for(choice)?;
        self.harness
            .vet_org_start(&task.id, choice.id(), bound.connection(), task.mode())
            .map_err(|error| error.to_string())?;
        let task_id = task.id.clone();
        let repo = task.worktree.repo.clone();
        let first = Turn {
            runtime: None,
            review: None,
            request_review: false,
            unattended: false,
            attended: false,
            output_schema: None,
            limits: Default::default(),
            consigne: start.prompt.clone(),
            attachments: Vec::new(),
            images: Vec::new(),
            model: Some(start.choice.clone()),
            permission_mode: None,
        };
        let mut sessions = self.sessions();
        crate::maintenance::refuse_during(&self.updates, choice.id())?;
        let session = Session::spawn(
            Arc::clone(&self.harness),
            Arc::clone(&self.hub),
            Spec {
                task_id: task_id.clone(),
                repo,
                engine: choice,
                bound,
                data_dir: self.data_dir.clone(),
                flags: self.flags.clone(),
                code_mode: false,
                origin: Origin::Worker,
                system: None,
                placement: placement::Placement::Worktree,
                copy: None,
                permission_mode: Default::default(),
                reopen_mode: None,
                worker: Some(Worker {
                    task,
                    notes: start.notes,
                }),
                workers: None,
                postman: Some(Arc::clone(&self.postman)),
                updates: Arc::clone(&self.updates),
                mcp_disabled: Vec::new(),
                extra_directories: Vec::new(),
                worktree_reader: None,
                offline: false,
                import: None,
            },
            first,
        )?;
        sessions.insert(task_id, session);
        Ok(())
    }

    fn state(&self, task_id: &str) -> WorkerState {
        let Some(view) = self.sessions().get(task_id).map(Session::view) else {
            return WorkerState::Closed;
        };
        match view.state {
            TaskState::Starting | TaskState::Running => WorkerState::Working,
            TaskState::Idle => WorkerState::Idle,
            TaskState::Failed => {
                WorkerState::Failed(view.error.unwrap_or_else(|| "unknown reason".into()))
            }
            // Closed before its engine started: why it did not.
            TaskState::Closed => match view.error {
                Some(error) => WorkerState::Failed(error),
                None => WorkerState::Closed,
            },
        }
    }

    fn stop(&self, task_id: &str) {
        self.approver
            .deny_task(task_id, "the coordinating session was stopped");
        if let Some(session) = self.sessions().get(task_id) {
            // Before its cell is interrupted: the turn ends there, the engine is not
            // given the interrupted cell to run again.
            session.stop_turn("the session that started this worker was stopped");
            session.interrupt();
            session.close();
        }
    }
}
