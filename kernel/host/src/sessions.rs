//! The life of a task: start, resume, send, interrupt, close, delete.

use crate::attachments::Turn;
use crate::engines::AccountId;
use crate::engines::EngineChoice;
use crate::hub::TaskState;
use crate::providers::{self, InstanceId};
use crate::session::{journaled_alias, EngineSwitch, Origin, Session, Spec, TaskView};
use crate::workers::HostWorkers;
use crate::HarnessHost;
use orcharness_kernel_core::harness::placement as workspace;
use orcharness_kernel_core::harness::Applied;
use orcharness_kernel_core::permissions::PermissionMode;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

/// Serialize the complete pause/resume/stop operation, including interruption.
/// A separate lock from admission avoids recursively acquiring the plan lock.
#[cfg(feature = "orchestration")]
fn plan_control_lock(data: &Path, task_id: &str) -> Result<std::fs::File, String> {
    use sha2::{Digest, Sha256};
    let dir = data.join("plan-control-locks");
    if std::fs::symlink_metadata(&dir).is_ok_and(|m| m.file_type().is_symlink()) {
        return Err("plan command folder replaced by a link".into());
    }
    orcharness_kernel_platform::private_dir(&dir).map_err(|e| e.to_string())?;
    let path = dir.join(format!("{:x}.lock", Sha256::digest(task_id.as_bytes())));
    if std::fs::symlink_metadata(&path).is_ok_and(|m| m.file_type().is_symlink()) {
        return Err("plan command lock replaced by a link".into());
    }
    let mut options = std::fs::OpenOptions::new();
    options.create(true).truncate(false).read(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options.custom_flags(0x0020_0000);
    }
    let file = orcharness_kernel_platform::private_file(&mut options)
        .open(path)
        .map_err(|e| e.to_string())?;
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if file
            .metadata()
            .map_err(|e| e.to_string())?
            .file_attributes()
            & 0x400
            != 0
        {
            return Err("plan command lock replaced by a link".into());
        }
    }
    // A process forked meanwhile (an engine, git) holds a copy of a just released lock's
    // descriptor until its exec closes it: a short bounded wait tells that window from a
    // command really running, which still gets the refusal.
    let deadline = std::time::Instant::now() + Duration::from_millis(250);
    loop {
        match file.try_lock() {
            Ok(()) => return Ok(file),
            Err(_) if std::time::Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(5))
            }
            Err(e) => return Err(format!("a plan command is already running: {e}")),
        }
    }
}

/// Longest wait for a task being deleted to stop. An engine ends its turn only
/// when it answers: past this, the task closes by itself and a retry deletes it.
const STOP_TIMEOUT: Duration = Duration::from_secs(20);

/// Why a turn the user stopped (`harness_stop`) ended, in its `turn.failed` error.
pub const USER_STOP: &str = "stopped by the user";

/// Why a task is held: until it is over, nothing starts, resumes or sends on it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Hold {
    Deletion,
    ReleaseWorktree,
    /// Back to a checkpoint (DEV-ESC-81): its folder is being rewritten.
    Restore,
    Compact,
    UserShell,
    Metadata,
    /// A new task from one of its checkpoints (DEV-ESC-81).
    Fork,
    /// Its change replayed on the project's current commit (`changes.rebase`).
    Rebase,
    /// Applying this task's checkpoint to its project.
    Apply,
    /// Publishing this task's checkpoint while Git and the remote are busy.
    Publish,
    /// Its session goes on with another engine (`harness_send` with `engine`).
    EngineSwitch,
    /// Its MCP servers' prompts are being read (issue #146).
    McpPrompt,
    /// One of its MCP servers is being connected (issue #156).
    McpConnect,
}

impl Hold {
    pub(crate) fn refusal(self, task_id: &str) -> String {
        match self {
            Self::Deletion => format!("task {task_id} is being deleted"),
            Self::ReleaseWorktree => format!("task {task_id} is releasing its worktree"),
            Self::Restore => {
                format!("task {task_id} is going back to a checkpoint: try again in a moment")
            }
            Self::Metadata => format!("task {task_id} is updating its details"),
            Self::Compact => format!("task {task_id} is compacting its context"),
            Self::UserShell => format!("a command is running in task {task_id}"),
            Self::Fork => {
                format!("task {task_id} is being forked: try again in a moment")
            }
            Self::Rebase => format!(
                "task {task_id} is being replayed on the project's current commit: try again in a moment"
            ),
            Self::Apply => format!(
                "task {task_id} is being applied to the project: try again in a moment"
            ),
            Self::Publish => format!(
                "task {task_id} is being published: try again in a moment"
            ),
            Self::EngineSwitch => {
                format!("task {task_id} is switching engines: try again in a moment")
            }
            Self::McpPrompt => {
                format!("task {task_id} is reading an MCP prompt: try again in a moment")
            }
            Self::McpConnect => {
                format!("task {task_id} is connecting an MCP server: try again in a moment")
            }
        }
    }
}

/// Holds a task, and frees it however the operation ends.
pub(crate) struct Held<'a> {
    tasks: &'a Mutex<HashMap<String, Hold>>,
    task_id: &'a str,
    postman: &'a Arc<crate::mail::Postman>,
}

impl Drop for Held<'_> {
    fn drop(&mut self) {
        let mut tasks = self.tasks.lock().unwrap_or_else(|p| p.into_inner());
        tasks.remove(self.task_id);
        drop(tasks);
        self.postman.notify(self.task_id);
    }
}

impl HarnessHost {
    #[cfg(feature = "orchestration")]
    /// Lists sessions belonging to this orchestration worker source, including retained tasks.
    pub fn worker_sessions(
        &self,
        task_id: &str,
    ) -> Result<orcharness_rpc::session::WorkerSessions, String> {
        use orcharness_kernel_core::harness::{worker_status, WorkerSource, WorkerStep};
        use orcharness_rpc::session::{WorkerSession, WorkerSessions};

        let ready = self.ready_ref()?;
        let harness = &ready.harness;
        let events = harness
            .journal()
            .task_events(task_id)
            .map_err(|error| error.to_string())?;
        if !events.iter().any(|event| event.kind == "task.created") {
            return Err("The coordinator is missing from the journal".into());
        }
        let plan = events
            .iter()
            .any(|event| event.kind == "plan.declared")
            .then(|| self.plan_state(task_id))
            .transpose()?;
        let records = harness
            .workers_of(task_id)
            .map_err(|error| error.to_string())?;
        let source = self.host_workers(None)?;
        let questions = ready.approver.waiting_questions();
        let mut workers = Vec::with_capacity(records.len());
        for record in records {
            let events = harness
                .journal()
                .task_events(&record.task)
                .map_err(|error| error.to_string())?;
            let status = worker_status(&record, &events, &source.state(&record.task));
            let latest_turn = events.iter().rev().find(|event| {
                matches!(
                    event.kind.as_str(),
                    "turn.started" | "turn.finished" | "turn.failed" | "turn.interrupted"
                )
            });
            let question = questions
                .iter()
                .find(|question| question.task_id == record.task);
            let (state, detail) = if question.is_some() {
                ("waiting_for_user", None)
            } else {
                match status.step {
                    WorkerStep::Working if status.turn == 0 => ("starting", None),
                    WorkerStep::Working => ("working", None),
                    WorkerStep::Queued { engine } => ("queued", Some(engine)),
                    WorkerStep::WaitingForUser { request } => ("waiting_for_user", Some(request)),
                    WorkerStep::Done => ("done", None),
                    WorkerStep::Failed { error } => ("failed", Some(error)),
                    WorkerStep::Closed { .. } => match latest_turn {
                        Some(event) if event.kind == "turn.finished" => ("done", None),
                        Some(event)
                            if event.kind == "turn.failed"
                                && event.payload["reason"] != "interrupted" =>
                        {
                            ("failed", event.payload["error"].as_str().map(str::to_owned))
                        }
                        _ => ("interrupted", None),
                    },
                }
            };
            workers.push(WorkerSession {
                task_id: record.task,
                title: record.title,
                engine: record.engine,
                state: state.into(),
                detail,
                worktree: events
                    .iter()
                    .find(|event| event.kind == "task.created")
                    .and_then(|event| event.payload["worktree"].as_str())
                    .map(str::to_owned),
                checkpoint: events
                    .iter()
                    .rev()
                    .filter(|event| {
                        matches!(event.kind.as_str(), "checkpoint.created" | "task.rebased")
                    })
                    .find_map(|event| event.payload["commit"].as_str().map(str::to_owned)),
            });
        }
        Ok(WorkerSessions {
            enabled: harness
                .workers_enabled(task_id)
                .map_err(|error| error.to_string())?,
            workers,
            plan,
        })
    }

    #[cfg(not(feature = "orchestration"))]
    /// Reports that this daemon cannot list writing workers.
    pub fn worker_sessions(
        &self,
        _task_id: &str,
    ) -> Result<orcharness_rpc::session::WorkerSessions, String> {
        Err("Writing workers are unavailable on this daemon".into())
    }

