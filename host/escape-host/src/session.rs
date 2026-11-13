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
use escape_core::engine::NO_GIT_NOTE;
use escape_core::flags::Flags;
use escape_core::harness::{CheckpointRestored, Identity, Rebased};
use escape_core::permissions::PermissionMode;
use escape_core::{Harness, Task};
use escape_kernel::Interrupter;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex, MutexGuard};
mod review;

/// What the folder of a task came back to, or why it did not.
pub type Restored = Result<CheckpointRestored, String>;

/// What a rebase on the project's current commit did, or why it did not.
pub type Rebase = Result<Rebased, String>;

enum Command {
    Turn(Turn),
    /// Back to a checkpoint between two turns: the thread owns the task (DEV-ESC-81).
    Restore(String, Sender<Restored>),
    /// Replayed on the project's current commit between two turns (`changes.rebase`).
    Rebase(bool, Sender<Rebase>),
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
    /// Where its workers run, when the window turned them on (mode dev `workers`): the
    /// engine then gets `spawn_task`, `wait` and `result`, unless the task cannot have
    /// any (no worktree, or a worker itself).
    pub workers: Option<Arc<HostWorkers>>,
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

pub use escape_rpc::session::TaskView;

struct Shared {
    view: Mutex<TaskView>,
    interrupter: Mutex<Option<Interrupter>>,
    /// Stops the sub-agents of the task, if any run.
    agents_stop: Mutex<Option<Arc<AtomicBool>>>,
    /// Tells the running turn that the user interrupted, or ends it.
    turn_control: Mutex<Option<escape_core::harness::TurnControl>>,
    hub: Arc<Hub>,
}

impl Shared {
    fn view(&self) -> MutexGuard<'_, TaskView> {
        self.view.lock().unwrap_or_else(|p| p.into_inner())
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
}

impl Session {
    pub fn spawn(
        harness: Arc<Harness>,
        hub: Arc<Hub>,
        mut spec: Spec,
        first: Turn,
    ) -> Result<Self, String> {
        if let Some(options) = &first.runtime {
            spec.flags = spec.flags.with_runtime(options);
        }
        let shared = Arc::new(Shared {
            view: Mutex::new(TaskView {
                task_id: spec.task_id.clone(),
                repo: spec.repo.display().to_string(),
                engine: spec.engine.id(),
                account: spec.journaled_account(),
                instance: spec.instance().to_string(),
                isolation: spec.engine.isolation(),
                state: TaskState::Starting,
                error: None,
            }),
            interrupter: Mutex::default(),
            agents_stop: Mutex::default(),
            turn_control: Mutex::default(),
            hub,
        });
        let (commands, inbox) = mpsc::channel();
        commands
            .send(Command::Turn(first))
            .map_err(|e| e.to_string())?;
        let worker = Arc::clone(&shared);
        std::thread::Builder::new()
            .name(format!("escape-task-{}", spec.task_id))
            .spawn(move || {
                guarded(&worker, || run(&harness, &worker, spec, inbox));
            })
            .map_err(|e| format!("tâche non démarrée : {e}"))?;
        Ok(Self { commands, shared })
    }

    pub fn view(&self) -> TaskView {
        self.shared.view().clone()
    }

    /// One turn at a time: a consigne sent while the task works is refused.
    pub fn send(&self, turn: Turn) -> Result<(), String> {
        {
            let mut view = self.shared.view();
            if view.state != TaskState::Idle {
                return Err(match view.state {
                    TaskState::Failed | TaskState::Closed => "la tâche est terminée".into(),
                    _ => "la tâche travaille déjà".into(),
                });
            }
            // Marked before the thread picks it up, so a second send is refused.
            view.state = TaskState::Running;
            view.error = None;
        }
        self.commands
            .send(Command::Turn(turn))
            .map_err(|_| "la tâche est terminée".to_string())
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

    fn turn_control(&self) -> MutexGuard<'_, Option<escape_core::harness::TurnControl>> {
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

    /// The thread of the task is over: nothing of it runs or writes any more.
    pub fn stopped(&self) -> bool {
        matches!(
            self.shared.view().state,
            TaskState::Closed | TaskState::Failed
        )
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
    eprintln!("[escape] tâche arrêtée par une erreur interne : {reason}");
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

fn run(harness: &Harness, shared: &Shared, mut spec: Spec, inbox: Receiver<Command>) {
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
            .create_task_in_folder_as(&spec.repo, &spec.task_id, spec.permission_mode, identity)
            .map(|task| (task, None)),
        Origin::New => harness
            .create_task_as(
                &spec.repo,
                &spec.task_id,
                "HEAD",
                spec.permission_mode,
                identity,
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
        escape_core::harness::RuntimeOptions::from_flags(&spec.flags),
    ) {
        return shared.set(TaskState::Failed, Some(error.to_string()));
    }
    *shared.interrupter.lock().unwrap_or_else(|p| p.into_inner()) = Some(task.interrupter());
    // A sub-agent's kernel is read-only, which an SSH host left without sandbox (`host`)
    // cannot enforce: no `delegate` there. With Landlock, as in the Linux app.
    let delegates = escape_sandbox::host_reason().is_none();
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
    // `escape.mcp` has servers. The agents come last: they keep to the task's skills and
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
    let mut engine = match LiveEngine::start(harness, &mut task, launch, recap) {
        Ok(engine) => engine,
        Err(error) => {
            let _ = harness.close_task(task);
            return shared.set(state_after_engine_failure(spec.origin), Some(error));
        }
    };
    // The window closing ends the channel: the task closes like on `Close`.
    loop {
        let mut turn = match inbox.recv() {
            Ok(Command::Turn(turn)) => turn,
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
            Ok(Command::Close) | Err(_) => break,
        };
        shared.set(TaskState::Running, None);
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
                Some(choice) => engine.set_model(&choice).map(|()| task.set_model(&choice)),
                None => Ok(()),
            });
        // The journal already holds `turn.failed`; the task stays usable.
        let error = match chosen.and_then(|()| turn.into_prompt(&task.worktree.path)) {
            Ok(prompt) => {
                let ran = engine.ready(harness, &mut task).and_then(|ready| {
                    harness
                        .run_turn(&mut task, &prompt, ready)
                        .map_err(|e| e.to_string())
                });
                ran.err()
                    .map(|error| engine.failed_turn(harness, &task, error))
            }
            Err(error) => Some(error),
        };
        shared.set(TaskState::Idle, error);
    }
    drop(engine);
    let error = harness.close_task(task).err().map(|e| e.to_string());
    *shared.interrupter.lock().unwrap_or_else(|p| p.into_inner()) = None;
    shared.set(TaskState::Closed, error);
}

#[cfg(test)]
mod tests {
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
        };
        guarded(&shared, || panic!("boom"));
        let view = shared.view().clone();
        assert_eq!(view.state, TaskState::Failed);
        assert!(view.error.unwrap().contains("boom"));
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
