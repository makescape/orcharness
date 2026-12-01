//! One desktop task: a thread owns its worktree, kernel and engine, and runs
//! the consignes it receives one turn at a time.
use super::attachments::Turn;
use super::engine_restart::{Launch, LiveEngine};
use super::engines::{self, EngineChoice};
use super::hub::{Hub, TaskState, Update};
use super::workspace::{self, Placement};
use crate::engines::AccountId;
use crate::providers::{self, InstanceId};
use crate::workers::HostWorkers;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex, MutexGuard};
use termorcharness_core::engine::NO_GIT_NOTE;
use termorcharness_core::flags::Flags;
use termorcharness_core::harness::{CheckpointRestored, Identity, Rebased};
use termorcharness_core::permissions::PermissionMode;
use termorcharness_core::{Harness, Task};
use termorcharness_kernel::Interrupter;
pub(crate) mod queue;
mod review;

/// What the folder of a task came back to, or why it did not.
pub type Restored = Result<CheckpointRestored, String>;

/// What a rebase on the project's current commit did, or why it did not.
pub type Rebase = Result<Rebased, String>;

enum Command {
    Turn(Turn, bool, Option<String>),
    /// Reconcile automatic plans on the owning thread without waking the model.
    AdvancePlan,
    /// Back to a checkpoint between two turns: the thread owns the task (DEV-ESC-81).
    Restore(String, Sender<Restored>),
    /// Replayed on the project's current commit between two turns (`changes.rebase`).
    Rebase(bool, Sender<Rebase>),
    #[cfg(feature = "orchestration")]
    Assembly(
        crate::assembly::AssemblyAction,
        Sender<Result<serde_json::Value, String>>,
    ),
    /// Ask the goal loop what comes next (a goal was set or resumed).
    Goal,
    Close,
}

/// A new task gets a worktree; a reopened one takes back the one it had; a worker's
/// was created by the harness for its coordinator ([`Spec::worker`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Origin {
    New,
    Reopen,
    Worker,
}

/// A worker's task, as the harness created it, and what its engine reads first.
pub struct Worker {
    pub task: Task,
    pub notes: String,
}

/// What a task needs to start.
pub struct Spec {
    pub task_id: String,
    pub repo: PathBuf,
    pub engine: EngineChoice,
    /// The provider instance it runs on, bound and checked ready by the host: its
    /// account in the engine's book, or its own home and key.
    pub bound: providers::Bound,
    pub data_dir: PathBuf,
    pub flags: Flags,
    pub origin: Origin,
    /// For a new task; a reopened one follows its journal.
    pub placement: Placement,
    /// For a new task; a reopened one follows its journal.
    pub permission_mode: PermissionMode,
    /// For [`Origin::Worker`]: its task.
    pub worker: Option<Worker>,
    pub system: Option<termorcharness_core::harness::systems::BoundSystem>,
    /// Where its workers run, when the window turned them on (mode dev `workers`): the
    /// engine then gets `spawn_task`, `wait` and `result`, unless the task cannot have
    /// any (no worktree, or a worker itself).
    pub workers: Option<Arc<HostWorkers>>,
    pub(crate) postman: Option<Arc<crate::mail::Postman>>,
    /// The engines' programs being updated: a restart of this one waits for its own.
    pub updates: Arc<crate::maintenance::Updates>,
}

impl Spec {
    /// The provider instance the task runs on.
    pub fn instance(&self) -> &InstanceId {
        &self.bound.id
    }

    /// The account journaled beside the instance, for an engine with several: an older
    /// app reads it.
    fn journaled_account(&self) -> Option<String> {
        self.engine
            .has_accounts()
            .then(|| self.bound.account.to_string())
    }
}

/// The instance a journal names by engine and account only (older than the instances,
/// or written by an older app): `None` for an engine or account this build does not know.
pub(crate) fn journaled_alias(engine: &str, account: &str) -> Option<String> {
    let engine = EngineChoice::parse(engine).ok()?;
    let account = AccountId::parse(account).ok()?;
    Some(providers::instance_of(engine, &account).to_string())
}

pub use termorcharness_rpc::session::TaskView;

/// A session set up ahead of its first message (`harness_prepare`, [`crate::prepare`]).
pub(crate) struct Prepared {
    /// The model the composer shows, when it shows one: the engine starts on it.
    pub model: Option<termorcharness_core::engine::ModelChoice>,
    /// The options the first message would bring, which decide the task's flags.
    pub runtime: Option<termorcharness_core::harness::RuntimeOptions>,
    /// Left this long without its first message, the session closes by itself.
    pub unused_after: std::time::Duration,
    /// Called once its thread is over while no message ever claimed it: it could not
    /// start, or nobody used it. The host then removes the task whole.
    pub unused: Box<dyn FnOnce() + Send>,
}

struct Shared {
    view: Mutex<TaskView>,
    interrupter: Mutex<Option<Interrupter>>,
    /// Stops the sub-agents of the task, if any run.
    agents_stop: Mutex<Option<Arc<AtomicBool>>>,
    /// Tells the running turn that the user interrupted, or ends it.
    turn_control: Mutex<Option<termorcharness_core::harness::TurnControl>>,
    hub: Arc<Hub>,
    admission: Mutex<Admission>,
}

#[derive(Default)]
struct Admission {
    queued: usize,
    mail_queued: bool,
    closing: bool,
    enabled: bool,
    rlm_enabled: bool,
    /// Automatic turns for the task's finished background commands (`kernel.jobs`), without
    /// the durable queue of human turns that `enabled` brings.
    job_wakes: bool,
    plans_enabled: bool,
    plan_queued: bool,
    plan_resumed: bool,
    /// `quota.wait`: a request refused for its quota waits here (`crate::quota_wait`).
    quota: Option<crate::quota_wait::Parked>,
    /// The woken request whose turn runs now.
    woken: Option<crate::quota_wait::Woken>,
    /// The user interrupted since the last admission: a refusal now parks nothing.
    interrupted: bool,
    /// Prepared ahead of its first message, which has not come ([`Session::first_turn`]).
    prepared: bool,
}

impl Admission {
    /// Any admitted turn replaces a waiting request and ends the woken one's chain.
    fn admitted(&mut self) {
        if let Some(parked) = self.quota.take() {
            parked.record(
                "replaced",
                "un autre tour admis remplace la demande en attente",
            );
        }
        self.woken = None;
        self.interrupted = false;
    }
}

/// What the end of a refused turn needs for its wait decision.
struct QuotaEnd {
    harness: Arc<Harness>,
    task_id: String,
    turn: u32,
    consigne: Option<String>,
}

impl Shared {
    /// A worker's task exists before its thread: its controls are installed now, so a
    /// stop that comes before the thread reaches its engine still holds (DEV-ESC-116).
    /// Other tasks get theirs once opened.
    fn new(view: TaskView, hub: Arc<Hub>, worker: Option<&Task>) -> Self {
        Self {
            view: Mutex::new(view),
            interrupter: Mutex::default(),
            agents_stop: Mutex::new(worker.map(Task::agents_stop)),
            turn_control: Mutex::new(worker.map(Task::turn_control)),
            hub,
            admission: Mutex::default(),
        }
    }

    fn take_turn(&self, harness: &Harness, task_id: &str, mail: bool) -> bool {
        {
            let mut admission = self.admission.lock().unwrap_or_else(|p| p.into_inner());
            admission.queued = admission.queued.saturating_sub(1);
            if mail {
                admission.mail_queued = false;
            }
            if admission.closing {
                return false;
            }
            if mail && harness.rlm_enabled() && admission.queued > 0 {
                // A queued human turn can consume the completion without another inference.
                return false;
            }
        }
        if mail {
            match harness.admit_mail_turn(task_id) {
                Ok(true) => {}
                allowed => {
                    self.end_turn(allowed.err().map(|e| e.to_string()));
                    return false;
                }
            }
        }
        self.set(TaskState::Running, None);
        true
    }

    /// Admission of a turn the goal loop starts, like a human's: refused once closing.
    fn admit_goal_turn(&self) -> bool {
        let mut admission = self.admission.lock().unwrap_or_else(|p| p.into_inner());
        if admission.closing {
            return false;
        }
        admission.admitted();
        admission.queued += 1;
        drop(admission);
        self.set(TaskState::Running, None);
        true
    }

