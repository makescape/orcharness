//! The life of a task: start, resume, send, interrupt, close, delete.

use crate::attachments::Turn;
use crate::engines::AccountId;
use crate::engines::EngineChoice;
use crate::hub::TaskState;
use crate::providers::{self, InstanceId};
use crate::session::{journaled_alias, EngineSwitch, Origin, Session, Spec, TaskView};
use crate::start_admission::{Admission, Started};
use crate::workers::HostWorkers;
use crate::HarnessHost;
use orcharness_kernel_core::harness::placement as workspace;
use orcharness_kernel_core::harness::{Applied, GoalLimits, GoalSpec};
use orcharness_kernel_core::permissions::PermissionMode;
use orcharness_kernel_store::journal::Event;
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

/// The caller may prove its start, never choose text to pass to the model.
#[derive(Clone, Copy)]
pub(crate) enum TargetedStop {
    User,
    ScheduledTimeLimit,
}

impl TargetedStop {
    pub(crate) fn reason(self) -> &'static str {
        match self {
            Self::User => USER_STOP,
            Self::ScheduledTimeLimit => "scheduled time limit reached",
        }
    }

    pub(crate) fn denial(self) -> &'static str {
        match self {
            Self::User => "the user interrupted the task",
            Self::ScheduledTimeLimit => self.reason(),
        }
    }
}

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

