use super::{Budget, Crossing, Limit, WARNING_RATIO};
use crate::flags::Flag;
use crate::harness::{Harness, HarnessError, Task};
use serde::Serialize;
use serde_json::{json, Value};
use std::sync::Mutex;
use termorcharness_store::journal::Event;

// Keep ceiling updates and delta admission ordered even between Harnesses in one host.
static POOL_WRITES: Mutex<()> = Mutex::new(());

#[derive(Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PoolView {
    pub budget: Budget,
    pub known_tokens: u64,
    pub known_usd: f64,
    pub tokens_complete: bool,
    pub usd_complete: bool,
    #[serde(skip)]
    early_stop: Option<String>,
}

impl PoolView {
    fn rebuild(events: &[Event]) -> Result<Self, HarnessError> {
        let mut view = Self {
            tokens_complete: true,
            usd_complete: true,
            ..Self::default()
        };
        for event in events {
            match event.kind.as_str() {
                "budget.pool_set" => {
                    view.budget = serde_json::from_value(event.payload.clone())
                        .map_err(|error| HarnessError::InvalidBudget(error.to_string()))?;
                    view.budget.check().map_err(HarnessError::InvalidBudget)?;
                    view.early_stop = None;
                }
                "budget.pool_usage" => {
                    let delta = &event.payload["delta"];
                    let tokens = delta["tokens"].as_u64().ok_or_else(|| {
                        HarnessError::InvalidBudget("delta de jetons illisible".into())
                    })?;
                    view.known_tokens = view.known_tokens.saturating_add(tokens);
                    let usd = delta["knownUsd"].as_f64().ok_or_else(|| {
                        HarnessError::InvalidBudget("delta en dollars illisible".into())
                    })?;
                    view.known_usd += usd;
                    view.usd_complete &= delta["usd"].is_number();
                }
                "budget.pool_unmeasured" => {
                    view.tokens_complete = false;
                    view.usd_complete = false;
                }
                "budget.pool_early_stop" => {
                    view.early_stop = Some(
                        event.payload["reason"]
                            .as_str()
                            .ok_or_else(|| {
                                HarnessError::InvalidBudget("arrêt anticipé illisible".into())
                            })?
                            .to_owned(),
                    );
                }
                _ => {}
            }
        }
        Ok(view)
    }

    fn levels(&self) -> impl Iterator<Item = Crossing> {
        let tokens = self.budget.tokens.map(|budget| Crossing {
            limit: Limit::Tokens,
            used: self.known_tokens as f64,
            budget: budget as f64,
        });
        let usd = self.budget.usd.map(|budget| Crossing {
            limit: Limit::Usd,
            used: self.known_usd,
            budget,
        });
        tokens.into_iter().chain(usd)
    }

    fn exceeded(&self) -> Option<Crossing> {
        self.levels().find(|level| level.used >= level.budget)
    }

    fn require_complete(&self) -> Result<(), HarnessError> {
        if self.budget.tokens.is_some() && !self.tokens_complete {
            return Err(HarnessError::Budget(
                "Budget partagé : consommation de jetons incomplète".into(),
            ));
        }
        if self.budget.usd.is_some() && !self.usd_complete {
            return Err(HarnessError::Budget(
                "Budget partagé : coût incomplet".into(),
            ));
        }
        Ok(())
    }

    fn require_running(&self) -> Result<(), HarnessError> {
        if let Some(reason) = &self.early_stop {
            return Err(HarnessError::Budget(reason.clone()));
        }
        if let Some(crossing) = self.exceeded() {
            return Err(HarnessError::Budget(format!(
                "Shared budget: {}",
                crossing.describe()
            )));
        }
        Ok(())
    }
}

impl Harness {
    pub fn pool_enabled(&self) -> bool {
        cfg!(feature = "orchestration") && self.config.flags.on(Flag::OrchestrationPool)
    }

    fn require_pool_coordinator(&self, task: &str) -> Result<(), HarnessError> {
        if !self.pool_enabled() {
            return Err(HarnessError::InvalidBudget(
                "Le flag orchestration.pool est désactivé".into(),
            ));
        }
        let events = self.journal.task_events(task)?;
        let created = events
            .iter()
            .find(|event| event.kind == "task.created")
            .ok_or_else(|| HarnessError::InvalidBudget(format!("Session inconnue « {task} »")))?;
        if created.payload["worker"].is_object() {
            return Err(HarnessError::InvalidBudget(
                "Le budget partagé appartient au coordinateur".into(),
            ));
        }
        Ok(())
    }