    /// The end of a turn, and for a request refused for its quota (`quota.wait` on, `ended`
    /// given) the wait decision, in the same critical section as the next admission.
    fn end_turn_quota(&self, error: Option<String>, ended: Option<QuotaEnd>) {
        let mut admission = self.admission.lock().unwrap_or_else(|p| p.into_inner());
        let woken = admission.woken.take();
        let interrupted = std::mem::take(&mut admission.interrupted);
        let mut note = None;
        if let Some(ended) = ended.filter(|_| error.is_some() && !admission.closing) {
            let now_ms = crate::quota_wait::now_ms();
            let outcome = crate::quota_wait::decide(crate::quota_wait::Ended {
                harness: &ended.harness,
                task_id: &ended.task_id,
                turn: ended.turn,
                consigne: ended.consigne,
                woken,
                interrupted,
                queued: admission.queued > 0,
                now: std::time::Instant::now(),
                now_ms,
            });
            match outcome {
                crate::quota_wait::Outcome::Park(parked) => {
                    let time = crate::quota_wait::local_time(parked.resets_at_ms, now_ms);
                    parked.record(
                        "wait",
                        &format!("quota épuisé : en attente {time}, puis la même demande repart sur le même compte"),
                    );
                    note = Some(format!("En attente de quota {time}"));
                    admission.quota = Some(parked);
                }
                crate::quota_wait::Outcome::Said(decision, reason) => {
                    crate::quota_wait::record(
                        &ended.harness,
                        &ended.task_id,
                        serde_json::json!({ "decision": decision, "reason": reason }),
                    );
                    note = Some(reason);
                }
                crate::quota_wait::Outcome::Nothing => {}
            }
        }
        self.set(
            if admission.queued == 0 {
                TaskState::Idle
            } else {
                TaskState::Running
            },
            note.or(error),
        );
    }

    fn end_turn(&self, error: Option<String>) {
        let admission = self.admission.lock().unwrap_or_else(|p| p.into_inner());
        self.set(
            if admission.queued == 0 {
                TaskState::Idle
            } else {
                TaskState::Running
            },
            error,
        );
    }

    fn view(&self) -> MutexGuard<'_, TaskView> {
        self.view.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// Prepared, and still waiting for its first message.
    fn unclaimed(&self) -> bool {
        self.admission
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .prepared
    }

    /// A prepared session is set up: it waits, unless its first message came meanwhile
    /// (the thread then takes it, and says the turn runs).
    fn prepared_ready(&self) {
        let admission = self.admission.lock().unwrap_or_else(|p| p.into_inner());
        if admission.queued == 0 {
            self.set(TaskState::Idle, None);
        }
    }

    /// Nobody used the prepared session in time: closed to any message from here, in the
    /// critical section of [`Session::first_turn`]. `false`: its first message came first.
    fn expire_unclaimed(&self) -> bool {
        let mut admission = self.admission.lock().unwrap_or_else(|p| p.into_inner());
        if !admission.prepared || admission.queued > 0 {
            return false;
        }
        admission.closing = true;
        true
    }

    fn set(&self, state: TaskState, error: Option<String>) {
        let task_id = {
            let mut view = self.view();
            view.state = state;
            view.error = error.clone();
            view.task_id.clone()
        };
        self.hub.send(Update::Status {
            task_id,
            state,
            error,
        });
    }
}

pub struct Session {
    commands: Sender<Command>,
    shared: Arc<Shared>,
    thread: Option<std::thread::JoinHandle<()>>,
    queue: Option<queue::Queue>,
    pub(crate) system_id: Option<String>,
    pub(crate) coordinator_id: Option<String>,
    pub(crate) coordinator_repo: Option<PathBuf>,
}

impl Session {
    #[cfg(all(test, not(windows), not(feature = "server")))]
    pub(crate) fn reset_fixture(data: PathBuf, task_id: &str, wait: Option<Receiver<()>>) -> Self {
        let view = TaskView {
            task_id: task_id.into(),
            repo: data.display().to_string(),
            engine: "codex",
            account: None,
            instance: "codex".into(),
            isolation: engines::Isolation::Kernel,
            state: TaskState::Running,
            error: None,
        };
        let shared = Arc::new(Shared::new(view, Arc::default(), None));
        let worker = Arc::clone(&shared);
        let (commands, inbox) = mpsc::channel();
        let thread = std::thread::spawn(move || {
            while let Ok(command) = inbox.recv() {
                if matches!(command, Command::Close) {
                    break;
                }
            }
            if let Some(wait) = wait {
                wait.recv().unwrap();
            }
            assert!(data.exists(), "data moved before the session joined");
            worker.set(TaskState::Closed, None);
        });
        Self {
            commands,
            shared,
            thread: Some(thread),
            queue: None,
            system_id: None,
            coordinator_id: None,
            coordinator_repo: None,
        }
    }

    pub fn spawn(
        harness: Arc<Harness>,
        hub: Arc<Hub>,
        spec: Spec,
        first: Turn,
    ) -> Result<Self, String> {
        Self::spawn_keyed(harness, hub, spec, first, None)
    }

    pub(crate) fn spawn_keyed(
        harness: Arc<Harness>,
        hub: Arc<Hub>,
        spec: Spec,
        first: Turn,
        identity: Option<&crate::attachments::RequestIdentity>,
    ) -> Result<Self, String> {
        Self::launch(harness, hub, spec, Some(first), identity, None)
    }

    /// A new task set up and its engine started with no message to run: the worktree,
    /// the engine's process, then an idle session that [`Self::first_turn`] claims.
    /// Nothing is asked of a model meanwhile.
    pub(crate) fn prepare(
        harness: Arc<Harness>,
        hub: Arc<Hub>,
        spec: Spec,
        prepared: Prepared,
    ) -> Result<Self, String> {
        Self::launch(harness, hub, spec, None, None, Some(prepared))
    }

    fn launch(
        harness: Arc<Harness>,
        hub: Arc<Hub>,
        mut spec: Spec,
        first: Option<Turn>,
        identity: Option<&crate::attachments::RequestIdentity>,
        prepared: Option<Prepared>,
    ) -> Result<Self, String> {
        let runtime = match (&first, &prepared) {
            (Some(first), _) => first.runtime.as_ref(),
            (None, Some(prepared)) => prepared.runtime.as_ref(),
            (None, None) => None,
        };
        if let Some(options) = runtime {
            spec.flags = spec.flags.with_runtime(options);
        }
        let view = TaskView {
            task_id: spec.task_id.clone(),
            repo: spec.repo.display().to_string(),
            engine: spec.engine.id(),
            account: spec.journaled_account(),
            instance: spec.instance().to_string(),
            isolation: spec.engine.isolation(),
            state: TaskState::Starting,
            error: None,
        };
        let response = serde_json::to_value(&view).map_err(|error| error.to_string())?;
        let worker = spec.worker.as_ref().map(|w| &w.task);
        let coordinator_id = match spec.origin {
            Origin::Worker => worker.and_then(Task::coordinator).map(str::to_owned),
            Origin::Reopen => harness
                .journal()
                .task_events(&spec.task_id)
                .map_err(|error| error.to_string())?
                .iter()
                .find(|event| event.kind == "task.created")
                .and_then(|event| {
                    event.payload["worker"]["coordinator"]
                        .as_str()
                        .map(str::to_owned)
                }),
            Origin::New => None,
        };
        let coordinator_repo = match &coordinator_id {
            Some(id) => harness
                .journal()
                .task_events(id)
                .map_err(|error| error.to_string())?
                .iter()
                .find(|event| event.kind == "task.created")
                .and_then(|event| event.payload["repo"].as_str().map(PathBuf::from)),
            None => None,
        };
        let system_id = match spec.origin {
            Origin::New => spec
                .system
                .as_ref()
                .map(|system| system.binding().id.clone()),
            Origin::Worker => worker
                .and_then(Task::system_binding)
                .map(|system| system.id.clone()),
            Origin::Reopen => harness
                .task_system_binding(&spec.task_id)
                .map_err(|error| error.to_string())?
                .map(|system| system.id),
        };
        let shared = Arc::new(Shared::new(view, hub, worker));
        {
            let mut admission = shared.admission.lock().unwrap_or_else(|p| p.into_inner());
            admission.enabled =
                harness.mail_enabled() || harness.wake_enabled() || harness.rlm_enabled();
            admission.rlm_enabled = harness.rlm_enabled();
            admission.job_wakes = harness.jobs_enabled();
            admission.plans_enabled = harness.plan_auto_advance_enabled() && spec.workers.is_some();
            admission.queued = 1;
            admission.prepared = prepared.is_some();
        }
        let queue = Some(queue::Queue {
            harness: Arc::clone(&harness),
            dir: spec.data_dir.clone(),
        });
        let Some(first) = first else {
            return Self::launch_prepared(harness, shared, spec, queue, system_id, prepared);
        };
        let initial = match (&queue, spec.origin) {
            (Some(queue), Origin::Reopen) if identity.is_some() => queue
                .reopen_keyed(&spec.task_id, first, identity.expect("checked"), &response)?
                .into_iter()
                .map(|(turn, id)| (turn, Some(id)))
                .collect(),
            (Some(queue), Origin::Reopen)
                if harness.mail_enabled() || harness.wake_enabled() || harness.rlm_enabled() =>
            {
                queue
                    .reopen(&spec.task_id, first)?
                    .into_iter()
                    .map(|(turn, id)| (turn, Some(id)))
                    .collect()
            }
            (Some(queue), Origin::Reopen) => {
                let mut pending: Vec<_> = queue
                    .recover(&spec.task_id)?
                    .into_iter()
                    .map(|(turn, id)| (turn, Some(id)))
                    .collect();
                pending.push((first, None));
                pending
            }
            _ => vec![(first, None)],
        };
        let (commands, inbox) = mpsc::channel();
        shared
            .admission
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .queued = initial.len();
        if spec.origin == Origin::Reopen
            && spec.workers.is_some()
            && harness.plan_auto_advance_enabled()
            && initial
                .iter()
                .all(|(turn, _)| turn.permission_mode.is_none() && turn.model.is_none())
        {
            shared
                .admission
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .plan_queued = true;
            commands
                .send(Command::AdvancePlan)
                .map_err(|e| e.to_string())?;
        }
        for (turn, id) in initial {
            commands
                .send(Command::Turn(turn, false, id))
                .map_err(|e| e.to_string())?;
        }
        let worker = Arc::clone(&shared);
        let task_id = spec.task_id.clone();
        let plan_postman = spec
            .postman
            .clone()
            .filter(|_| harness.plan_auto_advance_enabled());
        let thread = std::thread::Builder::new()
            .name(format!("termorcharness-task-{}", spec.task_id))
            .spawn(move || {
                guarded(&worker, || run(&harness, &worker, spec, inbox, None));
                if worker.view().state == TaskState::Failed {
                    if let Err(error) = harness.journal().append(
                        &task_id,
                        None,
                        "session.start_failed",
                        serde_json::json!({}),
                    ) {
                        eprintln!("[termorcharness] échec de démarrage non journalisé : {error}");
                    }
                }
                if let Some(postman) = plan_postman {
                    match harness.mail_coordinator(&task_id) {
                        Ok(Some(coordinator)) => postman.queue_plan(&coordinator, false),
                        Ok(None) => {}
                        Err(error) => eprintln!("[termorcharness] plan de {task_id} : {error}"),
                    }
                }
            })
            .map_err(|e| format!("tâche non démarrée : {e}"))?;
        Ok(Self {
            commands,
            shared,
            thread: Some(thread),
            queue,
            system_id,
            coordinator_id,
            coordinator_repo,
        })
    }

