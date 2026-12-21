//! Where a worker stands, from its journal and its session, and `wait`, which
//! returns once none of the workers it waits for is working any more.
use super::{Refusal, WorkerRecord, WorkerReply, WorkerState};
use crate::engine_tools::MAX_WAIT_SECS;
use crate::harness::{Harness, Task};
use orcharness_kernel_store::journal::Event;
use serde::{Deserialize, Serialize};
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

/// Between two looks at the workers of a `wait`.
const POLL: Duration = Duration::from_millis(250);

/// How a `wait` ends when the user interrupted the coordinator, during it or before.
const INTERRUPTED: &str = "Interrupted by the user.";
type WaitResult = (Vec<WorkerStatus>, WorkerReply);

/// What a worker is doing, in the words of the model.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case", tag = "state")]
pub enum WorkerStep {
    /// The worker is running its turn.
    Working,
    /// Its turn waits for a place of its engine (`HarnessConfig::max_agents`).
    Queued {
        /// Engine registry ID whose capacity the worker is waiting for.
        engine: String,
    },
    /// A card waits for the user, in the worker's session: what it asks.
    WaitingForUser {
        /// Summary of the action awaiting a human decision.
        request: String,
    },
    /// Its last turn ended.
    Done,
    /// Its last turn failed, or it never started.
    Failed {
        /// Diagnostic from the failed worker launch or turn.
        error: String,
    },
    /// Its session is closed (stopped, or by an earlier launch of the app), its
    /// worktree kept. `finished`: whether its last turn ended before.
    Closed {
        /// Whether the last worker turn finished before the session closed.
        finished: bool,
    },
}

/// Worker session status projected for its coordinator.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct WorkerStatus {
    /// Identifier of the worker task.
    pub task: String,
    /// Display title recorded when the worker was started.
    pub title: String,
    /// Its last turn, 0 before the first one.
    pub turn: u32,
    /// Most recent execution state reconstructed for the worker.
    #[serde(flatten)]
    pub step: WorkerStep,
}

impl WorkerStatus {
    /// Still to wait for: neither done nor waiting for someone else.
    pub fn working(&self) -> bool {
        matches!(self.step, WorkerStep::Working | WorkerStep::Queued { .. })
    }

    /// One line for the model.
    fn line(&self) -> String {
        let head = format!("- {} · {} (turn {}): ", self.task, self.title, self.turn);
        head + &match &self.step {
            WorkerStep::Working => "working".into(),
            WorkerStep::Queued { engine } => format!(
                "queued: every place of the engine {engine} is taken; it starts when one frees"
            ),
            WorkerStep::WaitingForUser { request } => format!(
                "waiting for the user's approval of \"{request}\". Only the user can answer it, in the worker's \
session: tell them, you cannot"
            ),
            WorkerStep::Done => "done: read it with `result`".into(),
            WorkerStep::Failed { error } => format!("failed: {error}"),
            WorkerStep::Closed { finished: true } => {
                "closed after its turn: read it with `result`".into()
            }
            WorkerStep::Closed { finished: false } => {
                "stopped before the end of its turn: `result` gives what it did".into()
            }
        }
    }
}

/// Where the worker of `record` stands: `events` are its journal, `state` its session.
pub fn worker_status(record: &WorkerRecord, events: &[Event], state: &WorkerState) -> WorkerStatus {
    let turn = events.iter().filter_map(|e| e.turn).max().unwrap_or(0);
    // The last end of a turn, `None` while one runs or before the first.
    let ended = events.iter().rev().find_map(|e| match e.kind.as_str() {
        "turn.started" => Some(None),
        "turn.finished" => Some(Some(Ok(()))),
        "turn.failed" => Some(Some(Err(e.payload["error"]
            .as_str()
            .unwrap_or("unknown reason")
            .to_owned()))),
        _ => None,
    });
    // Cut from outside (`reason: interrupted`): the worker did not get to its end.
    let cut = events
        .iter()
        .rev()
        .find(|e| {
            matches!(
                e.kind.as_str(),
                "turn.started" | "turn.finished" | "turn.failed"
            )
        })
        .is_some_and(|e| e.kind == "turn.failed" && e.payload["reason"] == "interrupted");
    let step = match state {
        WorkerState::Working => match (pending_card(events), queued(events)) {
            (Some(request), _) => WorkerStep::WaitingForUser { request },
            (None, Some(engine)) => WorkerStep::Queued { engine },
            (None, None) => WorkerStep::Working,
        },
        WorkerState::Idle => match ended.flatten() {
            Some(Err(error)) => WorkerStep::Failed { error },
            _ => WorkerStep::Done,
        },
        WorkerState::Failed(error) => WorkerStep::Failed {
            error: error.clone(),
        },
        WorkerState::Closed => WorkerStep::Closed {
            finished: matches!(ended, Some(Some(_))) && !cut,
        },
    };
    WorkerStatus {
        task: record.task.clone(),
        title: record.title.clone(),
        turn,
        step,
    }
}

