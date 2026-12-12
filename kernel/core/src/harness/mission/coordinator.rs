use super::budget::MissionAmounts;
use super::execution::{MissionExecutor, Run};
use super::{now_ms, plan, project, sha, Harness, HarnessError};
use crate::engine::Engine;
use serde::{Deserialize, Serialize};
use serde_json::json;

/// A coordinator turn admitted against the same budget as worker attempts.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MissionCoordinatorTurn {
    /// Unique reservation identity, suitable for durable receipts.
    pub id: String,
    /// Owning coordinator task.
    pub task_id: String,
    /// Approved mission revision authorizing this turn.
    pub revision: String,
    /// Coordinator journal turn number.
    pub turn: u32,
    /// Time of reservation, in Unix milliseconds.
    pub started_ms: i64,
    /// Maximum reserved usage for this turn and its tools.
    pub ceiling: MissionAmounts,
}

impl Harness {
    /// Pause a running mission when the operator closes its coordinator.
    /// An interruption of just the turn never comes through this path.
    pub fn pause_mission_on_close(&self, task_id: &str) -> Result<(), HarnessError> {
        if !self.missions_enabled()
            || self.journal.is_ephemeral(task_id)
            || self
                .journal
                .task_kinds(&[task_id], &["mission.revision_proposed"])?
                .is_empty()
        {
            return Ok(());
        }
        let lock = plan::run::coordinator_lock(task_id);
        let _coordinator = lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let _file = plan::run::coordinator_file_lock(&self.config.data_dir, task_id)
            .map_err(HarnessError::Plan)?;
        let view = project(&self.mission_events(task_id)?);
        let Some(execution) = view.get("execution") else {
            return Ok(());
        };
        let mut run: Run = serde_json::from_value(execution.clone())
            .map_err(|error| HarnessError::Plan(error.to_string()))?;
        if run.coordinator_closed
            || !matches!(
                run.state.as_str(),
                "running" | "paused" | "held" | "verified"
            )
        {
            return Ok(());
        }
        if run.state == "running" {
            run.change_state("paused")?;
        }
        run.coordinator_closed = true;
        self.persist_mission_run(task_id, &mut run)
    }