    /// The thread of a prepared session: no turn waits for it. A new task only, so no
    /// coordinator, no queue to recover and no plan to advance.
    fn launch_prepared(
        harness: Arc<Harness>,
        shared: Arc<Shared>,
        spec: Spec,
        queue: Option<queue::Queue>,
        system_id: Option<String>,
        prepared: Option<Prepared>,
    ) -> Result<Self, String> {
        let prepared = prepared.ok_or("session sans premier message")?;
        if spec.origin != Origin::New {
            return Err("seule une nouvelle tâche se prépare d’avance".into());
        }
        shared
            .admission
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .queued = 0;
        let (commands, inbox) = mpsc::channel();
        let worker = Arc::clone(&shared);
        let task_id = spec.task_id.clone();
        let warm = Warm {
            model: prepared.model,
            unused_after: prepared.unused_after,
        };
        let unused = prepared.unused;
        let thread = std::thread::Builder::new()
            .name(format!("termorcharness-task-{}", spec.task_id))
            .spawn(move || {
                guarded(&worker, || run(&harness, &worker, spec, inbox, Some(warm)));
                if worker.view().state == TaskState::Failed {
                    if let Err(error) = harness.journal().append(
                        &task_id,
                        None,
                        "session.start_failed",
                        serde_json::json!({}),
                    ) {
                        eprintln!("[termorcharness] échec de démarrage non journalisé : {error}");
                    }
                }
                // Over without ever being used: nothing of it is kept.
                if worker.unclaimed() {
                    unused();
                }
            })
            .map_err(|e| format!("tâche non démarrée : {e}"))?;
        Ok(Self {
            commands,
            shared,
            thread: Some(thread),
            queue,
            system_id,
            coordinator_id: None,
            coordinator_repo: None,
        })
    }

    pub fn view(&self) -> TaskView {
        self.shared.view().clone()
    }

    /// Prepared ahead ([`Self::prepare`]) and still waiting for its first message.
    pub(crate) fn unclaimed(&self) -> bool {
        self.shared.unclaimed()
    }

    /// The first message of a prepared session, as `harness_start` brings it: queued for
    /// its thread like the first turn of a new task, never through the durable queue.
    /// It may come while the session is still being set up. `Err` gives the turn back
    /// when the session cannot take it (it failed, closed, or was already claimed).
    // The turn comes back whole for the cold start that follows a refusal.
    #[allow(clippy::result_large_err)]
    pub(crate) fn first_turn(&self, turn: Turn) -> Result<TaskView, Turn> {
        let mut admission = self.admission();
        let mut view = self.shared.view();
        if !admission.prepared
            || admission.closing
            || matches!(view.state, TaskState::Failed | TaskState::Closed)
        {
            return Err(turn);
        }
        if let Err(mpsc::SendError(command)) = self.commands.send(Command::Turn(turn, false, None))
        {
            return match command {
                Command::Turn(turn, ..) => Err(turn),
                _ => unreachable!("the command sent is the turn"),
            };
        }
        admission.prepared = false;
        admission.admitted();
        admission.queued += 1;
        if view.state == TaskState::Idle {
            view.state = TaskState::Running;
            view.error = None;
        }
        Ok(view.clone())
    }

    /// Human and automatic turns share this admission lock. With mail disabled,
    /// the old refusal while running is preserved.
    pub fn send(&self, turn: Turn) -> Result<(), String> {
        self.enqueue(turn, false, None)
    }

    pub(crate) fn send_keyed(
        &self,
        turn: Turn,
        identity: &crate::attachments::RequestIdentity,
    ) -> Result<(), String> {
        self.enqueue(turn, false, Some(identity))
    }

    pub(crate) fn deliver(&self) -> Result<(), String> {
        self.enqueue(Turn::mail(), true, None)
    }