    pub fn coordinator_pool(&self, task: &str) -> Result<PoolView, HarnessError> {
        self.require_pool_coordinator(task)?;
        PoolView::rebuild(&self.pool_events(task)?)
    }

    pub fn set_coordinator_pool(
        &self,
        task: &str,
        budget: Budget,
    ) -> Result<PoolView, HarnessError> {
        self.require_pool_coordinator(task)?;
        budget.check().map_err(HarnessError::InvalidBudget)?;
        if budget.tokens.is_some_and(|tokens| tokens > (1 << 53) - 1) {
            return Err(HarnessError::InvalidBudget(
                "Le plafond de jetons est trop élevé".into(),
            ));
        }
        let _write = POOL_WRITES
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let mut view = PoolView::rebuild(&self.pool_events(task)?)?;
        if budget != view.budget {
            self.record(task, None, "budget.pool_set", json!(budget))?;
            view.budget = budget;
            view.early_stop = None;
        }
        Ok(view)
    }

    pub(in crate::harness) fn pool_left(&self, coordinator: &str) -> Result<(), HarnessError> {
        self.pool_left_for(coordinator, None)
    }

    pub(in crate::harness) fn pool_left_for(
        &self,
        coordinator: &str,
        continuation: Option<u64>,
    ) -> Result<(), HarnessError> {
        if self.pool_enabled() {
            let _write = continuation.map(|_| {
                POOL_WRITES
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
            });
            let pool = PoolView::rebuild(&self.pool_events(coordinator)?)?;
            pool.require_running()?;
            pool.require_complete()?;
            if let Some((required, limit)) = continuation.zip(pool.budget.tokens) {
                let remaining = limit.saturating_sub(pool.known_tokens);
                if required > remaining {
                    let reason = format!(
                        "Budget partagé : la prochaine requête est estimée à {required} jetons, il en reste {remaining}"
                    );
                    self.record(
                        coordinator,
                        None,
                        "budget.pool_early_stop",
                        json!({"reason":reason,"required":required,"remaining":remaining}),
                    )?;
                    return Err(HarnessError::Budget(reason));
                }
            }
        }
        Ok(())
    }

    /// A previously admitted turn may finish settling with incomplete usage.
    /// Crossing or an explicit early stop still tells every waiting driver to stop.
    pub(in crate::harness) fn pool_running(&self, coordinator: &str) -> Result<(), HarnessError> {
        PoolView::rebuild(&self.pool_events(coordinator)?)?.require_running()
    }

    fn pool_events(&self, task: &str) -> Result<Vec<Event>, HarnessError> {
        Ok(self.journal.task_events_matching(task, "budget.pool_*")?)
    }

    pub(super) fn record_pool_usage(
        &self,
        ids: (&str, &str),
        turn: u32,
        local: Value,
        source: Value,
        delta: Value,
    ) -> Result<Option<HarnessError>, HarnessError> {
        let (task, owner) = ids;
        let _write = POOL_WRITES
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let before = self.pool_events(owner)?;
        let was_exceeded = PoolView::rebuild(&before)?.exceeded().is_some();
        let since_limit = before
            .iter()
            .rev()
            .take_while(|event| event.kind != "budget.pool_set");
        let warned: Vec<_> = since_limit
            .filter(|event| event.kind == "budget.pool_warning")
            .filter_map(|event| {
                serde_json::from_value::<Limit>(event.payload["limit"].clone()).ok()
            })
            .collect();
        let mut local = local;
        let mut shared = json!({ "from": task, "turn": turn, "source": source, "delta": delta });
        for (id, payload) in [(task, &mut local), (owner, &mut shared)] {
            if let Some(values) = self.secret_values(id) {
                values.sanitize_value(payload);
            }
        }
        let records = self.journal.append_batch([
            (task, Some(turn), "budget.usage", local),
            (owner, None, "budget.pool_usage", shared),
        ])?;
        for event in &records {
            self.transcripts.append(&self.journal, event);
            self.sink.publish(event);
        }
        let view = PoolView::rebuild(&self.pool_events(owner)?)?;
        for crossing in view.levels() {
            if crossing.used >= crossing.budget * WARNING_RATIO && !warned.contains(&crossing.limit)
            {
                let mut payload = crossing.journal();
                payload["ratio"] = json!(WARNING_RATIO);
                self.record(owner, None, "budget.pool_warning", payload)?;
            }
        }
        let Some(exceeded) = view.exceeded() else {
            return Ok(None);
        };
        if !was_exceeded {
            self.record(owner, None, "budget.pool_exceeded", exceeded.journal())?;
        }
        Ok(Some(HarnessError::Budget(format!(
            "Shared budget: {}",
            exceeded.describe()
        ))))
    }