    pub(in super::super) fn begin_mission_coordinator(
        &self,
        task_id: &str,
        turn: u32,
        engine: &mut dyn Engine,
    ) -> Result<Option<std::fs::File>, HarnessError> {
        if !self.missions_enabled() || self.journal.is_ephemeral(task_id) {
            return Ok(None);
        }
        let lock = plan::run::coordinator_lock(task_id);
        let _coordinator = lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let _file = plan::run::coordinator_file_lock(&self.config.data_dir, task_id)
            .map_err(HarnessError::Plan)?;
        let events = self.mission_events(task_id)?;
        let view = project(&events);
        let backend = self.config.mission_executor.as_deref();
        let turn_lock = if backend.is_some() {
            Some(
                plan::run::coordinator_turn_file_lock(&self.config.data_dir, task_id)
                    .map_err(HarnessError::Plan)?,
            )
        } else {
            None
        };
        if let Some(execution) = view.get("execution") {
            let mut run: Run = serde_json::from_value(execution.clone())
                .map_err(|error| HarnessError::Plan(error.to_string()))?;
            if !matches!(view["state"].as_str(), Some("cancelled" | "applied"))
                || run.unreconciled_work()
            {
                if !matches!(view["state"].as_str(), Some("running" | "verified")) {
                    return Err(HarnessError::Plan(
                        "the mission cannot admit a coordinator turn in its current state".into(),
                    ));
                }
                let backend = backend.ok_or_else(|| {
                    HarnessError::Plan("the approved mission executor is unavailable".into())
                })?;
                self.ensure_mission_executor(&view["plan"], run.ledger.policy)
                    .map_err(HarnessError::Plan)?;
                self.mission_authority_current(task_id, &events, &view["plan"])?
                    .map_err(HarnessError::Plan)?;
                if self.settle_mission_coordinator(&mut run, backend) {
                    self.persist_mission_run(task_id, &mut run)?;
                }
                if run.decision_in_flight() {
                    return Err(HarnessError::Budget(
                        "an earlier coordinator decision turn still owns admission".into(),
                    ));
                }
                if run.coordinator.is_some() {
                    return Err(HarnessError::Budget(
                        "usage or stop proof for the previous coordinator turn is unknown".into(),
                    ));
                }
                let limit: MissionAmounts = serde_json::from_value(view["plan"]["budget"].clone())
                    .map_err(|error| HarnessError::Plan(error.to_string()))?;
                let ceiling = backend
                    .coordinator_ceiling(&view["plan"], engine)
                    .map_err(HarnessError::Plan)?;
                let id = format!(
                    "coordinator-{}",
                    sha(&json!({"task":task_id,"revision":run.revision,"turn":turn,
                        "event":events.last().map(|event| event.seq)}))
                );
                run.ledger
                    .reserve(limit, &id, ceiling)
                    .map_err(|reason| HarnessError::Budget(reason.into()))?;
                let reservation = MissionCoordinatorTurn {
                    id,
                    task_id: task_id.into(),
                    revision: run.revision.clone(),
                    turn,
                    started_ms: now_ms(),
                    ceiling,
                };
                run.coordinator = Some(reservation.clone());
                self.persist_mission_run(task_id, &mut run)?;
                if let Err(reason) = backend.bind_coordinator(&reservation, engine) {
                    let receipt = format!("unlaunched-{}", reservation.id);
                    run.ledger
                        .settle(&reservation.id, &receipt, MissionAmounts::default())
                        .map_err(|error| HarnessError::Plan(error.into()))?;
                    run.coordinator = None;
                    self.persist_mission_run(task_id, &mut run)?;
                    return Err(HarnessError::Plan(reason));
                }
            }
        }
        Ok(turn_lock)
    }

    pub(in super::super) fn finish_mission_coordinator(
        &self,
        task_id: &str,
        turn: u32,
        turn_lock: std::fs::File,
    ) -> Result<(), HarnessError> {
        let lock = plan::run::coordinator_lock(task_id);
        let _coordinator = lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let _file = plan::run::coordinator_file_lock(&self.config.data_dir, task_id)
            .map_err(HarnessError::Plan)?;
        let view = self.mission_state(task_id)?;
        if let (Some(backend), Some(execution)) = (
            self.config.mission_executor.as_deref(),
            view.get("execution"),
        ) {
            let mut run: Run = serde_json::from_value(execution.clone())
                .map_err(|error| HarnessError::Plan(error.to_string()))?;
            if run
                .coordinator
                .as_ref()
                .is_some_and(|active| active.turn == turn)
            {
                self.settle_mission_coordinator(&mut run, backend);
                self.persist_mission_run(task_id, &mut run)?;
                // turn.finished is published while the coordinator is still busy.
                // Let the next decision see both the receipt and an idle turn.
                drop(turn_lock);
                self.record(
                    task_id,
                    Some(turn),
                    "mission.coordinator_turn_finished",
                    json!({}),
                )?;
            }
        }
        Ok(())
    }

    pub(super) fn settle_mission_coordinator(
        &self,
        run: &mut Run,
        backend: &dyn MissionExecutor,
    ) -> bool {
        let Some(turn) = &run.coordinator else {
            return false;
        };
        let coordinator_hold = if let Some((receipt, actual)) = backend.coordinator_usage(turn) {
            match run.ledger.settle(&turn.id, &receipt, actual) {
                Ok(()) => {
                    run.coordinator = None;
                    run.coordinator_hold = None;
                    return true;
                }
                Err(reason) => reason,
            }
        } else {
            "coordinator usage or stop proof is unknown; reservation retained"
        };
        if run.coordinator_hold.as_deref() == Some(coordinator_hold) {
            return false;
        }
        run.coordinator_hold = Some(coordinator_hold.into());
        true
    }
}