    fn admission(&self) -> MutexGuard<'_, Admission> {
        self.shared
            .admission
            .lock()
            .unwrap_or_else(|p| p.into_inner())
    }

    /// A request waits for its quota and its time came.
    pub(crate) fn quota_due(&self, now: std::time::Instant) -> bool {
        self.admission()
            .quota
            .as_ref()
            .is_some_and(|p| now >= p.due)
    }

    pub(crate) fn quota_waits(&self) -> bool {
        self.admission().quota.is_some()
    }

    /// The wake of the waiting request, claimed and queued in the critical section of a
    /// send: a cancel, a message or a close that came first wins. `Ok(false)`: nothing sent.
    pub(crate) fn claim_quota_wake(&self, now: std::time::Instant) -> Result<bool, String> {
        let mut admission = self.admission();
        if !admission.quota.as_ref().is_some_and(|p| now >= p.due) {
            return Ok(false);
        }
        let Some(parked) = admission.quota.take() else {
            return Ok(false);
        };
        if admission.closing {
            parked.record("abandoned", "session fermée : attente abandonnée");
            return Ok(false);
        }
        if now > parked.deadline {
            parked.record(
                "gave_up",
                "attente de 7 jours dépassée : la tâche reste en échec, relance-la à la main",
            );
            return Ok(false);
        }
        let idle = admission.queued == 0 && self.shared.view().state == TaskState::Idle;
        if !idle {
            parked.record("replaced", "la session n'est plus au repos : aucun réveil");
            return Ok(false);
        }
        let wakes = parked.wakes + 1;
        let woken = crate::quota_wait::Woken {
            origin_seq: parked.origin_seq,
            wakes,
            deadline: parked.deadline,
        };
        let mut wake = parked;
        wake.wakes = wakes;
        wake.record(
            "resume",
            &format!(
                "heure de retour du quota passée : réveil {wakes} sur {}, la même demande repart",
                crate::quota_wait::MAX_WAKES
            ),
        );
        let turn = Turn::goal(std::mem::take(&mut wake.consigne));
        match self.admit(&mut admission, turn, false, None) {
            Ok(sent) => {
                admission.woken = sent.then_some(woken);
                Ok(sent)
            }
            Err(error) => {
                wake.record("abandoned", &format!("réveil refusé : {error}"));
                Err(error)
            }
        }
    }

    /// The user's interruption ends a wait: journaled, the status line says so.
    pub(crate) fn cancel_quota_wait(&self) -> bool {
        let mut admission = self.admission();
        let Some(parked) = admission.quota.take() else {
            return false;
        };
        parked.record("cancelled", "attente du quota annulée par l'utilisateur");
        if admission.queued == 0 && self.shared.view().state == TaskState::Idle {
            self.shared
                .set(TaskState::Idle, Some("Attente du quota annulée".into()));
        }
        true
    }

    fn enqueue(
        &self,
        turn: Turn,
        mail: bool,
        identity: Option<&crate::attachments::RequestIdentity>,
    ) -> Result<(), String> {
        let mut admission = self.admission();
        self.admit(&mut admission, turn, mail, identity).map(drop)
    }

    /// `Ok(true)`: the turn was queued; `Ok(false)`: nothing to do (already admitted, or a
    /// mail that waits).
    fn admit(
        &self,
        admission: &mut Admission,
        turn: Turn,
        mail: bool,
        identity: Option<&crate::attachments::RequestIdentity>,
    ) -> Result<bool, String> {
        let mut view = self.shared.view();
        if let Some(identity) = identity {
            let queue = self.queue.as_ref().ok_or("file durable indisponible")?;
            if queue.lookup(&view.task_id, identity)?.is_some() {
                return Ok(false);
            }
        }
        if admission.closing || matches!(view.state, TaskState::Failed | TaskState::Closed) {
            return Err("la tâche est terminée".into());
        }
        if mail {
            if !(admission.enabled || admission.job_wakes)
                || admission.mail_queued
                || view.state != TaskState::Idle
            {
                return Ok(false);
            }
        } else if !admission.enabled && view.state != TaskState::Idle {
            return Err("la tâche travaille déjà".into());
        }
        // From here the turn is admitted, durably or not: a waiting request is replaced.
        admission.admitted();
        let id = if !mail && (admission.enabled || identity.is_some()) {
            let queue = self.queue.as_ref().ok_or("file durable indisponible")?;
            let (id, created) = queue.accept_keyed(&view.task_id, &turn, identity, None)?;
            if !created {
                return Ok(false);
            }
            Some(id)
        } else {
            None
        };
        self.commands
            .send(Command::Turn(turn, mail, id))
            .map_err(|_| "la tâche est terminée".to_string())?;
        admission.queued += 1;
        admission.mail_queued |= mail;
        view.state = TaskState::Running;
        view.error = None;
        Ok(true)
    }

    /// A goal was set or resumed: the thread asks the goal loop between two turns.
    pub(crate) fn advance_goal(&self) {
        let admission = self
            .shared
            .admission
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        if !admission.closing {
            let _ = self.commands.send(Command::Goal);
        }
    }

    pub(crate) fn advance_plan(&self, resumed: bool) {
        let mut admission = self
            .shared
            .admission
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        if !admission.plans_enabled || admission.closing {
            return;
        }
        admission.plan_resumed |= resumed;
        if !admission.plan_queued && self.commands.send(Command::AdvancePlan).is_ok() {
            admission.plan_queued = true;
        }
    }

    /// Stops the running cell and sub-agents, if any. The engine's turn itself goes on,
    /// knowing the user interrupted: it starts no worker and waits for none any more.
    pub fn interrupt(&self) -> bool {
        self.admission().interrupted = true;
        if let Some(stop) = &*self
            .shared
            .agents_stop
            .lock()
            .unwrap_or_else(|p| p.into_inner())
        {
            stop.store(true, Ordering::SeqCst);
        }
        if let Some(control) = &*self.turn_control() {
            control.interrupt();
        }
        let interrupter = self
            .shared
            .interrupter
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone();
        interrupter.is_some_and(|i| i.interrupt())
    }

    /// Ends the running turn at its next step, before its engine does: for a session
    /// stopped from outside, whose model would otherwise run its interrupted cell again.
    pub fn stop_turn(&self, reason: &str) {
        if let Some(control) = &*self.turn_control() {
            control.stop(reason);
        }
    }

    /// Ends the turn the thread admitted, if one is, as [`Self::stop_turn`] does, for that
    /// turn alone: the session stays open and its next turn runs. `false` with no turn
    /// admitted: nothing is kept for a later one.
    ///
    /// Never on native OpenCode (`Isolation::Native`): there the interruption already aborts
    /// the remote turn, and the stopped path would send a second abort of its own that can
    /// land on the next turn of the same remote session. Stop is the interruption there.
    pub fn stop_admitted_turn(&self, reason: &str) -> bool {
        if self.shared.view().isolation == engines::Isolation::Native {
            return false;
        }
        self.turn_control()
            .as_ref()
            .is_some_and(|control| control.stop_admitted(reason))
    }

    /// Rechecked under the host's sessions lock immediately before an
    /// automatic worker can enter the host.
    pub(crate) fn blocks_plan_admission(&self) -> bool {
        let closing = self
            .shared
            .admission
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .closing;
        closing
            || self
                .turn_control()
                .as_ref()
                .is_some_and(|control| control.blocks_admission())
    }

    fn turn_control(&self) -> MutexGuard<'_, Option<termorcharness_core::harness::TurnControl>> {
        self.shared
            .turn_control
            .lock()
            .unwrap_or_else(|p| p.into_inner())
    }

    /// Whether a Python process runs for this task right now.
    pub fn kernel_alive(&self) -> bool {
        self.shared
            .interrupter
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .as_ref()
            .is_some_and(Interrupter::kernel_alive)
    }

    pub fn close(&self) {
        let mut admission = self
            .shared
            .admission
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        if let Some(parked) = admission.quota.take() {
            parked.record("abandoned", "session fermée : attente abandonnée");
        }
        // A wake already queued must not run a turn ahead of the close.
        if admission.enabled || admission.plans_enabled || admission.job_wakes {
            admission.closing = true;
        }
        let stop_admission = admission.plans_enabled || admission.rlm_enabled;
        drop(admission);
        if stop_admission {
            if let Some(control) = &*self.turn_control() {
                control.stop("la session a été fermée");
                control.interrupt();
            }
        }
        let _ = self.commands.send(Command::Close);
    }

    /// Brings the folder back to `checkpoint` once the thread picks it up, between two
    /// turns. The answer comes on the receiver; a thread that ended drops it unanswered.
    pub fn restore(&self, checkpoint: &str) -> Result<Receiver<Restored>, String> {
        let (answer, answered) = mpsc::channel();
        self.commands
            .send(Command::Restore(checkpoint.to_owned(), answer))
            .map_err(|_| "la tâche est terminée".to_string())?;
        Ok(answered)
    }

    /// Replays the change on the project's current commit once the thread picks it up,
    /// between two turns, as [`Self::restore`] does.
    pub fn rebase(&self, with_conflicts: bool) -> Result<Receiver<Rebase>, String> {
        let (answer, answered) = mpsc::channel();
        self.commands
            .send(Command::Rebase(with_conflicts, answer))
            .map_err(|_| "la tâche est terminée".to_string())?;
        Ok(answered)
    }

    #[cfg(feature = "orchestration")]
    pub(crate) fn assembly(
        &self,
        action: crate::assembly::AssemblyAction,
    ) -> Result<Receiver<Result<serde_json::Value, String>>, String> {
        let (answer, answered) = mpsc::channel();
        self.commands
            .send(Command::Assembly(action, answer))
            .map_err(|_| "la tâche est terminée".to_owned())?;
        Ok(answered)
    }

    /// The thread of the task is over: nothing of it runs or writes any more.
    pub fn stopped(&self) -> bool {
        matches!(
            self.shared.view().state,
            TaskState::Closed | TaskState::Failed
        )
    }

    /// Unlike a projected Closed status, a joined thread cannot write any more.
    pub(crate) fn join_if_finished(&mut self) -> Result<bool, String> {
        if self
            .thread
            .as_ref()
            .is_some_and(|thread| !thread.is_finished())
        {
            return Ok(false);
        }
        if let Some(thread) = self.thread.take() {
            thread
                .join()
                .map_err(|_| format!("session {} : arrêt en échec", self.view().task_id))?;
        }
        Ok(true)
    }
}

/// What the engine must know beyond its instructions, which speak of cards in a git
/// worktree: who approves what in a mode other than Ask. What holds the kernel comes with
/// the task's context (`Task::project_context`). A change of mode later on comes with its turn.
pub(crate) fn engine_notes(
    recap: Option<String>,
    no_git: bool,
    mode: PermissionMode,
) -> Option<String> {
    let notes: Vec<&str> = recap
        .as_deref()
        .into_iter()
        .chain(no_git.then_some(NO_GIT_NOTE))
        .chain((mode != PermissionMode::default()).then(|| mode.engine_note()))
        .collect();
    (!notes.is_empty()).then(|| notes.join("\n\n"))
}

/// A panic would otherwise leave the task shown at work forever, refusing every
/// send, apply and deletion: the thread is over, so the task has failed.
fn guarded(shared: &Shared, work: impl FnOnce()) {
    let Err(panic) = std::panic::catch_unwind(std::panic::AssertUnwindSafe(work)) else {
        return;
    };
    let reason = panic
        .downcast_ref::<&str>()
        .map(|s| (*s).to_owned())
        .or_else(|| panic.downcast_ref::<String>().cloned())
        .unwrap_or_else(|| "cause inconnue".into());
    eprintln!("[termorcharness] tâche arrêtée par une erreur interne : {reason}");
    shared.set(
        TaskState::Failed,
        Some(format!("erreur interne de la tâche : {reason}")),
    );
}

/// Where a task stands once its engine would not connect and its worktree was closed again.
/// A worker's task exists like a reopened one: closed, it can be resumed.
fn state_after_engine_failure(origin: Origin) -> TaskState {
    match origin {
        Origin::New => TaskState::Failed,
        Origin::Reopen | Origin::Worker => TaskState::Closed,
    }
}

/// What the thread of a prepared session does once its engine is connected.
struct Warm {
    model: Option<termorcharness_core::engine::ModelChoice>,
    unused_after: std::time::Duration,
}