/// The engine whose place the running turn waits for, if it waits ([`crate::harness`],
/// `places`): a `turn.queued` not followed by its `turn.placed` nor an end of turn.
fn queued(events: &[Event]) -> Option<String> {
    events.iter().rev().find_map(|e| match e.kind.as_str() {
        "turn.queued" => Some(e.payload["engine"].as_str().map(str::to_owned)),
        "turn.placed" | "turn.finished" | "turn.failed" => Some(None),
        _ => None,
    })?
}

/// The summary of a card not answered yet, if any: a permission card, or the
/// question of trust in the project, asked before the engine starts.
pub(in crate::harness) fn pending_card(events: &[Event]) -> Option<String> {
    let answers = [
        "permission.decided",
        "project.trusted",
        "project.trust_declined",
    ];
    let decided: Vec<&str> = events
        .iter()
        .filter(|e| answers.contains(&e.kind.as_str()))
        .filter_map(|e| e.payload["cardId"].as_str())
        .collect();
    events
        .iter()
        .rev()
        .filter(|e| e.kind == "permission.card" || e.kind == "project.trust_asked")
        .find(|e| {
            e.payload["id"]
                .as_str()
                .is_some_and(|id| !decided.contains(&id))
        })
        .map(|e| {
            let summary = e.payload["summary"].as_str().unwrap_or_default();
            match summary.is_empty() {
                true => e.payload["name"].as_str().unwrap_or("?").to_owned(),
                false => summary.to_owned(),
            }
        })
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Wait {
    #[serde(default)]
    tasks: Option<Vec<String>>,
    #[serde(default)]
    timeout: Option<u64>,
}

impl Harness {
    /// The status of each worker of `records`, read now.
    pub(super) fn worker_statuses(
        &self,
        records: &[WorkerRecord],
        source: &dyn super::WorkerSource,
    ) -> Result<Vec<WorkerStatus>, crate::harness::HarnessError> {
        records
            .iter()
            .map(|record| {
                let events = self.journal.task_events(&record.task)?;
                Ok(worker_status(record, &events, &source.state(&record.task)))
            })
            .collect()
    }

    pub(super) fn wait_workers(
        &self,
        task: &Task,
        turn: u32,
        tool_id: &str,
        input: &serde_json::Value,
    ) -> Result<WorkerReply, Refusal> {
        if self.missions_enabled() && self.mission_open(&task.id)? {
            let view = self.mission_state(&task.id)?;
            let state = view["state"].as_str().unwrap_or("held");
            let text = view["reason"].as_str().map_or_else(
                || format!("Mission is {state}."),
                |reason| format!("Mission is {state}: {reason}"),
            );
            return Ok((text, Vec::new()).into());
        }
        let wait: Wait = serde_json::from_value(input.clone())
            .map_err(|e| Refusal::Model(format!("wait: invalid input: {e}")))?;
        // The user interrupted this turn before this call (between two tools, where
        // nothing ran to interrupt): its workers were stopped then. Nothing of the plan
        // starts, nothing is waited for, and the model is told, as inside a `wait`.
        let interrupted = task.turn_control.interrupted();
        // The plan moves on first: its next tasks may start now.
        let mut plans = match interrupted {
            true => self.plans_of(&task.id)?,
            false => self.advance_plans(task, turn, tool_id)?,
        };
        let planned = !plans.is_empty();
        let all = self.workers_of(&task.id)?;
        if all.is_empty() && plans.is_empty() {
            return Err(Refusal::Model(
                "wait: no worker was started from this session".into(),
            ));
        }
        let chosen: Option<Vec<WorkerRecord>> = match &wait.tasks {
            None => None,
            Some(names) => {
                let mut chosen = Vec::new();
                for name in names {
                    // A task id, or the id of the plan node the worker was started for.
                    let record =
                        super::named::named("wait", name, &all, &plans).map_err(Refusal::Model)?;
                    if !chosen.iter().any(|c: &WorkerRecord| c.task == record.task) {
                        chosen.push(record.clone());
                    }
                }
                Some(chosen)
            }
        };
        if interrupted {
            let source = task.workers.clone().expect("checked by the turn");
            let records = chosen.unwrap_or(all);
            let statuses = self.worker_statuses(&records, source.as_ref())?;
            let mut text: Vec<String> = statuses.iter().map(WorkerStatus::line).collect();
            text.extend(plans.iter().map(crate::harness::PlanView::lines));
            if let Some(note) = self.paused_plan_note(&task.id)? {
                text.push(note);
            }
            text.push(INTERRUPTED.to_owned());
            return Ok(WorkerReply::from((text.join("\n"), Vec::new())));
        }
        let limit = Duration::from_secs(
            wait.timeout
                .unwrap_or(MAX_WAIT_SECS)
                .clamp(1, MAX_WAIT_SECS),
        );
        let started = Instant::now();
        // An interruption of the coordinator ends the wait, as it stops sub-agents.
        task.agents_stop.store(false, Ordering::SeqCst);
        // Its workers may need the place of its engine: lent while it waits.
        let lent = self.lend_place(task);
        let waited = self.wait_loop(
            task, turn, tool_id, &chosen, planned, &mut plans, limit, started,
        );
        self.take_back_place(task, lent);
        let (statuses, mut reply) = waited?;
        let mut text: Vec<String> = statuses.iter().map(WorkerStatus::line).collect();
        text.extend(plans.iter().map(crate::harness::PlanView::lines));
        if let Some(note) = self.paused_plan_note(&task.id)? {
            text.push(note);
        }
        if !reply.text.is_empty() {
            text.push(reply.text);
        }
        reply.text = text.join("\n");
        Ok(reply)
    }

    /// Looks at the workers until none works, the time is up or the user interrupts.
    #[allow(clippy::too_many_arguments)]
    fn wait_loop(
        &self,
        task: &Task,
        turn: u32,
        tool_id: &str,
        chosen: &Option<Vec<WorkerRecord>>,
        planned: bool,
        plans: &mut Vec<crate::harness::PlanView>,
        limit: Duration,
        started: Instant,
    ) -> Result<WaitResult, Refusal> {
        let source = task.workers.clone().expect("checked by the turn");
        Ok(loop {
            // All of them: those the plan just started too.
            let records = match &chosen {
                Some(chosen) => chosen.clone(),
                None => self.workers_of(&task.id)?,
            };
            let statuses = self.worker_statuses(&records, source.as_ref())?;
            // Before the plan moves on: stopping the workers freed their places, and none
            // of its next tasks may start in their stead (DEV-ESC-116).
            if task.agents_stop.load(Ordering::SeqCst) || task.turn_control.interrupted() {
                break (
                    statuses,
                    WorkerReply::from((INTERRUPTED.to_owned(), Vec::new())),
                );
            }
            // The coordinator's turn was stopped (closed, deleted): nothing more is awaited.
            if let Some(reason) = task.turn_control.stopped() {
                break (
                    statuses,
                    WorkerReply::from((format!("The turn was stopped ({reason})."), Vec::new())),
                );
            }
            if !statuses.iter().any(WorkerStatus::working) {
                // A task of the plan may have become ready since it was last looked at.
                if planned {
                    *plans = self.advance_plans(task, turn, tool_id)?;
                    if chosen.is_none() && self.workers_of(&task.id)?.len() > records.len() {
                        continue;
                    }
                }
                break (statuses, WorkerReply::default());
            }
            if started.elapsed() >= limit {
                break (
                    statuses,
                    WorkerReply::from((
                        "Time is up: some still work. Call `wait` again, or go on.".to_owned(),
                        Vec::new(),
                    )),
                );
            }
            std::thread::sleep(POLL);
            if planned && !task.turn_control.interrupted() {
                *plans = self.advance_plans(task, turn, tool_id)?;
            }
        })
    }
}
