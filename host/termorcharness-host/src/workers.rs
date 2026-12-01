//! The sessions of workers (DEV-ESC-71): the harness creates a worker's task for its
//! coordinator, and this machine runs it as a session like any other, which the window
//! lists, opens and answers. Its cards go to the user through the same approver.
use crate::approver::UiApprover;
use crate::attachments::Turn;
use crate::engines::{EngineChoice, ENGINE_IDS};
use crate::hub::{Hub, TaskState};
use crate::providers::Bound;
use crate::session::{Origin, Session, Spec, Worker};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use termorcharness_core::flags::Flags;
use termorcharness_core::harness::{placement, WorkerSource, WorkerStart, WorkerState};
use termorcharness_core::{Harness, Task};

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

    /// The quota relays the machine's policy lists for the worker's instance, with
    /// `quota.fallback` on: approved with its route, the only ones a relay may use.
    fn relays(&self, engine: &str) -> Result<Vec<String>, String> {
        if !self
            .flags
            .on(termorcharness_core::flags::Flag::QuotaFallback)
        {
            return Ok(Vec::new());
        }
        let choice = EngineChoice::parse_on(engine, &self.data_dir)?;
        let bound = self.bound_for(choice)?;
        Ok(match crate::fallback::policy::read(&self.data_dir) {
            crate::fallback::PolicyRead::Policy(policy) => policy
                .fallbacks_of(&bound.id)
                .unwrap_or_default()
                .iter()
                .map(ToString::to_string)
                .collect(),
            _ => Vec::new(),
        })
    }

    fn start(&self, task: Task, start: WorkerStart) -> Result<(), String> {
        let _work = crate::reset::gate::machine(&self.data_dir).enter()?;
        let choice = EngineChoice::parse_on(&start.engine, &self.data_dir)?;
        let bound = self.bound_for(choice)?;
        let task_id = task.id.clone();
        let repo = task.worktree.repo.clone();
        let first = Turn {
            runtime: None,
            review: None,
            request_review: false,
            consigne: start.prompt.clone(),
            attachments: Vec::new(),
            model: Some(start.choice.clone()),
            permission_mode: None,
        };
        let mut sessions = self.sessions();
        if self.harness.plan_auto_advance_enabled() {
            let events = self
                .harness
                .journal()
                .task_events(&task_id)
                .map_err(|error| error.to_string())?;
            let created = events
                .iter()
                .find(|event| event.kind == "task.created")
                .ok_or("travailleur non enregistré")?;
            if created.payload["worker"]["attempt"] == 1 {
                if sessions
                    .get(&start.coordinator)
                    .is_none_or(Session::blocks_plan_admission)
                {
                    return Err("le coordinateur est arrêté ou fermé : admission suspendue".into());
                }
                if sessions.contains_key(&task_id)
                    || created.payload["instance"].as_str() != Some(bound.id.to_string().as_str())
                    || created.payload["account"].as_str()
                        != choice
                            .has_accounts()
                            .then(|| bound.account.to_string())
                            .as_deref()
                {
                    return Err("la session ou l’instance autorisée du travailleur a changé".into());
                }
                if let Some(system) = task.system_binding() {
                    if self
                        .harness
                        .inspect_system(&system.id)
                        .map_err(|error| error.to_string())?
                        .revoked
                    {
                        return Err("le système d’orchestration a été révoqué".into());
                    }
                }
            }
        }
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
                origin: Origin::Worker,
                system: None,
                placement: placement::Placement::Worktree,
                permission_mode: Default::default(),
                worker: Some(Worker {
                    task,
                    notes: start.notes,
                }),
                workers: None,
                postman: Some(Arc::clone(&self.postman)),
                updates: Arc::clone(&self.updates),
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
                WorkerState::Failed(view.error.unwrap_or_else(|| "raison inconnue".into()))
            }
            // Closed before its engine started: why it did not.
            TaskState::Closed => match view.error {
                Some(error) => WorkerState::Failed(error),
                None => WorkerState::Closed,
            },
        }
    }

    fn schedule_proposal(
        &self,
        task: &Task,
        id: &str,
        input: &serde_json::Value,
    ) -> Result<serde_json::Value, String> {
        crate::schedules::proposals::prepare(self, task, id, input)
    }

    fn isolated_worker_engine(&self, engine: &str) -> bool {
        EngineChoice::parse_on(engine, &self.data_dir).is_ok_and(|choice| !choice.is_native())
    }

    fn publish_schedule(&self, proposal: &serde_json::Value) -> Result<(), String> {
        let _work = crate::reset::gate::machine(&self.data_dir).enter()?;
        crate::schedules::proposals::publish(self, proposal)
    }

    fn deliver(&self, task_id: &str) {
        self.postman.notify(task_id);
    }

    fn stop(&self, task_id: &str) {
        self.approver
            .deny_task(task_id, "the coordinating session was stopped");
        if let Some(session) = self.sessions().get(task_id) {
            // Before its cell is interrupted: the turn ends there, the engine is not
            // given the interrupted cell to run again.
            session.stop_turn("la session qui a lancé ce travailleur a été arrêtée");
            session.interrupt();
            session.close();
        }
    }
}