fn run(
    harness: &Arc<Harness>,
    shared: &Shared,
    mut spec: Spec,
    inbox: Receiver<Command>,
    warm: Option<Warm>,
) {
    if spec.origin == Origin::New && spec.placement == Placement::Folder {
        if let Err(error) = workspace::check_size(&spec.repo) {
            return shared.set(TaskState::Failed, Some(error));
        }
    }
    // The account is journaled for an engine with accounts only (Claude): Codex has a
    // single one. The instance always, beside it.
    let identity = Identity {
        account: spec.journaled_account(),
        instance: Some(spec.instance().to_string()),
    };
    let mut worker_notes = None;
    let opened = match spec.origin {
        Origin::New if spec.placement == Placement::Folder => harness
            .create_folder_with_system(
                &spec.repo,
                &spec.task_id,
                spec.permission_mode,
                identity,
                spec.system.take(),
            )
            .map(|task| (task, None)),
        Origin::New => harness
            .create_task_with_system(
                &spec.repo,
                &spec.task_id,
                "HEAD",
                spec.permission_mode,
                identity,
                spec.system.take(),
            )
            .map(|task| (task, None)),
        // The engine starts a new conversation: the recap tells it what came before.
        Origin::Reopen => harness
            .reopen_task(&spec.task_id)
            .map(|reopened| (reopened.task, Some(reopened.recap))),
        // Created for its coordinator: its note goes first, as a recap would, and stays
        // first for an engine started again ([`Launch`]).
        Origin::Worker => match spec.worker.take() {
            Some(worker) => {
                worker_notes = Some(worker.notes);
                Ok((worker.task, None))
            }
            None => return shared.set(TaskState::Failed, Some("travailleur sans tâche".into())),
        },
    };
    let (mut task, recap) = match opened {
        Ok(opened) => opened,
        // A reopening that fails leaves the task closed, its journal and worktree intact.
        Err(error) => {
            return shared.set(
                state_after_engine_failure(spec.origin),
                Some(error.to_string()),
            );
        }
    };
    if let Err(error) = harness.configure_runtime(
        &mut task,
        termorcharness_core::harness::RuntimeOptions::from_flags(&spec.flags),
    ) {
        return shared.set(TaskState::Failed, Some(error.to_string()));
    }
    *shared.interrupter.lock().unwrap_or_else(|p| p.into_inner()) = Some(task.interrupter());
    // A sub-agent's kernel is read-only, which an SSH host left without sandbox (`host`)
    // cannot enforce: no `delegate` there. With Landlock, as in the Linux app.
    let delegates = termorcharness_sandbox::host_reason().is_none();
    // The instance's secret values, read once for the sub-agents and masked from the
    // opening on; its engine reads them again at each start (`Launch`).
    let identity = spec
        .bound
        .identity(&spec.data_dir)
        .and_then(|(identity, resolved)| {
            providers::mask(harness, &mut task, &spec.bound, &resolved).map(|()| identity)
        });
    let identity = match identity {
        Ok(identity) => identity,
        Err(error) => {
            let _ = harness.close_task(task);
            return shared.set(state_after_engine_failure(spec.origin), Some(error));
        }
    };
    if delegates {
        task.set_agents(Arc::new(engines::Agents::new(
            spec.data_dir.clone(),
            spec.flags.clone(),
            identity,
            spec.engine,
        )));
    }
    *shared.agents_stop.lock().unwrap_or_else(|p| p.into_inner()) = Some(task.agents_stop());
    *shared
        .turn_control
        .lock()
        .unwrap_or_else(|p| p.into_inner()) = Some(task.turn_control());
    // A worker, or a task without a worktree, never gets the worker tools.
    let workers = spec
        .workers
        .take()
        .is_some_and(|workers| task.set_workers(workers));
    // What the project declares (skills, MCP servers, agents) waits for the user's word,
    // asked by a card: no engine starts before the answer.
    // Then the skills, MCP servers and declared agents, the project's only once trusted:
    // the engine's instructions list the skills and the agents, and say whether
    // `termorcharness.mcp` has servers. The agents come last: they keep to the task's skills and
    // servers.
    let attached = harness
        .settle_trust(&mut task)
        .and_then(|_| harness.load_skills(&mut task))
        .and_then(|()| harness.attach_mcp(&mut task))
        .and_then(|mcp| harness.load_agents(&mut task).map(|()| mcp));
    // The engine learns of the task's MCP servers from the task (`Task::has_mcp`), at a
    // restart too.
    if let Err(error) = attached {
        let _ = harness.close_task(task);
        return shared.set(
            state_after_engine_failure(spec.origin),
            Some(error.to_string()),
        );
    }
    let launch = Launch {
        engine: spec.engine,
        bound: spec.bound.clone(),
        data_dir: spec.data_dir.clone(),
        flags: spec.flags.clone(),
        delegates,
        workers,
        worker_notes,
        updates: Arc::clone(&spec.updates),
    };
    // Prepared ahead of its first message: what `warm` starts below may start while the
    // engine connects. `runtime.context` sets the engine up in its first turn.
    let ahead = warm.is_some()
        && !termorcharness_core::harness::RuntimeOptions::from_flags(&spec.flags).context;
    let mut engine = match LiveEngine::start(harness, &mut task, launch, recap, ahead) {
        Ok(engine) => engine,
        Err(error) => {
            let _ = harness.close_task(task);
            return shared.set(state_after_engine_failure(spec.origin), Some(error));
        }
    };
    if let Err(error) = harness.journal().append(
        &task.id,
        None,
        "session.engine_ready",
        serde_json::json!({}),
    ) {
        drop(engine);
        let _ = harness.close_task(task);
        return shared.set(
            state_after_engine_failure(spec.origin),
            Some(error.to_string()),
        );
    }
    // Prepared ahead of its first message: the engine starts what it can without a prompt
    // (no model request), on the model the composer shows. `runtime.context` sets the
    // engine up in its first turn: nothing is started before it there.
    let unused_after = warm.map(|warm| {
        if let Some(choice) = &warm.model {
            if let Err(error) = engine.set_model(choice) {
                eprintln!(
                    "[termorcharness] modèle de {} non appliqué d’avance : {error}",
                    task.id
                );
            }
        }
        if ahead {
            engine.warm();
        }
        if let Err(error) =
            harness
                .journal()
                .append(&task.id, None, "session.prepared", serde_json::json!({}))
        {
            eprintln!("[termorcharness] préparation non journalisée : {error}");
        }
        shared.prepared_ready();
        warm.unused_after
    });
    // The window closing ends the channel: the task closes like on `Close`.
    let mut admission_error = None;
    // The goal loop (`runtime.goal`): the turn its last decision asked for, and how long to
    // wait before asking again (`Some(None)`: until no background command runs).
    let mut goal_prompt: Option<String> = None;
    let mut goal_wait: Option<Option<std::time::Instant>> = None;
    if spec.origin == Origin::Reopen {
        // Never spends by itself when a session is opened again: the user resumes it.
        if let Err(error) = harness.goal_reopened(&task.id) {
            eprintln!("[termorcharness] objectif de {} : {error}", task.id);
        }
    }
    // A worker's refusal is its plan's to answer: a worker never waits here.
    let quota_wait =
        spec.flags.on(termorcharness_core::flags::Flag::QuotaWait) && spec.worker.is_none();
    loop {
        match harness.collect_rlm_jobs(&mut task) {
            Ok(true) => {
                if let Some(postman) = &spec.postman {
                    postman.notify(&task.id);
                }
            }
            Ok(false) => {}
            Err(error) => {
                admission_error = Some(error.to_string());
                break;
            }
        }
        let mut from_goal = false;
        let command = if let Some(prompt) = goal_prompt.take() {
            match inbox.try_recv() {
                Ok(command) => {
                    // What the user sent goes first; the goal loop is asked again after it.
                    if matches!(command, Command::Turn(..)) {
                        task.clear_goal_turn();
                    } else {
                        goal_prompt = Some(prompt);
                    }
                    Ok(command)
                }
                Err(mpsc::TryRecvError::Disconnected) => break,
                Err(mpsc::TryRecvError::Empty) => {
                    if !shared.admit_goal_turn() {
                        task.clear_goal_turn();
                        continue;
                    }
                    from_goal = true;
                    Ok(Command::Turn(Turn::goal(prompt), false, None))
                }
            }
        } else if let Some(until) = goal_wait {
            match inbox.recv_timeout(std::time::Duration::from_millis(200)) {
                Ok(command) => Ok(command),
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    let over = match until {
                        Some(at) => std::time::Instant::now() >= at,
                        None => !task.has_rlm_jobs(),
                    };
                    if over {
                        goal_wait = None;
                        goal_step(harness, &mut task, &mut goal_prompt, &mut goal_wait);
                    }
                    continue;
                }
            }
        } else if task.has_rlm_jobs() {
            match inbox.recv_timeout(std::time::Duration::from_millis(200)) {
                Err(mpsc::RecvTimeoutError::Timeout) => continue,
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
                Ok(command) => Ok(command),
            }
        } else if let Some(wait) = unused_after.filter(|_| shared.unclaimed()) {
            match inbox.recv_timeout(wait) {
                Ok(command) => Ok(command),
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
                // Nobody used it: its engine and kernel stop, and the host removes it.
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    if shared.expire_unclaimed() {
                        break;
                    }
                    continue;
                }
            }
        } else {
            inbox.recv()
        };
        let (mut turn, mail, admission_id) = match command {
            Ok(Command::Turn(turn, mail, id)) => (turn, mail, id),
            Ok(Command::AdvancePlan) => {
                let mut admission = shared.admission.lock().unwrap_or_else(|p| p.into_inner());
                admission.plan_queued = false;
                let resumed = std::mem::take(&mut admission.plan_resumed);
                let allowed = !admission.closing;
                drop(admission);
                #[cfg(feature = "orchestration")]
                if allowed {
                    let machine = crate::reset::gate::machine(&spec.data_dir);
                    loop {
                        match machine.enter() {
                            Ok(_work) => {
                                let result = if resumed {
                                    harness.resume_automatic_plans(&task)
                                } else {
                                    harness.advance_automatic_plans(&task)
                                };
                                if let Err(error) = result {
                                    eprintln!("[termorcharness] plan de {} : {error}", task.id);
                                }
                                break;
                            }
                            Err(error) if error == crate::reset::gate::UPDATING => {
                                let Some(postman) = &spec.postman else { break };
                                if postman.defer_plan(&task.id, resumed) {
                                    break;
                                }
                            }
                            Err(_) => break,
                        }
                    }
                }
                #[cfg(not(feature = "orchestration"))]
                let _ = (resumed, allowed);
                continue;
            }
            // Between two turns, here or nowhere: the task is this thread's. The kernel
            // stops, and the engine reads why with its next message.
            Ok(Command::Restore(checkpoint, answer)) => {
                let restored = harness
                    .restore_checkpoint(&mut task, &checkpoint)
                    .map_err(|e| e.to_string());
                let _ = answer.send(restored);
                continue;
            }
            Ok(Command::Rebase(with_conflicts, answer)) => {
                let rebased = harness
                    .rebase_checkpoint(&mut task, with_conflicts)
                    .map_err(|e| e.to_string());
                let _ = answer.send(rebased);
                continue;
            }
            #[cfg(feature = "orchestration")]
            Ok(Command::Assembly(action, answer)) => {
                let result = crate::assembly::execute(harness, &mut task, action);
                let _ = answer.send(result);
                continue;
            }
            Ok(Command::Goal) => {
                goal_wait = None;
                goal_step(harness, &mut task, &mut goal_prompt, &mut goal_wait);
                continue;
            }
            Ok(Command::Close) | Err(_) => break,
        };
        if !shared.take_turn(harness, &task.id, mail) {
            continue;
        }
        // The user's stop (`harness_stop`) holds from here to the turn's end, its
        // preparation included, and for this turn alone.
        let admitted = task.turn_control().admit();
        // `quota.wait`: the request as it may be sent again, text only.
        let resend = (quota_wait
            && !mail
            && !from_goal
            && turn.attachments.is_empty()
            && turn.review.is_none()
            && !turn.request_review
            && !turn.consigne.trim_start().starts_with('/'))
        .then(|| turn.consigne.clone());
        let moved = match turn.permission_mode.take() {
            Some(mode) => harness.set_mode(&mut task, mode).map_err(|e| e.to_string()),
            None => Ok(()),
        };
        // Declarations added or changed since: asked again, unless the session said « not now ».
        // MCP servers declared, trusted or turned off since reach the task from this message.
        let settled = moved.and_then(|()| {
            harness
                .settle_trust(&mut task)
                .and_then(|_| harness.refresh_mcp(&mut task))
                .map(drop)
                .map_err(|e| e.to_string())
        });
        // An engine whose process ended is started again here, before the model is set
        // (DEV-ESC-100); a failed turn is never played again by itself.
        let chosen = settled
            .and_then(|()| review::configure(harness, &task, &mut turn))
            .and_then(|()| engine.ready(harness, &mut task).map(drop))
            .and_then(|()| match turn.model.take() {
                // Kept by the task too: its workers and sub-agents on this engine
                // run on the same model and effort unless they name another.
                Some(choice) => {
                    engine.set_model(&choice)?;
                    task.set_model(&choice);
                    if harness.mail_enabled() || harness.wake_enabled() || harness.plan_auto_advance_enabled() {
                        harness.journal().append(&task.id, None, "task.model_selected",
                            serde_json::json!({"engine": spec.engine.id(), "model": choice.model, "effort": choice.effort, "fast": choice.fast}))
                            .map_err(|e| e.to_string())?;
                    }
                    Ok(())
                },
                None => Ok(()),
            });
        // `/goal …` (`runtime.goal`): the goal's first turn replaces this one; a control
        // runs none.
        let run = chosen.and_then(|()| goal_message(harness, &mut task, &mut turn));
        if let (Ok(false), Some(id)) = (&run, admission_id.as_deref()) {
            // Settled without a turn: never replayed from the durable queue.
            if let Err(error) =
                harness.fail_queued_turn(&task.id, id, "commande /goal appliquée sans tour")
            {
                admission_error = Some(error.to_string());
                break;
            }
        }
        // The journal already holds `turn.failed`; the task stays usable.
        let prompt = run.and_then(|run| {
            if run {
                turn.into_prompt(&task.worktree.path).map(Some)
            } else {
                Ok(None)
            }
        });
        let error = match prompt {
            Ok(None) => None,
            Ok(Some(prompt)) => {
                let ran = engine.ready(harness, &mut task).and_then(|ready| {
                    harness
                        .run_admitted_turn(&mut task, &prompt, ready, admission_id.as_deref())
                        .map_err(|e| e.to_string())
                });
                ran.err()
                    .map(|error| engine.failed_turn(harness, &task, error))
            }
            Err(error) => Some(error),
        };
        // The turn is over: a stop from now on finds none, and the goal loop below is not cut.
        drop(admitted);
        let error = match (admission_id.as_deref(), error) {
            (Some(id), Some(error)) => match harness.fail_queued_turn(&task.id, id, &error) {
                Ok(()) => Some(error),
                Err(journal) => {
                    // Continuing would allow an unresolved failed admission to replay.
                    admission_error = Some(format!("{error} ; {journal}"));
                    break;
                }
            },
            (_, error) => error,
        };
        let failed = error.is_some();
        let ended = quota_wait.then(|| QuotaEnd {
            harness: Arc::clone(harness),
            task_id: task.id.clone(),
            turn: task.turn(),
            consigne: resend,
        });
        shared.end_turn_quota(error, ended);
        if let Some(postman) = &spec.postman {
            postman.turn_ended(&task.id, task.coordinator(), failed);
        }
        goal_step(harness, &mut task, &mut goal_prompt, &mut goal_wait);
    }
    drop(engine);
    let error = harness.close_task(task).err().map(|e| e.to_string());
    let error = admission_error.or(error);
    *shared.interrupter.lock().unwrap_or_else(|p| p.into_inner()) = None;
    if shared.unclaimed() {
        // Prepared and never used: no session closes for a client, and a task started
        // cold under the same id meanwhile must not read this as its own end.
        let mut view = shared.view();
        view.state = TaskState::Closed;
        view.error = error;
        return;
    }
    shared.set(TaskState::Closed, error);
}

