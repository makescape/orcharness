//! Workers (DEV-ESC-71): agents that write, started by the model of a coordinating
//! task with `spawn_task`, waited for with `wait` and read with `result`. Unlike a
//! sub-agent (`delegate`), a worker is a real task: its own detached worktree of the
//! coordinator's repository, kernel, cards, checkpoints and journal, run as a session
//! of the host ([`WorkerSource`]) that the user sees, answers and applies.
//!
//! - [`spawn`]: checks, base, creation of the worker's task, its first message
//! - [`status`]: where a worker stands, from its journal and its session; `wait`
//! - [`result`]: its report, checkpoints and diff, for the coordinator's model
//!
//! What holds: depth 1 (a worker never gets the tools), a mode never wider than the
//! coordinator's (its own, taken at start), cards that go to the human through the
//! [`crate::permissions::Approver`] like any task's, never to the coordinator, and
//! nothing written into the project except through « Appliquer au projet ».
//!
//! The tools themselves ([`spawn`], [`status`], [`result`], [`Harness::worker_tool`]) come
//! with the `orchestration` feature only. Without it, what stays reads what past sessions
//! journaled (a worker's coordinator, a coordinator's workers) and stops the workers
//! of a coordinator whose sessions this host still runs.
#[cfg(feature = "orchestration")]
pub(in crate::harness) mod named;
#[cfg(feature = "orchestration")]
mod result;
#[cfg(feature = "orchestration")]
mod spawn;
#[cfg(feature = "orchestration")]
mod status;
#[cfg(all(test, feature = "orchestration"))]
mod tests;

#[cfg(feature = "orchestration")]
pub(in crate::harness) use spawn::{check_coordinator, launch, PlanSlot, Spawn};
#[cfg(feature = "orchestration")]
pub(in crate::harness) use status::pending_card;
#[cfg(feature = "orchestration")]
pub use status::{worker_status, WorkerStatus, WorkerStep};

use super::{Harness, HarnessError, Task};
use crate::engine::ModelChoice;
use serde_json::{json, Value};

/// Runs the sessions of workers. The host owns engines, accounts and sessions; the
/// harness creates the worker's task and decides everything else.
pub trait WorkerSource: Send + Sync {
    /// The registry id of the coordinator's engine: a worker without one runs on it.
    fn home_engine(&self) -> String;

    /// The engines a worker may run on; empty when it does not say.
    fn engines(&self) -> Vec<String> {
        Vec::new()
    }

    /// Engines left out of [`Self::engines`] because they act with their own tools,
    /// outside the isolated kernel, while the coordinator is kernel-isolated: refused by
    /// name, saying why. Empty when none is.
    fn withheld(&self) -> Vec<String> {
        Vec::new()
    }

    /// The account a worker on `engine` runs on, journaled in its `task.created`: the
    /// coordinator's for an engine with several, `None` for an engine with one.
    fn account(&self, engine: &str) -> Result<Option<String>, String>;

    /// The provider instance a worker on `engine` runs on, journaled beside its account
    /// as an opaque id; `None` for a host that knows no instances.
    fn instance(&self, _engine: &str) -> Result<Option<String>, String> {
        Ok(None)
    }

    /// Runs the session of the worker on `task`, which the harness created: connects
    /// its engine and sends `start.prompt` as its first message, in the background.
    /// A failure after this returns is the session's: [`Self::state`] says it.
    fn start(&self, task: Task, start: WorkerStart) -> Result<(), String>;

    /// Where the session of `task_id` is now.
    fn state(&self, task_id: &str) -> WorkerState;

    /// Stops the worker: its cards refused, its cell interrupted, its session closed
    /// at the end of its turn. Its worktree, checkpoints and journal stay.
    fn stop(&self, task_id: &str);
}

/// What a worker's session is told before its first message.
#[derive(Debug, Clone)]
pub struct WorkerStart {
    /// Task ID of the coordinator that launched the worker.
    pub coordinator: String,
    /// Registry id.
    pub engine: String,
    /// Effective model, effort and speed choices for the worker's engine.
    pub choice: ModelChoice,
    /// For the engine's instructions: [`crate::engine::WORKER_NOTE`], then the declared
    /// agent's own instructions.
    pub notes: String,
    /// First user prompt assigned to the worker.
    pub prompt: String,
}

/// The session of a worker, as the host runs it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WorkerState {
    /// Starting or in a turn.
    Working,
    /// Waiting for a message: its turn is over.
    Idle,
    /// It never started: why.
    Failed(String),
    /// Closed, or not run by this host (a launch of the app before).
    Closed,
}

/// A worker of a coordinator, as `worker.spawned` journaled it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkerRecord {
    /// Identifier of the worker task.
    pub task: String,
    /// Worker's label in the coordinator's journal.
    pub title: String,
    /// Registry ID of the worker's selected engine.
    pub engine: String,
}

/// Why a worker tool did nothing: told to the model, or the journal failing.
#[cfg(feature = "orchestration")]
pub(in crate::harness) enum Refusal {
    Model(String),
    Harness(HarnessError),
}

#[cfg(feature = "orchestration")]
impl From<HarnessError> for Refusal {
    fn from(error: HarnessError) -> Self {
        Self::Harness(error)
    }
}

/// What a worker tool tells the model, and what taints the coordinator with it.
#[cfg(feature = "orchestration")]
#[derive(Default)]
pub(in crate::harness) struct WorkerReply {
    pub text: String,
    pub sources: Vec<crate::taint::TaintSource>,
}

#[cfg(feature = "orchestration")]
impl From<(String, Vec<crate::taint::TaintSource>)> for WorkerReply {
    fn from((text, sources): (String, Vec<crate::taint::TaintSource>)) -> Self {
        Self { text, sources }
    }
}