    #[cfg(feature = "orchestration")]
    /// Returns the task's current orchestration plan and each step's state.
    pub fn plan_state(
        &self,
        task_id: &str,
    ) -> Result<orcharness_rpc::session::PlanControlState, String> {
        let ready = self.ready_ref()?;
        let plans = ready
            .harness
            .plans_of(task_id)
            .map_err(|error| error.to_string())?;
        if plans.is_empty() {
            return Err("no plan for this task".into());
        }
        let events = ready
            .harness
            .journal()
            .task_events(task_id)
            .map_err(|e| e.to_string())?;
        let retired = ready
            .harness
            .retired_plans_of(task_id)
            .map_err(|error| error.to_string())?;
        let mut holds = Vec::new();
        for plan in plans {
            // Never advanced again: resuming it changes nothing, only a new plan does.
            if retired.contains(&plan.id) {
                for node in plan.nodes {
                    if node.state != orcharness_kernel_core::harness::NodeState::Done {
                        holds.push(orcharness_rpc::session::PlanHold {
                            plan: plan.id.clone(),
                            node: node.node.id,
                            state: "retired".into(),
                            reason: orcharness_kernel_core::harness::RETIRED_PLAN.into(),
                            action: "Declare a new plan for the remaining steps".into(),
                        });
                    }
                }
                continue;
            }
            for node in plan.nodes {
                let (state, reason, action) = match node.state {
                    orcharness_kernel_core::harness::NodeState::Uncertain => (
                        "uncertain",
                        "The outcome of the attempt is not confirmed".to_owned(),
                        "Reconcile the attempt and its worker before going on",
                    ),
                    orcharness_kernel_core::harness::NodeState::Pending => {
                        let hold = events.iter().rev().find(|event| {
                            event.kind == "plan.held"
                                && event.payload["plan"] == plan.id
                                && event.payload["node"] == node.node.id
                        });
                        let Some(reason) = hold.and_then(|event| event.payload["reason"].as_str())
                        else {
                            continue;
                        };
                        (
                            "held",
                            reason.to_owned(),
                            "Resolve the reported hold, then resume the plan",
                        )
                    }
                    orcharness_kernel_core::harness::NodeState::Failed { error }
                        if events.iter().rev().find(|event| {
                            event.kind == "plan.node"
                                && event.payload["plan"] == plan.id
                                && event.payload["node"] == node.node.id
                        }).is_some_and(|event| event.payload["state"] == "failed" && event.payload["conflict"].is_object()) => (
                            "conflict",
                            error,
                            "Resolve the conflicting paths in the kept worktrees, then declare a new plan",
                        ),
                    _ => continue,
                };
                holds.push(orcharness_rpc::session::PlanHold {
                    plan: plan.id.clone(),
                    node: node.node.id,
                    state: state.into(),
                    reason,
                    action: action.into(),
                });
            }
        }
        Ok(orcharness_rpc::session::PlanControlState {
            paused: ready
                .harness
                .plan_is_paused(task_id)
                .map_err(|error| error.to_string())?,
            holds: (!holds.is_empty()).then_some(holds),
        })
    }

    #[cfg(not(feature = "orchestration"))]
    /// Reports that this daemon cannot inspect an orchestration plan.
    pub fn plan_state(
        &self,
        _task_id: &str,
    ) -> Result<orcharness_rpc::session::PlanControlState, String> {
        Err("orchestration unavailable on this machine".into())
    }

    #[cfg(feature = "orchestration")]
    /// Applies a pause, resume or stop to a task's durable orchestration plan.
    pub fn plan_control(
        &self,
        task_id: &str,
        action: orcharness_rpc::session::PlanAction,
    ) -> Result<orcharness_rpc::session::PlanControlState, String> {
        use orcharness_rpc::session::PlanAction;
        let ready = self.ready_ref()?;
        let _work = ready.reset.enter()?;
        let _control = plan_control_lock(&ready.data_dir, task_id)?;
        let paused = !matches!(action, PlanAction::Resume);
        ready
            .harness
            .set_plan_paused(task_id, paused)
            .map_err(|error| error.to_string())?;
        if matches!(action, PlanAction::Stop) {
            let active = self.sessions()?.contains_key(task_id);
            if active {
                let stopped = self
                    .with_session(task_id, |session| session.stop_turn("the plan was stopped"))
                    .and_then(|()| self.interrupt(task_id).map(drop));
                if let Err(error) = stopped {
                    self.stop_workers(task_id, "plan stopped")?;
                    return Err(error);
                }
            } else {
                self.stop_workers(task_id, "plan stopped")?;
            }
        }
        self.plan_state(task_id)
    }

    #[cfg(not(feature = "orchestration"))]
    /// Rejects plan changes on a daemon built without orchestration.
    pub fn plan_control(
        &self,
        _task_id: &str,
        _action: orcharness_rpc::session::PlanAction,
    ) -> Result<orcharness_rpc::session::PlanControlState, String> {
        Err("orchestration unavailable on this machine".into())
    }

    /// A goal for an open session; its thread starts the first turn when idle.
    pub fn goal_set(
        &self,
        call: orcharness_rpc::session::GoalSet,
    ) -> Result<orcharness_kernel_core::harness::GoalState, String> {
        let ready = self.ready_ref()?;
        let _work = ready.reset.enter()?;
        let defaults = orcharness_kernel_core::harness::GoalLimits::default();
        let limits = call
            .limits
            .map(|l| orcharness_kernel_core::harness::GoalLimits {
                continuations: l.continuations.unwrap_or(defaults.continuations),
                seconds: l.seconds.unwrap_or(defaults.seconds),
                tokens: l.tokens,
            });
        // Refused before anything is journaled when the window has no such session.
        self.with_session(&call.task_id, |_| ())?;
        let goal = ready
            .harness
            .set_goal(
                &call.task_id,
                orcharness_kernel_core::harness::GoalSpec {
                    objective: call.objective,
                    checks: call.checks.unwrap_or_default(),
                    limits,
                },
            )
            .map_err(|e| e.to_string())?;
        self.with_session(&call.task_id, Session::advance_goal)?;
        Ok(goal)
    }

    /// Pauses, resumes or otherwise controls the task's stored goal.
    pub fn goal_control(
        &self,
        task_id: &str,
        action: orcharness_rpc::session::GoalAction,
    ) -> Result<orcharness_kernel_core::harness::GoalState, String> {
        use orcharness_kernel_core::harness::GoalAction;
        let ready = self.ready_ref()?;
        let _work = ready.reset.enter()?;
        let action = match action {
            orcharness_rpc::session::GoalAction::Pause => GoalAction::Pause,
            orcharness_rpc::session::GoalAction::Resume => GoalAction::Resume,
            orcharness_rpc::session::GoalAction::Clear => GoalAction::Clear,
        };
        if action == GoalAction::Resume {
            self.with_session(task_id, |_| ())?;
        }
        let goal = ready
            .harness
            .control_goal(task_id, action)
            .map_err(|e| e.to_string())?;
        if action == GoalAction::Resume {
            self.with_session(task_id, Session::advance_goal)?;
        }
        Ok(goal)
    }

    /// Returns the goal and its progress recorded for this task.
    pub fn goal_get(
        &self,
        task_id: &str,
    ) -> Result<Option<orcharness_kernel_core::harness::GoalState>, String> {
        self.ready_ref()?
            .harness
            .goal(task_id)
            .map_err(|e| e.to_string())
    }