/// A message `/goal …` with `runtime.goal` on: `Ok(true)` runs the turn, whose consigne is
/// then the goal's first continuation; `Ok(false)` runs none (a pause, a clear, a goal that
/// waits). Any other message runs as it is.
fn goal_message(harness: &Harness, task: &mut Task, turn: &mut Turn) -> Result<bool, String> {
    use termorcharness_core::harness::{GoalAction, GoalMessage, GoalSpec, GoalStep};
    if !harness.goal_enabled() {
        return Ok(true);
    }
    let Some(message) = GoalMessage::parse(&turn.consigne) else {
        return Ok(true);
    };
    match message {
        GoalMessage::Set(objective) => {
            let spec = GoalSpec {
                objective,
                checks: Vec::new(),
                limits: None,
            };
            harness
                .set_goal(&task.id, spec)
                .map_err(|e| e.to_string())?;
        }
        GoalMessage::Control(action) => {
            harness
                .control_goal_said(&task.id, action, Some(&turn.consigne))
                .map_err(|e| e.to_string())?;
            if action != GoalAction::Resume {
                return Ok(false);
            }
        }
    }
    match harness.goal_next(task).map_err(|e| e.to_string())? {
        GoalStep::Continue(prompt) => {
            turn.consigne = prompt;
            Ok(true)
        }
        GoalStep::Wait(_) | GoalStep::Idle => Ok(false),
    }
}

/// Asks the goal loop what follows, between two turns of the task's own thread.
fn goal_step(
    harness: &Harness,
    task: &mut Task,
    prompt: &mut Option<String>,
    wait: &mut Option<Option<std::time::Instant>>,
) {
    match harness.goal_next(task) {
        Ok(termorcharness_core::harness::GoalStep::Continue(next)) => {
            *prompt = Some(next);
            *wait = None;
        }
        Ok(termorcharness_core::harness::GoalStep::Wait(delay)) => {
            *wait = Some(delay.map(|delay| std::time::Instant::now() + delay));
        }
        Ok(termorcharness_core::harness::GoalStep::Idle) => *wait = None,
        Err(error) => eprintln!("[termorcharness] objectif de {} : {error}", task.id),
    }
}

#[cfg(all(test, feature = "orchestration"))]
mod mail_tests;