/// The coordinator of a task, from the payload of its `task.created`.
pub(super) fn journaled_coordinator(created: &Value) -> Option<String> {
    journaled_coordinator_of(&created["worker"])
}

/// The coordinator named in the `worker` of a `task.created`.
pub(super) fn journaled_coordinator_of(worker: &Value) -> Option<String> {
    worker["coordinator"].as_str().map(str::to_owned)
}

impl Harness {
    /// The latest writing-worker opt-in for this coordinator. Old sessions are solo.
    pub fn workers_enabled(&self, task_id: &str) -> Result<bool, HarnessError> {
        let events = self.journal.task_events(task_id)?;
        Ok(events
            .iter()
            .rev()
            .find(|event| event.kind == "task.workers")
            .is_some_and(|event| event.payload["enabled"] == true))
    }

    /// Persist the effective preference before a coordinator's first turn in this session.
    pub fn record_workers_enabled(&self, task_id: &str, enabled: bool) -> Result<(), HarnessError> {
        if self.workers_enabled(task_id)? != enabled {
            self.record(task_id, None, "task.workers", json!({"enabled": enabled}))?;
        }
        Ok(())
    }

    /// The workers `coordinator` started, oldest first, from its journal: a reopened
    /// coordinator finds them again.
    pub fn workers_of(&self, coordinator: &str) -> Result<Vec<WorkerRecord>, HarnessError> {
        let events = self.journal.task_events(coordinator)?;
        Ok(events
            .iter()
            .filter(|e| e.kind == "worker.spawned")
            .filter_map(|e| {
                let field = |key: &str| e.payload[key].as_str().map(str::to_owned);
                Some(WorkerRecord {
                    task: field("task")?,
                    title: field("title").unwrap_or_default(),
                    engine: field("engine").unwrap_or_default(),
                })
            })
            .collect())
    }

    /// Stops every worker of `coordinator` whose session is open, when the coordinator
    /// is interrupted or deleted, or its plan is stopped. Closing the coordinator
    /// leaves its workers running. Each stopped worker stays a session the user can
    /// resume, apply or delete. Returns the workers stopped.
    pub fn stop_workers(
        &self,
        coordinator: &str,
        source: &dyn WorkerSource,
        reason: &str,
    ) -> Result<Vec<String>, HarnessError> {
        let mut stopped = Vec::new();
        let mut journal_error = None;
        for worker in self.workers_of(coordinator)? {
            // A mission attempt is retired only through its own stop proof.
            #[cfg(feature = "orchestration")]
            if self.is_mission_worker(&worker.task)? {
                continue;
            }
            if !matches!(
                source.state(&worker.task),
                WorkerState::Working | WorkerState::Idle
            ) {
                continue;
            }
            source.stop(&worker.task);
            if let Err(error) = self.record(
                coordinator,
                None,
                "worker.stopped",
                json!({ "task": worker.task, "title": worker.title, "reason": reason }),
            ) {
                journal_error.get_or_insert(error);
            }
            stopped.push(worker.task);
        }
        match journal_error {
            Some(error) => Err(error),
            None => Ok(stopped),
        }
    }

    /// `spawn_task`, `plan_tasks`, `wait` or `result` of `task`'s model; its answer is journaled
    /// (`tool.result`) like a sub-agent's. Also returns what taints the coordinator.
    #[cfg(feature = "orchestration")]
    pub(super) fn worker_tool(
        &self,
        task: &mut Task,
        turn: u32,
        tool_id: &str,
        name: &str,
        input: &Value,
    ) -> Result<(Value, Vec<crate::taint::TaintSource>), HarnessError> {
        use crate::engine::{PLAN_TOOL, RESULT_TOOL, SPAWN_TASK_TOOL, WAIT_TOOL};
        use crate::taint::TaintSource;
        let started = std::time::Instant::now();
        let answered = match name {
            // The user interrupted this turn, which stopped its workers: starting others
            // would undo what they asked. `wait` says it at once, `result` still reads.
            SPAWN_TASK_TOOL | PLAN_TOOL if task.turn_control.interrupted() => {
                Err(Refusal::Model(format!(
                    "{name}: the user interrupted this turn and its workers were stopped; no \
worker starts now. Say where things stand and end your turn"
                )))
            }
            SPAWN_TASK_TOOL => self
                .spawn_task(task, turn, tool_id, input)
                .map(WorkerReply::from),
            PLAN_TOOL => self
                .declare_plan(task, turn, tool_id, input)
                .map(WorkerReply::from),
            WAIT_TOOL => self.wait_workers(task, turn, tool_id, input),
            RESULT_TOOL => self.worker_result(task, input),
            _ => Err(Refusal::Model(format!("{name} is not a worker tool"))),
        };
        let (status, reply) = match answered {
            Ok(reply) => ("ok", reply),
            Err(Refusal::Model(reason)) => ("error", WorkerReply::from((reason, Vec::new()))),
            Err(Refusal::Harness(error)) => return Err(error),
        };
        let WorkerReply { text, mut sources } = reply;
        let mut output = json!({
            "status": status,
            "stdout": text,
            "durationMs": started.elapsed().as_millis() as u64,
        });
        // The coordinator's values; `result` sanitized with the worker's own and the
        // coordinator's already, in one pass, with the task its name resolved to.
        let cleaned = task.secrets.values().sanitize_value(&mut output);
        if cleaned.redacted {
            sources.push(TaintSource::redacted("worker", None));
        }
        for hit in cleaned.hits {
            sources.push(TaintSource::masked("worker", None, &hit));
        }
        self.record(
            &task.id,
            Some(turn),
            "tool.result",
            json!({ "toolId": tool_id, "status": status, "output": output["stdout"] }),
        )?;
        Ok((output, sources))
    }
}