    pub(crate) fn sessions(&self) -> Result<MutexGuard<'_, HashMap<String, Session>>, String> {
        Ok(self
            .ready_ref()?
            .sessions
            .lock()
            .unwrap_or_else(|p| p.into_inner()))
    }

    fn held(&self) -> Result<MutexGuard<'_, HashMap<String, Hold>>, String> {
        Ok(self
            .ready_ref()?
            .held
            .lock()
            .unwrap_or_else(|p| p.into_inner()))
    }

    /// For `start`, `resume`, `send` and `apply_changes`, which call it with the sessions
    /// locked, as [`Self::hold`] does: a task is either running or held.
    pub(crate) fn refuse_held(&self, task_id: &str) -> Result<(), String> {
        match self.held()?.get(task_id) {
            Some(hold) => Err(hold.refusal(task_id)),
            None => Ok(()),
        }
    }

    /// Holds `task_id` for `hold` once `check` accepts what its session does, both under
    /// the lock of the sessions: no turn can start between the check and the hold.
    pub(crate) fn hold<'a>(
        &'a self,
        task_id: &'a str,
        hold: Hold,
        check: impl FnOnce(Option<&Session>) -> Result<(), String>,
    ) -> Result<Held<'a>, String> {
        let sessions = self.sessions()?;
        let mut held = self.held()?;
        if let Some(other) = held.get(task_id) {
            return Err(other.refusal(task_id));
        }
        if hold != Hold::Deletion && sessions.get(task_id).is_some_and(Session::ephemeral) {
            return Err("this operation is unavailable on an ephemeral session".into());
        }
        check(sessions.get(task_id))?;
        held.insert(task_id.to_owned(), hold);
        Ok(Held {
            tasks: &self.ready_ref()?.held,
            task_id,
            postman: &self.ready_ref()?.postman,
        })
    }

    fn reserve_deletion<'a>(&'a self, task_id: &'a str) -> Result<Held<'a>, String> {
        self.hold(task_id, Hold::Deletion, |_| Ok(()))
    }

    /// Where the workers of a coordinator on `home` run; `None` when only stopping them.
    fn host_workers(
        &self,
        home: Option<(EngineChoice, providers::Bound)>,
    ) -> Result<Arc<HostWorkers>, String> {
        let ready = self.ready_ref()?;
        Ok(Arc::new(HostWorkers {
            harness: Arc::clone(&ready.harness),
            hub: Arc::clone(&ready.hub),
            approver: Arc::clone(&ready.approver),
            sessions: Arc::clone(&ready.sessions),
            data_dir: ready.data_dir.clone(),
            flags: ready.flags.clone(),
            home,
            postman: Arc::clone(&ready.postman),
            updates: Arc::clone(&ready.updates),
        }))
    }

    /// Stops the workers of `task_id` when it is interrupted, closed or deleted: their
    /// cards refused, their sessions closed after their turn. None is deleted; each
    /// stays a session the user resumes, applies or deletes.
    fn stop_workers(&self, task_id: &str, reason: &str) -> Result<(), String> {
        let workers = self.host_workers(None)?;
        self.ready_ref()?
            .harness
            .stop_workers(task_id, workers.as_ref(), reason)
            .map(drop)
            .map_err(|e| e.to_string())
    }

    /// `workers`: the window turned the workers on (mode dev `workers`), and the engine
    /// gets `spawn_task`, `wait` and `result` when the task can have any.
    // One argument per thing the window decides.
    #[allow(clippy::too_many_arguments)]
    pub fn start(
        &self,
        task_id: String,
        repo: &Path,
        engine: EngineChoice,
        account: AccountId,
        instance: Option<InstanceId>,
        expected: workspace::Placement,
        permission_mode: PermissionMode,
        turn: Turn,
        workers: bool,
    ) -> Result<TaskView, String> {
        self.start_with_system(
            task_id,
            repo,
            engine,
            account,
            instance,
            expected,
            permission_mode,
            turn,
            workers,
            None,
            None,
            &[],
            false,
            &[],
            false,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn start_with_system(
        &self,
        task_id: String,
        repo: &Path,
        engine: EngineChoice,
        account: AccountId,
        instance: Option<InstanceId>,
        expected: workspace::Placement,
        permission_mode: PermissionMode,
        turn: Turn,
        workers: bool,
        system: Option<&str>,
        system_digest: Option<&str>,
        mcp_disabled: &[String],
        ephemeral: bool,
        directories: &[PathBuf],
        code_mode: bool,
    ) -> Result<TaskView, String> {
        let ready = self.ready_ref()?;
        turn.check_output_schema(engine.id(), permission_mode, ready.harness.goal_enabled())?;
        let _work = ready.reset.enter()?;
        if ephemeral && workers {
            return Err("ephemeral sessions cannot start writing workers".into());
        }
        if !directories.is_empty() && (workers || system.is_some() || engine.is_native()) {
            return Err("Additional directories require a non-native session without workers or an orchestration system".into());
        }
        let directories = ready
            .harness
            .extra_directories(repo, permission_mode, directories)
            .map_err(|error| error.to_string())?;
        let wanted = New {
            task_id: &task_id,
            repo,
            engine,
            account: &account,
            instance: instance.as_ref(),
            expected,
            workers,
            code_mode,
            system,
            system_digest,
        };
        let mut turn = turn;
        // Twice at most: a prepared session that cannot take this message is removed,
        // then the task starts as if nothing had been prepared.
        for _ in 0..2 {
            let mut sessions = self.sessions()?;
            let prepared = ready.prepared.get(&task_id);
            if (ephemeral && prepared.is_some())
                || (prepared.is_none() && sessions.contains_key(&task_id))
            {
                return Err(format!("task {task_id} already exists"));
            }
            let (mut spec, print) =
                self.new_task(&wanted, permission_mode, turn.runtime.as_ref())?;
            let Some(prepared) = prepared else {
                spec.mcp_disabled = mcp_disabled.to_vec();
                spec.extra_directories = directories;
                if ephemeral {
                    ready
                        .harness
                        .journal()
                        .begin_ephemeral(&task_id)
                        .map_err(|e| e.to_string())?;
                    spec.postman = None;
                }
                let session = Session::spawn(
                    Arc::clone(&ready.harness),
                    Arc::clone(&ready.hub),
                    spec,
                    turn,
                );
                let session = match session {
                    Ok(session) => session,
                    Err(error) => {
                        if ephemeral {
                            ready.harness.journal().end_ephemeral(&task_id);
                        }
                        return Err(error);
                    }
                };
                let view = session.view();
                sessions.insert(task_id, session);
                return Ok(view);
            };
            // Set up ahead for exactly this (`harness_prepare`): only the turn is left to
            // run. Another mode comes with it, as with any later message.
            let serves = directories.is_empty() && prepared.serves(&print, turn.model.as_ref());
            if let Some(session) = sessions.get(&task_id).filter(|_| serves) {
                if prepared.mode != permission_mode {
                    turn.permission_mode = Some(permission_mode);
                }
                if !mcp_disabled.is_empty() {
                    session.mcp_turn_off(mcp_disabled.to_vec());
                }
                match session.first_turn(turn) {
                    Ok(view) => {
                        ready.prepared.forget(&task_id);
                        return Ok(view);
                    }
                    Err(mut back) => {
                        back.permission_mode = None;
                        turn = back;
                    }
                }
            }
            drop(sessions);
            self.reaper()?.release(&task_id)?;
        }
        Err(format!("task {task_id} already exists"))
    }

    /// The checks a new task passes before anything of it exists, and what it starts
    /// with, for `start` and `prepare` alike. Called with the sessions locked.
    fn new_task(
        &self,
        new: &New<'_>,
        permission_mode: PermissionMode,
        runtime: Option<&orcharness_kernel_core::harness::RuntimeOptions>,
    ) -> Result<(Spec, crate::prepare::Print), String> {
        let ready = self.ready_ref()?;
        let engine = new.engine;
        check_code_mode(&ready.harness, engine, new.code_mode)?;
        self.refuse_held(new.task_id)?;
        self.refuse_during_update(engine.id())?;
        // Sandbox before anything: no worktree, no engine without it.
        orcharness_kernel_sandbox::require().map_err(|e| e.to_string())?;
        // The instance named wins over the account; either must be ready, never replaced.
        let account = engine_account(engine, Some(new.account.clone()));
        let bound = self.bind_instance(engine, new.instance, &account)?;
        let placement = workspace::confirmed(&ready.data_dir, new.repo, new.expected)?;
        if new.workers {
            require_workers(engine, placement == workspace::Placement::Worktree)?;
            if permission_mode == PermissionMode::Plan {
                return Err("Writing workers require Auto or Full access".into());
            }
        }
        let system = match (new.system, new.system_digest) {
            (Some(id), Some(digest)) => Some(ready.harness.bind_system_revision(id, digest)),
            (Some(id), None) => Some(ready.harness.bind_system(id)),
            (None, Some(_)) => return Err("A system ID is required when selecting a digest".into()),
            (None, None) => None,
        }
        .transpose()
        .map_err(|error| error.to_string())?;
        if system.is_some()
            && (engine.is_native() || orcharness_kernel_sandbox::host_reason().is_some())
        {
            return Err("This engine or this machine cannot enforce the restrictions of the orchestration system".into());
        }
        let print = crate::prepare::Print::new(
            new.repo,
            engine.id(),
            bound.id.as_str(),
            placement,
            new.workers,
            new.system,
            system
                .as_ref()
                .map(|system| system.binding().digest.as_str()),
            runtime,
        )
        .with_code_mode(new.code_mode);
        let workers = new
            .workers
            .then(|| self.host_workers(Some((engine, bound.clone()))))
            .transpose()?;
        let spec = Spec {
            task_id: new.task_id.to_owned(),
            placement,
            repo: new.repo.to_path_buf(),
            engine,
            bound,
            data_dir: ready.data_dir.clone(),
            flags: ready.flags.clone(),
            code_mode: new.code_mode,
            origin: Origin::New,
            permission_mode,
            reopen_mode: None,
            system,
            worker: None,
            workers,
            postman: Some(Arc::clone(&ready.postman)),
            updates: Arc::clone(&ready.updates),
            mcp_disabled: Vec::new(),
            extra_directories: Vec::new(),
        };
        Ok((spec, print))
    }

    pub(crate) fn reaper(&self) -> Result<crate::prepare::Reaper, String> {
        let ready = self.ready_ref()?;
        Ok(crate::prepare::Reaper {
            harness: Arc::clone(&ready.harness),
            sessions: Arc::clone(&ready.sessions),
            held: Arc::clone(&ready.held),
            approver: Arc::clone(&ready.approver),
            postman: Arc::clone(&ready.postman),
            data_dir: ready.data_dir.clone(),
            book: Arc::clone(&ready.prepared),
        })
    }

    /// Sets a new task up before its first message (`harness_prepare`): its worktree, its
    /// engine's process on `model` when the client names one, then an idle session.
    /// Everything [`Self::start`] checks is checked here, and nothing is asked of a model:
    /// the task has no turn until `start` brings its first message under the same id and
    /// for the same folder, engine, instance, placement and options. A `start` that asks
    /// for something else removes it and starts cold; one left unused is removed whole
    /// (`prepare`). Preparing the same task for the same thing again changes nothing.
    #[allow(clippy::too_many_arguments)]
    pub fn prepare(
        &self,
        task_id: String,
        repo: &Path,
        engine: EngineChoice,
        account: AccountId,
        instance: Option<InstanceId>,
        expected: workspace::Placement,
        permission_mode: PermissionMode,
        workers: bool,
        system: Option<&str>,
        system_digest: Option<&str>,
        runtime: Option<orcharness_kernel_core::harness::RuntimeOptions>,
        model: Option<orcharness_kernel_core::engine::ModelChoice>,
    ) -> Result<TaskView, String> {
        self.prepare_with_code_mode(
            task_id,
            repo,
            engine,
            account,
            instance,
            expected,
            permission_mode,
            workers,
            system,
            system_digest,
            runtime,
            model,
            false,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn prepare_with_code_mode(
        &self,
        task_id: String,
        repo: &Path,
        engine: EngineChoice,
        account: AccountId,
        instance: Option<InstanceId>,
        expected: workspace::Placement,
        permission_mode: PermissionMode,
        workers: bool,
        system: Option<&str>,
        system_digest: Option<&str>,
        runtime: Option<orcharness_kernel_core::harness::RuntimeOptions>,
        model: Option<orcharness_kernel_core::engine::ModelChoice>,
        code_mode: bool,
    ) -> Result<TaskView, String> {
        let ready = self.ready_ref()?;
        let _work = ready.reset.enter()?;
        let wanted = New {
            task_id: &task_id,
            repo,
            engine,
            account: &account,
            instance: instance.as_ref(),
            expected,
            workers,
            code_mode,
            system,
            system_digest,
        };
        let view = {
            let mut sessions = self.sessions()?;
            let (spec, print) = self.new_task(&wanted, permission_mode, runtime.as_ref())?;
            match (ready.prepared.get(&task_id), sessions.get(&task_id)) {
                (Some(entry), Some(session))
                    if entry.print == print
                        && entry.mode == permission_mode
                        && entry.model == model =>
                {
                    return Ok(session.view());
                }
                (Some(_), _) => {
                    return Err(format!(
                        "task {task_id} is already prepared differently: delete it, or prepare another identifier"
                    ));
                }
                (None, Some(_)) => return Err(format!("task {task_id} already exists")),
                (None, None) => {}
            }
            // An id the journal knows is a session of the user's: never taken for a
            // prepared one, which may be removed whole.
            let known = ready
                .harness
                .journal()
                .task_events(&task_id)
                .map_err(|e| e.to_string())?;
            if !known.is_empty() {
                return Err(format!("task {task_id} already exists"));
            }
            ready
                .prepared
                .add(&task_id, print, permission_mode, model.clone())?;
            let reaper = self.reaper()?;
            let (machine, unused_id) = (Arc::clone(&ready.reset), task_id.clone());
            let prepared = crate::session::Prepared {
                model,
                runtime,
                unused_after: crate::prepare::UNUSED_AFTER,
                // On a thread of its own: the removal waits for the session's thread.
                unused: Box::new(move || release_later(&machine, reaper, unused_id)),
            };
            let session = Session::prepare(
                Arc::clone(&ready.harness),
                Arc::clone(&ready.hub),
                spec,
                prepared,
            );
            let session = match session {
                Ok(session) => session,
                Err(error) => {
                    ready.prepared.forget(&task_id);
                    return Err(error);
                }
            };
            let view = session.view();
            sessions.insert(task_id.clone(), session);
            view
        };
        for other in ready.prepared.surplus(&task_id) {
            release_later(&ready.reset, self.reaper()?, other);
        }
        Ok(view)
    }

    /// A prepared task has no turn to add to: its first message is `start`'s.
    fn refuse_prepared(&self, task_id: &str) -> Result<(), String> {
        if self.ready_ref()?.prepared.hides(task_id) {
            return Err(
                "this task is prepared: send its first message through harness_start".into(),
            );
        }
        Ok(())
    }

    /// Reopens a task closed here or by an earlier launch of the app, on its
    /// worktree, and runs `turn` as its next one. A task still open, or one
    /// that never started, is refused. `account`: the Claude account to go on
    /// with; `None` keeps the one of the journal (a window that names none).
    /// Claude Code's own history stays in the folder of an account, so the
    /// engine always starts over from the recap, whichever account it was.
    pub fn resume(
        &self,
        task_id: String,
        engine: EngineChoice,
        account: Option<AccountId>,
        instance: Option<InstanceId>,
        turn: Turn,
        workers: bool,
    ) -> Result<TaskView, String> {
        self.resume_keyed(
            task_id, engine, account, instance, turn, workers, None, false,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn resume_keyed(
        &self,
        task_id: String,
        engine: EngineChoice,
        account: Option<AccountId>,
        instance: Option<InstanceId>,
        turn: Turn,
        workers: bool,
        identity: Option<&crate::attachments::RequestIdentity>,
        code_mode: bool,
    ) -> Result<TaskView, String> {
        let ready = self.ready_ref()?;
        check_code_mode(&ready.harness, engine, code_mode)?;
        check_existing_output_schema(&ready.harness, &task_id, &turn, engine.id())?;
        let _work = ready.reset.enter()?;
        let mut sessions = self.sessions()?;
        self.refuse_held(&task_id)?;
        if ready.harness.journal().is_ephemeral(&task_id) {
            return Err("an ephemeral session cannot be resumed".into());
        }
        self.refuse_during_update(engine.id())?;
        // Before anything is journaled: a task that cannot reopen leaves no admission.
        refuse_native_opencode(ready.harness.journal(), &task_id)?;
        ready
            .harness
            .refuse_standby(&task_id)
            .map_err(|e| e.to_string())?;
        let (repo, worktree) = created_repo(ready.harness.journal(), &task_id)?;
        if workers {
            require_workers(engine, worktree)?;
        }
        orcharness_kernel_sandbox::require().map_err(|e| e.to_string())?;
        if let Some(identity) = identity {
            let queue = crate::session::queue::Queue {
                harness: Arc::clone(&ready.harness),
                dir: ready.data_dir.clone(),
            };
            if queue.lookup(&task_id, identity)?.is_some() {
                if let Some(session) = sessions.get(&task_id) {
                    if !matches!(session.view().state, TaskState::Closed | TaskState::Failed) {
                        return Ok(session.view());
                    }
                }
            }
        }
        if let Some(state) = sessions.get(&task_id).map(|s| s.view().state) {
            match state {
                TaskState::Closed => {}
                TaskState::Failed => {
                    return Err("the task did not start: open a new session".into())
                }
                _ => return Err(format!("task {task_id} is still open")),
            }
        }
        // The instance the window names, else the one of the journal on this engine, else
        // that of the account (named, or the journal's): an older journal maps to it.
        let instance = match (instance, &account) {
            (Some(instance), _) => Some(instance),
            (None, None) => resume_instance(&ready.harness, &task_id, engine)?,
            (None, Some(_)) => None,
        };
        let account = resume_account(&ready.harness, &task_id, engine, account)?;
        let account = engine_account(engine, account);
        // Checked before the journal says anything: a removed account or instance stops here.
        let bound = self.bind_instance(engine, instance.as_ref(), &account)?;
        let events = ready
            .harness
            .journal()
            .task_events(&task_id)
            .map_err(|error| error.to_string())?;
        let from = ready
            .harness
            .task_engine(&task_id)
            .map_err(|error| error.to_string())?;
        let extra = if let Some(from) = from.filter(|from| from != engine.id()) {
            let name = EngineChoice::parse(&from)
                .map(EngineChoice::name)
                .unwrap_or(&from);
            let saved = crate::engine_restart::journaled_model(&events, engine.id())?;
            let model = turn
                .model
                .as_ref()
                .or(saved.as_ref())
                .and_then(|choice| choice.model.as_deref());
            let budget = crate::model_catalog::handoff_budget(
                &ready.data_dir,
                &bound.entry,
                model,
                turn.consigne.len(),
            );
            let recap = ready
                .harness
                .engine_handoff(&events, name, engine.name(), budget, None)
                .map_err(|error| error.to_string())?;
            Some(serde_json::json!({"portable":true,"recap":recap}))
        } else {
            None
        };
        ready
            .harness
            .record_engine_change_with(
                &task_id,
                engine.id(),
                bound.account.as_str(),
                bound.id.as_str(),
                journaled_alias,
                extra,
            )
            .map_err(|e| e.to_string())?;
        let workers = workers
            .then(|| self.host_workers(Some((engine, bound.clone()))))
            .transpose()?;
        let session = Session::spawn_keyed(
            Arc::clone(&ready.harness),
            Arc::clone(&ready.hub),
            Spec {
                task_id: task_id.clone(),
                placement: workspace::Placement::Worktree,
                repo,
                engine,
                bound,
                data_dir: ready.data_dir.clone(),
                flags: ready.flags.clone(),
                code_mode,
                origin: Origin::Reopen,
                system: None,
                permission_mode: PermissionMode::default(),
                reopen_mode: None,
                worker: None,
                workers,
                postman: Some(Arc::clone(&ready.postman)),
                updates: Arc::clone(&ready.updates),
                mcp_disabled: Vec::new(),
                extra_directories: Vec::new(),
            },
            turn,
            identity,
        )?;
        let view = session.view();
        sessions.insert(task_id, session);
        Ok(view)
    }

    /// Brings the work of a task into its repository. The turn must be over: its
    /// last checkpoint is what the user read before deciding.
    pub fn apply_changes(&self, task_id: &str) -> Result<Applied, String> {
        let _held = self.hold(task_id, Hold::Apply, |session| {
            if session
                .is_some_and(|s| matches!(s.view().state, TaskState::Running | TaskState::Starting))
            {
                return Err("the agent is still working: wait for the end of the turn".into());
            }
            Ok(())
        })?;
        self.ready_ref()?
            .harness
            .apply_changes(task_id)
            .map_err(|e| e.to_string())
    }

    /// Publishes the work of a task as one commit on a new branch pushed to `origin`
    /// (flag `changes.publish`). Phase 1: no RPC method calls it yet. The turn must be
    /// over, as for [`Self::apply_changes`]. Only this task stays held during Git.
    pub fn publish_changes(
        &self,
        task_id: &str,
        request: &orcharness_kernel_core::harness::PublishRequest,
    ) -> Result<orcharness_kernel_core::harness::Published, String> {
        self.during_publication(task_id, |harness| {
            harness
                .publish_changes(task_id, request)
                .map_err(|e| e.to_string())
        })
    }

    fn during_publication<T>(
        &self,
        task_id: &str,
        publish: impl FnOnce(&orcharness_kernel_core::Harness) -> Result<T, String>,
    ) -> Result<T, String> {
        let _held = self.hold(task_id, Hold::Publish, |session| {
            if session
                .is_some_and(|s| matches!(s.view().state, TaskState::Running | TaskState::Starting))
            {
                return Err("the agent is still working: wait for the end of the turn".into());
            }
            Ok(())
        })?;
        publish(&self.ready_ref()?.harness)
    }

    /// Sets the display title in durable session metadata.
    pub fn set_session_title(&self, task_id: &str, title: &str) -> Result<(), String> {
        let ready = self.ready_ref()?;
        let _work = ready.reset.enter()?;
        let _held = self.hold(task_id, Hold::Metadata, |_| self.refuse_prepared(task_id))?;
        ready
            .harness
            .set_task_title(task_id, title)
            .map_err(|e| e.to_string())
    }

    /// Changes whether this session appears as archived.
    pub fn set_session_archived(&self, task_id: &str, archived: bool) -> Result<(), String> {
        let ready = self.ready_ref()?;
        let _work = ready.reset.enter()?;
        let _held = self.hold(task_id, Hold::Metadata, |_| self.refuse_prepared(task_id))?;
        ready
            .harness
            .set_task_archived(task_id, archived)
            .map_err(|e| e.to_string())
    }

    /// Requests context compaction on an idle session.
    pub fn compact(&self, task_id: &str) -> Result<(), String> {
        let ready = self.ready_ref()?;
        let _work = ready.reset.enter()?;
        let mut answer = None;
        let _held = self.hold(task_id, Hold::Compact, |session| {
            let session = session.ok_or("compaction needs an open, idle session")?;
            self.refuse_during_update(session.view().engine)?;
            answer = Some(session.compact()?);
            Ok(())
        })?;
        answer
            .expect("a reserved compaction has an answer")
            .recv()
            .map_err(|_| "the task closed during compaction".to_string())?
    }

    /// The prompts of the MCP servers of the open task `task_id` (issue #146), read by its
    /// thread between two turns.
    pub fn mcp_prompts(
        &self,
        task_id: &str,
    ) -> Result<Vec<orcharness_rpc::mcp::McpPrompt>, String> {
        use orcharness_rpc::mcp::{McpPrompt, McpPromptArgument};
        let ready = self.ready_ref()?;
        let _work = ready.reset.enter()?;
        let mut answer = None;
        let _held = self.hold(task_id, Hold::McpPrompt, |session| {
            let session = session.ok_or("MCP prompts need an open, idle session")?;
            answer = Some(session.mcp_prompts()?);
            Ok(())
        })?;
        let listed = answer
            .expect("a reserved prompt listing has an answer")
            .recv()
            .map_err(|_| "the task closed while the prompts were read".to_string())??;
        Ok(listed
            .into_iter()
            .map(|prompt| McpPrompt {
                server: prompt.server,
                name: prompt.name,
                command: prompt.command,
                description: prompt.description,
                arguments: prompt
                    .arguments
                    .into_iter()
                    .map(|a| McpPromptArgument {
                        name: a.name,
                        description: a.description,
                        required: a.required,
                    })
                    .collect(),
            })
            .collect())
    }

    /// The text of one prompt of `task_id`'s MCP servers, with its arguments.
    pub(crate) fn mcp_prompt(
        &self,
        task_id: &str,
        ask: crate::session::McpPromptAsk,
    ) -> Result<String, String> {
        let ready = self.ready_ref()?;
        let _work = ready.reset.enter()?;
        let mut answer = None;
        let _held = self.hold(task_id, Hold::McpPrompt, |session| {
            let session = session.ok_or("MCP prompts need an open, idle session")?;
            answer = Some(session.mcp_prompt(ask)?);
            Ok(())
        })?;
        answer
            .expect("a reserved prompt has an answer")
            .recv()
            .map_err(|_| "the task closed while the prompt was read".to_string())?
    }

    /// Connects the MCP server `name` of the open task `task_id` now, on its thread
    /// between two turns (issue #156), and gives its status after it. `None` when that
    /// cannot be now (a turn runs, or another operation holds the task): the switch
    /// [`orcharness_kernel_core::harness::Harness::mcp_connect`] turned stays, and the
    /// turn's next use connects it.
    pub(crate) fn mcp_connect_now(
        &self,
        task_id: &str,
        name: &str,
    ) -> Result<Option<orcharness_kernel_core::mcp::Status>, String> {
        let ready = self.ready_ref()?;
        let _work = ready.reset.enter()?;
        let mut answer = None;
        let Ok(_held) = self.hold(task_id, Hold::McpConnect, |session| {
            answer = session.and_then(|s| s.mcp_connect(name.to_owned()).ok());
            Ok(())
        }) else {
            return Ok(None);
        };
        let Some(answer) = answer else {
            return Ok(None);
        };
        answer
            .recv()
            .map_err(|_| "the task closed while the MCP server was connecting".to_string())?
            .map(Some)
    }

    fn with_session<T>(&self, task_id: &str, act: impl FnOnce(&Session) -> T) -> Result<T, String> {
        let sessions = self.sessions()?;
        let session = sessions
            .get(task_id)
            .ok_or_else(|| format!("task {task_id} unknown in this app window"))?;
        Ok(act(session))
    }

    /// Admits a user message on an open task without an idempotency key.
    pub fn send(&self, task_id: &str, turn: Turn) -> Result<(), String> {
        let ready = self.ready_ref()?;
        let _work = ready.reset.enter()?;
        let sessions = self.sessions()?;
        self.refuse_held(task_id)?;
        self.refuse_prepared(task_id)?;
        let session = sessions
            .get(task_id)
            .ok_or_else(|| format!("task {task_id} unknown in this app window"))?;
        check_existing_output_schema(&ready.harness, task_id, &turn, session.view().engine)?;
        self.refuse_during_update(session.view().engine)?;
        session.send(turn)
    }

    pub(crate) fn decide_plan(
        &self,
        call: &orcharness_rpc::session::ProposedPlanDecisionCall,
        mode: PermissionMode,
    ) -> Result<(), String> {
        let ready = self.ready_ref()?;
        let _work = ready.reset.enter()?;
        let sessions = self.sessions()?;
        self.refuse_held(&call.task_id)?;
        self.refuse_prepared(&call.task_id)?;
        let session = sessions
            .get(&call.task_id)
            .ok_or_else(|| format!("task {} unknown in this app window", call.task_id))?;
        self.refuse_during_update(session.view().engine)?;
        session.decide_plan(call, mode)
    }

    pub(crate) fn send_keyed(
        &self,
        task_id: &str,
        turn: Turn,
        identity: &crate::attachments::RequestIdentity,
    ) -> Result<(), String> {
        let ready = self.ready_ref()?;
        let queue = crate::session::queue::Queue {
            harness: Arc::clone(&ready.harness),
            dir: ready.data_dir.clone(),
        };
        if queue.lookup(task_id, identity)?.is_some() {
            return Ok(());
        }
        let _work = ready.reset.enter()?;
        let sessions = self.sessions()?;
        self.refuse_held(task_id)?;
        self.refuse_prepared(task_id)?;
        let session = sessions
            .get(task_id)
            .ok_or_else(|| format!("task {task_id} unknown in this app window"))?;
        check_existing_output_schema(&ready.harness, task_id, &turn, session.view().engine)?;
        self.refuse_during_update(session.view().engine)?;
        session.send_keyed(turn, identity)
    }

    /// `harness_send` that names an engine (`engine`, and maybe its `account` or
    /// `instance`): the same open session, its id, worktree, kernel and transcript, goes on
    /// with that engine from this message on. Named as the session's own engine and
    /// instance, it is an ordinary send. Otherwise the instance is bound and checked ready
    /// first (unknown, removed, disabled or signed out: refused here), the task is held
    /// while its thread switches ([`Session::switch_engine`]), and the message is admitted
    /// only once the new engine started, in the same critical section. A switch that fails
    /// leaves the session on its engine and admits nothing: the client keeps its message.
    /// A keyed message admitted already is answered as admitted, without a switch.
    pub(crate) fn send_on(
        &self,
        task_id: &str,
        turn: Turn,
        target: EngineTarget,
        identity: Option<&crate::attachments::RequestIdentity>,
    ) -> Result<(), String> {
        let ready = self.ready_ref()?;
        if let Some(identity) = identity {
            let queue = crate::session::queue::Queue {
                harness: Arc::clone(&ready.harness),
                dir: ready.data_dir.clone(),
            };
            if queue.lookup(task_id, identity)?.is_some() {
                return Ok(());
            }
        }
        self.refuse_prepared(task_id)?;
        let running = self.with_session(task_id, Session::view)?;
        let engine = target.engine;
        check_existing_output_schema(&ready.harness, task_id, &turn, engine.id())?;
        let current = running.engine == engine.id()
            && match (&target.instance, &target.account) {
                (None, None) => true,
                (instance, account) => {
                    let bound = self.bind_instance(
                        engine,
                        instance.as_ref(),
                        &engine_account(engine, account.clone()),
                    )?;
                    bound.id.as_str() == running.instance
                }
            };
        if current {
            return match identity {
                Some(identity) => self.send_keyed(task_id, turn, identity),
                None => self.send(task_id, turn),
            };
        }
        let _work = ready.reset.enter()?;
        self.refuse_during_update(engine.id())?;
        let instance = match (target.instance, &target.account) {
            (Some(instance), _) => Some(instance),
            (None, None) => resume_instance(&ready.harness, task_id, engine)?,
            (None, Some(_)) => None,
        };
        let account = resume_account(&ready.harness, task_id, engine, target.account)?;
        let account = engine_account(engine, account);
        let bound = self.bind_instance(engine, instance.as_ref(), &account)?;
        // A card or a question waits for the user: its turn is not over.
        let waiting = ready
            .approver
            .waiting()
            .iter()
            .any(|c| c.task_id == task_id)
            || ready
                .approver
                .waiting_questions()
                .iter()
                .any(|q| q.task_id == task_id);
        if waiting {
            return Err(
                "a request is waiting for your answer in this session: answer it before switching \
                 engines"
                    .into(),
            );
        }
        let mut answer = None;
        let held = self.hold(task_id, Hold::EngineSwitch, |session| {
            let session =
                session.ok_or_else(|| format!("task {task_id} unknown in this app window"))?;
            answer = Some(session.switch_engine(EngineSwitch {
                engine,
                bound,
                model: turn.model.clone(),
                prompt_bytes: turn.consigne.len(),
            })?);
            Ok(())
        })?;
        let switched = answer
            .expect("a switch held has an answer")
            .recv()
            .unwrap_or_else(|_| Err("the task closed during the engine switch".into()));
        let admitted = {
            let sessions = self.sessions()?;
            match sessions.get(task_id) {
                Some(session) => session.after_switch(switched, turn, identity),
                None => switched.and(Err("the task is over".into())),
            }
        };
        drop(held);
        admitted
    }

    /// Interrupts a named delegated agent, leaving the owning task open.
    pub fn interrupt_agent(
        &self,
        task_id: &str,
        expected_turn: u32,
        agent_id: &str,
    ) -> Result<orcharness_rpc::session::InterruptAgentResult, String> {
        use orcharness_rpc::session::{InterruptAgentResult, InterruptAgentStatus};
        let ready = self.ready_ref()?;
        let (isolation, control) = self.with_session(task_id, |session| {
            (session.view().isolation, session.turn_control().clone())
        })?;
        let (status, reason) = if isolation != crate::engines::Isolation::Kernel {
            (
                InterruptAgentStatus::Unsupported,
                Some("this engine does not hand its subagents to the harness"),
            )
        } else if orcharness_kernel_sandbox::host_reason().is_some() {
            (
                InterruptAgentStatus::Unsupported,
                Some("isolated delegation is unavailable on this machine"),
            )
        } else if let Some(control) = control.filter(|_| expected_turn != 0) {
            if ready
                .harness
                .interrupt_agent(task_id, &control, expected_turn, agent_id)
                .map_err(|error| error.to_string())?
            {
                (InterruptAgentStatus::Interrupted, None)
            } else {
                (
                    InterruptAgentStatus::NotRunning,
                    Some("this subagent is no longer working in this turn"),
                )
            }
        } else {
            (
                InterruptAgentStatus::NotRunning,
                Some("no active subagent in this turn"),
            )
        };
        Ok(InterruptAgentResult {
            status,
            reason: reason.map(str::to_owned),
        })
    }

    /// Admits a user shell command on the session's kernel under its normal policy.
    pub fn user_shell(
        &self,
        task_id: &str,
        command: String,
    ) -> Result<orcharness_kernel_core::harness::UserShellResult, String> {
        let _work = self.ready_ref()?.reset.enter()?;
        let mut answer = None;
        let _held = self.hold(task_id, Hold::UserShell, |session| {
            let session = session.ok_or("the command needs an open, idle session")?;
            self.refuse_during_update(session.view().engine)?;
            answer = Some(session.user_shell(command)?);
            Ok(())
        })?;
        answer
            .expect("a reserved shell command has an answer")
            .recv()
            .map_err(|_| "the task closed during the command".to_string())?
    }

    /// Passes a steering message to the active engine when it supports steering.
    pub fn steer(
        &self,
        task_id: &str,
        expected_turn: u32,
        text: String,
    ) -> Result<orcharness_kernel_core::engine::SteeringResult, String> {
        use orcharness_kernel_core::engine::SteeringResult;
        let (engine, steering) = self.with_session(task_id, |session| {
            (session.view().engine, session.steering())
        })?;
        if !matches!(engine, "codex" | "claude") {
            return Ok(SteeringResult::Unsupported);
        }
        Ok(steering.map_or(SteeringResult::Unavailable, |steering| {
            steering.submit(expected_turn, text)
        }))
    }

    /// Refuses the waiting cards and stops the running cell, and the workers it started.
    pub fn interrupt(&self, task_id: &str) -> Result<bool, String> {
        let ready = self.ready_ref()?;
        let interrupted = self.with_session(task_id, |s| s.interrupt());
        ready
            .approver
            .deny_task(task_id, "the user interrupted the task");
        let interrupted = interrupted?;
        self.stop_workers(task_id, "interrupted")?;
        Ok(interrupted)
    }

    /// The user's Stop: everything [`Self::interrupt`] does, and the end of the turn the
    /// session admitted, by the path of a stopped turn (checkpoint, `turn.failed` with
    /// `reason: interrupted`, the engine ended as for a cap). Unlike [`Session::stop_turn`],
    /// for that turn alone: the session stays open and the next message runs. The turn's
    /// stop is raised first, so that the cell the interruption ends gives the model no result.
    /// Only that stop is bound to the admitted turn: the interruption is `harness_interrupt`'s,
    /// unchanged, raised after it and outside the admission, with the races it has at a turn
    /// boundary (`task-runtime.md`, "Stopping a turn"). `true` when a turn was admitted or
    /// something was interrupted.
    pub fn stop(&self, task_id: &str) -> Result<bool, String> {
        // Without a session here, `interrupt` still refuses the task's cards, then returns
        // the same error: this one is left to it.
        let stopped = self
            .with_session(task_id, |s| s.stop_admitted_turn(USER_STOP))
            .unwrap_or(false);
        Ok(self.interrupt(task_id)? || stopped)
    }

    /// Its workers go on: a close is also how the window switches the engine of a task,
    /// and the coordinator reopened finds them in its journal.
    pub fn close(&self, task_id: &str) -> Result<(), String> {
        let ready = self.ready_ref()?;
        if ready.harness.journal().is_ephemeral(task_id) {
            return self.close_ephemeral(task_id);
        }
        #[cfg(feature = "orchestration")]
        if ready.harness.missions_enabled() {
            self.with_session(task_id, |_| ())?;
            ready
                .harness
                .pause_mission_on_close(task_id)
                .map_err(|e| e.to_string())?;
        }
        let closed = self.with_session(task_id, |s| {
            s.interrupt();
            s.close();
        });
        ready.approver.deny_task(task_id, "the task was closed");
        closed
    }

    /// Preview or release a stopped task's checkout while holding exclusive access.
    pub fn release_worktree(
        &self,
        task_id: &str,
        preview: bool,
    ) -> Result<orcharness_kernel_core::harness::WorktreeRelease, String> {
        use orcharness_kernel_core::harness::WorktreeRelease;
        let ready = self.ready_ref()?;
        let _work = ready.reset.enter()?;
        let mut open = false;
        let _held = self.hold(task_id, Hold::ReleaseWorktree, |session| {
            open = session.is_some_and(|session| !session.stopped());
            Ok(())
        })?;
        if open || ready.prepared.hides(task_id) {
            return Ok(WorktreeRelease::Retained {
                reason: "close the session before releasing its worktree".into(),
            });
        }
        ready
            .harness
            .release_worktree(task_id, preview)
            .map_err(|error| error.to_string())
    }

    /// Stops the task if it runs, then removes all of it. A request the engine
    /// makes meanwhile is refused too: the task would wait for an answer. The
    /// task stays held throughout: another window cannot bring it back halfway.
    pub fn delete(&self, task_id: &str) -> Result<(), String> {
        let ready = self.ready_ref()?;
        if ready.harness.journal().is_ephemeral(task_id) {
            return self.close_ephemeral(task_id);
        }
        #[cfg(feature = "orchestration")]
        ready
            .harness
            .guard_mission_deletion(task_id)
            .map_err(|e| e.to_string())?;
        // Prepared and not used yet: its engine may still be starting, which its own
        // removal waits for. Claimed meanwhile, it is left to the deletion below.
        if ready.prepared.hides(task_id) {
            self.reaper()?.release(task_id)?;
        }
        let _held = self.reserve_deletion(task_id)?;
        // A task of an earlier launch has no session here: it is already stopped.
        let _ = self.with_session(task_id, Session::close);
        // Its workers stop, and stay: deleting them is the user's choice, one by one.
        self.stop_workers(task_id, "deleted")?;
        let deadline = Instant::now() + STOP_TIMEOUT;
        loop {
            ready.approver.deny_task(task_id, "the task was deleted");
            let stopped = self
                .with_session(task_id, |s| {
                    s.interrupt();
                    s.stopped()
                })
                .unwrap_or(true);
            if stopped {
                break;
            }
            if Instant::now() >= deadline {
                return Err("the session is finishing its turn: try again in a moment".into());
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        ready
            .harness
            .delete_task(task_id)
            .map_err(|e| e.to_string())?;
        self.sessions()?.remove(task_id);
        // A prepared task deleted before its first message: nothing of it is left.
        ready.prepared.forget(task_id);
        Ok(())
    }

    fn close_ephemeral(&self, task_id: &str) -> Result<(), String> {
        let ready = self.ready_ref()?;
        let _held = self.hold(task_id, Hold::Deletion, |session| {
            if let Some(session) = session.filter(|session| session.ephemeral()) {
                session.close();
                session.stop_turn("the ephemeral session was closed");
                session.interrupt();
            }
            Ok(())
        })?;
        let deadline = Instant::now() + STOP_TIMEOUT;
        loop {
            ready
                .approver
                .deny_task(task_id, "the ephemeral session was closed");
            let mut sessions = self.sessions()?;
            let Some(session) = sessions
                .get_mut(task_id)
                .filter(|session| session.ephemeral())
            else {
                return Ok(());
            };
            if session.join_if_finished()? {
                ready.harness.journal().end_ephemeral(task_id);
                ready.hub.forget_task(task_id);
                sessions.remove(task_id);
                return Ok(());
            }
            drop(sessions);
            if Instant::now() >= deadline {
                return Err("the ephemeral session is still closing".into());
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// Resolves a pending approval card in the task.
    pub fn answer(
        &self,
        card_id: &str,
        answer: orcharness_kernel_core::permissions::Answer,
    ) -> Result<(), String> {
        let ready = self.ready_ref()?;
        let _work = ready.reset.enter()?;
        ready.approver.answer(card_id, answer)
    }

    /// A card refused by a client with nobody there (`orcli -p`): nobody's refusal.
    pub fn answer_unattended(&self, card_id: &str, note: Option<&str>) -> Result<(), String> {
        let ready = self.ready_ref()?;
        let _work = ready.reset.enter()?;
        ready.approver.answer_unattended(card_id, note)
    }

    /// Submits the answer to a pending question in the task.
    pub fn answer_question(
        &self,
        id: &str,
        answers: orcharness_kernel_core::questions::QuestionAnswers,
    ) -> Result<(), String> {
        let ready = self.ready_ref()?;
        let _work = ready.reset.enter()?;
        ready.approver.answer_question(id, answers)
    }
}

/// What a client asks a new task for, in `start` and `prepare`.
struct New<'a> {
    task_id: &'a str,
    repo: &'a Path,
    engine: EngineChoice,
    account: &'a AccountId,
    instance: Option<&'a InstanceId>,
    expected: workspace::Placement,
    workers: bool,
    code_mode: bool,
    system: Option<&'a str>,
    system_digest: Option<&'a str>,
}

fn check_code_mode(
    harness: &orcharness_kernel_core::Harness,
    engine: EngineChoice,
    enabled: bool,
) -> Result<(), String> {
    if enabled && (!harness.jobs_enabled() || engine.is_native()) {
        return Err("Code Mode needs a Kernel engine with sandboxed background jobs".into());
    }
    Ok(())
}

fn check_existing_output_schema(
    harness: &orcharness_kernel_core::harness::Harness,
    task: &str,
    turn: &Turn,
    engine: &str,
) -> Result<(), String> {
    if turn.output_schema.is_none() {
        return Ok(());
    }
    let mode = match turn.permission_mode {
        Some(mode) => mode,
        None => harness
            .task_permission_mode(task)
            .map_err(|error| error.to_string())?,
    };
    turn.check_output_schema(engine, mode, harness.goal_enabled())
}

/// Removes an unused prepared task from a thread of the host's own: the removal waits
/// for the session to stop, which neither a call nor the session's thread should.
fn release_later(
    machine: &Arc<crate::reset::gate::Machine>,
    reaper: crate::prepare::Reaper,
    task_id: String,
) {
    let spawned = machine.spawn("prepared-release", move |_| {
        if let Err(error) = reaper.release(&task_id) {
            eprintln!("[orcharness] prepared task {task_id} not removed: {error}");
        }
    });
    if let Err(error) = spawned {
        eprintln!("[orcharness] prepared task not removed: {error}");
    }
}

/// The account a task runs on: an engine without accounts has one, the default one.
/// Whether it still exists is the binding's check (`bind_instance`).
fn engine_account(engine: EngineChoice, account: Option<AccountId>) -> AccountId {
    if !engine.has_accounts() {
        return AccountId::default();
    }
    account.unwrap_or_default()
}

/// The engine a message names for its session (`harness_send` with `engine`), and the
/// account or instance it names for it, if any.
pub(crate) struct EngineTarget {
    pub engine: EngineChoice,
    pub account: Option<AccountId>,
    pub instance: Option<InstanceId>,
}

/// The instance the journal names for a reopened task on `engine`, when that engine ran
/// it last (or none did): an instance is one engine's. `None`: a journal older than
/// the instances, whose account says it.
fn resume_instance(
    harness: &orcharness_kernel_core::harness::Harness,
    task_id: &str,
    engine: EngineChoice,
) -> Result<Option<InstanceId>, String> {
    let ran = harness.task_engine(task_id).map_err(|e| e.to_string())?;
    if ran.is_some_and(|ran| ran != engine.id()) {
        return Ok(None);
    }
    let journaled = harness.task_instance(task_id).map_err(|e| e.to_string())?;
    journaled.as_deref().map(InstanceId::parse).transpose()
}

/// The account a reopened task goes on with: the one the window names to switch to,
/// else the last one of the journal, a change of account included. The window does not
/// name it otherwise: what it keeps may lag behind the journal. An account is one
/// engine's: towards another engine, its default one, never a homonym of the other's.
fn resume_account(
    harness: &orcharness_kernel_core::harness::Harness,
    task_id: &str,
    engine: EngineChoice,
    account: Option<AccountId>,
) -> Result<Option<AccountId>, String> {
    match account {
        Some(account) => Ok(Some(account)),
        None if engine.has_accounts() => {
            let ran = harness.task_engine(task_id).map_err(|e| e.to_string())?;
            if ran.is_some_and(|ran| ran != engine.id()) {
                return Ok(Some(AccountId::default()));
            }
            let journaled = harness.task_account(task_id).map_err(|e| e.to_string())?;
            Ok(Some(
                AccountId::parse(&journaled).map_err(|e| e.to_string())?,
            ))
        }
        None => Ok(None),
    }
}

/// A task whose session ran on OpenCode's native driver (`engine.opencode.isolation`
/// native), removed on 01/12/2026, is not reopened: its conversation lived on that driver's
/// server and its tools acted outside the kernel. A new session starts it again.
fn refuse_native_opencode(
    journal: &orcharness_kernel_store::journal::Journal,
    task_id: &str,
) -> Result<(), String> {
    let native = journal
        .task_events(task_id)
        .map_err(|e| e.to_string())?
        .iter()
        .any(|e| e.kind == "engine.opencode.isolation" && e.payload["isolation"] == "native");
    if native {
        return Err(format!(
            "task {task_id} ran on the former native OpenCode driver, now removed: it does not \
             reopen. Open a new session (OpenCode now goes through the kernel)."
        ));
    }
    Ok(())
}

fn require_workers(engine: EngineChoice, coordinator_worktree: bool) -> Result<(), String> {
    if !cfg!(feature = "orchestration") || engine.is_native() {
        return Err("Writing workers are unavailable on this engine or daemon".into());
    }
    if !coordinator_worktree {
        return Err("Writing workers require a coordinator's Git worktree".into());
    }
    Ok(())
}

/// The repository and eligibility of a task that can be resumed. A worker started in another project
/// (a removed feature) never reopens: refused here, as `reopen_task` refuses it.
fn created_repo(
    journal: &orcharness_kernel_store::journal::Journal,
    task_id: &str,
) -> Result<(PathBuf, bool), String> {
    let created = journal
        .task_events(task_id)
        .map_err(|e| e.to_string())?
        .into_iter()
        .find(|e| e.kind == "task.created")
        .ok_or_else(|| format!("task {task_id} is missing from the journal"))?;
    if !created.payload["worker"]["project"].is_null() {
        return Err("a worker launched in another project no longer reopens".into());
    }
    let repo = created.payload["repo"]
        .as_str()
        .ok_or_else(|| format!("task {task_id} is missing from the journal"))?;
    let worktree = created.payload["worker"].is_null()
        && created.payload["inPlace"] != true
        && created.payload["worktree"]
            .as_str()
            .is_some_and(|path| path != repo);
    Ok((PathBuf::from(repo), worktree))
}

#[cfg(test)]
mod tests {
    #[cfg(feature = "orchestration")]
    #[test]
    fn plan_controls_are_serialized_per_coordinator() {
        let dir = tempfile::tempdir().unwrap();
        let first = super::plan_control_lock(dir.path(), "first").unwrap();
        assert!(super::plan_control_lock(dir.path(), "first").is_err());
        let other = super::plan_control_lock(dir.path(), "other").unwrap();
        drop(first);
        let resumed = super::plan_control_lock(dir.path(), "first").unwrap();
        drop((other, resumed));
    }
    use super::*;

    #[test]
    fn code_mode_fails_closed_before_a_provider_is_selected_without_kernel_jobs() {
        use orcharness_kernel_core::harness::{HarnessConfig, NullSink};
        use orcharness_kernel_core::permissions::{Decision, StaticApprover};
        let dir = tempfile::tempdir().unwrap();
        let mut config = HarnessConfig::new(dir.path().join("data"));
        config.flags = config
            .flags
            .without(orcharness_kernel_core::flags::Flag::KernelJobs);
        let deny = Decision::Deny {
            reason: "Fixture has no approvals".into(),
        };
        let harness = orcharness_kernel_core::Harness::open(
            config,
            Arc::new(StaticApprover(deny)),
            Arc::new(NullSink),
        )
        .unwrap();
        let log = dir.path().join("unused");
        let engine = crate::engines::scripted("text", &log);
        check_code_mode(&harness, engine, false).unwrap();
        assert!(check_code_mode(&harness, engine, true)
            .unwrap_err()
            .contains("background jobs"));
        assert!(!log.exists());
    }

    #[test]
    fn publication_holds_only_its_task_until_the_operation_finishes() {
        use std::sync::mpsc;
        let dir = tempfile::tempdir().unwrap();
        let host = Arc::new(HarnessHost::open(dir.path().to_path_buf()));
        let task = "desk-publish-hold";
        let (started_tx, started_rx) = mpsc::channel();
        let (finish_tx, finish_rx) = mpsc::channel();
        let worker = {
            let host = Arc::clone(&host);
            std::thread::spawn(move || {
                host.during_publication(task, |_| {
                    started_tx.send(()).unwrap();
                    finish_rx.recv_timeout(Duration::from_secs(10)).unwrap();
                    Err::<(), _>("publication failed".to_owned())
                })
            })
        };
        started_rx.recv_timeout(Duration::from_secs(10)).unwrap();
        let turn = Turn {
            runtime: None,
            review: None,
            request_review: false,
            unattended: false,
            attended: false,
            output_schema: None,
            limits: Default::default(),
            consigne: "suite".into(),
            attachments: Vec::new(),
            images: Vec::new(),
            model: None,
            permission_mode: None,
        };
        assert_eq!(
            host.send(task, turn).unwrap_err(),
            Hold::Publish.refusal(task)
        );
        assert_eq!(host.delete(task).unwrap_err(), Hold::Publish.refusal(task));
        let other = host.hold("another-task", Hold::Apply, |_| Ok(())).unwrap();
        drop(other);
        finish_tx.send(()).unwrap();
        assert_eq!(worker.join().unwrap().unwrap_err(), "publication failed");
        let held_again = host.hold(task, Hold::Apply, |_| Ok(())).unwrap();
        drop(held_again);
    }

    fn engine(name: &str) -> EngineChoice {
        EngineChoice::parse(name).unwrap()
    }

    #[test]
    fn a_task_of_an_earlier_launch_is_deleted_without_a_session() {
        let dir = tempfile::tempdir().unwrap();
        let host = HarnessHost::open(dir.path().to_path_buf());
        let folder = workspace::session_folder(dir.path(), "desk-earlier-1").unwrap();
        host.delete("desk-earlier-1").unwrap();
        assert!(!folder.exists());
        // Asked again, it has nothing left to do.
        host.delete("desk-earlier-1").unwrap();
    }

    #[test]
    fn a_refused_deletion_keeps_the_project_less_sessions_files() {
        let dir = tempfile::tempdir().unwrap();
        let host = HarnessHost::open(dir.path().to_path_buf());
        let task = "pending-apply";
        let folder = workspace::session_folder(dir.path(), task).unwrap();
        std::fs::write(folder.join("keep.txt"), "keep contents").unwrap();
        let journal = host.ready_ref().unwrap().harness.journal();
        journal
            .append(
                task,
                None,
                "task.created",
                serde_json::json!({
                    "repo": folder, "inPlace": true
                }),
            )
            .unwrap();
        journal
            .append(
                task,
                None,
                "task.apply_intent",
                serde_json::json!({
                    "from": "a", "to": "b"
                }),
            )
            .unwrap();

        let refusal = host.delete(task).unwrap_err();
        assert!(refusal.contains("apply"), "{refusal}");
        assert_eq!(
            std::fs::read_to_string(folder.join("keep.txt")).unwrap(),
            "keep contents"
        );
        assert_eq!(journal.task_events(task).unwrap().len(), 2);
    }

    #[test]
    fn a_task_being_deleted_cannot_start_or_come_back() {
        let dir = tempfile::tempdir().unwrap();
        let host = HarnessHost::open(dir.path().to_path_buf());
        let task = "desk-race-1";
        let turn = || Turn {
            runtime: None,
            review: None,
            request_review: false,
            unattended: false,
            attended: false,
            output_schema: None,
            limits: Default::default(),
            consigne: "suite".into(),
            attachments: Vec::new(),
            images: Vec::new(),
            model: None,
            permission_mode: None,
        };
        let resume = || host.resume(task.into(), engine("codex"), None, None, turn(), false);
        let held = Hold::Deletion.refusal(task);

        let deletion = host.reserve_deletion(task).unwrap();
        assert_eq!(resume().unwrap_err(), held);
        let start = host.start(
            task.into(),
            dir.path(),
            engine("codex"),
            AccountId::default(),
            None,
            workspace::Placement::Folder,
            PermissionMode::default(),
            turn(),
            false,
        );
        assert_eq!(start.unwrap_err(), held);
        assert_eq!(host.delete(task).unwrap_err(), held);

        // Freed when the deletion ends, even by a failure.
        drop(deletion);
        assert_ne!(resume().unwrap_err(), held);
        host.delete(task).unwrap();
        assert_ne!(resume().unwrap_err(), held);
    }

    /// Created on one account, switched to another, closed, then reopened by a window
    /// that names none (one that imported the task from the machine): the switch holds.
    #[test]
    fn a_reopened_task_goes_on_with_the_account_it_was_switched_to() {
        let dir = tempfile::tempdir().unwrap();
        let host = HarnessHost::open(dir.path().to_path_buf());
        let harness = &host.ready_ref().unwrap().harness;
        let task = "desk-switched-1";
        let journal = harness.journal();
        journal
            .append(
                task,
                None,
                "task.created",
                serde_json::json!({ "account": "travail-1" }),
            )
            .unwrap();
        journal
            .append(task, Some(1), "engine.claude.init", serde_json::json!({}))
            .unwrap();
        harness
            .record_engine_change(task, "claude", "perso-2", "claude-perso-2", journaled_alias)
            .unwrap();
        journal
            .append(task, None, "task.closed", serde_json::json!({}))
            .unwrap();
        let account = |named: Option<&str>, engine| {
            resume_account(
                harness,
                task,
                engine,
                named.map(|id| AccountId::parse(id).unwrap()),
            )
            .unwrap()
            .map(|id| id.to_string())
        };
        assert_eq!(account(None, engine("claude")).as_deref(), Some("perso-2"));
        // A switch chosen in the window names its account, which wins.
        assert_eq!(
            account(Some("equipe-3"), engine("claude")).as_deref(),
            Some("equipe-3")
        );
        // Another engine never takes this one's account, even one of the same name.
        let other = account(None, engine("codex"));
        assert!(other.is_none_or(|id| id == AccountId::default().to_string()));
        // A journal older than the accounts: the default one.
        journal
            .append("desk-old-1", None, "task.created", serde_json::json!({}))
            .unwrap();
        let old = resume_account(harness, "desk-old-1", engine("claude"), None).unwrap();
        assert!(old.unwrap().is_default());
    }

    /// A task journaled on an instance goes on with it, not with the one its account would
    /// map to; another engine never takes it.
    #[test]
    fn a_reopened_task_keeps_its_journaled_instance_on_its_engine() {
        let dir = tempfile::tempdir().unwrap();
        let host = HarnessHost::open(dir.path().to_path_buf());
        let harness = &host.ready_ref().unwrap().harness;
        let task = "desk-key-2";
        harness
            .journal()
            .append(
                task,
                None,
                "task.created",
                serde_json::json!({ "account": "claude-cle", "instance": "claude-cle" }),
            )
            .unwrap();
        harness
            .journal()
            .append(task, Some(1), "engine.claude.init", serde_json::json!({}))
            .unwrap();
        let kept = resume_instance(harness, task, engine("claude")).unwrap();
        assert_eq!(kept.as_ref().map(InstanceId::as_str), Some("claude-cle"));
        assert_eq!(
            resume_instance(harness, task, engine("codex")).unwrap(),
            None
        );
        // A journal older than the instances names none: its account decides.
        harness
            .journal()
            .append("desk-old-3", None, "task.created", serde_json::json!({}))
            .unwrap();
        assert_eq!(
            resume_instance(harness, "desk-old-3", engine("claude")).unwrap(),
            None
        );
        // Resumed on it: the instance is gone here, refused with why, nothing journaled.
        let refused = host
            .bind_instance(engine("claude"), kept.as_ref(), &AccountId::default())
            .unwrap_err();
        assert!(refused.contains("claude-cle"), "{refused}");
    }

    /// A task of OpenCode's former native driver is refused, whatever engine reopens it,
    /// before the journal says anything; one that ran on OpenCode through ACP is not.
    #[test]
    fn a_task_of_the_native_opencode_driver_refuses_to_reopen() {
        let dir = tempfile::tempdir().unwrap();
        let host = HarnessHost::open(dir.path().to_path_buf());
        let journal = host.ready_ref().unwrap().harness.journal();
        let created = serde_json::json!({ "repo": dir.path() });
        for (task, isolation) in [("desk-native-1", "native"), ("desk-acp-1", "kernel")] {
            journal
                .append(task, None, "task.created", created.clone())
                .unwrap();
            journal
                .append(
                    task,
                    Some(1),
                    "engine.opencode.isolation",
                    serde_json::json!({ "isolation": isolation }),
                )
                .unwrap();
        }
        let resume = |task: &str, engine_id: &str| {
            host.resume(
                task.into(),
                engine(engine_id),
                None,
                None,
                crate::attachments::Turn {
                    runtime: None,
                    review: None,
                    request_review: false,
                    unattended: false,
                    attended: false,
                    output_schema: None,
                    limits: Default::default(),
                    consigne: "suite".into(),
                    attachments: Vec::new(),
                    images: Vec::new(),
                    model: None,
                    permission_mode: None,
                },
                false,
            )
        };
        for engine_id in ["opencode", "codex"] {
            let refused = resume("desk-native-1", engine_id).unwrap_err();
            assert!(
                refused.contains("former native OpenCode driver")
                    && refused.contains("new session"),
                "{refused}"
            );
        }
        let kinds = journal.task_events("desk-native-1").unwrap();
        assert_eq!(kinds.len(), 2, "nothing journaled: {kinds:?}");
        assert_eq!(
            refuse_native_opencode(journal, "desk-acp-1"),
            Ok(()),
            "an OpenCode task over ACP reopens"
        );
    }

    /// A task that ran on Antigravity is refused by a build without `agy`, in French and
    /// whatever engine reopens it, before the journal says anything; another task is not.
    #[cfg(not(feature = "agy"))]
    #[test]
    fn a_task_of_agy_refuses_to_reopen_without_the_feature() {
        let dir = tempfile::tempdir().unwrap();
        let host = HarnessHost::open(dir.path().to_path_buf());
        let journal = host.ready_ref().unwrap().harness.journal();
        let created = serde_json::json!({ "repo": dir.path() });
        for (task, kind, payload) in [
            ("desk-agy-1", "engine.agy.usage", serde_json::json!({})),
            (
                "desk-agy-2",
                "task.engine_changed",
                serde_json::json!({ "from": "agy", "to": "codex" }),
            ),
            ("desk-codex-1", "engine.codex.usage", serde_json::json!({})),
        ] {
            journal
                .append(task, None, "task.created", created.clone())
                .unwrap();
            journal.append(task, Some(1), kind, payload).unwrap();
        }
        for task in ["desk-agy-1", "desk-agy-2"] {
            for engine_id in ["codex", "opencode"] {
                let refused = host
                    .resume(
                        task.into(),
                        engine(engine_id),
                        None,
                        None,
                        crate::attachments::Turn {
                            runtime: None,
                            review: None,
                            request_review: false,
                            unattended: false,
                            attended: false,
                            output_schema: None,
                            limits: Default::default(),
                            consigne: "suite".into(),
                            attachments: Vec::new(),
                            images: Vec::new(),
                            model: None,
                            permission_mode: None,
                        },
                        false,
                    )
                    .unwrap_err();
                assert!(
                    refused.contains("Antigravity (agy), on standby")
                        && refused.contains("new session"),
                    "{refused}"
                );
            }
            let events = journal.task_events(task).unwrap();
            assert_eq!(events.len(), 2, "nothing journaled: {events:?}");
        }
        let harness = &host.ready_ref().unwrap().harness;
        assert!(harness.refuse_standby("desk-codex-1").is_ok());
    }

    /// A journal older than the instances goes on with the one its engine and account
    /// map to, and the switch notes both sides of it; an older app's reader skips them.
    #[test]
    fn an_old_journal_resumes_on_the_instance_of_its_engine_and_account() {
        let dir = tempfile::tempdir().unwrap();
        let host = HarnessHost::open(dir.path().to_path_buf());
        let harness = &host.ready_ref().unwrap().harness;
        let journal = harness.journal();
        let task = "desk-old-2";
        journal
            .append(
                task,
                None,
                "task.created",
                serde_json::json!({ "account": "travail-1" }),
            )
            .unwrap();
        journal
            .append(task, Some(1), "engine.claude.init", serde_json::json!({}))
            .unwrap();
        assert_eq!(harness.task_instance(task).unwrap(), None);
        let resumed = |engine| {
            let account = resume_account(harness, task, engine, None)
                .unwrap()
                .unwrap_or_default();
            providers::instance_of(engine, &account).to_string()
        };
        assert_eq!(resumed(engine("claude")), "claude-travail-1");
        assert_eq!(resumed(engine("codex")), "codex");
        // Reopened where it ran: nothing to note, the old journal stays as it was.
        harness
            .record_engine_change(
                task,
                "claude",
                "travail-1",
                "claude-travail-1",
                journaled_alias,
            )
            .unwrap();
        let changes = || {
            journal
                .task_events(task)
                .unwrap()
                .into_iter()
                .filter(|e| e.kind == "task.engine_changed")
                .map(|e| e.payload)
                .collect::<Vec<_>>()
        };
        assert!(changes().is_empty());
        // To Codex: the side it leaves is resolved from engine and account.
        harness
            .record_engine_change(task, "codex", "default", "codex", journaled_alias)
            .unwrap();
        assert_eq!(
            changes(),
            [serde_json::json!({
                "from": "claude", "to": "codex", "fromAccount": "travail-1", "toAccount": "default",
                "fromInstance": "claude-travail-1", "toInstance": "codex",
            })]
        );
        assert_eq!(
            harness.task_instance(task).unwrap().as_deref(),
            Some("codex")
        );
        // What an older app reads of that change: the fields it knows, the rest ignored.
        #[derive(serde::Deserialize, Debug, PartialEq)]
        #[serde(rename_all = "camelCase")]
        struct OlderChange {
            from: String,
            to: String,
            from_account: Option<String>,
            to_account: Option<String>,
        }
        let older: OlderChange = serde_json::from_value(changes()[0].clone()).unwrap();
        assert_eq!(older.to_account.as_deref(), Some("default"));
        assert_eq!(older.from_account.as_deref(), Some("travail-1"));
        assert_eq!(
            (older.from.as_str(), older.to.as_str()),
            ("claude", "codex")
        );
        // An engine or account this build does not know has no alias.
        assert_eq!(journaled_alias("absent", "default"), None);
        assert_eq!(journaled_alias("claude", "../x"), None);
    }
}