#[cfg(test)]
mod tests {
    /// On native OpenCode a Stop raises no stop of the turn (the interruption alone aborts
    /// its remote turn); on a kernel-isolated session it does.
    #[cfg(all(not(windows), not(feature = "server")))]
    #[test]
    fn a_user_stop_raises_no_turn_stop_on_native_opencode() {
        let dir = tempfile::tempdir().unwrap();
        let mut session = super::Session::reset_fixture(dir.path().into(), "native", None);
        let control = termorcharness_core::harness::TurnControl::default();
        *session.shared.turn_control.lock().unwrap() = Some(control.clone());
        let _admitted = control.admit();
        session.shared.view().isolation = engines::Isolation::Native;
        // What the turn loop and the engine read of a stop: the probe.
        let raised = || control.stop_probe().check().is_err();
        assert!(!session.stop_admitted_turn("arrêté"));
        assert!(!raised());
        session.shared.view().isolation = engines::Isolation::Kernel;
        assert!(session.stop_admitted_turn("arrêté"));
        assert!(raised());
        // The stop of this turn alone is not the stop for good that blocks admissions.
        assert!(!control.blocks_admission());
        session.close();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        while !session.join_if_finished().unwrap() {
            assert!(std::time::Instant::now() < deadline);
            std::thread::yield_now();
        }
    }

    #[cfg(all(not(windows), not(feature = "server")))]
    #[test]
    fn closing_an_automatic_coordinator_blocks_worker_admission_immediately() {
        let dir = tempfile::tempdir().unwrap();
        let mut session = super::Session::reset_fixture(dir.path().into(), "coordinator", None);
        session.shared.admission.lock().unwrap().plans_enabled = true;
        assert!(!session.blocks_plan_admission());
        session.close();
        assert!(session.blocks_plan_admission());
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        while !session.join_if_finished().unwrap() {
            assert!(std::time::Instant::now() < deadline);
            std::thread::yield_now();
        }
    }
    use super::*;

    #[test]
    fn the_engine_hears_of_a_missing_repository_and_of_full_access() {
        assert_eq!(engine_notes(None, false, PermissionMode::Ask), None);
        let auto = engine_notes(None, false, PermissionMode::Auto).unwrap();
        assert!(auto.contains("without asking"));

        let folder = engine_notes(None, true, PermissionMode::Ask).unwrap();
        assert!(folder.contains("not a git repository") && folder.contains("read the files"));

        let full = engine_notes(Some("recap".into()), true, PermissionMode::Full).unwrap();
        assert!(full.starts_with("recap\n\n"));
        assert!(full.contains("not a git repository") && full.contains("Full access"));
        // The kernel is said once, by the task's context, from what really holds it.
        assert!(!full.contains("network"));
    }

    #[test]
    fn a_panic_in_the_task_thread_leaves_it_failed_not_at_work() {
        let shared = Shared {
            view: Mutex::new(TaskView {
                task_id: "t".into(),
                repo: "/r".into(),
                engine: "codex",
                account: None,
                instance: "codex".into(),
                isolation: engines::Isolation::Kernel,
                state: TaskState::Running,
                error: None,
            }),
            interrupter: Mutex::default(),
            agents_stop: Mutex::default(),
            turn_control: Mutex::default(),
            hub: Arc::new(Hub::default()),
            admission: Mutex::default(),
        };
        guarded(&shared, || panic!("boom"));
        let view = shared.view().clone();
        assert_eq!(view.state, TaskState::Failed);
        assert!(view.error.unwrap().contains("boom"));
    }

    /// DEV-ESC-116: a worker stopped by its coordinator before its session's thread got
    /// to its engine (the stop comes right after `Session::spawn`) runs nothing of its
    /// first turn; a session without those early controls would run it whole.
    #[test]
    fn a_worker_stopped_before_its_thread_starts_runs_nothing() {
        if termorcharness_kernel::find_python().is_none() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        std::fs::write(repo.join("a.txt"), "a\n").unwrap();
        for args in [
            &["init", "-q", "-b", "main"][..],
            &["add", "."],
            &[
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@t",
                "commit",
                "-q",
                "-m",
                "init",
            ],
        ] {
            let ok = std::process::Command::new("git")
                .arg("-C")
                .arg(&repo)
                .args(args)
                .status()
                .unwrap()
                .success();
            assert!(ok);
        }
        let harness = Harness::open(
            termorcharness_core::HarnessConfig::new(dir.path().join("data")),
            Arc::new(termorcharness_core::permissions::StaticApprover(
                termorcharness_core::permissions::Decision::Allow,
            )),
            Arc::new(termorcharness_core::NullSink),
        )
        .unwrap();
        let view = |id: &str| TaskView {
            task_id: id.into(),
            repo: repo.display().to_string(),
            engine: "codex",
            account: None,
            instance: "codex".into(),
            isolation: engines::Isolation::Kernel,
            state: TaskState::Starting,
            error: None,
        };
        let write = |file: &str| {
            termorcharness_core::engine::ScriptedEngine::from_cells(&[&format!(
                "open({file:?}, 'w').write('x')"
            )])
        };
        for (id, early) in [("early-w1", true), ("late-w1", false)] {
            let mut task = harness.create_task(&repo, id, "HEAD").unwrap();
            let worker = early.then_some(&task);
            let shared = Shared::new(view(id), Arc::new(Hub::default()), worker);
            let session = Session {
                thread: None,
                commands: mpsc::channel().0,
                shared: Arc::new(shared),
                queue: None,
                system_id: None,
                coordinator_id: None,
                coordinator_repo: None,
            };
            session.stop_turn("la session qui a lancé ce travailleur a été arrêtée");
            let _ = harness.run_turn(&mut task, "Écris", &mut write("written.txt"));
            let written = task.worktree.path.join("written.txt").exists();
            assert_eq!(written, !early, "{id}");
            harness.close_task(task).unwrap();
        }
    }

    #[test]
    fn a_reopened_task_whose_engine_fails_is_closed_again_not_failed() {
        // Its journal and worktree exist, so it can be resumed; `Failed` is for a task that never was.
        assert_eq!(
            state_after_engine_failure(Origin::Reopen),
            TaskState::Closed
        );
    }
}

/// The wait of a request refused for its quota, in the session's critical section: parked
/// at the end of a refused turn, then claimed, cancelled or replaced, with a session whose
/// commands the test reads instead of a thread.
#[cfg(test)]
mod quota_wait_tests {
    use super::*;
    use crate::quota_wait::{Parked, KIND, MAX_WAIT};
    use serde_json::{json, Value};
    use std::time::{Duration, Instant};
    use termorcharness_core::refusal::Refusal;

    struct Fixture {
        _dir: tempfile::TempDir,
        harness: Arc<Harness>,
        session: Session,
        inbox: Receiver<Command>,
    }

    const TASK: &str = "t-wait";

    fn fixture() -> Fixture {
        let dir = tempfile::tempdir().unwrap();
        let harness = Arc::new(
            Harness::open(
                termorcharness_core::HarnessConfig::new(dir.path().join("data")),
                Arc::new(termorcharness_core::permissions::StaticApprover(
                    termorcharness_core::permissions::Decision::Allow,
                )),
                Arc::new(termorcharness_core::NullSink),
            )
            .unwrap(),
        );
        let view = TaskView {
            task_id: TASK.into(),
            repo: "/r".into(),
            engine: "codex",
            account: None,
            instance: "codex-b".into(),
            isolation: engines::Isolation::Kernel,
            state: TaskState::Idle,
            error: None,
        };
        let (commands, inbox) = mpsc::channel();
        let session = Session {
            commands,
            shared: Arc::new(Shared::new(view, Arc::new(Hub::default()), None)),
            thread: None,
            queue: None,
            system_id: None,
            coordinator_id: None,
            coordinator_repo: None,
        };
        Fixture {
            _dir: dir,
            harness,
            session,
            inbox,
        }
    }

    impl Fixture {
        /// Turn `turn` of the task refused for its quota, reset a minute ahead, nothing done.
        fn refuse(&self, turn: u32, consigne: &str) -> i64 {
            let journal = self.harness.journal();
            journal
                .append(
                    TASK,
                    Some(turn),
                    "turn.started",
                    json!({ "consigne": consigne }),
                )
                .unwrap();
            let refusal = Refusal::Quota {
                limit: Some("five_hour".into()),
                resets_at_ms: Some(crate::quota_wait::now_ms() + 60_000),
            };
            journal
                .append(
                    TASK,
                    Some(turn),
                    "turn.failed",
                    json!({ "error": "refusé", "refusal": refusal.payload() }),
                )
                .unwrap()
                .seq
        }

        /// The session thread's end of turn `turn`, refused, as it runs it.
        fn end(&self, turn: u32, consigne: &str) {
            self.session.shared.end_turn_quota(
                Some("refusé".into()),
                Some(QuotaEnd {
                    harness: Arc::clone(&self.harness),
                    task_id: TASK.into(),
                    turn,
                    consigne: Some(consigne.into()),
                }),
            );
        }

        /// The session thread takes the queued turn, as `take_turn` does.
        fn take(&self) -> String {
            let Ok(Command::Turn(turn, false, _)) = self.inbox.try_recv() else {
                panic!("no turn queued");
            };
            self.session.shared.take_turn(&self.harness, TASK, false);
            turn.consigne
        }