    pub(in crate::harness) fn recover_pool_measurement(
        &self,
        task: &Task,
        events: &[Event],
    ) -> Result<(), HarnessError> {
        if !self.pool_enabled() && !self.plan_auto_advance_enabled() {
            return Ok(());
        }
        for event in events
            .iter()
            .filter(|event| matches!(event.kind.as_str(), "turn.interrupted" | "turn.failed"))
        {
            let Some(turn) = event.turn else { continue };
            let accepted = events
                .iter()
                .any(|entry| entry.kind == "turn.prompt_accepted" && entry.turn == Some(turn));
            // A report received before a crash is only a lower bound: the
            // engine may have consumed more before the turn was interrupted.
            let settled = events.iter().any(|entry| {
                entry.kind == "budget.inference_settled"
                    && entry.turn == Some(turn)
                    && entry.payload["phase"] == "main"
                    && entry.payload["complete"] == true
            });
            if accepted && !settled {
                self.record_failed_measurement(task, turn, "unknown")?;
            }
        }
        Ok(())
    }

    pub(in crate::harness) fn record_failed_measurement(
        &self,
        task: &Task,
        turn: u32,
        engine: &str,
    ) -> Result<(), HarnessError> {
        if self.plan_auto_advance_enabled()
            && !self.journal.task_events(&task.id)?.iter().any(|event| {
                event.kind == "budget.unmeasured"
                    && event.turn == Some(turn)
                    && event.payload["source"] == "engine"
            })
        {
            self.record(
                &task.id,
                Some(turn),
                "budget.unmeasured",
                json!({"source": "engine", "engine": engine}),
            )?;
        }
        if self.pool_enabled() {
            self.record_pool_failed_measurement(task, turn, engine)?;
        }
        Ok(())
    }

    pub(in crate::harness) fn record_pool_failed_measurement(
        &self,
        task: &Task,
        turn: u32,
        engine: &str,
    ) -> Result<(), HarnessError> {
        let owner = task.coordinator().unwrap_or(&task.id);
        let events = self.pool_events(owner)?;
        if events.iter().any(|event| {
            event.kind == "budget.pool_unmeasured"
                && event.payload["from"] == task.id
                && event.payload["turn"] == turn
                && event.payload["source"]["source"] == "engine"
        }) {
            return Ok(());
        }
        self.record_pool_unmeasured(task, turn, json!({"source": "engine", "engine": engine}))
    }

    pub(super) fn record_pool_unmeasured(
        &self,
        task: &Task,
        turn: u32,
        source: Value,
    ) -> Result<(), HarnessError> {
        self.record_pool_unmeasured_for(
            (&task.id, task.coordinator().unwrap_or(&task.id)),
            turn,
            source,
        )
    }

    pub(super) fn record_pool_unmeasured_for(
        &self,
        (task, owner): (&str, &str),
        turn: u32,
        source: Value,
    ) -> Result<(), HarnessError> {
        if self.pool_enabled() {
            self.record(
                owner,
                None,
                "budget.pool_unmeasured",
                json!({"from": task, "turn": turn, "source": source}),
            )?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_incomplete_measurement_blocks_only_its_configured_ceiling() {
        let mut pool = PoolView {
            tokens_complete: false,
            usd_complete: false,
            ..PoolView::default()
        };
        assert!(pool.require_complete().is_ok());
        pool.budget.tokens = Some(100);
        assert!(pool.require_complete().is_err());
        pool.tokens_complete = true;
        assert!(pool.require_complete().is_ok());
        pool.budget.usd = Some(1.0);
        assert!(pool.require_complete().is_err());
        pool.budget.usd = None;
        assert!(pool.require_complete().is_ok());
    }
}
