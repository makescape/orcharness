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
use orcharness_kernel_core::engine::{EngineError, NO_GIT_NOTE};
use orcharness_kernel_core::flags::Flags;
use orcharness_kernel_core::harness::{
    CheckpointRestored, GoalSpec, Identity, Rebased, TurnChange, TurnEdit, TurnHistoryOutcome,
    TurnHistoryRefusal,
};
use orcharness_kernel_core::permissions::PermissionMode;
use orcharness_kernel_core::{Harness, HarnessError, Task};
use orcharness_kernel_python::Interrupter;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex, MutexGuard};
pub(crate) mod fresh;
pub(crate) mod queue;
mod review;

/// What the folder of a task came back to, or why it did not.
pub type Restored = Result<CheckpointRestored, String>;

/// What a rebase on the project's current commit did, or why it did not.
pub type Rebase = Result<Rebased, String>;

enum Command {
    Turn(Turn, TurnSource, Option<String>),
    Fresh(Box<fresh::Request>, Sender<Result<(), String>>),
    /// Back to a checkpoint between two turns: the thread owns the task (DEV-ESC-81).
    Restore(String, Sender<Restored>),
    EditTurn(bool, Sender<Result<TurnEdit, String>>),
    /// The turn the client names (`turnHistoryProtocol`), as `EditTurn`.
    ChangeTurn(TurnChange, Sender<Result<TurnHistoryOutcome, String>>),
    Compact(Sender<Result<(), String>>),
    UserShell(
        String,
        Sender<Result<orcharness_kernel_core::harness::UserShellResult, String>>,
    ),
    /// Replayed on the project's current commit between two turns (`changes.rebase`).
    Rebase(bool, Sender<Rebase>),
    /// Ask the goal loop what comes next (a goal was set or resumed).
    Goal,
    /// Another engine for the session, between two turns ([`Session::switch_engine`]).
    SwitchEngine(Box<EngineSwitch>, Sender<Result<(), String>>),
    /// The prompts of the task's MCP servers, between two turns (issue #146), with the
    /// task's interruptions when the request was accepted: one raised after ends it.
    McpPrompts(
        Option<u64>,
        Sender<Result<Vec<orcharness_kernel_core::harness::McpPromptView>, String>>,
    ),
    /// One of them with its arguments: its joined text.
    McpPrompt(Option<u64>, McpPromptAsk, Sender<Result<String, String>>),
    /// One MCP server connected now, between two turns (issue #156), as `McpPrompts`.
    McpConnect(
        Option<u64>,
        String,
        Sender<Result<orcharness_kernel_core::mcp::Status, String>>,
    ),
    /// MCP servers a prepared session's first message names off (`mcpDisabled`), sent
    /// just ahead of that message ([`Session::mcp_turn_off`]).
    McpTurnOff(Vec<String>),
    Close,
}

/// A prompt a client asks for ([`Session::mcp_prompt`]): its server, its name as listed,
/// and its arguments by name.
pub(crate) struct McpPromptAsk {
    pub server: String,
    pub name: String,
    pub arguments: std::collections::BTreeMap<String, String>,
}

/// What a message that names another engine asks of the session's thread
/// ([`Session::switch_engine`]): the engine, the provider instance the host bound and
/// checked ready, and the model the message names, which must suit the new engine.
pub(crate) struct EngineSwitch {
    pub engine: EngineChoice,
    pub bound: providers::Bound,
    pub model: Option<orcharness_kernel_core::engine::ModelChoice>,
    pub prompt_bytes: usize,
}

#[derive(PartialEq, Eq)]
enum TurnSource {
    User,
    Start {
        goal: Option<Box<GoalSpec>>,
        keyed: bool,
    },
    Mail,
    Goal,
}

impl TurnSource {
    fn first(goal: Option<GoalSpec>, keyed: bool) -> Self {
        if keyed || goal.is_some() {
            Self::Start {
                goal: goal.map(Box::new),
                keyed,
            }
        } else {
            Self::User
        }
    }
}

/// A new task gets a worktree; a reopened one takes back the one it had; a worker's
/// was created by the harness for its coordinator ([`Spec::worker`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Origin {
    /// Create a task before its first turn.
    New,
    /// Reopen the task and worktree from its journal.
    Reopen,
    /// Start a worker the coordinator has already placed.
    Worker,
}

/// A worker's task, as the harness created it, and what its engine reads first.
pub struct Worker {
    /// Task created by the coordinator, with its worktree and kernel settings.
    pub task: Task,
    /// Instructions the worker receives before its first request.
    pub notes: String,
}

/// What a task needs to start.
pub struct Spec {
    /// Stable task identifier shared by the host and journal.
    pub task_id: String,
    /// Project directory for new tasks and worker launches.
    pub repo: PathBuf,
    /// Registry engine to connect for the first turn.
    pub engine: EngineChoice,
    /// The provider instance it runs on, bound and checked ready by the host: its
    /// account in the engine's book, or its own home and key.
    pub bound: providers::Bound,
    /// Host data directory for journal, worktrees and engine programs.
    pub data_dir: PathBuf,
    /// Effective flags for this session's runtime and capabilities.
    pub flags: Flags,
    /// Applies to this opening only, including its prepared engine.
    pub code_mode: bool,
    /// Whether to create, reopen or attach to a worker's task.
    pub origin: Origin,
    /// For a new task; a reopened one follows its journal.
    pub placement: Placement,
    /// For a new task asked to work apart from `repo` where sessions work in place: the folder
    /// of the copy it will work in (`Harness::create_task_in_copy`).
    pub copy: Option<PathBuf>,
    /// For a new task; a reopened one follows its journal.
    pub permission_mode: PermissionMode,
    /// For a reopened task: the mode its resume request names (else its first turn's), set
    /// before its engine starts, so that a change of mode ends native resume before any
    /// session is loaded.
    pub reopen_mode: Option<PermissionMode>,
    /// For [`Origin::Worker`]: its task.
    pub worker: Option<Worker>,
    /// Installed system revision applied to the session, when bound.
    pub system: Option<orcharness_kernel_core::harness::systems::BoundSystem>,
    /// Where its workers run, when the window turned them on (mode dev `workers`): the
    /// engine then gets `spawn_task`, `wait` and `result`, unless the task cannot have
    /// any (no worktree, or a worker itself).
    pub workers: Option<Arc<HostWorkers>>,
    pub(crate) postman: Option<Arc<crate::mail::Postman>>,
    /// The engines' programs being updated: a restart of this one waits for its own.
    pub updates: Arc<crate::maintenance::Updates>,
    /// The MCP servers `harness_start` names off (`mcpDisabled`): off before the engine
    /// starts, so that it gets no native tool of theirs.
    pub mcp_disabled: Vec<String>,
    /// Explicit daemon-validated grants for a new session. Later turns use its journal.
    pub extra_directories: Vec<orcharness_kernel_python::DirectoryGrant>,
    /// Only for a fresh worktree reader. Reopening derives it from the journal.
    pub worktree_reader: Option<orcharness_kernel_core::harness::WorktreeReader>,
    /// No way out but the model ([`orcharness_kernel_core::harness::offline`]).
    pub offline: bool,
    /// Only for a new task that goes on in a conversation of its engine's CLI, already its own.
    pub(crate) import: Option<crate::native_import::Import>,
}

/// The flags of a session opened by `first`: an app's, unless nobody answers that turn's
/// cards (`orcli -p`, [`Turn::unattended`]).
fn session_flags(flags: Flags, first: Option<&Turn>) -> Flags {
    match first.is_some_and(|turn| turn.unattended) {
        true => flags.unattended(),
        false => flags,
    }
}

impl Spec {
    /// The provider instance the task runs on.
    pub fn instance(&self) -> &InstanceId {
        &self.bound.id
    }

    /// The task as its session first shows it, before anything of it is set up.
    pub(crate) fn first_view(&self) -> TaskView {
        TaskView {
            task_id: self.task_id.clone(),
            repo: self
                .copy
                .as_ref()
                .unwrap_or(&self.repo)
                .display()
                .to_string(),
            engine: self.engine.id(),
            account: self.journaled_account(),
            instance: self.instance().to_string(),
            isolation: self.engine.isolation(),
            state: TaskState::Starting,
            error: None,
        }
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

pub use orcharness_rpc::session::TaskView;

/// A session set up ahead of its first message (`harness_prepare`, [`crate::prepare`]).
pub(crate) struct Prepared {
    /// The model the composer shows, when it shows one: the engine starts on it.
    pub model: Option<orcharness_kernel_core::engine::ModelChoice>,
    /// The options the first message would bring, which decide the task's flags.
    pub runtime: Option<orcharness_kernel_core::harness::RuntimeOptions>,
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
    turn_control: Mutex<Option<orcharness_kernel_core::harness::TurnControl>>,
    hub: Arc<Hub>,
    admission: Mutex<Admission>,
    /// Reopened for a goal or a decision: what gives it back to the operator, with the reason,
    /// should the session end before that began. Runs before the end is told: a client that
    /// reads the goal or the plan then finds it as it stays.
    unopened: Mutex<Option<Unopened>>,
}

type Unopened = Box<dyn FnOnce(Option<&str>) + Send>;

#[derive(Default)]
struct Admission {
    code_mode: bool,
    /// Also refuse any card already journaled but still on its way to the UI.
    stopping: Option<crate::approver::TurnDenial>,
    queued: usize,
    mail_queued: bool,
    between_turns: bool,
    closing: bool,
    /// Automatic turns for the task's finished background commands (`kernel.jobs`).
    job_wakes: bool,
    /// Prepared ahead of its first message, which has not come ([`Session::first_turn`]).
    prepared: bool,
    ephemeral: bool,
    /// Reopened for its goal alone, and whether someone answers its cards: until the thread
    /// is ready to ask the goal loop ([`Session::reopen_for_goal`]).
    goal: Option<bool>,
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
            unopened: Mutex::default(),
        }
    }