        fn parked(&self) -> Option<(i64, i64, u32, String)> {
            self.session
                .admission()
                .quota
                .as_ref()
                .map(|p| (p.failed_seq, p.origin_seq, p.wakes, p.consigne.clone()))
        }

        fn due(&self) -> Instant {
            self.session.admission().quota.as_ref().unwrap().due
        }

        fn decisions(&self) -> Vec<String> {
            self.harness
                .journal()
                .task_events(TASK)
                .unwrap()
                .into_iter()
                .filter(|e| e.kind == KIND)
                .map(|e| e.payload["decision"].as_str().unwrap().to_owned())
                .collect()
        }
    }

    #[test]
    fn a_parked_request_wakes_once_at_its_time_with_its_own_consigne() {
        let f = fixture();
        let seq = f.refuse(2, "Écris le rapport");
        f.end(2, "Écris le rapport");
        assert_eq!(f.parked(), Some((seq, seq, 0, "Écris le rapport".into())));
        let view = f.session.view();
        assert_eq!(view.state, TaskState::Idle);
        assert!(view.error.unwrap().starts_with("En attente de quota jusqu"));
        // Before its time: nothing.
        let due = f.due();
        assert!(!f.session.quota_due(due - Duration::from_millis(1)));
        assert_eq!(
            f.session.claim_quota_wake(due - Duration::from_millis(1)),
            Ok(false)
        );
        assert!(f.inbox.try_recv().is_err());
        // At its time: once.
        assert_eq!(f.session.claim_quota_wake(due), Ok(true));
        assert_eq!(f.session.claim_quota_wake(due), Ok(false));
        assert_eq!(f.take(), "Écris le rapport");
        assert_eq!(f.decisions(), ["wait", "resume"]);
        // Refused again: the same request, one wake counted.
        let again = f.refuse(3, "Écris le rapport");
        f.end(3, "Écris le rapport");
        assert_eq!(f.parked(), Some((again, seq, 1, "Écris le rapport".into())));
    }

    #[test]
    fn an_interruption_cancels_the_wait_before_the_wake_and_during_it() {
        let f = fixture();
        f.refuse(2, "A");
        f.end(2, "A");
        let due = f.due();
        // Waiting: the interruption cancels, the wake finds nothing.
        assert!(f.session.cancel_quota_wait());
        assert_eq!(f.session.claim_quota_wake(due), Ok(false));
        assert!(f.inbox.try_recv().is_err());
        assert_eq!(f.decisions(), ["wait", "cancelled"]);
        assert_eq!(
            f.session.view().error.as_deref(),
            Some("Attente du quota annulée")
        );

        // Woken, then interrupted while its turn runs and refused again: never parked.
        let f = fixture();
        f.refuse(2, "A");
        f.end(2, "A");
        let due = f.due();
        assert_eq!(f.session.claim_quota_wake(due), Ok(true));
        f.take();
        f.session.interrupt();
        f.refuse(3, "A");
        f.end(3, "A");
        assert_eq!(f.parked(), None);
        assert_eq!(f.decisions(), ["wait", "resume", "cancelled"]);

        // Interrupted between the refusal and the end of the turn: not parked either.
        let f = fixture();
        f.session.interrupt();
        f.refuse(2, "A");
        f.end(2, "A");
        assert_eq!(f.parked(), None);
        assert_eq!(f.decisions(), ["cancelled"]);
    }

    #[test]
    fn a_message_replaces_the_waiting_request_and_only_its_own_can_wake() {
        let f = fixture();
        f.refuse(2, "Ancienne consigne");
        f.end(2, "Ancienne consigne");
        let due = f.due();
        f.session
            .send(Turn::goal("Nouvelle consigne".into()))
            .unwrap();
        assert_eq!(f.parked(), None);
        assert_eq!(f.session.claim_quota_wake(due), Ok(false));
        assert_eq!(f.take(), "Nouvelle consigne");
        // The new message refused for its quota in turn: it waits, as its own request.
        let seq = f.refuse(3, "Nouvelle consigne");
        f.end(3, "Nouvelle consigne");
        assert_eq!(f.parked(), Some((seq, seq, 0, "Nouvelle consigne".into())));
        assert_eq!(f.session.claim_quota_wake(f.due()), Ok(true));
        assert_eq!(f.take(), "Nouvelle consigne");
        assert_eq!(f.decisions(), ["wait", "replaced", "wait", "resume"]);
    }

    #[test]
    fn a_close_abandons_the_wait_and_a_spent_deadline_gives_up() {
        let f = fixture();
        f.refuse(2, "A");
        f.end(2, "A");
        f.session.close();
        assert_eq!(f.parked(), None);
        assert_eq!(f.decisions(), ["wait", "abandoned"]);

        let f = fixture();
        let seq = f.refuse(2, "A");
        let now = Instant::now();
        f.session.admission().quota = Some(Parked {
            harness: Arc::clone(&f.harness),
            task_id: TASK.into(),
            failed_seq: seq,
            origin_seq: seq,
            wakes: 1,
            due: now,
            deadline: now,
            resets_at_ms: 0,
            consigne: "A".into(),
        });
        // The daemon was held past the deadline (an apply, an update): no wake.
        assert_eq!(
            f.session.claim_quota_wake(now + Duration::from_secs(1)),
            Ok(false)
        );
        assert!(f.inbox.try_recv().is_err());
        assert_eq!(f.decisions(), ["gave_up"]);
        let _ = (MAX_WAIT, Value::Null);
    }
}

/// A session prepared ahead of its first message, with a session whose commands the test
/// reads instead of a thread: who may claim it, and until when.
#[cfg(test)]
mod prepared_tests {
    use super::*;

    fn session(state: TaskState) -> (Session, Receiver<Command>) {
        let view = TaskView {
            task_id: "desk-prepared".into(),
            repo: "/r".into(),
            engine: "codex",
            account: None,
            instance: "codex".into(),
            isolation: engines::Isolation::Kernel,
            state,
            error: None,
        };
        let (commands, inbox) = mpsc::channel();
        let session = Session {
            commands,
            shared: Arc::new(Shared::new(view, Arc::new(Hub::default()), None)),
            thread: None,
            queue: None,
            system_id: None,
            coordinator_id: None,
            coordinator_repo: None,
        };
        session.admission().prepared = true;
        (session, inbox)
    }

    fn turn(consigne: &str) -> Turn {
        Turn {
            runtime: None,
            review: None,
            request_review: false,
            consigne: consigne.into(),
            attachments: Vec::new(),
            model: None,
            permission_mode: None,
        }
    }

    #[test]
    fn the_first_message_claims_a_prepared_session_once() {
        let (session, inbox) = session(TaskState::Idle);
        assert!(session.unclaimed());
        let view = session.first_turn(turn("premier")).unwrap();
        assert_eq!(view.state, TaskState::Running);
        assert!(!session.unclaimed());
        // Queued like the first turn of a new task: no mail, no durable admission.
        match inbox.try_recv() {
            Ok(Command::Turn(queued, false, None)) => assert_eq!(queued.consigne, "premier"),
            _ => panic!("the first turn is queued for the thread"),
        }
        // Claimed: a second first message gets its turn back, and nothing is queued.
        let back = session.first_turn(turn("second")).unwrap_err();
        assert_eq!(back.consigne, "second");
        assert!(inbox.try_recv().is_err());
    }

    #[test]
    fn a_first_message_that_comes_during_the_set_up_waits_for_it() {
        let (session, inbox) = session(TaskState::Starting);
        let view = session.first_turn(turn("tôt")).unwrap();
        assert_eq!(view.state, TaskState::Starting, "as a task started cold");
        assert!(matches!(inbox.try_recv(), Ok(Command::Turn(..))));
        // The thread, set up, finds the turn queued: it does not say the task waits.
        session.shared.prepared_ready();
        assert_eq!(session.view().state, TaskState::Starting);
        assert!(!session.shared.expire_unclaimed(), "claimed: never expired");
    }

    #[test]
    fn a_prepared_session_set_up_and_unused_waits_then_expires() {
        let (session, inbox) = session(TaskState::Starting);
        session.shared.prepared_ready();
        assert_eq!(session.view().state, TaskState::Idle);
        assert!(session.shared.expire_unclaimed());
        // Expired in the critical section of the claim: the message starts cold instead.
        let back = session.first_turn(turn("tard")).unwrap_err();
        assert_eq!(back.consigne, "tard");
        assert!(inbox.try_recv().is_err());
        assert!(session.unclaimed(), "still the host's to remove");
    }

    #[test]
    fn a_prepared_session_that_failed_or_closed_takes_no_message() {
        for state in [TaskState::Failed, TaskState::Closed] {
            let (session, inbox) = session(state);
            assert!(session.first_turn(turn("x")).is_err());
            assert!(inbox.try_recv().is_err());
        }
        // Its thread gone, the turn comes back too.
        let (session, inbox) = session(TaskState::Idle);
        drop(inbox);
        assert_eq!(session.first_turn(turn("y")).unwrap_err().consigne, "y");
        assert!(session.unclaimed());
    }
}