/// What a closed task is reopened for ([`HarnessHost::reopen`]).
pub(crate) enum Opening<'a> {
    /// A message, its next turn, with the key of its request.
    Message(Box<Turn>, Option<&'a crate::attachments::RequestIdentity>),
    /// A closed, observed task. Only a new admission at this sequence may start it.
    AfterTurn(Box<Turn>, &'a crate::attachments::RequestIdentity, i64),
    /// A keyed message that must start a new conversation on the same instance.
    Fresh(Box<crate::session::fresh::Request>),
    /// Its goal: whether someone answers the cards, and what journals the goal, called once
    /// nothing known refuses the reopening.
    Goal(bool, JournalGoal<'a>),
}

pub(crate) type JournalGoal<'a> =
    Box<dyn FnOnce(&orcharness_kernel_core::Harness) -> Result<(), String> + 'a>;

fn goal_key(
    identity: &crate::attachments::RequestIdentity,
) -> orcharness_kernel_core::harness::GoalKey<'_> {
    orcharness_kernel_core::harness::GoalKey {
        key_digest: &identity.key_digest,
        request_digest: &identity.request_digest,
    }
}

pub(crate) fn goal_spec(call: orcharness_rpc::session::StartGoal) -> GoalSpec {
    let defaults = GoalLimits::default();
    GoalSpec {
        objective: call.objective,
        checks: call.checks.unwrap_or_default(),
        limits: call.limits.map(|limits| GoalLimits {
            continuations: limits.continuations.unwrap_or(defaults.continuations),
            seconds: limits.seconds.unwrap_or(defaults.seconds),
            tokens: limits.tokens,
        }),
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

    /// A goal for a session; its thread starts the first turn when idle. A closed session is
    /// reopened for it, as a message would ([`Self::start_goal`]).
    pub(crate) fn goal_set(
        &self,
        call: orcharness_rpc::session::GoalSet,
        identity: Option<&crate::attachments::RequestIdentity>,
    ) -> Result<orcharness_kernel_core::harness::GoalState, String> {
        let _work = self.ready_ref()?.reset.enter()?;
        let spec = goal_spec(orcharness_rpc::session::StartGoal {
            objective: call.objective,
            checks: call.checks,
            limits: call.limits,
        });
        let task_id = &call.task_id;
        self.start_goal(
            task_id,
            call.attended.unwrap_or_default(),
            identity,
            None,
            |harness, _| harness.set_goal_keyed(task_id, spec, identity.map(goal_key)),
        )
    }

    /// Pauses, resumes or otherwise controls the task's stored goal. A resume reopens a
    /// closed session, as [`Self::goal_set`] does.
    pub(crate) fn goal_control(
        &self,
        call: &orcharness_rpc::session::GoalControl,
        identity: Option<&crate::attachments::RequestIdentity>,
    ) -> Result<orcharness_kernel_core::harness::GoalState, String> {
        use orcharness_kernel_core::harness::GoalAction;
        let ready = self.ready_ref()?;
        let _work = ready.reset.enter()?;
        let task_id = call.task_id.as_str();
        let action = match call.action {
            orcharness_rpc::session::GoalAction::Pause => GoalAction::Pause,
            orcharness_rpc::session::GoalAction::Resume => GoalAction::Resume,
            orcharness_rpc::session::GoalAction::Clear => GoalAction::Clear,
        };
        let key = identity.map(goal_key);
        let expected = call.expected_goal_id.as_deref();
        if action == GoalAction::Resume {
            let attended = call.attended.unwrap_or_default();
            return self.start_goal(task_id, attended, identity, expected, |harness, open| {
                harness.control_goal_if_current(task_id, action, key, open, expected)
            });
        }
        let sessions = self.sessions()?;
        if let Some(key) = key {
            let asked = ready.harness.goal_request(task_id, key);
            if asked.map_err(|e| e.to_string())?.is_some() {
                drop(sessions);
                return self.goal_now(task_id);
            }
        }
        let open = sessions.get(task_id).is_some_and(|session| {
            matches!(session.view().state, TaskState::Idle | TaskState::Running)
        });
        ready
            .harness
            .control_goal_if_current(task_id, action, key, open, expected)
            .map_err(|e| e.to_string())?;
        drop(sessions);
        self.goal_now(task_id)
    }

    /// Journals what a client asks of a goal (`journal`: it sets one or resumes it) and has
    /// its session start the turn that follows. A closed session is reopened for it, like
    /// [`Self::resume_keyed`] does for a message: its folder (a released copy is made again),
    /// engine, model, account and permission mode are the journal's.
    ///
    /// All under the lock of the sessions. The goal is journaled last, once nothing known
    /// refuses the reopening; should the session then not open, the goal pauses with the
    /// reason. The same request (`identity`) journals nothing again: it only starts the
    /// turn that a stop cut before it began.
    fn start_goal(
        &self,
        task_id: &str,
        attended: bool,
        identity: Option<&crate::attachments::RequestIdentity>,
        expected_id: Option<&str>,
        journal: impl FnOnce(
            &orcharness_kernel_core::Harness,
            bool,
        ) -> Result<
            orcharness_kernel_core::harness::GoalState,
            orcharness_kernel_core::HarnessError,
        >,
    ) -> Result<orcharness_kernel_core::harness::GoalState, String> {
        use orcharness_kernel_core::harness::GoalRequest;
        let ready = self.ready_ref()?;
        let harness = &ready.harness;
        let mut sessions = self.sessions()?;
        self.refuse_held(task_id)?;
        self.refuse_prepared(task_id)?;
        let asked = identity
            .map(|identity| harness.goal_request(task_id, goal_key(identity)))
            .transpose()
            .map_err(|e| e.to_string())?
            .flatten();
        let open = sessions
            .get(task_id)
            .filter(|session| !session.stopped())
            .is_some();
        if asked == Some(GoalRequest::Settled) || (asked.is_some() && open) {
            drop(sessions);
            return self.goal_now(task_id);
        }
        let journal = |harness: &orcharness_kernel_core::Harness| match asked {
            Some(_) => Ok(()),
            None => journal(harness, open).map(drop).map_err(|e| e.to_string()),
        };
        if open {
            sessions[task_id].start_goal(|| journal(harness))?;
        } else {
            if expected_id.is_some() {
                harness
                    .goal_for_control(task_id, expected_id)
                    .map_err(|e| e.to_string())?;
            }
            let opening = Opening::Goal(attended, Box::new(journal));
            self.reopen_as_it_was(&mut sessions, task_id, opening)?;
        }
        drop(sessions);
        self.goal_now(task_id)
    }

    fn goal_now(
        &self,
        task_id: &str,
    ) -> Result<orcharness_kernel_core::harness::GoalState, String> {
        self.goal_get(task_id)?
            .ok_or_else(|| "goal: unreadable goal".into())
    }

    /// Returns the goal and its progress recorded for this task. An active goal whose
    /// session is closed starts nothing: it reads paused, for the client to offer its resume.
    pub fn goal_get(
        &self,
        task_id: &str,
    ) -> Result<Option<orcharness_kernel_core::harness::GoalState>, String> {
        use orcharness_kernel_core::harness::GoalStatus;
        let ready = self.ready_ref()?;
        let state = self.sessions()?.get(task_id).map(|s| s.view().state);
        // A newly spawned thread may not have journaled task.reopened yet. Its earlier
        // session may have stopped without a task.closed event.
        let working = matches!(state, Some(TaskState::Running | TaskState::Idle));
        let goal = ready.harness.goal_read(task_id, working);
        let Some(mut goal) = goal.map_err(|e| e.to_string())? else {
            return Ok(None);
        };
        if goal.status == GoalStatus::Active && !working && state != Some(TaskState::Starting) {
            goal.status = GoalStatus::Paused;
            goal.reason = Some("session closed: resume to continue".into());
        }
        Ok(Some(goal))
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

    /// What holds `task_id` now, if anything.
    pub(crate) fn hold_of(&self, task_id: &str) -> Result<Option<Hold>, String> {
        Ok(self.held()?.get(task_id).copied())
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
        self.hold(task_id, Hold::Deletion, |session| {
            // A worker still spawning during the sweep must see the interruption,
            // and a dismissed card must wake a turn that is already stopped.
            if let Some(session) = session {
                session.close_for_deletion();
            }
            Ok(())
        })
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
        let started = self.start_keyed(
            task_id,
            repo,
            engine,
            account,
            instance,
            expected,
            permission_mode,
            turn,
            None,
            workers,
            system,
            system_digest,
            mcp_disabled,
            ephemeral,
            (directories, false),
            None,
            code_mode,
            false,
            None,
        )?;
        match started {
            Started::Fresh(view) => Ok(view),
            Started::Admitted(_) => Err("a start without a key was answered as a keyed one".into()),
            Started::Refused(refused) => Err(refused.reason),
        }
    }

    /// [`Self::start_with_system`], admitted once under `identity` when the client gave a key
    /// (`start_admission`): its session and its first message together.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn start_keyed(
        &self,
        task_id: String,
        repo: &Path,
        engine: EngineChoice,
        account: AccountId,
        instance: Option<InstanceId>,
        expected: workspace::Placement,
        permission_mode: PermissionMode,
        turn: Turn,
        goal: Option<GoalSpec>,
        workers: bool,
        system: Option<&str>,
        system_digest: Option<&str>,
        mcp_disabled: &[String],
        ephemeral: bool,
        // The folders, and whether each write there is asked for ([`crate::roots`]).
        directories: (&[PathBuf], bool),
        reader: Option<orcharness_kernel_core::harness::WorktreeReader>,
        code_mode: bool,
        offline: bool,
        identity: Option<&crate::attachments::RequestIdentity>,
    ) -> Result<Started, String> {
        self.start_importing(
            task_id,
            repo,
            engine,
            account,
            instance,
            expected,
            permission_mode,
            turn,
            goal,
            workers,
            system,
            system_digest,
            mcp_disabled,
            ephemeral,
            directories,
            reader,
            code_mode,
            offline,
            identity,
            None,
        )
    }

    /// [`Self::start_keyed`] in a session that goes on in `import`, a conversation of the
    /// engine's own CLI ([`crate::native_import`]), or refuses it and starts nothing.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn start_importing(
        &self,
        task_id: String,
        repo: &Path,
        engine: EngineChoice,
        account: AccountId,
        instance: Option<InstanceId>,
        expected: workspace::Placement,
        permission_mode: PermissionMode,
        turn: Turn,
        goal: Option<GoalSpec>,
        workers: bool,
        system: Option<&str>,
        system_digest: Option<&str>,
        mcp_disabled: &[String],
        ephemeral: bool,
        (directories, asked): (&[PathBuf], bool),
        reader: Option<orcharness_kernel_core::harness::WorktreeReader>,
        code_mode: bool,
        offline: bool,
        identity: Option<&crate::attachments::RequestIdentity>,
        import: Option<crate::native_import::Import>,
    ) -> Result<Started, String> {
        let ready = self.ready_ref()?;
        turn.check_output_schema(engine.id(), permission_mode, ready.harness.goal_enabled())?;
        let _work = ready.reset.enter()?;
        if let Some(receipt) = &reader {
            if permission_mode != PermissionMode::Plan
                || expected != workspace::Placement::Folder
                || workers
                || engine.is_native()
                || system.is_some()
                || system_digest.is_some()
                || ephemeral
                || !directories.is_empty()
                || goal.is_some()
                || code_mode
            {
                return Err(
                    "A worktree reader needs its private folder and the Plan kernel alone".into(),
                );
            }
            self.refuse_held(&receipt.task_id)?;
            ready
                .harness
                .check_worktree_reader(repo, &task_id, receipt)
                .map_err(|e| e.to_string())?;
        }
        if offline {
            if permission_mode != PermissionMode::Plan
                || expected != workspace::Placement::Folder
                || reader.is_some()
                || workers
                || system.is_some()
                || system_digest.is_some()
                || goal.is_some()
                || import.is_some()
            {
                return Err("An offline session needs Plan mode in the folder it reads, with no worker, system, goal or imported conversation".into());
            }
            check_offline_engine(engine)?;
            ready
                .harness
                .check_offline(permission_mode)
                .map_err(|error| error.to_string())?;
        }
        if import.is_some() && (identity.is_none() || goal.is_some() || workers || system.is_some())
        {
            return Err(crate::native_import::PLAIN.into());
        }
        if ephemeral && workers {
            return Err("ephemeral sessions cannot start writing workers".into());
        }
        if ephemeral && identity.is_some() {
            return Err(
                "an ephemeral session keeps no journal to check its start by: it takes no \
                 idempotency key"
                    .into(),
            );
        }
        if !directories.is_empty() && (workers || system.is_some() || engine.is_native()) {
            return Err("Additional directories require a non-native session without workers or an orchestration system".into());
        }
        let mut directories = ready
            .harness
            .extra_directories(repo, permission_mode, directories)
            .map_err(|error| error.to_string())?;
        if asked {
            directories = directories.into_iter().map(|dir| dir.asked()).collect();
        }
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
            // First: a repeat finds its own session there, and is no new task.
            if let Some(identity) = identity {
                if let Some(answer) = self.admitted_start_among(&sessions, identity)? {
                    return Ok(Started::Admitted(answer));
                }
            }
            let prepared = ready.prepared.get(&task_id);
            if ((ephemeral || reader.is_some() || offline) && prepared.is_some())
                || (prepared.is_none() && sessions.contains_key(&task_id))
            {
                return Err(format!("task {task_id} already exists"));
            }
            let (mut spec, print) =
                self.new_task(&wanted, permission_mode, turn.runtime.as_ref())?;
            self.admit_org(&task_id, engine, &spec.bound, Some(permission_mode))?;
            let Some(prepared) = prepared else {
                spec.mcp_disabled = mcp_disabled.to_vec();
                spec.extra_directories = directories;
                spec.worktree_reader = reader;
                spec.offline = offline;
                if ephemeral {
                    ready
                        .harness
                        .journal()
                        .begin_ephemeral(&task_id)
                        .map_err(|e| e.to_string())?;
                    spec.postman = None;
                }
                if let Some(import) = &import {
                    if let Some(refused) = self.import_taken(&sessions, import)? {
                        return Ok(Started::Refused(refused));
                    }
                }
                // Every check passed, and nothing of the task exists yet.
                let admitted = match identity {
                    Some(identity) => {
                        let view = spec.first_view();
                        match self.admit_start(&sessions, identity, &view, true, offline)? {
                            Admission::New(answer) => Some(answer),
                            Admission::Repeated(answer) => return Ok(Started::Admitted(answer)),
                        }
                    }
                    None => None,
                };
                if let (Some(import), Some(identity)) = (import, identity) {
                    if let Some(refused) =
                        self.take_import(&sessions, &task_id, &import, identity)?
                    {
                        return Ok(Started::Refused(refused));
                    }
                    spec.import = Some(import);
                }
                let session = Session::start(
                    Arc::clone(&ready.harness),
                    Arc::clone(&ready.hub),
                    spec,
                    turn,
                    goal,
                    admitted.is_some(),
                );
                let session = match session {
                    Ok(session) => session,
                    Err(error) => {
                        if ephemeral {
                            ready.harness.journal().end_ephemeral(&task_id);
                        }
                        if let Some(identity) = identity {
                            self.withdraw_import(&task_id)?;
                            self.withdraw_start(identity, &task_id)?;
                        }
                        return Err(error);
                    }
                };
                let view = session.view();
                sessions.insert(task_id, session);
                return Ok(admitted.map_or(Started::Fresh(view), Started::Admitted));
            };
            // Set up ahead for exactly this (`harness_prepare`): only the turn is left to
            // run. Another mode comes with it, as with any later message.
            let serves = import.is_none()
                && directories.is_empty()
                && prepared.serves(&print, turn.model.as_ref());
            if let Some(session) = sessions.get(&task_id).filter(|_| serves) {
                if prepared.mode != permission_mode {
                    turn.permission_mode = Some(permission_mode);
                }
                if !mcp_disabled.is_empty() {
                    session.mcp_turn_off(mcp_disabled.to_vec());
                }
                let admitted = match identity {
                    Some(identity) => {
                        let mut view = session.view();
                        if view.state == TaskState::Idle {
                            view.state = TaskState::Running;
                        }
                        // An offline start takes no prepared session (above).
                        match self.admit_start(&sessions, identity, &view, false, false)? {
                            Admission::New(answer) => Some(answer),
                            Admission::Repeated(answer) => return Ok(Started::Admitted(answer)),
                        }
                    }
                    None => None,
                };
                match session.first_turn(turn, goal.clone(), admitted.is_some()) {
                    Ok(view) => {
                        ready.prepared.forget(&task_id);
                        return Ok(admitted.map_or(Started::Fresh(view), Started::Admitted));
                    }
                    Err(mut back) => {
                        // Nothing ran: the cold start below admits the key again.
                        if let Some(identity) = identity {
                            self.withdraw_start(identity, &task_id)?;
                        }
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
        // Before a worktree, a program or a key: nothing of a refused task ever exists.
        ready
            .harness
            .vet_org_start(
                new.task_id,
                engine.id(),
                bound.connection(),
                permission_mode,
            )
            .map_err(|error| error.to_string())?;
        let (placement, copy) = ready
            .harness
            .place_for(new.repo, new.expected, new.task_id)?;
        if new.workers {
            require_workers(
                engine,
                placement == workspace::Placement::Worktree && copy.is_none(),
            )?;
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
            copy,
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
            worktree_reader: None,
            offline: false,
            import: None,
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
            // A keyed start can outlive a crash before its very first event.
            // Reaping a preparation must never retire that earlier receipt.
            if !known.is_empty()
                || ready
                    .harness
                    .journal()
                    .has_start_admission(&task_id)
                    .map_err(|e| e.to_string())?
            {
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
    pub(crate) fn refuse_prepared(&self, task_id: &str) -> Result<(), String> {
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
        let opening = Opening::Message(Box::new(turn), identity);
        self.reopen(
            &mut sessions,
            task_id,
            engine,
            account,
            instance,
            opening,
            workers,
            code_mode,
        )
    }

    pub(crate) fn resume_after_turn(
        &self,
        call: &orcharness_rpc::session::ResumeAfterTurn,
        identity: &crate::attachments::RequestIdentity,
    ) -> Result<(), String> {
        let ready = self.ready_ref()?;
        let _work = ready.reset.enter()?;
        let mut sessions = self.sessions()?;
        let task = call.task_id.as_str();
        let queue = crate::session::queue::Queue {
            harness: Arc::clone(&ready.harness),
            dir: ready.data_dir.clone(),
        };
        // A receipt acknowledges admission, never dispatch or completion.
        // A retry after a host restart must not reopen an active or changed task.
        if queue.lookup(task, identity)?.is_some() {
            return Ok(());
        }
        self.refuse_held(task)?;
        if ready.approver.waiting().iter().any(|c| c.task_id == task)
            || ready
                .approver
                .waiting_questions()
                .iter()
                .any(|q| q.task_id == task)
        {
            return Err("answer the pending request before resuming".into());
        }
        let engine = self.engine_named(&call.engine)?;
        let events = ready
            .harness
            .journal()
            .task_events(task)
            .map_err(|e| e.to_string())?;
        let sandbox = resume_sandbox(&ready.flags).ok_or("resuming needs a sandboxed engine")?;
        check_resume_after_turn(call, &ready.data_dir, engine, sandbox, &events)?;
        let mut turn = crate::api::turn(
            call.consigne.clone(),
            vec![],
            vec![],
            None,
            None,
            None,
            Some(PermissionMode::Auto),
        )?;
        turn.attended = true;
        self.reopen(
            &mut sessions,
            task.to_owned(),
            engine,
            None,
            None,
            Opening::AfterTurn(Box::new(turn), identity, call.expected_last_seq),
            false,
            false,
        )
        .map(drop)
    }

    pub(crate) fn send_fresh(
        &self,
        task: &str,
        target: EngineTarget,
        request: crate::session::fresh::Request,
    ) -> Result<(), String> {
        let ready = self.ready_ref()?;
        let _work = ready.reset.enter()?;
        let mut sessions = self.sessions()?;
        let session = sessions
            .get(task)
            .filter(|s| s.view().state != TaskState::Closed);
        let queue = crate::session::queue::Queue {
            harness: Arc::clone(&ready.harness),
            dir: ready.data_dir.clone(),
        };
        if let Some(id) = queue.lookup(task, &request.identity)? {
            let events = ready
                .harness
                .journal()
                .task_events(task)
                .map_err(|e| e.to_string())?;
            if session.is_some()
                || events.iter().any(|e| {
                    orcharness_kernel_core::harness::mail::consumed_admission(e) == Some(&id)
                })
            {
                return Ok(());
            }
            // Admitted before a crash, never dispatched. Reopening recovers
            // that admission once, without appending another message.
        }
        self.refuse_held(task)?;
        self.refuse_during_update(target.engine.id())?;
        if !crate::session::fresh::supported(&ready.flags) || target.engine.id() != "claude" {
            return Err("fresh context needs the local Claude SDK".into());
        }
        if ready.approver.waiting().iter().any(|c| c.task_id == task)
            || ready
                .approver
                .waiting_questions()
                .iter()
                .any(|q| q.task_id == task)
        {
            return Err("fresh context: answer the pending request first".into());
        }
        let account = ready
            .harness
            .task_account(task)
            .map_err(|e| e.to_string())?;
        let instance = ready
            .harness
            .task_instance(task)
            .map_err(|e| e.to_string())?
            .ok_or("fresh context: the original provider instance is unknown")?;
        if ready
            .harness
            .task_engine(task)
            .map_err(|e| e.to_string())?
            .as_deref()
            != Some("claude")
            || target
                .account
                .as_ref()
                .is_some_and(|id| id.as_str() != account)
            || target
                .instance
                .as_ref()
                .is_some_and(|id| id.as_str() != instance)
        {
            return Err("fresh context cannot switch the engine, account or instance".into());
        }
        if let Some(session) = session {
            let view = session.view();
            if view.engine != "claude"
                || view.instance != instance
                || view.account.as_deref() != Some(&account)
            {
                return Err("fresh context: reopen the original Claude session".into());
            }
            self.admit_org_open(&view, request.turn.permission_mode)?;
            let answer = session.send_fresh(request)?;
            drop(sessions);
            return answer
                .recv()
                .map_err(|_| "the session closed during fresh context admission")?;
        }
        self.reopen(
            &mut sessions,
            task.into(),
            target.engine,
            None,
            None,
            Opening::Fresh(Box::new(request)),
            false,
            false,
        )
        .map(drop)
    }

    /// [`Self::reopen`] with what the journal says of the task: its engine, account and
    /// workers. Its folder, model and permission mode are always the journal's.
    pub(crate) fn reopen_as_it_was(
        &self,
        sessions: &mut HashMap<String, Session>,
        task_id: &str,
        opening: Opening,
    ) -> Result<TaskView, String> {
        let harness = &self.ready_ref()?.harness;
        created_repo(harness.journal(), task_id)?;
        let engine = harness
            .task_engine(task_id)
            .map_err(|e| e.to_string())?
            .ok_or("no engine has run for this task yet: send it a message first")?;
        let engine = self.engine_named(&engine)?;
        let workers = harness
            .workers_enabled(task_id)
            .map_err(|e| e.to_string())?;
        let task_id = task_id.to_owned();
        self.reopen(
            sessions, task_id, engine, None, None, opening, workers, false,
        )
    }

    /// Reopens a closed task for `opening`, the caller holding the sessions.
    #[allow(clippy::too_many_arguments)]
    fn reopen(
        &self,
        sessions: &mut HashMap<String, Session>,
        task_id: String,
        engine: EngineChoice,
        account: Option<AccountId>,
        instance: Option<InstanceId>,
        opening: Opening,
        workers: bool,
        code_mode: bool,
    ) -> Result<TaskView, String> {
        let ready = self.ready_ref()?;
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
        if let Opening::Message(_, Some(identity)) = &opening {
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
            } else if let Some(expected) = identity.expected_turn {
                // Checked again when the message is admitted; here, before anything of the
                // reopening is journaled.
                let stands = ready.harness.stands_at_turn(&task_id, expected);
                if stands.map_err(|e| e.to_string())?.is_none() {
                    return Err(orcharness_rpc::admission::EXPECTED_TURN_CHANGED.into());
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
        let from = ready
            .harness
            .task_engine(&task_id)
            .map_err(|error| error.to_string())?;
        let target = resume_target(self, &task_id, engine, from.as_deref(), account, instance)?;
        let asked = target.instance.as_ref().map(InstanceId::as_str);
        crate::native_import::stays(&ready.harness, &task_id, engine.id(), asked)?;
        // Checked before the journal says anything: a removed account or instance stops here.
        let bound = if matches!(opening, Opening::AfterTurn(..)) {
            if from.as_deref() != Some(engine.id())
                || target.instance.as_ref().map(InstanceId::as_str) != Some(engine.id())
                || target.account != AccountId::default()
            {
                return Err("the original engine or account changed".into());
            }
            let bound =
                self.bind_instance_read_only(engine, target.instance.as_ref(), &target.account)?;
            if !bound.account.is_default()
                || bound.home.is_some()
                || engine.instances().auth.first() != Some(&bound.entry.auth)
                || bound.entry.endpoint.is_some()
                || !bound.entry.environment.is_empty()
            {
                return Err("resuming needs the original default account".into());
            }
            bound
        } else {
            self.bind_instance(engine, target.instance.as_ref(), &target.account)?
        };
        let mode = match &opening {
            Opening::Message(turn, _) | Opening::AfterTurn(turn, ..) => turn.permission_mode,
            Opening::Fresh(request) => request.turn.permission_mode,
            Opening::Goal(..) => None,
        };
        self.admit_org(&task_id, engine, &bound, mode)?;
        let events = ready
            .harness
            .journal()
            .task_events(&task_id)
            .map_err(|error| error.to_string())?;
        let fresh_pending = events
            .iter()
            .rfind(|event| {
                event.kind == "turn.queued_by_user" && event.payload["freshContext"] == true
            })
            .filter(|event| {
                let Some(id) = event.payload["admissionId"].as_str() else {
                    return true;
                };
                !events.iter().any(|e| {
                    orcharness_kernel_core::harness::mail::consumed_admission(e) == Some(id)
                })
            });
        if fresh_pending.is_some() || matches!(opening, Opening::Fresh(_)) {
            let attended = match &opening {
                Opening::Fresh(_) => true,
                Opening::Message(turn, _) => {
                    turn.attended
                        && turn
                            .runtime
                            .as_ref()
                            .is_none_or(|runtime| runtime.claude_sdk != Some(false))
                }
                Opening::Goal(..) | Opening::AfterTurn(..) => false,
            };
            if !attended
                || workers
                || code_mode
                || fresh_pending.is_some_and(|request| {
                    events
                        .iter()
                        .any(|event| event.seq > request.seq && event.kind == "task.engine_changed")
                })
                || !crate::session::fresh::supported(&ready.flags)
                || engine.id() != "claude"
                || from.as_deref() != Some("claude")
                || ready
                    .harness
                    .task_account(&task_id)
                    .map_err(|e| e.to_string())?
                    != bound.account.as_str()
                || ready
                    .harness
                    .task_instance(&task_id)
                    .map_err(|e| e.to_string())?
                    .as_deref()
                    != Some(bound.id.as_str())
            {
                return Err(
                    "fresh context: reopen with the original Claude account and instance".into(),
                );
            }
        }
        let extra = if let Some(from) = from.filter(|from| from != engine.id()) {
            let name = EngineChoice::parse(&from)
                .map(EngineChoice::name)
                .unwrap_or(&from);
            let saved = crate::engine_restart::journaled_model(&events, engine.id())?;
            let turn = match &opening {
                Opening::Message(turn, _) => Some(turn),
                Opening::Fresh(_) => return Err("fresh context cannot switch engines".into()),
                Opening::AfterTurn(..) => return Err("resuming cannot switch engines".into()),
                Opening::Goal(..) => None,
            };
            let model = turn
                .and_then(|turn| turn.model.as_ref())
                .or(saved.as_ref())
                .and_then(|choice| choice.model.as_deref());
            let budget = crate::model_catalog::handoff_budget(
                &ready.data_dir,
                &bound.entry,
                model,
                turn.map_or(0, |turn| turn.consigne.len()),
            );
            let recap = ready
                .harness
                .engine_handoff(&events, name, engine.name(), budget, None)
                .map_err(|error| error.to_string())?;
            Some(serde_json::json!({"portable":true,"recap":recap}))
        } else {
            target.source
        };
        if !matches!(opening, Opening::Fresh(_) | Opening::AfterTurn(..)) && fresh_pending.is_none()
        {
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
        }
        let workers = workers
            .then(|| self.host_workers(Some((engine, bound.clone()))))
            .transpose()?;
        let spec = Spec {
            task_id: task_id.clone(),
            placement: workspace::Placement::Worktree,
            copy: None,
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
            worktree_reader: None,
            offline: false,
            import: None,
        };
        let (harness, hub) = (Arc::clone(&ready.harness), Arc::clone(&ready.hub));
        let session = match opening {
            Opening::AfterTurn(turn, identity, expected) => {
                let queue = crate::session::queue::Queue {
                    harness: Arc::clone(&ready.harness),
                    dir: ready.data_dir.clone(),
                };
                if !queue.accept_after_turn(&task_id, &turn, identity, expected)? {
                    return Ok(spec.first_view());
                }
                Session::spawn_keyed(harness, hub, spec, *turn, Some(identity), None)?
            }
            Opening::Fresh(request) => {
                let queue = crate::session::queue::Queue {
                    harness: Arc::clone(&ready.harness),
                    dir: ready.data_dir.clone(),
                };
                request.admit(&queue, &task_id, &spec.bound)?;
                Session::spawn_keyed(
                    harness,
                    hub,
                    spec,
                    request.turn,
                    Some(&request.identity),
                    None,
                )?
            }
            Opening::Message(turn, identity) => {
                let decides = identity.is_some_and(|identity| identity.decision.is_some());
                Session::spawn_keyed(harness, hub, spec, *turn, identity, None).inspect_err(
                    |error| {
                        if !decides {
                            return;
                        }
                        if let Err(error) = ready.harness.withdraw_decision(&task_id, error) {
                            eprintln!("[orcharness] decision on {task_id}: {error}");
                        }
                    },
                )?
            }
            Opening::Goal(attended, journal) => {
                journal(&harness)?;
                Session::reopen_for_goal(harness, hub, spec, attended).inspect_err(|error| {
                    if let Err(error) = ready.harness.goal_unopened(&task_id, error) {
                        eprintln!("[orcharness] goal of {task_id}: {error}");
                    }
                })?
            }
        };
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
        self.admit_org_open(&session.view(), turn.permission_mode)?;
        session.send(turn)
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
        self.admit_org_open(&session.view(), turn.permission_mode)?;
        session.send_keyed(turn, identity)
    }

    /// `harness_send_admission`: what became of a message, by the digest of its key.
    pub(crate) fn send_admission(
        &self,
        task_id: &str,
        key_digest: &str,
    ) -> Result<orcharness_rpc::admission::SendAdmissionView, String> {
        use orcharness_rpc::admission::{SendAdmissionView, SendState};
        let events = self
            .ready_ref()?
            .harness
            .journal()
            .task_events(task_id)
            .map_err(|e| e.to_string())?;
        // Never « not admitted » for a session this host does not know: that would allow a
        // second sending of a message it may have taken.
        if !events.iter().any(|event| event.kind == "task.created") {
            return Err("unknown session".into());
        }
        let Some(admitted) = events.iter().find(|event| {
            event.kind == "turn.queued_by_user"
                && event.payload["idempotencyKeyDigest"] == key_digest
        }) else {
            return Ok(SendAdmissionView {
                admitted: false,
                state: None,
                turn: None,
            });
        };
        let id = &admitted.payload["admissionId"];
        let of = |kind: &str| {
            events
                .iter()
                .find(|event| event.kind == kind && event.payload["admissionId"] == *id)
        };
        let started = of("turn.started").or_else(|| of("turn.admission_dispatched"));
        Ok(SendAdmissionView {
            admitted: true,
            state: Some(match started {
                _ if of("turn.admission_failed").is_some() => SendState::Failed,
                Some(_) => SendState::Started,
                None => SendState::Waiting,
            }),
            turn: started.and_then(|event| event.turn),
        })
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
        let target = resume_target(
            self,
            task_id,
            engine,
            Some(running.engine),
            target.account,
            target.instance,
        )?;
        let bound = self.bind_instance(engine, target.instance.as_ref(), &target.account)?;
        // Before the switch: the session stays on its engine, and the message with its client.
        self.admit_org(task_id, engine, &bound, turn.permission_mode)?;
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
        self.interrupt_with(task_id, Session::interrupt)
    }

    fn interrupt_with(
        &self,
        task_id: &str,
        interrupt: impl FnOnce(&Session) -> bool,
    ) -> Result<bool, String> {
        let ready = self.ready_ref()?;
        let interrupted = self.with_session(task_id, interrupt);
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
    /// stop is raised before interrupting the cell, both before the session takes its next
    /// turn. The subsequent sweep of cards and workers is still task-wide.
    /// `true` when a turn was admitted or something was interrupted.
    pub fn stop(&self, task_id: &str) -> Result<bool, String> {
        self.interrupt_with(task_id, |s| s.stop_and_interrupt(USER_STOP))
    }

    /// Pin the session throughout the creation check and targeted interruption.
    /// A separate checkout needs an admitted first command and no workers.
    /// This path never sweeps all the workers or cards of a task.
    pub(crate) fn stop_turn(
        &self,
        call: &orcharness_rpc::session::StopTurn,
        scheduled_key_digest: Option<&str>,
    ) -> Result<bool, String> {
        let ready = self.ready_ref()?;
        let sessions = self.sessions()?;
        let Some(session) = sessions.get(&call.task_id).filter(|s| !s.stopped()) else {
            return Ok(false);
        };
        let Some(created) = ready
            .harness
            .journal()
            .latest_task_kind(&call.task_id, "task.created")
            .map_err(|error| error.to_string())?
        else {
            return Ok(false);
        };
        if (created.seq, created.ts_ms) != (call.expected_created, call.expected_created_ms) {
            return Ok(false);
        }
        let journal = ready.harness.journal();
        let cause = if let Some(key) = scheduled_key_digest {
            if !scheduled_time_limit_allowed(journal, call, key).map_err(|e| e.to_string())? {
                return Ok(false);
            }
            TargetedStop::ScheduledTimeLimit
        } else {
            TargetedStop::User
        };
        if session.view().isolation != crate::engines::Isolation::Kernel
            || !targeted_stop_allowed(journal, &created, call).map_err(|e| e.to_string())?
        {
            return Err("targeted stop requires Kernel isolation and an in-place task or a keyed first turn without workers".into());
        }
        Ok(session.stop_matching_turn(call, &ready.approver, cause))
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
                reason: crate::worktree_release::CLOSE_FIRST.into(),
            });
        }
        ready
            .harness
            .release_worktree(task_id, preview)
            .map_err(|error| error.to_string())
    }

    /// Stops the task if it runs, then removes all of it. A request the engine
    /// makes meanwhile is refused too: the task would wait for an answer. The
    /// task stays held throughout: another window cannot bring it back halfway. Gives back
    /// what stays, when something does.
    pub fn delete(
        &self,
        task_id: &str,
    ) -> Result<Option<orcharness_rpc::variant_fork::DeletedSession>, String> {
        let ready = self.ready_ref()?;
        if ready.harness.journal().is_ephemeral(task_id) {
            return self.close_ephemeral(task_id).map(|()| None);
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
        // Its workers stop, and stay: deleting them is the user's choice, one by one.
        self.stop_workers(task_id, "deleted")?;
        let deadline = Instant::now() + STOP_TIMEOUT;
        loop {
            ready.approver.deny_task(task_id, "the task was deleted");
            let stopped = self
                .with_session(task_id, |s| {
                    // A cell may have been starting at the first interruption.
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
        let kept = ready
            .harness
            .delete_task_and_copy(task_id)
            .map_err(|e| e.to_string())?;
        self.sessions()?.remove(task_id);
        // A prepared task deleted before its first message: nothing of it is left.
        ready.prepared.forget(task_id);
        Ok(kept.map(crate::variant_fork::kept_copy))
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

    /// [`Self::answer`] with the folder the user was shown, if the client named one.
    pub(crate) fn answer_in_root(
        &self,
        card_id: &str,
        root_id: Option<&str>,
        answer: orcharness_kernel_core::permissions::Answer,
    ) -> Result<(), String> {
        let ready = self.ready_ref()?;
        let _work = ready.reset.enter()?;
        ready.approver.answer_in_root(card_id, root_id, answer)
    }

    /// A card refused by a client with nobody there (`orcli -p`): nobody's refusal.
    pub fn answer_unattended(&self, card_id: &str, note: Option<&str>) -> Result<(), String> {
        let ready = self.ready_ref()?;
        let _work = ready.reset.enter()?;
        ready.approver.answer_unattended(card_id, note)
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

struct ResumeTarget {
    instance: Option<InstanceId>,
    account: AccountId,
    /// Evidence for a change notice only. This engine need not have run.
    source: Option<serde_json::Value>,
}

pub(crate) fn resume_sandbox(flags: &orcharness_kernel_core::flags::Flags) -> Option<&'static str> {
    orcharness_kernel_sandbox::backend().filter(|_| {
        orcharness_kernel_core::engine::engine_sandboxed(flags)
            && orcharness_kernel_sandbox::partial_reason().is_none()
    })
}

/// A subscription is a list of live sessions. After a restart a closed task
/// may have no entry there, so the journal must prove the whole observation.
fn check_resume_after_turn(
    call: &orcharness_rpc::session::ResumeAfterTurn,
    data: &Path,
    engine: EngineChoice,
    sandbox: &str,
    events: &[Event],
) -> Result<(), String> {
    let changed = "session changed: reload it before resuming";
    let mut created = events.iter().filter(|e| e.kind == "task.created");
    let birth = created.next().ok_or(changed)?;
    if birth.task_id != call.task_id
        || birth.turn.is_some()
        || birth.seq != call.expected_created
        || birth.ts_ms != call.expected_created_ms
        || created.next().is_some()
        || events
            .last()
            .is_none_or(|e| e.seq != call.expected_last_seq)
        || events
            .iter()
            .rfind(|e| e.kind == "task.archive_set")
            .is_some_and(|e| e.payload["archived"] != false)
    {
        return Err(changed.into());
    }
    let p = &birth.payload;
    if p["inPlace"] != true
        || p["repo"] != call.repo
        || p["worktree"] != call.repo
        || !p.get("commonDir").is_some_and(serde_json::Value::is_null)
        || !p.get("worker").is_some_and(serde_json::Value::is_null)
        || [
            "extraDirectories",
            "extraDirectoryGrants",
            "worktreeReader",
            "system",
            "forkedFrom",
            "copy",
        ]
        .iter()
        .any(|field| p.get(field).is_some())
    {
        return Err("resuming needs the same independent project in place".into());
    }
    let project = Path::new(&call.repo);
    let history =
        orcharness_kernel_core::harness::folder_history(data, project).map_err(|_| changed)?;
    if !project.is_absolute()
        || !project.is_dir()
        || orcharness_kernel_platform::canonicalize(project)
            .as_deref()
            .ok()
            != Some(project)
        || p["gitDir"].as_str().map(Path::new) != Some(history.as_path())
        || !history.is_dir()
    {
        return Err("the original project or its history changed".into());
    }
    let account = if engine.has_accounts() {
        serde_json::Value::String(AccountId::default().to_string())
    } else {
        serde_json::Value::Null
    };
    let isolation = format!("engine.{}.isolation", call.engine);
    if engine.id() != call.engine
        || engine.isolation() != crate::engines::Isolation::Kernel
        || p["sandbox"] != sandbox
        || p["flags"]["engine.sandbox"]["on"] != true
        || p["instance"] != call.engine
        || p.get("account") != Some(&account)
        || p["permissionMode"] != "auto"
        || events
            .iter()
            .rfind(|e| e.kind == "task.mode_changed")
            .is_some_and(|e| e.payload["to"] != "auto")
        || !events
            .iter()
            .any(|e| e.kind == isolation && e.seq > birth.seq && e.seq < call.expected_started_seq)
        || events.iter().any(|e| {
            e.kind.starts_with("engine.")
                && e.kind.ends_with(".isolation")
                && (e.kind != isolation || e.payload["isolation"] != "kernel")
                || e.kind == "task.engine_changed"
                || e.kind == "task.workers" && e.payload["enabled"] != false
                || e.kind.starts_with("mission.")
        })
    {
        return Err(
            "resuming needs the original Kernel engine, default account and Auto mode".into(),
        );
    }
    if !resumable_end(call, events) {
        return Err("the last observed turn has no verified end".into());
    }
    if pending_resume_work(events) {
        return Err("finish pending requests and background commands before resuming".into());
    }
    Ok(())
}

fn resumable_end(call: &orcharness_rpc::session::ResumeAfterTurn, events: &[Event]) -> bool {
    let mut starts = events.iter().rev().filter(|e| e.kind == "turn.started");
    let Some(start) = starts.next() else {
        return false;
    };
    if start.seq != call.expected_started_seq
        || start.turn != Some(call.expected_turn)
        || starts.any(|e| e.turn.is_none_or(|n| n >= call.expected_turn))
        || events.iter().any(|e| {
            e.seq > start.seq
                && (e.turn.is_some_and(|n| n > call.expected_turn)
                    || matches!(
                        e.kind.as_str(),
                        "task.reopened" | "checkpoint.restored" | "task.rebased" | "plan.proposed"
                    ))
        })
    {
        return false;
    }
    let mut ends = events.iter().filter(|e| {
        (e.seq > start.seq || e.turn == start.turn)
            && matches!(
                e.kind.as_str(),
                "turn.finished" | "turn.failed" | "turn.interrupted"
            )
    });
    let Some(end) = ends.next() else { return false };
    if ends.next().is_some() || end.turn != start.turn || end.seq <= start.seq {
        return false;
    }
    // A turn.interrupted written by crash recovery merely seals a gap. A
    // queued turn can also fail as "interrupted" before leaving the host.
    end.kind == "turn.finished"
        || (end.kind == "turn.failed"
            && end.payload["reason"] == "interrupted"
            && interrupted_turn_settled(events, call.expected_created, start, end))
}

fn interrupted_turn_settled(events: &[Event], created: i64, start: &Event, end: &Event) -> bool {
    let relevant = |e: &Event| e.turn == start.turn || e.seq > start.seq;
    let mut prompts = events
        .iter()
        .filter(|e| relevant(e) && e.kind == "turn.prompt_accepted");
    let Some(prompt) = prompts.next() else {
        return false;
    };
    if prompts.next().is_some()
        || prompt.turn != start.turn
        || prompt.seq <= start.seq
        || prompt.seq >= end.seq
        || events.iter().any(|e| {
            relevant(e)
                && matches!(
                    e.kind.as_str(),
                    "turn.admission_failed"
                        | "turn.queued_by_user"
                        | "engine.execution_unconfirmed"
                )
        })
        || !settled_kernel_cells(events, prompt, end)
    {
        return false;
    }
    // A keyed launch owns the first turn directly. It has no user queue
    // entry. A failed launch followed by a manual message must not qualify.
    if start.turn == Some(1) {
        let mut admissions = events.iter().filter(|e| e.kind == "session.start_admitted");
        return admissions.next().is_some_and(|e| {
            e.seq > created
                && e.seq < start.seq
                && e.turn.is_none()
                && e.payload.as_object().is_some_and(|p| p.is_empty())
        }) && admissions.next().is_none()
            && start.payload.as_object().is_some_and(|p| {
                !p.contains_key("admissionId") && !p.contains_key("admissionPending")
            })
            && !events.iter().any(|e| {
                matches!(
                    e.kind.as_str(),
                    "session.start_no_turn"
                        | "session.start_failed"
                        | "turn.queued_by_user"
                        | "turn.admission_dispatched"
                        | "turn.admission_failed"
                        | "task.reopened"
                ) || e.kind == "task.closed" && e.seq < start.seq
            });
    }
    let Some(id) = start.payload["admissionId"]
        .as_str()
        .filter(|id| !id.trim().is_empty())
    else {
        return false;
    };
    let mut queued = events
        .iter()
        .filter(|e| e.kind == "turn.queued_by_user" && e.payload["admissionId"] == id);
    let mut dispatched = events.iter().filter(|e| {
        e.kind == "turn.admission_dispatched" && (relevant(e) || e.payload["admissionId"] == id)
    });
    start.payload["admissionPending"] == true
        && queued
            .next()
            .is_some_and(|e| e.turn.is_none() && e.seq > created && e.seq < start.seq)
        && queued.next().is_none()
        && dispatched.next().is_some_and(|e| {
            e.payload["admissionId"] == id
                && e.turn == start.turn
                && e.seq > start.seq
                && e.seq < prompt.seq
        })
        && dispatched.next().is_none()
        && !events.iter().any(|e| {
            e.seq < start.seq
                && matches!(e.kind.as_str(), "turn.started" | "turn.admission_failed")
                && e.payload["admissionId"] == id
        })
}

/// Permission to run a cell does not establish that the cell stopped. Only
/// its own result, before this turn ended, can close an execution.
fn settled_kernel_cells(events: &[Event], prompt: &Event, end: &Event) -> bool {
    let mut requested = std::collections::HashSet::new();
    let mut running = None;
    for event in events
        .iter()
        .filter(|e| e.turn == prompt.turn || e.seq > prompt.seq)
    {
        let p = &event.payload;
        match event.kind.as_str() {
            "tool.requested" if p["name"] == "run_code" => {}
            "tool.denied" => {
                if let Some(id) = p["toolId"].as_str() {
                    requested.remove(id);
                }
                continue;
            }
            "kernel.exec" | "kernel.result" => {}
            _ => continue,
        }
        let Some(id) = p["toolId"].as_str().filter(|id| !id.is_empty()) else {
            return false;
        };
        if event.turn != prompt.turn || event.seq <= prompt.seq || event.seq >= end.seq {
            return false;
        }
        match event.kind.as_str() {
            "tool.requested" => {
                if !requested.insert(id) {
                    return false;
                }
            }
            "kernel.exec" => {
                if running.replace(id).is_some() {
                    return false;
                }
            }
            _ => {
                if running.take() != Some(id)
                    || !matches!(
                        p["outcome"]["status"].as_str(),
                        Some(
                            "ok" | "error"
                                | "interrupted"
                                | "timed_out"
                                | "crashed"
                                | "memory_limit"
                                | "cpu_limit"
                        )
                    )
                {
                    return false;
                }
                requested.remove(id);
            }
        }
    }
    running.is_none() && requested.is_empty()
}

/// Read past the disappearance of a card from the live approver on restart.
/// Only a later answer for that request proves it is no longer pending.
fn pending_resume_work(events: &[Event]) -> bool {
    use std::collections::HashSet;
    let mut closed = HashSet::new();
    for event in events.iter().rev() {
        let p = &event.payload;
        let (kind, field, answer) = match event.kind.as_str() {
            "permission.card" | "project.trust_asked" => ("card", "id", false),
            "permission.decided" | "project.trusted" | "project.trust_declined" => {
                ("card", "cardId", true)
            }
            "question.asked" => ("question", "id", false),
            "question.answered" => ("question", "questionId", true),
            "question.unanswered" if p["skipped"] == true => ("question", "questionId", true),
            "kernel.job_started" => ("job", "id", false),
            "kernel.job_finished" => ("job", "id", true),
            _ => continue,
        };
        let Some(id) = p[field].as_str().filter(|s| !s.is_empty()) else {
            if !answer {
                return true;
            }
            continue;
        };
        if answer {
            closed.insert((kind, id));
        } else if !closed.remove(&(kind, id)) {
            return true;
        }
    }
    events
        .iter()
        .rfind(|e| {
            matches!(
                e.kind.as_str(),
                "user.shell_requested" | "user.shell_result"
            )
        })
        .is_some_and(|e| e.kind == "user.shell_requested")
}

/// Only an engine whose own tools are known to be off keeps an offline session's promise.
fn check_offline_engine(engine: EngineChoice) -> Result<(), String> {
    match !engine.is_native()
        && orcharness_kernel_core::harness::offline::ENGINES.contains(&engine.id())
    {
        true => Ok(()),
        false => Err(format!(
            "An offline session runs on Codex or Claude Code only, not on {}",
            engine.name()
        )),
    }
}

/// Inherit the journal's identity only on its own engine. A newly forked task
/// already has an instance, but no engine has run yet. Its owner identifies the
/// account's scope without inventing a previous turn or an engine handoff.
fn resume_target(
    host: &HarnessHost,
    task_id: &str,
    engine: EngineChoice,
    ran: Option<&str>,
    account: Option<AccountId>,
    instance: Option<InstanceId>,
) -> Result<ResumeTarget, String> {
    let offline = host.ready_ref()?.harness.task_offline(task_id);
    if offline.map_err(|error| error.to_string())? {
        check_offline_engine(engine)?;
    }
    let explicit = instance.is_some() || account.is_some();
    let mut target = ResumeTarget {
        instance,
        account: engine_account(engine, account),
        source: None,
    };
    if ran.is_some_and(|ran| explicit || ran != engine.id()) {
        return Ok(target);
    }
    let harness = &host.ready_ref()?.harness;
    let journaled = harness.task_instance(task_id).map_err(|e| e.to_string())?;
    if let (None, Some(saved)) = (ran, journaled.as_deref()) {
        let owner = InstanceId::parse(saved).and_then(|id| host.journaled_instance_engine(&id));
        match owner {
            Ok(owner) => {
                target.source = Some(serde_json::json!({"from":owner.id(),"fromInstance":saved}));
                if owner != engine {
                    return Ok(target);
                }
            }
            // An explicit choice inherits nothing. Its own binding is still mandatory.
            Err(_) if explicit => return Ok(target),
            Err(error) => return Err(error),
        }
    }
    if explicit {
        return Ok(target);
    }
    target.instance = journaled.as_deref().map(InstanceId::parse).transpose()?;
    let journaled = harness.task_account(task_id).map_err(|e| e.to_string())?;
    if ran.is_none() && target.instance.is_none() && journaled != AccountId::default().as_str() {
        return Err(
            "the saved account has no known engine: choose an account or instance explicitly"
                .into(),
        );
    }
    if engine.has_accounts() {
        target.account = AccountId::parse(&journaled).map_err(|e| e.to_string())?;
    }
    Ok(target)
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

/// Even in place, the deadline covers only the key's own first command.
/// Read under the sessions lock, which also guards deletion and task id reuse.
fn scheduled_time_limit_allowed(
    journal: &orcharness_kernel_store::journal::Journal,
    call: &orcharness_rpc::session::StopTurn,
    key_digest: &str,
) -> Result<bool, orcharness_kernel_store::journal::JournalError> {
    let task = &call.task_id;
    if call.expected_turn != 1
        || !journal
            .start_admission(key_digest)?
            .0
            .is_some_and(|row| !row.deleted && row.task_id == *task)
    {
        return Ok(false);
    }
    // Reject a session that continued long ago before reading its old prompts.
    if !journal
        .latest_task_kind(task, "turn.started")?
        .is_some_and(|e| e.turn == Some(1) && e.seq == call.expected_started_seq)
    {
        return Ok(false);
    }
    let mut events = journal.task_kinds(
        &[task],
        &[
            "task.created",
            "session.start_admitted",
            "session.start_no_turn",
            "session.start_failed",
            "task.reopened",
            "task.closed",
            "task.workers",
            "turn.started",
            "turn.finished",
            "turn.interrupted",
            "turn.failed",
        ],
    )?;
    events.retain(|e| e.kind != "task.workers" || e.payload["enabled"] != false);
    let [created, admitted, started] = events.as_slice() else {
        return Ok(false);
    };
    Ok(created.kind == "task.created"
        && created.turn.is_none()
        && created.seq == call.expected_created
        && created.ts_ms == call.expected_created_ms
        && created.payload["worker"].is_null()
        && admitted.kind == "session.start_admitted"
        && admitted.turn.is_none()
        && admitted.payload.as_object().is_some_and(|p| p.is_empty())
        && started.kind == "turn.started"
        && started.turn == Some(1)
        && started.seq == call.expected_started_seq
        && started
            .payload
            .as_object()
            .is_some_and(|p| !p.contains_key("admissionId") && !p.contains_key("admissionPending")))
}

/// In-place tasks cannot run writing workers. For a checkout the first command
/// must still belong to this creation, before any reopen or failed start. A
/// worker cannot use this path to impersonate its coordinator.
fn targeted_stop_allowed(
    journal: &orcharness_kernel_store::journal::Journal,
    created: &orcharness_kernel_store::journal::Event,
    call: &orcharness_rpc::session::StopTurn,
) -> Result<bool, orcharness_kernel_store::journal::JournalError> {
    let payload = &created.payload;
    let (Some(repo), Some(folder)) = (payload["repo"].as_str(), payload["worktree"].as_str())
    else {
        return Ok(false);
    };
    if repo.is_empty() || folder.is_empty() {
        return Ok(false);
    }
    if payload["inPlace"] == true {
        return Ok(folder == repo);
    }
    if payload["inPlace"] != false
        || folder == repo
        || !payload["worker"].is_null()
        || call.expected_turn != 1
    {
        return Ok(false);
    }
    let latest = |kind| journal.latest_task_kind(&call.task_id, kind);
    let Some(start) = latest("session.start_admitted")? else {
        return Ok(false);
    };
    Ok(start.turn.is_none()
        && created.seq < start.seq
        && start.seq < call.expected_started_seq
        && latest("session.start_no_turn")?.is_none()
        && latest("task.reopened")?.is_none()
        && latest("task.workers")?.is_none_or(|e| e.payload["enabled"] == false))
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
mod resume_tests;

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
    fn scheduled_time_limit_requires_the_keys_own_first_turn_in_both_placements() {
        use orcharness_kernel_store::journal::Journal;
        use serde_json::json;
        let dir = tempfile::tempdir().unwrap();
        let log = Journal::open(dir.path().join("journal.sqlite3")).unwrap();
        for in_place in [true, false] {
            for case in [
                "ready",
                "foreign-key",
                "deleted",
                "worker",
                "workers",
                "reopened",
                "without-marker",
                "two-markers",
                "marker-turn",
                "marker-data",
                "no-turn",
                "keyed-send",
                "pending-send",
                "late-marker",
                "first-failed",
                "finished",
                "two-starts",
                "next-turn",
            ] {
                let id = format!("desk-{in_place}-{case}");
                let key = format!("inser-rule:{id}");
                let identity = crate::rpc::request_identity(
                    "harness_start",
                    &json!({"taskId":id, "idempotencyKey":key}),
                )
                .unwrap()
                .unwrap();
                let digest = &identity.key_digest;
                let admitted = |task: &str, digest: &str| {
                    let (_, new) = log
                        .admit_start(
                            digest,
                            &identity.request_digest,
                            task,
                            json!({"taskId":task}),
                        )
                        .unwrap();
                    assert!(new);
                };
                let other = format!("other-{in_place}");
                admitted(if case == "foreign-key" { &other } else { &id }, digest);
                if case == "deleted" {
                    log.append(&id, None, "task.created", json!({})).unwrap();
                    log.delete_task(&id).unwrap();
                }
                if matches!(case, "foreign-key" | "deleted") {
                    admitted(&id, &format!("other-{digest}"));
                }
                let append = |turn, kind, payload| log.append(&id, turn, kind, payload).unwrap();
                let mut placement = json!({
                    "repo":"origin", "inPlace":in_place,
                    "worktree": if in_place { "origin" } else { "checkout" },
                });
                if case == "worker" {
                    placement["worker"] = json!({"coordinator":"owner"});
                }
                let created = append(None, "task.created", placement);
                if case == "workers" {
                    append(None, "task.workers", json!({"enabled":true}));
                }
                append(None, "task.workers", json!({"enabled":false}));
                append(None, "session.engine_ready", json!({}));
                if !matches!(case, "without-marker" | "late-marker") {
                    let turn = (case == "marker-turn").then_some(1);
                    let payload = if case == "marker-data" {
                        json!({"extra":true})
                    } else {
                        json!({})
                    };
                    append(turn, "session.start_admitted", payload);
                }
                let marker = match case {
                    "no-turn" => Some("session.start_no_turn"),
                    "first-failed" => Some("session.start_failed"),
                    "reopened" => Some("task.reopened"),
                    "two-markers" => Some("session.start_admitted"),
                    _ => None,
                };
                if let Some(marker) = marker {
                    append(None, marker, json!({}));
                }
                let payload = match case {
                    "keyed-send" => json!({"admissionId":"manual"}),
                    "pending-send" => json!({"admissionPending":true}),
                    _ => json!({"consigne":"work"}),
                };
                let started = append(Some(1), "turn.started", payload);
                let later = match case {
                    "two-starts" => Some((Some(1), "turn.started")),
                    "next-turn" => Some((Some(2), "turn.started")),
                    "finished" => Some((Some(1), "turn.finished")),
                    "late-marker" => Some((None, "session.start_admitted")),
                    _ => None,
                };
                if let Some((turn, kind)) = later {
                    append(turn, kind, json!({}));
                }
                let call = orcharness_rpc::session::StopTurn {
                    task_id: id.clone(),
                    expected_created: created.seq,
                    expected_created_ms: created.ts_ms,
                    expected_turn: 1,
                    expected_started_seq: started.seq,
                };
                let proof = |call: &orcharness_rpc::session::StopTurn| {
                    scheduled_time_limit_allowed(&log, call, digest).unwrap()
                };
                let last = log.last_seq().unwrap();
                assert_eq!(proof(&call), case == "ready", "{id}");
                if case == "ready" {
                    assert!(targeted_stop_allowed(&log, &created, &call).unwrap());
                    let mut stale = call.clone();
                    stale.expected_turn = 2;
                    assert!(!proof(&stale));
                    stale = call.clone();
                    stale.expected_created += 1;
                    assert!(!proof(&stale));
                    stale = call.clone();
                    stale.expected_created_ms += 1;
                    assert!(!proof(&stale));
                    stale = call.clone();
                    stale.expected_started_seq += 1;
                    assert!(!proof(&stale));
                    assert!(proof(&call));
                }
                assert_eq!(log.last_seq().unwrap(), last);
                assert!(!log
                    .task_events(&id)
                    .unwrap()
                    .iter()
                    .any(|e| e.payload.to_string().contains(&key)));
            }
        }
    }

    #[test]
    fn targeted_stop_requires_a_keyed_first_turn_and_no_workers_in_a_checkout() {
        use orcharness_kernel_store::journal::Journal;
        use serde_json::json;
        let dir = tempfile::tempdir().unwrap();
        let log = Journal::open(dir.path().join("journal.sqlite3")).unwrap();
        let created = log
            .append(
                "test",
                None,
                "task.created",
                json!({"inPlace": false, "repo": "origin", "worktree": "checkout"}),
            )
            .unwrap();
        let mut target = orcharness_rpc::session::StopTurn {
            task_id: "test".into(),
            expected_created: created.seq,
            expected_created_ms: created.ts_ms,
            expected_turn: 1,
            expected_started_seq: created.seq + 2,
        };
        let allowed = |event: &orcharness_kernel_store::journal::Event,
                       call: &orcharness_rpc::session::StopTurn| {
            targeted_stop_allowed(&log, event, call).unwrap()
        };
        assert!(!allowed(&created, &target));
        let admitted = log
            .append("test", None, "session.start_admitted", json!({}))
            .unwrap();
        let started = log
            .append("test", Some(1), "turn.started", json!({}))
            .unwrap();
        target.expected_started_seq = started.seq;
        assert!(allowed(&created, &target));
        for (field, invalid) in [
            ("worker", json!({"coordinator":"owner"})),
            ("inPlace", json!(true)),
            ("worktree", json!("origin")),
            ("repo", json!("")),
        ] {
            let mut other = created.clone();
            other.payload[field] = invalid;
            assert!(!allowed(&other, &target), "{field}");
        }
        target.expected_turn = 2;
        assert!(!allowed(&created, &target));
        target.expected_turn = 1;
        target.expected_started_seq = admitted.seq;
        assert!(!allowed(&created, &target));
        target.expected_started_seq = started.seq;
        log.append("test", None, "task.workers", json!({"enabled":true}))
            .unwrap();
        assert!(!allowed(&created, &target));
        log.append("test", None, "task.workers", json!({"enabled":false}))
            .unwrap();
        assert!(allowed(&created, &target));
        log.append("test", None, "task.reopened", json!({}))
            .unwrap();
        assert!(!allowed(&created, &target));
    }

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

    #[cfg(all(not(windows), not(feature = "server")))]
    #[test]
    fn deletion_signals_the_coordinator_before_the_worker_and_card_sweeps() {
        let dir = tempfile::tempdir().unwrap();
        let host = HarnessHost::open(dir.path().into());
        let task = "desk-deleting";
        let session = Session::reset_fixture(dir.path().into(), task, None);
        let control = orcharness_kernel_core::harness::TurnControl::default();
        *session.turn_control() = Some(control.clone());
        let _admitted = control.admit();
        host.sessions().unwrap().insert(task.into(), session);

        let _held = host.reserve_deletion(task).unwrap();
        assert!(control.interruptions() > 0);
        let probe = control.stop_probe();
        assert!(probe.check().is_err());
        assert_eq!(
            probe.take_seen().as_deref(),
            Some("its session was deleted")
        );
        let mut session = host.sessions().unwrap().remove(task).unwrap();
        let deadline = Instant::now() + Duration::from_secs(2);
        while !session.join_if_finished().unwrap() {
            assert!(Instant::now() < deadline);
            std::thread::yield_now();
        }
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

    fn reopened_target(
        host: &HarnessHost,
        task: &str,
        engine: EngineChoice,
        account: Option<AccountId>,
    ) -> (Option<InstanceId>, AccountId) {
        let ran = host.ready_ref().unwrap().harness.task_engine(task).unwrap();
        let target = resume_target(host, task, engine, ran.as_deref(), account, None).unwrap();
        (target.instance, target.account)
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
            reopened_target(
                &host,
                task,
                engine,
                named.map(|id| AccountId::parse(id).unwrap()),
            )
            .1
            .to_string()
        };
        assert_eq!(account(None, engine("claude")), "perso-2");
        // A switch chosen in the window names its account, which wins.
        assert_eq!(account(Some("equipe-3"), engine("claude")), "equipe-3");
        // Another engine never takes this one's account, even one of the same name.
        let other = account(None, engine("codex"));
        assert_eq!(other, AccountId::default().to_string());
        // A journal older than the accounts: the default one.
        journal
            .append("desk-old-1", None, "task.created", serde_json::json!({}))
            .unwrap();
        let old = reopened_target(&host, "desk-old-1", engine("claude"), None);
        assert!(old.1.is_default());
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
        let kept = reopened_target(&host, task, engine("claude"), None).0;
        assert_eq!(kept.as_ref().map(InstanceId::as_str), Some("claude-cle"));
        assert_eq!(reopened_target(&host, task, engine("codex"), None).0, None);
        // A journal older than the instances names none: its account decides.
        harness
            .journal()
            .append("desk-old-3", None, "task.created", serde_json::json!({}))
            .unwrap();
        assert_eq!(
            reopened_target(&host, "desk-old-3", engine("claude"), None).0,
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
            let account = reopened_target(&host, task, engine, None).1;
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