    fn unless_opened(&self, unopened: impl FnOnce(Option<&str>) + Send + 'static) {
        *self.unopened.lock().unwrap_or_else(|p| p.into_inner()) = Some(Box::new(unopened));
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
        if admission.closing || admission.between_turns || admission.queued != 0 {
            return false;
        }
        admission.queued += 1;
        self.set(TaskState::Running, None);
        true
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

    /// Reopened for its goal, once: `None` for any other session, and after the first call.
    fn take_goal(&self) -> Option<bool> {
        let mut admission = self.admission.lock().unwrap_or_else(|p| p.into_inner());
        let goal = admission.goal.take();
        if goal.is_some() {
            drop(admission);
            self.unopened
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .take();
        }
        goal
    }

    fn turns_queued(&self) -> bool {
        let admission = self.admission.lock().unwrap_or_else(|p| p.into_inner());
        admission.queued != 0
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
        if matches!(state, TaskState::Closed | TaskState::Failed) {
            let mut unopened = self.unopened.lock().unwrap_or_else(|p| p.into_inner());
            if let Some(unopened) = unopened.take() {
                unopened(error.as_deref());
            }
        }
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

/// Handle to one task thread and its current client view.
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

    /// Starts a session thread and admits the first message without an idempotency key.
    pub fn spawn(
        harness: Arc<Harness>,
        hub: Arc<Hub>,
        spec: Spec,
        first: Turn,
    ) -> Result<Self, String> {
        Self::spawn_keyed(harness, hub, spec, first, None, None)
    }

    pub(crate) fn spawn_keyed(
        harness: Arc<Harness>,
        hub: Arc<Hub>,
        spec: Spec,
        first: Turn,
        identity: Option<&crate::attachments::RequestIdentity>,
        goal: Option<GoalSpec>,
    ) -> Result<Self, String> {
        let first = (first, TurnSource::first(goal, false));
        Self::launch(harness, hub, spec, Some(first), identity, None, None)
    }

    /// A new session's start key covers its first command, not a queued message.
    pub(crate) fn start(
        harness: Arc<Harness>,
        hub: Arc<Hub>,
        spec: Spec,
        first: Turn,
        goal: Option<GoalSpec>,
        keyed: bool,
    ) -> Result<Self, String> {
        if !keyed
            && harness
                .journal()
                .has_start_admission(&spec.task_id)
                .map_err(|e| e.to_string())?
        {
            return Err("this task id belongs to an admitted start".into());
        }
        let first = (first, TurnSource::first(goal, keyed));
        Self::launch(harness, hub, spec, Some(first), None, None, None)
    }

    /// A closed task opened again for its goal, which the caller journaled active: no message
    /// runs, but those a stop left in the durable queue, which go first. The goal loop then
    /// starts the turn. `attended`: as for a message. Should the session not open, the goal
    /// pauses with the reason (`Harness::goal_unopened`).
    pub(crate) fn reopen_for_goal(
        harness: Arc<Harness>,
        hub: Arc<Hub>,
        spec: Spec,
        attended: bool,
    ) -> Result<Self, String> {
        Self::launch(harness, hub, spec, None, None, None, Some(attended))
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
        Self::launch(harness, hub, spec, None, None, Some(prepared), None)
    }

    fn launch(
        harness: Arc<Harness>,
        hub: Arc<Hub>,
        mut spec: Spec,
        first: Option<(Turn, TurnSource)>,
        identity: Option<&crate::attachments::RequestIdentity>,
        prepared: Option<Prepared>,
        goal: Option<bool>,
    ) -> Result<Self, String> {
        let (first, mut source) = first.unzip();
        let runtime = match (&first, &prepared) {
            (Some(first), _) => first.runtime.as_ref(),
            (None, Some(prepared)) => prepared.runtime.as_ref(),
            (None, None) => None,
        };
        if let Some(options) = runtime {
            spec.flags = spec.flags.with_runtime(options);
        }
        spec.flags = session_flags(spec.flags, first.as_ref());
        let view = spec.first_view();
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
        let ephemeral = harness.journal().is_ephemeral(&spec.task_id);
        {
            let mut admission = shared.admission.lock().unwrap_or_else(|p| p.into_inner());
            admission.ephemeral = ephemeral;
            admission.code_mode = spec.code_mode;
            admission.job_wakes = !ephemeral && harness.jobs_enabled();
            admission.queued = 1;
            admission.prepared = prepared.is_some();
            admission.goal = goal;
        }
        let queue = (!ephemeral).then(|| queue::Queue {
            harness: Arc::clone(&harness),
            dir: spec.data_dir.clone(),
        });
        let initial = match (first, &queue, spec.origin) {
            (Some(first), Some(queue), Origin::Reopen) if identity.is_some() => queue
                .reopen_keyed(&spec.task_id, first, identity.expect("checked"), &response)?
                .into_iter()
                .map(|(turn, id)| (turn, Some(id)))
                .collect(),
            (Some(first), Some(queue), Origin::Reopen) => queue.reopen(&spec.task_id, first)?,
            (Some(first), ..) => vec![(first, None)],
            (None, Some(queue), Origin::Reopen) if goal.is_some() => queue
                .recover(&spec.task_id)?
                .into_iter()
                .map(|(mut turn, id)| {
                    turn.attended &= goal == Some(true);
                    (turn, Some(id))
                })
                .collect(),
            (None, ..) => {
                return Self::launch_prepared(harness, shared, spec, queue, system_id, prepared)
            }
        };
        // The mode the resume request names (the last turn), else the first turn's: set before
        // the engine starts, so that a session of another mode is never loaded, not even for a
        // turn recovered ahead of the request. That turn still runs in its own mode, never
        // wider, which it sets when it starts.
        if spec.origin == Origin::Reopen {
            spec.reopen_mode = initial
                .last()
                .and_then(|(turn, _)| turn.permission_mode)
                .or_else(|| initial.first().and_then(|(turn, _)| turn.permission_mode));
        }
        let (commands, inbox) = mpsc::channel();
        shared
            .admission
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .queued = initial.len();
        for (turn, id) in initial {
            let source = source.take().unwrap_or(TurnSource::User);
            commands
                .send(Command::Turn(turn, source, id))
                .map_err(|e| e.to_string())?;
        }
        let worker = Arc::clone(&shared);
        let task_id = spec.task_id.clone();
        let (asked, task) = (Arc::clone(&harness), spec.task_id.clone());
        if goal.is_some() {
            shared.unless_opened(move |error| {
                let error = error.unwrap_or("the session closed first");
                if let Err(error) = asked.goal_unopened(&task, error) {
                    eprintln!("[orcharness] goal of {task}: {error}");
                }
            });
        } else if identity.is_some_and(|identity| identity.decision.is_some()) {
            // Closed in order before its turn, the decision stays: it goes with the next
            // opening, like a message.
            shared.unless_opened(move |error| {
                let Some(error) = error else { return };
                if let Err(error) = asked.withdraw_decision(&task, error) {
                    eprintln!("[orcharness] decision on {task}: {error}");
                }
            });
        }
        let thread = std::thread::Builder::new()
            .name(format!("orcharness-task-{}", spec.task_id))
            .spawn(move || {
                guarded(&worker, || run(&harness, &worker, spec, inbox, None));
                keep_start_failure(&harness, &worker, &task_id);
            })
            .map_err(|e| format!("task not started: {e}"))?;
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
        let prepared = prepared.ok_or("session without a first message")?;
        if spec.origin != Origin::New {
            return Err("only a new task is prepared in advance".into());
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
            .name(format!("orcharness-task-{}", spec.task_id))
            .spawn(move || {
                guarded(&worker, || run(&harness, &worker, spec, inbox, Some(warm)));
                keep_start_failure(&harness, &worker, &task_id);
                // Over without ever being used: nothing of it is kept.
                if worker.unclaimed() {
                    unused();
                }
            })
            .map_err(|e| format!("task not started: {e}"))?;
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

    /// Clones the latest published state of the session.
    pub fn view(&self) -> TaskView {
        self.shared.view().clone()
    }

    pub(crate) fn ephemeral(&self) -> bool {
        self.admission().ephemeral
    }

    pub(crate) fn code_mode(&self) -> bool {
        self.admission().code_mode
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
    pub(crate) fn first_turn(
        &self,
        turn: Turn,
        goal: Option<GoalSpec>,
        keyed: bool,
    ) -> Result<TaskView, Turn> {
        let mut admission = self.admission();
        let mut view = self.shared.view();
        if !admission.prepared
            || admission.closing
            || matches!(view.state, TaskState::Failed | TaskState::Closed)
        {
            return Err(turn);
        }
        if let Err(mpsc::SendError(command)) =
            self.commands
                .send(Command::Turn(turn, TurnSource::first(goal, keyed), None))
        {
            return match command {
                Command::Turn(turn, ..) => Err(turn),
                _ => unreachable!("the command sent is the turn"),
            };
        }
        admission.prepared = false;
        admission.queued += 1;
        if view.state == TaskState::Idle {
            view.state = TaskState::Running;
            view.error = None;
        }
        Ok(view.clone())
    }

    /// The MCP servers the first message of a prepared session names off (`mcpDisabled`
    /// of `harness_start`), sent just ahead of [`Self::first_turn`]: the thread turns them
    /// off before it takes that message. A session gone meanwhile refuses the message too.
    pub(crate) fn mcp_turn_off(&self, servers: Vec<String>) {
        let _ = self.commands.send(Command::McpTurnOff(servers));
    }

    /// Human and automatic turns share this admission lock. A human turn is refused
    /// while the task runs, keyed or not: the client holds it until the turn ends. A
    /// keyed one is journaled in the durable queue once admitted, and its repeat is
    /// answered as admitted, even during the turn it started.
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

    pub(crate) fn decide_plan(
        &self,
        call: &orcharness_rpc::session::ProposedPlanDecisionCall,
        mode: PermissionMode,
    ) -> Result<(), String> {
        let mut admission = self.admission();
        let queue = self.queue.as_ref().ok_or("durable queue unavailable")?;
        let identity = crate::decisions::of_plan(&queue.harness, call)?;
        if queue.lookup(&call.task_id, &identity)?.is_some() {
            return Ok(());
        }
        let turn = crate::decisions::plan_turn(&queue.harness, call, mode)?;
        self.admit(&mut admission, turn, false, Some(&identity))
            .map(drop)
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
        if admission.ephemeral {
            return Err("an ephemeral session runs only its first turn".into());
        }
        if let Some(identity) = identity {
            let queue = self.queue.as_ref().ok_or("durable queue unavailable")?;
            if queue.lookup(&view.task_id, identity)?.is_some() {
                return Ok(false);
            }
        }
        if admission.closing || matches!(view.state, TaskState::Failed | TaskState::Closed) {
            return Err("the task is over".into());
        }
        if admission.between_turns {
            return if mail {
                Ok(false)
            } else {
                Err("an operation is running between turns".into())
            };
        }
        if mail {
            if !admission.job_wakes || admission.mail_queued || view.state != TaskState::Idle {
                return Ok(false);
            }
        } else if view.state != TaskState::Idle {
            return Err("the task is already working".into());
        }
        let id = match identity.filter(|_| !mail) {
            Some(identity) => {
                let queue = self.queue.as_ref().ok_or("durable queue unavailable")?;
                let (id, created) = queue.accept_keyed(&view.task_id, &turn, identity, None)?;
                if !created {
                    return Ok(false);
                }
                Some(id)
            }
            None => {
                if let Some(queue) = self.queue.as_ref().filter(|_| !mail) {
                    queue
                        .harness
                        .expire_turn_redo(&view.task_id)
                        .map_err(|e| e.to_string())?;
                }
                None
            }
        };
        let source = if mail {
            TurnSource::Mail
        } else {
            TurnSource::User
        };
        self.commands
            .send(Command::Turn(turn, source, id))
            .map_err(|_| "the task is over".to_string())?;
        admission.queued += 1;
        admission.mail_queued |= mail;
        view.state = TaskState::Running;
        view.error = None;
        Ok(true)
    }

    /// Sets or resumes the goal of the open session: `journal` records it, then the thread
    /// asks the goal loop between two turns. Refused once closing, with nothing journaled:
    /// no turn would follow.
    pub(crate) fn start_goal<T>(
        &self,
        journal: impl FnOnce() -> Result<T, String>,
    ) -> Result<T, String> {
        let admission = self.admission();
        if admission.closing {
            return Err("the session is closing: try again in a moment".into());
        }
        let started = journal()?;
        let _ = self.commands.send(Command::Goal);
        Ok(started)
    }

    /// Stops the running cell and sub-agents, if any. The engine's turn itself goes on,
    /// knowing the user interrupted: it starts no worker and waits for none any more.
    pub fn interrupt(&self) -> bool {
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

    pub(crate) fn stop_and_interrupt(&self, reason: &str) -> bool {
        // The stopped turn can finish as soon as its control sees the reason.
        // Keep take_turn from starting another cell until the interrupt is sent.
        let _admission = self.admission();
        let stopped = self.stop_admitted_turn(reason);
        self.interrupt() || stopped
    }

    /// Keep the next turn out until both the interruption and this turn's card
    /// dismissals are complete. An untargeted interrupt is never a fallback.
    pub(crate) fn stop_matching_turn(
        &self,
        call: &orcharness_rpc::session::StopTurn,
        approver: &Arc<crate::approver::UiApprover>,
        cause: crate::sessions::TargetedStop,
    ) -> bool {
        let mut admission = self.admission();
        let stopped = self.turn_control().as_ref().is_some_and(|control| {
            control.stop_started_turn(
                call.expected_turn,
                call.expected_started_seq,
                cause.reason(),
            )
        });
        if !stopped {
            return false;
        }
        admission.stopping = Some(approver.deny_turn(&call.task_id, call.expected_turn, cause));
        self.interrupt();
        true
    }

    pub(crate) fn steering(&self) -> Option<orcharness_kernel_core::harness::Steering> {
        self.turn_control()
            .as_ref()
            .map(|control| control.steering())
    }

    pub(crate) fn turn_control(
        &self,
    ) -> MutexGuard<'_, Option<orcharness_kernel_core::harness::TurnControl>> {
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

    /// Deletion also cancels a first turn queued before its control was installed,
    /// even on sessions without automatic wakes.
    pub(crate) fn close_for_deletion(&self) {
        self.admission().closing = true;
        self.stop_turn("its session was deleted");
        self.interrupt();
        let _ = self.commands.send(Command::Close);
    }

    /// Requests orderly close on the task thread and blocks later automatic wakes.
    pub fn close(&self) {
        let mut admission = self
            .shared
            .admission
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        // A wake already queued must not run a turn ahead of the close.
        if admission.job_wakes || admission.ephemeral {
            admission.closing = true;
        }
        drop(admission);
        let _ = self.commands.send(Command::Close);
    }

    /// Brings the folder back to `checkpoint` once the thread picks it up, between two
    /// turns. The answer comes on the receiver; a thread that ended drops it unanswered.
    pub fn restore(&self, checkpoint: &str) -> Result<Receiver<Restored>, String> {
        let (answer, answered) = mpsc::channel();
        self.commands
            .send(Command::Restore(checkpoint.to_owned(), answer))
            .map_err(|_| "the task is over".to_string())?;
        Ok(answered)
    }

    pub(crate) fn edit_turn(
        &self,
        redo: bool,
    ) -> Result<Receiver<Result<TurnEdit, String>>, String> {
        self.between_turns(|answer| Command::EditTurn(redo, answer))
    }

    /// Takes back or puts back the turn the client names, between two turns.
    pub(crate) fn change_turn(
        &self,
        asked: TurnChange,
    ) -> Result<Receiver<Result<TurnHistoryOutcome, String>>, String> {
        self.between_turns(|answer| Command::ChangeTurn(asked, answer))
    }

    pub(crate) fn compact(&self) -> Result<Receiver<Result<(), String>>, String> {
        self.between_turns(Command::Compact)
    }

    /// The prompts of the task's MCP servers, read by its thread between two turns, on
    /// the task's own connections. A Stop or a close raised once it is accepted (here)
    /// ends it, even before the thread takes it.
    pub(crate) fn mcp_prompts(
        &self,
    ) -> Result<Receiver<Result<Vec<orcharness_kernel_core::harness::McpPromptView>, String>>, String>
    {
        let since = self.accepted_interruptions();
        self.between_turns(|answer| Command::McpPrompts(since, answer))
    }

    /// One prompt's text, as [`Self::mcp_prompts`] reads.
    pub(crate) fn mcp_prompt(
        &self,
        ask: McpPromptAsk,
    ) -> Result<Receiver<Result<String, String>>, String> {
        let since = self.accepted_interruptions();
        self.between_turns(|answer| Command::McpPrompt(since, ask, answer))
    }

    /// Connects the MCP server `server` now, on the task's own hub, as
    /// [`Self::mcp_prompts`] reads: refused while a turn runs.
    pub(crate) fn mcp_connect(
        &self,
        server: String,
    ) -> Result<Receiver<Result<orcharness_kernel_core::mcp::Status, String>>, String> {
        let since = self.accepted_interruptions();
        self.between_turns(|answer| Command::McpConnect(since, server, answer))
    }

    /// The task's interruptions as a request is accepted; `None` before its thread shared
    /// its control, which then reads them as it takes the request.
    fn accepted_interruptions(&self) -> Option<u64> {
        self.turn_control()
            .as_ref()
            .map(orcharness_kernel_core::harness::TurnControl::interruptions)
    }

    pub(crate) fn user_shell(
        &self,
        command: String,
    ) -> Result<Receiver<Result<orcharness_kernel_core::harness::UserShellResult, String>>, String>
    {
        if self.shared.view().isolation != engines::Isolation::Kernel {
            return Err("this session gives no access to the task's kernel".into());
        }
        self.between_turns(|answer| Command::UserShell(command, answer))
    }

    /// Switches the session to another engine once the thread picks it up, between two
    /// turns. Refused while a turn runs or another operation is under way, like any
    /// message. The session stays between turns (no message, mail or wake admitted) until
    /// [`Self::after_switch`], which the caller always calls with the answer.
    pub(crate) fn switch_engine(
        &self,
        switch: EngineSwitch,
    ) -> Result<Receiver<Result<(), String>>, String> {
        let mut admission = self.admission();
        if admission.closing || admission.prepared {
            return Err("the session is not open".into());
        }
        let state = self.shared.view().state;
        if matches!(state, TaskState::Failed | TaskState::Closed) {
            return Err("the task is over".into());
        }
        if state != TaskState::Idle || admission.between_turns {
            return Err(
                "the agent is still working: wait for the end of the turn to switch engines".into(),
            );
        }
        let (answer, answered) = mpsc::channel();
        self.commands
            .send(Command::SwitchEngine(Box::new(switch), answer))
            .map_err(|_| "the task is over".to_string())?;
        admission.between_turns = true;
        Ok(answered)
    }

    /// The thread answered a switch: the session takes turns again and, when the switch
    /// went through, `turn` is admitted in the same critical section, so no other message
    /// runs on the new engine first. On a failed switch nothing is admitted: the caller
    /// keeps its message.
    pub(crate) fn after_switch(
        &self,
        switched: Result<(), String>,
        turn: Turn,
        identity: Option<&crate::attachments::RequestIdentity>,
    ) -> Result<(), String> {
        let mut admission = self.admission();
        admission.between_turns = false;
        switched?;
        self.admit(&mut admission, turn, false, identity).map(drop)
    }

    fn between_turns<T>(
        &self,
        command: impl FnOnce(Sender<Result<T, String>>) -> Command,
    ) -> Result<Receiver<Result<T, String>>, String> {
        let mut admission = self.admission();
        if admission.closing || admission.prepared {
            return Err("the session is not open".into());
        }
        if self.shared.view().state != TaskState::Idle || admission.between_turns {
            return Err("the agent is still working: wait for the end of the turn".into());
        }
        let (answer, answered) = mpsc::channel();
        self.commands
            .send(command(answer))
            .map_err(|_| "the task is over".to_string())?;
        admission.between_turns = true;
        Ok(answered)
    }

    /// Replays the change on the project's current commit once the thread picks it up,
    /// between two turns, as [`Self::restore`] does.
    pub fn rebase(&self, with_conflicts: bool) -> Result<Receiver<Rebase>, String> {
        let (answer, answered) = mpsc::channel();
        self.commands
            .send(Command::Rebase(with_conflicts, answer))
            .map_err(|_| "the task is over".to_string())?;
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
                .map_err(|_| format!("session {}: stop failed", self.view().task_id))?;
        }
        Ok(true)
    }
}

/// What the engine must know beyond its instructions, which speak of cards in a git
/// worktree: who approves what in the selected mode. What holds the kernel comes with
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
        .chain(std::iter::once(mode.engine_note()))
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
        .unwrap_or_else(|| "unknown cause".into());
    eprintln!("[orcharness] task stopped by an internal error: {reason}");
    shared.set(
        TaskState::Failed,
        Some(format!("internal error of the task: {reason}")),
    );
}

/// `session.start_failed`, with why (`error`): the window that was told may be gone when someone
/// looks for it. Secrets are masked as in any event, and a long reason keeps its beginning.
fn keep_start_failure(harness: &Harness, worker: &Shared, task_id: &str) {
    const KEPT: usize = 2_000;
    let error = {
        let view = worker.view();
        if view.state != TaskState::Failed {
            return;
        }
        view.error.clone()
    };
    let payload = match error {
        Some(error) => {
            serde_json::json!({ "error": error.chars().take(KEPT).collect::<String>() })
        }
        None => serde_json::json!({}),
    };
    if let Err(error) = (harness.journal()).append(task_id, None, "session.start_failed", payload) {
        eprintln!("[orcharness] start failure not journaled: {error}");
    }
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
    model: Option<orcharness_kernel_core::engine::ModelChoice>,
    unused_after: std::time::Duration,
}

fn run(
    harness: &Arc<Harness>,
    shared: &Shared,
    mut spec: Spec,
    inbox: Receiver<Command>,
    warm: Option<Warm>,
) {
    let ephemeral = harness.journal().is_ephemeral(&spec.task_id);
    // In a copy too: its history is that of a folder.
    if spec.origin == Origin::New && (spec.placement == Placement::Folder || spec.copy.is_some()) {
        if let Err(error) = workspace::check_size(&spec.repo) {
            return shared.set(TaskState::Failed, Some(error));
        }
    }
    // The account is journaled for an engine with accounts only (Claude): Codex has a
    // single one. The instance always, beside it.
    let identity = Identity {
        account: spec.journaled_account(),
        instance: Some(spec.instance().to_string()),
        engine: Some(spec.engine.id().to_owned()),
    };
    let mut worker_notes = None;
    let opened = match spec.origin {
        Origin::New if spec.worktree_reader.is_some() => harness
            .create_worktree_reader(
                &spec.repo,
                &spec.task_id,
                identity,
                spec.worktree_reader.take().unwrap(),
            )
            .map(|task| (task, None)),
        Origin::New if spec.offline => harness
            .create_offline_task(
                &spec.repo,
                &spec.task_id,
                identity,
                std::mem::take(&mut spec.extra_directories),
            )
            .map(|task| (task, None)),
        Origin::New if spec.copy.is_some() => harness
            .create_task_in_copy(
                &spec.repo,
                &spec.task_id,
                spec.permission_mode,
                identity,
                spec.system.take(),
                std::mem::take(&mut spec.extra_directories),
            )
            .map(|task| (task, None)),
        Origin::New if !spec.extra_directories.is_empty() => harness
            .create_task_with_directories(
                &spec.repo,
                &spec.task_id,
                spec.placement,
                spec.permission_mode,
                identity,
                std::mem::take(&mut spec.extra_directories),
            )
            .map(|task| (task, None)),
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
            .reopen_task_on(&spec.task_id, Some(spec.engine.id()))
            .map(|reopened| (reopened.task, Some(reopened.recap))),
        // Created for its coordinator: its note goes first, as a recap would, and stays
        // first for an engine started again ([`Launch`]).
        Origin::Worker => match spec.worker.take() {
            Some(worker) => {
                worker_notes = Some(worker.notes);
                Ok((worker.task, None))
            }
            None => return shared.set(TaskState::Failed, Some("worker without a task".into())),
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
    if let Some(import) = spec.import.take() {
        if let Err(error) = import.keep(harness, &spec.task_id) {
            let _ = harness.close_task(task);
            return shared.set(TaskState::Failed, Some(error));
        }
    }
    if spec.code_mode {
        if let Err(error) = task.enable_code_mode() {
            let _ = harness.close_task(task);
            return shared.set(TaskState::Failed, Some(error));
        }
    }
    if let Err(error) = harness.configure_runtime(
        &mut task,
        orcharness_kernel_core::harness::RuntimeOptions::from_flags(&spec.flags),
    ) {
        return shared.set(TaskState::Failed, Some(error.to_string()));
    }
    // Reopened in another mode than the journal's: a mode change, journaled before the engine
    // starts, so that it starts from the recap with that mode's notes, never in a session
    // whose instructions name the old mode.
    if let Some(mode) = spec.reopen_mode.filter(|mode| *mode != task.mode()) {
        if let Err(error) = harness.set_mode(&mut task, mode) {
            let _ = harness.close_task(task);
            return shared.set(
                state_after_engine_failure(spec.origin),
                Some(error.to_string()),
            );
        }
    }
    *shared.interrupter.lock().unwrap_or_else(|p| p.into_inner()) = Some(task.interrupter());
    // A sub-agent's kernel is read-only, which an SSH host left without sandbox (`host`)
    // cannot enforce: no `delegate` there. With Landlock, as in the Linux app.
    let delegates = !task.is_worktree_reader()
        && !task.is_offline()
        && orcharness_kernel_sandbox::host_reason().is_none();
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
    if let Err(error) = harness.record_workers_enabled(&spec.task_id, workers) {
        let _ = harness.close_task(task);
        return shared.set(
            state_after_engine_failure(spec.origin),
            Some(error.to_string()),
        );
    }
    // What the project declares (skills, MCP servers, agents) waits for the user's word,
    // asked by a card: no engine starts before the answer.
    // Then the skills, MCP servers and declared agents, the project's only once trusted:
    // the engine's instructions list the skills and the agents, and say whether
    // `tools` has servers. The agents come last: they keep to the task's skills and
    // servers.
    // Each engine reads the user's own skills and MCP servers of its agent.
    task.set_engine(spec.engine.id());
    let attached = harness
        .settle_trust(&mut task)
        .and_then(|_| harness.load_skills(&mut task))
        .and_then(|()| harness.attach_mcp(&mut task))
        // Before the engine starts, which lists the native tools of the servers still on.
        .and_then(|mcp| {
            harness
                .mcp_turn_off(&mut task, &spec.mcp_disabled)
                .map(|_| mcp)
        })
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
        && !orcharness_kernel_core::harness::RuntimeOptions::from_flags(&spec.flags).context;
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
            if let Err(error) = engine.prepare_model(choice) {
                eprintln!(
                    "[orcharness] model of {} not applied in advance: {error}",
                    task.id
                );
            }
        }
        if ahead {
            engine.warm(harness, &task);
        }
        if let Err(error) =
            harness
                .journal()
                .append(&task.id, None, "session.prepared", serde_json::json!({}))
        {
            eprintln!("[orcharness] preparation not journaled: {error}");
        }
        shared.prepared_ready();
        warm.unused_after
    });
    // The window closing ends the channel: the task closes like on `Close`.
    let mut admission_error = None;
    let mut one_shot_result = None;
    // The goal loop (`runtime.goal`): the turn its last decision asked for, and how long to
    // wait before asking again (`Some(None)`: until no background command runs).
    let mut goal_prompt: Option<String> = None;
    let mut goal_wait: Option<Option<std::time::Instant>> = None;
    if let Some(attended) = shared.take_goal() {
        // Opened for it: the user asked just now. The messages recovered ahead of it go
        // first, and the loop asks for the goal after each.
        task.set_attended(attended);
        if !shared.turns_queued() {
            goal_step(harness, &mut task, &mut goal_prompt, &mut goal_wait);
            if goal_prompt.is_none() {
                shared.set(TaskState::Idle, None);
            }
        }
    } else if spec.origin == Origin::Reopen {
        // Never spends by itself when a session is opened again: the user resumes it.
        if let Err(error) = harness.goal_reopened(&task.id) {
            eprintln!("[orcharness] goal of {}: {error}", task.id);
        }
    }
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
                        goal_prompt = Some(prompt);
                        continue;
                    }
                    Ok(Command::Turn(Turn::goal(prompt), TurnSource::Goal, None))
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
        let (mut turn, source, admission_id) = match command {
            Ok(Command::Turn(turn, source, id)) => (turn, source, id),
            Ok(Command::Fresh(request, answer)) => {
                let queue = queue::Queue {
                    harness: Arc::clone(harness),
                    dir: spec.data_dir.clone(),
                };
                let accepted = request.admit_open(&queue, shared, &task, &engine);
                let _ = answer.send(accepted.as_ref().map(|_| ()).map_err(Clone::clone));
                let Ok(Some(id)) = accepted else { continue };
                // Admission is durable. A failure from now on may never make the
                // previous native session or its summary available again.
                engine.end_conversation();
                task.begin_fresh_context(id.clone());
                (request.turn, TurnSource::User, Some(id))
            }
            // Between two turns, here or nowhere: the task is this thread's. The kernel
            // stops, and the engine reads why with its next message.
            Ok(Command::Restore(checkpoint, answer)) => {
                let restored = harness
                    .restore_checkpoint(&mut task, &checkpoint)
                    .map_err(|e| e.to_string());
                // The engine's conversation holds turns whose files are gone.
                if restored.is_ok() {
                    engine.end_conversation();
                }
                let _ = answer.send(restored);
                continue;
            }
            Ok(Command::EditTurn(redo, answer)) => {
                let edited = if engine.execution_confirmed_stopped() {
                    harness
                        .edit_turn(&mut task, redo)
                        .map_err(|e| e.to_string())
                } else {
                    Err("the engine did not confirm that its tools stopped".into())
                };
                if edited.is_ok() {
                    engine.end_conversation();
                    goal_wait = None;
                    goal_prompt = None;
                    task.clear_goal_turn();
                }
                shared
                    .admission
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .between_turns = false;
                let _ = answer.send(edited);
                continue;
            }
            Ok(Command::ChangeTurn(asked, answer)) => {
                let changed = if engine.execution_confirmed_stopped() {
                    harness
                        .change_turn(&mut task, &asked)
                        .map_err(|e| e.to_string())
                } else {
                    Ok(crate::turn_history::refused(
                        TurnHistoryRefusal::EngineNotStopped,
                        "the engine did not confirm that its tools stopped".into(),
                    ))
                };
                if matches!(changed, Ok(TurnHistoryOutcome::Done(_))) {
                    engine.end_conversation();
                    goal_wait = None;
                    goal_prompt = None;
                    task.clear_goal_turn();
                }
                shared
                    .admission
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .between_turns = false;
                let _ = answer.send(changed);
                continue;
            }
            Ok(Command::UserShell(command, answer)) => {
                shared.set(TaskState::Running, None);
                let result = if engine.execution_confirmed_stopped() {
                    harness
                        .user_shell(&mut task, &command)
                        .map_err(|error| error.to_string())
                } else {
                    Err("the engine did not confirm that its tools stopped".into())
                };
                shared
                    .admission
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .between_turns = false;
                shared.end_turn(None);
                let _ = answer.send(result);
                continue;
            }
            Ok(Command::Compact(answer)) => {
                shared.set(TaskState::Running, None);
                task.agents_stop().store(false, Ordering::SeqCst);
                let result = engine.compact(harness, &mut task);
                shared
                    .admission
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .between_turns = false;
                shared.end_turn(None);
                let _ = answer.send(result);
                continue;
            }
            Ok(Command::McpPrompts(since, answer)) => {
                let listed = harness
                    .mcp_prompts(&mut task, since)
                    .map_err(|e| e.to_string());
                shared
                    .admission
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .between_turns = false;
                let _ = answer.send(listed);
                continue;
            }
            Ok(Command::McpPrompt(since, ask, answer)) => {
                let text = harness
                    .mcp_prompt(&mut task, since, &ask.server, &ask.name, ask.arguments)
                    .map_err(|e| e.to_string());
                shared
                    .admission
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .between_turns = false;
                let _ = answer.send(text);
                continue;
            }
            Ok(Command::McpConnect(since, server, answer)) => {
                let status = harness
                    .mcp_connect_now(&mut task, since, &server)
                    .map_err(|e| e.to_string());
                shared
                    .admission
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .between_turns = false;
                let _ = answer.send(status);
                continue;
            }
            // Ahead of a prepared session's first message: its engine started with the
            // native tools of every server, so it starts again without those turned off.
            Ok(Command::McpTurnOff(servers)) => {
                let restarted = harness
                    .mcp_turn_off(&mut task, &servers)
                    .map_err(|e| e.to_string())
                    .and_then(|native| match native {
                        true => engine.start_over(harness, &mut task),
                        false => Ok(()),
                    });
                if let Err(error) = restarted {
                    eprintln!("[orcharness] MCP servers of {}: {error}", task.id);
                }
                continue;
            }
            Ok(Command::Rebase(with_conflicts, answer)) => {
                let rebased = harness
                    .rebase_checkpoint(&mut task, with_conflicts)
                    .map_err(|e| e.to_string());
                // The files its conversation worked on moved under it.
                if rebased.is_ok() {
                    engine.end_conversation();
                }
                let _ = answer.send(rebased);
                continue;
            }
            Ok(Command::Goal) => {
                goal_wait = None;
                goal_step(harness, &mut task, &mut goal_prompt, &mut goal_wait);
                continue;
            }
            // `between_turns` stays set: the host frees it and admits the message at once.
            Ok(Command::SwitchEngine(switch, answer)) => {
                shared.set(TaskState::Starting, None);
                let switched = switch_engine(
                    harness,
                    shared,
                    &mut task,
                    &mut engine,
                    (&spec.data_dir, &spec.flags),
                    *switch,
                );
                shared.set(TaskState::Idle, None);
                let _ = answer.send(switched);
                continue;
            }
            Ok(Command::Close) | Err(_) => break,
        };
        let (source, initial_goal, keyed_start) = match source {
            TurnSource::Start { goal, keyed } => (TurnSource::User, goal.map(|g| *g), keyed),
            source => (source, None, false),
        };
        if !shared.take_turn(harness, &task.id, source == TurnSource::Mail) {
            continue;
        }
        // The user's stop (`harness_stop`) holds from here to the turn's end, its
        // preparation included, and for this turn alone.
        let admitted = task.turn_control().admit();
        // A claimed preparation and a cold start have the same boundary. Never
        // run the command if its receipt cannot distinguish it from a later send.
        if keyed_start {
            if let Err(error) = harness.journal().append(
                &task.id,
                None,
                "session.start_admitted",
                serde_json::json!({}),
            ) {
                admission_error = Some(error.to_string());
                break;
            }
        }
        // Who answers this turn's cards, as its client says; a turn the harness starts by
        // itself (mail, goal) keeps the last message's.
        if source == TurnSource::User {
            task.set_attended(turn.attended);
            task.set_auto_title(
                session_flags(spec.flags.clone(), Some(&turn))
                    .on(orcharness_kernel_core::flags::Flag::SessionAutoTitle),
            );
        }
        let mode = turn.permission_mode.unwrap_or_else(|| task.mode());
        let moved = turn
            .check_output_schema(shared.view().engine, mode, harness.goal_enabled())
            .and_then(|()| match turn.permission_mode.take() {
                Some(mode) => harness.set_mode(&mut task, mode).map_err(|e| e.to_string()),
                None => Ok(()),
            });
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
        let configured = settled
            .and_then(|()| review::configure(harness, &task, &mut turn))
            .and_then(|()| engine.ready(harness, &mut task).map(drop));
        // `/goal …` (`runtime.goal`): the goal's first turn replaces this one; a control
        // runs none.
        let run =
            configured.and_then(|()| goal_message(harness, &mut task, &mut turn, initial_goal));
        if let (Ok(false), Some(id)) = (&run, admission_id.as_deref()) {
            // Settled without a turn: never replayed from the durable queue.
            if let Err(error) =
                harness.fail_queued_turn(&task.id, id, "/goal command applied without a turn")
            {
                admission_error = Some(error.to_string());
                break;
            }
        }
        // The journal already holds failures after the turn started; the task stays usable.
        let error = match run {
            Ok(false) => None,
            Ok(true) => engine
                .run_turn(
                    harness,
                    &mut task,
                    turn,
                    admission_id.as_deref(),
                    source != TurnSource::User,
                )
                .err()
                .map(|error| engine.failed_turn(harness, &task, error)),
            Err(error) => Some(error),
        };
        // The turn is over: a stop from now on finds none, and the goal loop below is not cut.
        drop(admitted);
        shared
            .admission
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .stopping = None;
        if ephemeral {
            one_shot_result = Some(error);
            break;
        }
        // A decision whose turn could not start leaves the session as it was: its plan or its
        // question waits for the operator again.
        if let (Some(id), Some(_)) = (admission_id.as_deref(), &error) {
            let back = harness
                .undecided_mode(&task.id, id)
                .and_then(|mode| mode.map_or(Ok(()), |mode| harness.set_mode(&mut task, mode)));
            if let Err(error) = back {
                eprintln!("[orcharness] mode of {} not put back: {error}", task.id);
            }
        }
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
        // Its dispatch or failure is journaled: its staged bytes are no longer needed.
        if let Some(id) = admission_id.as_deref() {
            queue::release(&spec.data_dir, &task.id, id);
        }
        let failed = error.is_some();
        // A goal turn that could not start pauses its goal: `goal_step` below would
        // otherwise ask for the same turn again, failing at the same place.
        if let Some(error) = &error {
            if let Err(journal) = harness.goal_turn_unstarted(&mut task, error) {
                eprintln!("[orcharness] goal of {}: {journal}", task.id);
            }
        }
        // The turn number advances before its checkpoint. On failure only
        // turn.started proves dispatch was possible. Seal a command that ran no
        // turn before going idle, taking mail or asking the goal loop again.
        if keyed_start && (task.turn() == 0 || failed) {
            let journal = harness.journal();
            let sealed = journal.first_run(&task.id).and_then(|first| {
                if first.turn_started {
                    return Ok(());
                }
                journal
                    .append(
                        &task.id,
                        None,
                        "session.start_no_turn",
                        serde_json::json!({}),
                    )
                    .map(drop)
            });
            if let Err(journal) = sealed {
                admission_error = Some(match error {
                    Some(error) => format!("{error} ; {journal}"),
                    None => journal.to_string(),
                });
                break;
            }
        }
        shared.end_turn(error);
        if let Some(postman) = &spec.postman {
            postman.turn_ended(&task.id, failed);
        }
        goal_step(harness, &mut task, &mut goal_prompt, &mut goal_wait);
    }
    drop(engine);
    let error = harness.close_task(task).err().map(|e| e.to_string());
    let error = admission_error.or(error);
    *shared.interrupter.lock().unwrap_or_else(|p| p.into_inner()) = None;
    if let Some(result) = one_shot_result {
        // The usual terminal turn status lets the caller read the result, even though
        // the engine and kernel have already stopped. Close discards the in-memory view.
        shared.end_turn(result.or(error));
        return;
    }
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

fn switch_extra(
    from: EngineChoice,
    instance: &InstanceId,
    after_turn: u32,
    recap: &str,
) -> serde_json::Value {
    serde_json::json!({
        "from":from.id(), "fromInstance":instance.as_str(),
        "inSession":true,"portable":true,"afterTurn":after_turn,"recap":recap,
    })
}

/// Switches the open session to `switch.engine` between two turns (`harness_send` with
/// `engine`): the task, its kernel, worktree, cards, budget and transcript stay, only the
/// engine changes. The change is journaled first (`task.engine_changed` with `inSession`,
/// `afterTurn` and the `recap` the new engine reads), so a daemon that stops during the
/// switch reopens the task on the new engine. The task then reads the skills, MCP servers
/// and declared agents of the new engine's agent, and the new engine starts from the
/// recap ([`LiveEngine::switch`]). Should it fail, all of that goes back to the old engine,
/// which never stopped, and a change the other way (`reverted`, with the error) says so.
fn switch_engine(
    harness: &Harness,
    shared: &Shared,
    task: &mut Task,
    engine: &mut LiveEngine,
    (data_dir, flags): (&std::path::Path, &Flags),
    switch: EngineSwitch,
) -> Result<(), String> {
    let (from, from_bound) = {
        let (from, bound) = engine.running();
        (from, bound.clone())
    };
    let to = switch.engine;
    if from == to && from_bound.id == switch.bound.id {
        return Ok(());
    }
    // Before the journal names another engine: the conversation would end there.
    let instance = switch.bound.id.as_str();
    crate::native_import::stays(harness, &task.id, to.id(), Some(instance))?;
    if engine.has_workers() {
        return Err(
            "this session has workers: close it, then resume it on the other engine".into(),
        );
    }
    if [from, to]
        .iter()
        .any(|e| e.isolation() == engines::Isolation::Native)
    {
        return Err(format!(
            "switching engines during a session does not support a native agent \
             ({} → {}): close the session, then resume it on the other engine",
            from.name(),
            to.name()
        ));
    }
    let events = harness
        .journal()
        .task_events(&task.id)
        .map_err(|e| e.to_string())?;
    let saved = crate::engine_restart::journaled_model(&events, to.id())?;
    let model = switch
        .model
        .as_ref()
        .or(saved.as_ref())
        .and_then(|choice| choice.model.as_deref());
    let budget = crate::model_catalog::handoff_budget(
        data_dir,
        &switch.bound.entry,
        model,
        switch.prompt_bytes,
    );
    let recap = harness
        .engine_handoff(
            &events,
            from.name(),
            to.name(),
            budget,
            Some((task, engine.current())),
        )
        .map_err(|error| error.to_string())?;
    harness
        .record_engine_change_with(
            &task.id,
            to.id(),
            switch.bound.account.as_str(),
            switch.bound.id.as_str(),
            journaled_alias,
            Some(switch_extra(from, &from_bound.id, task.turn(), &recap)),
        )
        .map_err(|e| e.to_string())?;
    // The new engine reads its own agent's user skills, MCP servers and rules.
    let attach = |task: &mut Task, id: &str| {
        task.set_engine(id);
        harness
            .load_skills(task)
            .and_then(|()| harness.attach_mcp(task))
            .and_then(|_| harness.load_agents(task))
            .map_err(|e| e.to_string())
    };
    let switched = attach(task, to.id()).and_then(|()| {
        engine.switch(
            harness,
            task,
            to,
            switch.bound.clone(),
            recap,
            switch.model.as_ref(),
        )
    });
    let error = match switched {
        Ok(()) => {
            // Its sub-agents run on the new engine, with its instance's identity.
            if orcharness_kernel_sandbox::host_reason().is_none() {
                match switch.bound.identity(data_dir) {
                    Ok((identity, _)) => task.set_agents(Arc::new(engines::Agents::new(
                        data_dir.to_path_buf(),
                        flags.clone(),
                        identity,
                        to,
                    ))),
                    Err(error) => eprintln!(
                        "[orcharness] subagents of {} not reconnected: {error}",
                        task.id
                    ),
                }
            }
            let mut view = shared.view();
            view.engine = to.id();
            view.account = to.has_accounts().then(|| switch.bound.account.to_string());
            view.instance = switch.bound.id.to_string();
            view.isolation = to.isolation();
            return Ok(());
        }
        Err(error) => error,
    };
    if let Err(back) = attach(task, from.id()) {
        eprintln!(
            "[orcharness] {}: configuration of {} not restored: {back}",
            task.id,
            from.name()
        );
    }
    let reverted = harness.record_engine_change_with(
        &task.id,
        from.id(),
        from_bound.account.as_str(),
        from_bound.id.as_str(),
        journaled_alias,
        Some(serde_json::json!({ "inSession": true, "reverted": true, "error": error })),
    );
    let kept = match reverted {
        Ok(_) => format!("the session stays on {}", from.name()),
        Err(journal) => format!(
            "the session stays on {}, but the journal could not record it ({journal}): it \
             still names {}",
            from.name(),
            to.name()
        ),
    };
    Err(format!(
        "{} could not start ({error}): {kept}. Your message was not sent; send it again, \
         or choose another engine.",
        to.name()
    ))
}

/// The turn of `prompt` with the images the user joined to it ([`Engine::attach_images`]):
/// given to the engine first, none too, and taken back when the turn fails, whether it failed
/// before its engine sent them (a stop, a budget, a folder gone) or after.
///
/// [`Engine::attach_images`]: orcharness_kernel_core::engine::Engine::attach_images
pub(crate) fn run_with_images(
    harness: &Harness,
    task: &mut Task,
    engine: &mut dyn orcharness_kernel_core::engine::Engine,
    mut turn: Turn,
    admission_id: Option<&str>,
    automatic: bool,
) -> Result<(), HarnessError> {
    let images = std::mem::take(&mut turn.images);
    let output_schema = turn.output_schema.take().map(|schema| *schema);
    let limits = turn.limits;
    let sounds = turn.sounds();
    let editor_prompt = (!turn.attachments.is_empty()).then(|| turn.consigne.clone());
    let (prompt, files) = turn
        .prepare_prompt(&task.worktree.path)
        .map_err(EngineError)?;
    engine.attach_images(images)?;
    engine.attach_sounds(sounds);
    engine.set_output_schema(output_schema)?;
    let ran = if automatic {
        harness.run_automatic_turn(task, &prompt, engine)
    } else {
        task.with_turn_limits(limits.max_steps, limits.max_cost_usd, |task| {
            harness.run_admitted_turn_with_editor_message(
                task,
                &prompt,
                engine,
                admission_id,
                editor_prompt.as_deref().map(|text| {
                    orcharness_kernel_core::harness::EditorMessage {
                        text,
                        attachments: &files,
                    }
                }),
            )
        })
    }
    .map(drop);
    engine.set_output_schema(None)?;
    if ran.is_err() {
        let _ = engine.attach_images(Vec::new());
        engine.attach_sounds(Vec::new());
    }
    ran
}

/// A message `/goal …` with `runtime.goal` on: `Ok(true)` runs the turn, whose consigne is
/// then the goal's first continuation; `Ok(false)` runs none (a pause, a clear, a goal that
/// waits). Any other message runs as it is.
fn goal_message(
    harness: &Harness,
    task: &mut Task,
    turn: &mut Turn,
    initial_goal: Option<GoalSpec>,
) -> Result<bool, String> {
    use orcharness_kernel_core::harness::{GoalAction, GoalMessage, GoalStep};
    // A structured objective is always a new goal, even when its text is "pause".
    let spec = match initial_goal {
        Some(spec) => Some(spec),
        None if !harness.goal_enabled() => return Ok(true),
        None => match GoalMessage::parse(&turn.consigne) {
            None => return Ok(true),
            Some(GoalMessage::Set(objective)) => Some(GoalSpec {
                objective,
                checks: Vec::new(),
                limits: None,
            }),
            Some(GoalMessage::Control(action)) => {
                harness
                    .control_goal_said(&task.id, action, Some(&turn.consigne))
                    .map_err(|e| e.to_string())?;
                if action != GoalAction::Resume {
                    return Ok(false);
                }
                None
            }
        },
    };
    if let Some(spec) = spec {
        harness
            .set_goal(&task.id, spec)
            .map_err(|e| e.to_string())?;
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
        Ok(orcharness_kernel_core::harness::GoalStep::Continue(next)) => {
            *prompt = Some(next);
            *wait = None;
        }
        Ok(orcharness_kernel_core::harness::GoalStep::Wait(delay)) => {
            *wait = Some(delay.map(|delay| std::time::Instant::now() + delay));
        }
        Ok(orcharness_kernel_core::harness::GoalStep::Idle) => *wait = None,
        Err(error) => eprintln!("[orcharness] goal of {}: {error}", task.id),
    }
}

#[cfg(all(test, feature = "orchestration"))]
mod admission_tests;

#[cfg(test)]
mod tests {
    #[test]
    fn a_live_switch_before_the_first_engine_fact_names_its_running_instance() {
        let dir = tempfile::tempdir().unwrap();
        let host = crate::HarnessHost::open(dir.path().into());
        let harness = &host.ready_ref().unwrap().harness;
        harness
            .journal()
            .append(
                "prepared",
                None,
                "task.created",
                serde_json::json!({"instance":"claude"}),
            )
            .unwrap();
        let extra = super::switch_extra(
            super::EngineChoice::parse("claude").unwrap(),
            &super::InstanceId::parse("claude").unwrap(),
            0,
            "initial context",
        );
        harness
            .record_engine_change_with(
                "prepared",
                "codex",
                "default",
                "codex",
                super::journaled_alias,
                Some(extra),
            )
            .unwrap();
        let events = harness.journal().task_events("prepared").unwrap();
        assert_eq!(events[1].payload["from"], "claude");
        assert_eq!(events[1].payload["fromInstance"], "claude");
        assert_eq!(events[1].payload["inSession"], true);
        assert_eq!(events[1].payload["afterTurn"], 0);
        assert_eq!(events[1].payload["recap"], "initial context");
    }

    /// On native OpenCode a Stop raises no stop of the turn (the interruption alone aborts
    /// its remote turn); on a kernel-isolated session it does.
    #[cfg(all(not(windows), not(feature = "server")))]
    #[test]
    fn a_user_stop_raises_no_turn_stop_on_native_opencode() {
        let dir = tempfile::tempdir().unwrap();
        let mut session = super::Session::reset_fixture(dir.path().into(), "native", None);
        let control = orcharness_kernel_core::harness::TurnControl::default();
        *session.shared.turn_control.lock().unwrap() = Some(control.clone());
        let _admitted = control.admit();
        session.shared.view().isolation = engines::Isolation::Native;
        // What the turn loop and the engine read of a stop: the probe.
        let raised = || control.stop_probe().check().is_err();
        assert!(!session.stop_admitted_turn("stopped"));
        assert!(!raised());
        session.shared.view().isolation = engines::Isolation::Kernel;
        assert!(session.stop_admitted_turn("stopped"));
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

    use super::*;

    #[cfg(all(not(windows), not(feature = "server")))]
    #[test]
    fn ephemeral_close_discards_only_the_memory_journal() {
        use crate::rpc::dispatch;
        use orcharness_kernel_store::journal::Journal;
        use serde_json::json;

        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("data");
        let host = crate::HarnessHost::open(data.clone());
        let ready = host.ready_ref().unwrap();
        let journal = ready.harness.journal();
        let write = |task, kind, payload| {
            let event = journal.append(task, Some(1), kind, payload).unwrap();
            ready.harness.transcripts().append(journal, &event);
        };
        let durable = "desk-ephemeral-test-durable";
        write(
            durable,
            "task.created",
            json!({"engine":"codex","repo":dir.path()}),
        );
        write(
            durable,
            "turn.started",
            json!({"consigne":"keep this prompt"}),
        );
        let disk = Journal::open_query_only(data.join("journal.sqlite3")).unwrap();
        let expected = disk.events_after(0, 100).unwrap();
        let durable_transcript = data.join("transcripts").join(format!("{durable}.jsonl"));
        let transcript = std::fs::read(&durable_transcript).unwrap();

        for (task, state, end) in [
            ("desk-succeeded", TaskState::Idle, "turn.finished"),
            ("desk-failed", TaskState::Failed, "turn.failed"),
            ("desk-cancelled", TaskState::Running, "turn.failed"),
        ] {
            journal.begin_ephemeral(task).unwrap();
            let session = Session::reset_fixture(data.clone(), task, None);
            session.admission().ephemeral = true;
            session.shared.set(state, None);
            host.sessions().unwrap().insert(task.into(), session);
            write(
                task,
                "task.created",
                json!({"engine":"codex","repo":dir.path()}),
            );
            write(
                task,
                "turn.started",
                json!({"consigne":"memory-only marker"}),
            );
            write(task, end, json!({}));
            assert!(disk.task_events(task).unwrap().is_empty());
            assert!(!data
                .join("transcripts")
                .join(format!("{task}.jsonl"))
                .exists());
            assert!(host
                .list_sessions(true)
                .unwrap()
                .iter()
                .all(|row| row.task_id != task));
            assert!(dispatch(
                &host,
                "harness_resume",
                json!({
                    "taskId": task, "consigne": "again", "attachments": []
                })
            )
            .is_err());
            assert!(host.transcript(task).unwrap().iter().any(|entry| {
                serde_json::to_string(entry)
                    .unwrap()
                    .contains("memory-only marker")
            }));
            dispatch(&host, "harness_close", json!({"taskId": task})).unwrap();
            assert!(!journal.is_ephemeral(task));
            assert!(host.transcript(task).unwrap().is_empty());
            assert!(!host.sessions().unwrap().contains_key(task));
        }
        assert_eq!(disk.events_after(0, 100).unwrap(), expected);
        assert_eq!(std::fs::read(durable_transcript).unwrap(), transcript);
    }

    /// The images of a turn that failed before its engine sent them are taken back: the
    /// engine never keeps them for a later turn, whoever calls it next.
    #[test]
    fn images_of_a_turn_that_failed_before_its_engine_are_released() {
        use orcharness_kernel_core::engine::{Engine, EngineError, EngineStep, ToolResult};
        use orcharness_kernel_core::image::ToolImage;
        if orcharness_kernel_sandbox::testing::backend_or_skip().is_none() {
            return;
        }
        struct Recording(Arc<Mutex<Vec<usize>>>);
        impl Engine for Recording {
            fn name(&self) -> &str {
                "recording"
            }
            fn attach_images(&mut self, images: Vec<ToolImage>) -> Result<(), EngineError> {
                self.0.lock().unwrap().push(images.len());
                Ok(())
            }
            fn start_turn(&mut self, _: &str) -> Result<(), EngineError> {
                panic!("a stopped turn reached its engine")
            }
            fn next(&mut self, _: Option<ToolResult>) -> Result<EngineStep, EngineError> {
                Ok(EngineStep::Done)
            }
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
            assert!(std::process::Command::new("git")
                .arg("-C")
                .arg(&repo)
                .args(args)
                .status()
                .unwrap()
                .success());
        }
        let harness = Harness::open(
            orcharness_kernel_core::HarnessConfig::new(dir.path().join("data")),
            Arc::new(orcharness_kernel_core::permissions::StaticApprover(
                orcharness_kernel_core::permissions::Decision::Allow,
            )),
            Arc::new(orcharness_kernel_core::NullSink),
        )
        .unwrap();
        let mut task = harness.create_task(&repo, "desk-img", "HEAD").unwrap();
        // Stopped before it began: the turn fails before its engine is given the message.
        task.turn_control().stop("stopped");
        let calls = Arc::new(Mutex::new(Vec::new()));
        let mut engine = Recording(Arc::clone(&calls));
        let image =
            ToolImage::from_data_url(&crate::attachments::tests::png_url(64, 48), "capture.png")
                .unwrap();
        assert!(run_with_images(
            &harness,
            &mut task,
            &mut engine,
            Turn {
                images: vec![image],
                consigne: "Look".into(),
                ..Turn::mail()
            },
            None,
            false,
        )
        .is_err());
        assert_eq!(*calls.lock().unwrap(), [1, 0]);
        harness.close_task(task).unwrap();
    }

    #[test]
    fn the_engine_hears_of_a_missing_repository_and_of_full_access() {
        let auto = engine_notes(None, false, PermissionMode::Auto).unwrap();
        assert!(auto.contains("without asking"));

        let folder = engine_notes(None, true, PermissionMode::Auto).unwrap();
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
            unopened: Mutex::default(),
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
        if orcharness_kernel_python::find_python().is_none() {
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
            orcharness_kernel_core::HarnessConfig::new(dir.path().join("data")),
            Arc::new(orcharness_kernel_core::permissions::StaticApprover(
                orcharness_kernel_core::permissions::Decision::Allow,
            )),
            Arc::new(orcharness_kernel_core::NullSink),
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
            orcharness_kernel_core::engine::ScriptedEngine::from_cells(&[&format!(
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
            session.stop_turn("the session that started this worker was stopped");
            let _ = harness.run_turn(&mut task, "Write", &mut write("written.txt"));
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

    #[test]
    fn a_failed_start_keeps_why_without_its_secrets_nor_its_length() {
        let dir = tempfile::tempdir().unwrap();
        let host = crate::HarnessHost::open(dir.path().into());
        let harness = &host.ready_ref().unwrap().harness;
        let token = "ghp_abcdefghijklmnopqrstuvwxyz0123456789";
        let said = format!("the engine refused {token}: {}", "é".repeat(5_000));
        for (state, error, kept) in [
            (TaskState::Failed, Some(said), true),
            (TaskState::Failed, None, true),
            (TaskState::Closed, Some("not a failed start".into()), false),
        ] {
            let task = format!("desk-{state:?}-{}", error.is_some()).to_lowercase();
            let (session, _inbox) = session(state);
            session.shared.view().error = error.clone();
            keep_start_failure(harness, &session.shared, &task);
            let event = harness
                .journal()
                .latest_task_kind(&task, "session.start_failed");
            let event = event.unwrap();
            assert_eq!(event.is_some(), kept, "{task}");
            let Some(event) = event else { continue };
            assert_eq!(event.payload["error"].is_string(), error.is_some());
            let why = event.payload["error"].as_str().unwrap_or_default();
            assert!(
                !why.contains(token) && why.chars().count() <= 2_100,
                "{why}"
            );
            assert!(error.is_none() || why.starts_with("the engine refused"));
        }
    }

    #[test]
    fn deletion_blocks_a_queued_first_turn_and_stops_a_native_prompt_for_good() {
        let dir = tempfile::tempdir().unwrap();
        let host = crate::HarnessHost::open(dir.path().into());
        let harness = &host.ready_ref().unwrap().harness;
        let (starting, inbox) = session(TaskState::Starting);
        starting.first_turn(turn("early"), None, false).unwrap();
        starting.close_for_deletion();
        assert!(matches!(inbox.try_recv(), Ok(Command::Turn(..))));
        assert!(!starting.shared.take_turn(harness, "desk-prepared", false));
        assert!(matches!(inbox.try_recv(), Ok(Command::Close)));

        let (running, _inbox) = session(TaskState::Running);
        running.shared.view().isolation = engines::Isolation::Native;
        let control = orcharness_kernel_core::harness::TurnControl::default();
        *running.turn_control() = Some(control.clone());
        let admitted = control.admit();
        running.close_for_deletion();
        assert!(control.stop_probe().check().is_err());
        drop(admitted);
        assert!(control.stop_probe().check().is_err());
    }

    #[test]
    fn scheduled_time_limit_never_overwrites_a_manual_stop_or_carries_to_the_next_turn() {
        use crate::sessions::TargetedStop::{ScheduledTimeLimit, User};
        let control = orcharness_kernel_core::harness::TurnControl::default();
        for (first, second, expected) in [
            (User, ScheduledTimeLimit, "stopped by the user"),
            (ScheduledTimeLimit, User, "scheduled time limit reached"),
        ] {
            let _admitted = control.admit();
            let probe = control.stop_probe();
            assert!(probe.check().is_ok());
            assert!(control.stop_admitted(first.reason()));
            assert!(control.stop_admitted(second.reason()));
            assert!(probe.check().is_err());
            assert_eq!(probe.take_seen().as_deref(), Some(expected));
        }
    }

    #[test]
    fn a_stop_finishes_interrupting_the_old_cell_before_the_next_turn_can_start() {
        let (session, _inbox) = session(TaskState::Running);
        let control = orcharness_kernel_core::harness::TurnControl::default();
        *session.turn_control() = Some(control.clone());
        let admitted = control.admit();
        // Hold the interruption at its first step, after Stop reached the turn loop.
        let hold = session.shared.agents_stop.lock().unwrap();
        std::thread::scope(|scope| {
            let stopping = scope.spawn(|| session.stop_and_interrupt("stopped by the user"));
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
            while control.stop_probe().check().is_ok() {
                assert!(std::time::Instant::now() < deadline);
                std::thread::yield_now();
            }
            drop(admitted);
            let blocked = matches!(
                session.shared.admission.try_lock(),
                Err(std::sync::TryLockError::WouldBlock)
            );
            drop(hold);
            assert!(stopping.join().unwrap());
            assert!(blocked, "the next turn could receive the previous Stop");
        });
        assert!(session.shared.admission.try_lock().is_ok());
        let _next = control.admit();
        assert!(control.stop_probe().check().is_ok());
    }

    /// D3': a session opened for an app runs Claude Code's classifier; one opened by an
    /// unattended turn (`orcli -p`) does not, and an explicit choice holds in both.
    #[test]
    fn an_unattended_first_turn_opens_its_session_with_the_machines_settings() {
        use orcharness_kernel_core::flags::Flag;
        let flag = Flag::ClaudeAutoClassifier;
        let app = Flags::default().attended();
        let mut first = turn("go");
        assert!(session_flags(app.clone(), Some(&first)).on(flag));
        assert!(
            session_flags(app.clone(), None).on(flag),
            "prepared for an app"
        );
        first.unattended = true;
        assert!(!session_flags(app, Some(&first)).on(flag));
        let dir = tempfile::tempdir().unwrap();
        let on = Flags::load(dir.path(), Some("claude.auto_classifier=on"), &[]).unwrap();
        assert!(session_flags(on.attended(), Some(&first)).on(flag));
    }

    fn turn(consigne: &str) -> Turn {
        Turn {
            runtime: None,
            review: None,
            request_review: false,
            unattended: false,
            attended: false,
            output_schema: None,
            limits: Default::default(),
            consigne: consigne.into(),
            attachments: Vec::new(),
            images: Vec::new(),
            model: None,
            permission_mode: None,
        }
    }

    #[test]
    fn the_first_message_claims_a_prepared_session_once() {
        let (session, inbox) = session(TaskState::Idle);
        assert!(session.unclaimed());
        let view = session.first_turn(turn("first"), None, false).unwrap();
        assert_eq!(view.state, TaskState::Running);
        assert!(!session.unclaimed());
        // Queued like the first turn of a new task: no mail, no durable admission.
        match inbox.try_recv() {
            Ok(Command::Turn(queued, TurnSource::User, None)) => {
                assert_eq!(queued.consigne, "first")
            }
            _ => panic!("the first turn is queued for the thread"),
        }
        // Claimed: a second first message gets its turn back, and nothing is queued.
        let back = session.first_turn(turn("second"), None, false).unwrap_err();
        assert_eq!(back.consigne, "second");
        assert!(inbox.try_recv().is_err());
    }

    #[test]
    fn a_first_message_that_comes_during_the_set_up_waits_for_it() {
        let (session, inbox) = session(TaskState::Starting);
        let view = session.first_turn(turn("early"), None, false).unwrap();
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
        let back = session.first_turn(turn("tard"), None, false).unwrap_err();
        assert_eq!(back.consigne, "tard");
        assert!(inbox.try_recv().is_err());
        assert!(session.unclaimed(), "still the host's to remove");
    }

    #[test]
    fn a_prepared_session_that_failed_or_closed_takes_no_message() {
        for state in [TaskState::Failed, TaskState::Closed] {
            let (session, inbox) = session(state);
            assert!(session.first_turn(turn("x"), None, false).is_err());
            assert!(inbox.try_recv().is_err());
        }
        // Its thread gone, the turn comes back too.
        let (session, inbox) = session(TaskState::Idle);
        drop(inbox);
        assert_eq!(
            session
                .first_turn(turn("y"), None, false)
                .unwrap_err()
                .consigne,
            "y"
        );
        assert!(session.unclaimed());
    }
}
