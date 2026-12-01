//! Budgets of a task (DEV-ESC-32): tokens and API-equivalent dollars, counted from
//! what its engine reports ([`crate::engine::EngineStep::Usage`]) and from its
//! sub-agents, journaled at each report (`budget.usage`) and read again when the
//! task is reopened. The engine never applies the rule: the harness counts and stops.
//! The model is only told, in a note on a tool result, once a limit of the task's own
//! budget is at 80 % (`budget_note` in `turn/mod.rs`); its instructions never name it.
//!
//! - [`prices`]: the one table of prices per model, with the date it was read and
//!   its tiers by prompt size
//! - [`spend`]: what a task spent, warnings at 80 % and the limit, pure
//!
//! At 80 % of a limit, `budget.warning`; at 100 %, `budget.exceeded`, and the turn
//! stops after its checkpoint with `turn.failed` (`reason: budget`); no turn starts
//! again until the budget is raised ([`Harness::set_budget`]). A model without a
//! price is said once (`budget.unpriced`), and the budget in dollars then no longer
//! applies to the task: only its tokens count.
mod pool;
mod prices;
mod spend;

pub use pool::PoolView;
pub use prices::{cost, price, Cost, Price, Rates, Tier, PRICES_AS_OF};
pub use spend::{Budget, Crossing, Limit, Spend, WARNING_RATIO};

use super::{Harness, HarnessError, Task};
use crate::engine::{Engine, EngineError, EngineStep, ToolResult};
use crate::usage::TokenUsage;
use serde_json::{json, Value};

/// What one sub-agent of a `delegate` call used: its id, its engine (`launch.engine`, as
/// in `agent.started`), and its usage, `None` when its engine reported nothing.
pub(super) type AgentUsage = (String, String, Option<Vec<TokenUsage>>);

impl Harness {
    /// Check admission before sending a result, then watch the same pool while
    /// a driver waits for its next step. Preserve the harness error category.
    pub(super) fn next_budgeted(
        &self,
        owner: &str,
        engine: &mut dyn Engine,
        last: Option<ToolResult>,
    ) -> Result<EngineStep, HarnessError> {
        if !self.pool_enabled() {
            return Ok(engine.next(last)?);
        }
        if let Some(estimate) = last
            .as_ref()
            .and_then(|result| engine.continuation_tokens(result))
        {
            self.pool_left_for(owner, Some(estimate))?;
        }
        let mut stopped = None;
        let step = engine.next_guarded(last, &mut || match self.pool_running(owner) {
            Ok(()) => Ok(()),
            Err(error) => {
                let reason = error.to_string();
                stopped = Some(error);
                Err(EngineError(reason))
            }
        });
        match stopped {
            Some(error) => Err(error),
            None => Ok(step?),
        }
    }

    /// Sets the budget of `task` from its next report on, journaled (`budget.set`) and
    /// read again when the task is reopened. What it spent stays; an empty budget
    /// lifts the limits.
    pub fn set_budget(&self, task: &mut Task, budget: Budget) -> Result<(), HarnessError> {
        budget.check().map_err(HarnessError::InvalidBudget)?;
        if &budget == task.spend.budget() {
            return Ok(());
        }
        let mut payload = serde_json::to_value(&budget).unwrap_or(Value::Null);
        payload["pricesAsOf"] = json!(PRICES_AS_OF);
        self.record(&task.id, None, "budget.set", payload)?;
        task.spend.set_budget(budget);
        Ok(())
    }

    /// A budget wholly spent refuses the next turn before its engine starts.
    pub(super) fn budget_left(&self, task: &Task) -> Result<(), HarnessError> {
        self.pool_left(task.coordinator().unwrap_or(&task.id))?;
        match task.spend.exceeded() {
            Some(crossing) => Err(HarnessError::Budget(crossing.describe())),
            None => Ok(()),
        }
    }

    /// The engine's report of the running turn. Returns why the turn stops, when its
    /// budget is now spent.
    ///
    /// `engine` is the name of the turn's engine, as in its `turn.started`.
    pub(super) fn engine_usage(
        &self,
        task: &mut Task,
        turn: u32,
        engine: &str,
        report: &[TokenUsage],
    ) -> Result<Option<HarnessError>, HarnessError> {
        let added = task.spend.report(report);
        self.count(
            (&task.id, task.coordinator.as_deref().unwrap_or(&task.id)),
            &mut task.spend,
            turn,
            json!({ "source": "engine", "engine": engine }),
            &added,
        )
    }

    /// Stop an inference before checkpointing or acknowledging the failure.
    /// The report is cumulative within this inference, so earlier deltas are
    /// deduplicated by the same accounting used during an ordinary turn.
    pub(super) fn settle_stopped_usage(
        &self,
        task: &mut Task,
        engine: &mut dyn crate::engine::Engine,
        reason: &str,
        phase: &str,
    ) -> Result<(), HarnessError> {
        let turn = task.turn;
        if phase == "main"
            && self.journal.task_events(&task.id)?.iter().any(|event| {
                event.kind == "budget.inference_settled"
                    && event.turn == Some(turn)
                    && event.payload["phase"] == phase
            })
        {
            return Ok(());
        }
        let receipt = engine.stop_with_usage(reason);
        if !receipt.report.is_empty() {
            let _ = self.engine_usage(task, turn, engine.name(), &receipt.report)?;
        }
        if !receipt.complete {
            self.turn_measured(task, turn, engine.name())?;
            if self.pool_enabled() || self.plan_auto_advance_enabled() {
                self.record_failed_measurement(task, turn, engine.name())?;
            }
        }
        self.record(
            &task.id,
            Some(turn),
            "budget.inference_settled",
            json!({
                "engine":engine.name(), "phase":phase, "complete":receipt.complete
            }),
        )?;
        Ok(())
    }

    pub(super) fn count_agents(
        &self,
        ids: (&str, &str),
        spend: &mut Spend,
        turn: u32,
        tool_id: &str,
        usages: &[AgentUsage],
    ) -> Result<Option<HarnessError>, HarnessError> {
        let mut stop = None;
        for (agent, engine, usage) in usages {
            let source = json!({
                "source": "agent", "toolId": tool_id, "agentId": agent, "engine": engine,
            });
            match usage {
                Some(usage) => stop = self.count(ids, spend, turn, source, usage)?.or(stop),
                None if !spend.budget().is_empty()
                    || self.pool_enabled()
                    || self.plan_auto_advance_enabled() =>
                {
                    if !spend.budget().is_empty() || self.plan_auto_advance_enabled() {
                        self.record(ids.0, Some(turn), "budget.unmeasured", source.clone())?;
                    }
                    self.record_pool_unmeasured_for(ids, turn, source)?;
                }
                None => {}
            }
        }
        Ok(stop)
    }

    /// At the end of a turn of a task with a budget: an engine that reported no tokens
    /// is said, as its turn did not count.
    pub(super) fn turn_measured(
        &self,
        task: &Task,
        turn: u32,
        engine: &str,
    ) -> Result<(), HarnessError> {
        if task.spend.measured()
            || (task.spend.budget().is_empty()
                && !self.pool_enabled()
                && !self.plan_auto_advance_enabled())
        {
            return Ok(());
        }
        let source = json!({ "source": "engine", "engine": engine });
        if !task.spend.budget().is_empty() || self.plan_auto_advance_enabled() {
            self.record(&task.id, Some(turn), "budget.unmeasured", source.clone())?;
        }
        self.record_pool_unmeasured(task, turn, source)
    }

    fn count(
        &self,
        ids: (&str, &str),
        spend: &mut Spend,
        turn: u32,
        source: Value,
        usages: &[TokenUsage],
    ) -> Result<Option<HarnessError>, HarnessError> {
        if usages.is_empty() {
            return Ok(None);
        }
        let spent_before = spend.exceeded().is_some();
        let added = spend.add(usages);
        for model in &added.unpriced {
            self.record(
                ids.0,
                Some(turn),
                "budget.unpriced",
                json!({
                    "model": model, "pricesAsOf": PRICES_AS_OF,
                    "usdApplies": false, "usdBudget": spend.budget().usd,
                }),
            )?;
        }
        let mut payload = spend.journal(&added);
        if let (Some(payload), Some(source)) = (payload.as_object_mut(), source.as_object()) {
            payload.extend(source.clone());
        }
        // Each model with its cost as counted above: what the usage page reads, the
        // same figure as the budget's (`docs/agents/budgets-and-places.md`).
        let mut models = json!(usages);
        if let Some(models) = models.as_array_mut() {
            for (model, (usd, estimated)) in models.iter_mut().zip(&added.per_model) {
                model["usd"] = json!(usd);
                model["estimated"] = json!(estimated);
            }
        }
        payload["models"] = models;
        let pool_stop = if self.pool_enabled() {
            let delta = json!({
                "tokens": added.tokens, "usd": added.usd, "knownUsd": added.known_usd,
            });
            self.record_pool_usage(ids, turn, payload, source, delta)?
        } else {
            self.record(ids.0, Some(turn), "budget.usage", payload)?;
            None
        };
        let (warnings, exceeded) = spend.crossings();
        for warning in warnings {
            let mut payload = warning.journal();
            payload["ratio"] = json!(WARNING_RATIO);
            self.record(ids.0, Some(turn), "budget.warning", payload)?;
        }
        let Some(exceeded) = exceeded else {
            return Ok(pool_stop);
        };
        if !spent_before {
            self.record(ids.0, Some(turn), "budget.exceeded", exceeded.journal())?;
        }
        Ok(Some(HarnessError::Budget(exceeded.describe())))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::harness::{HarnessConfig, NullSink};
    use crate::permissions::{Decision, StaticApprover};
    use std::sync::Arc;

    fn usage(model: &str, input: u64, output: u64) -> TokenUsage {
        TokenUsage {
            model: Some(model.into()),
            input,
            output,
            ..TokenUsage::default()
        }
    }

    fn usages(harness: &Harness, task: &str) -> Vec<Value> {
        let events = harness.journal().task_events(task).unwrap();
        events
            .into_iter()
            .filter(|e| e.kind == "budget.usage")
            .map(|e| e.payload)
            .collect()
    }

    /// Each model of `budget.usage` carries its cost, the same as the budget's, and the
    /// report its engine; a reopened task reads its spending as before.
    #[test]
    fn a_usage_report_names_its_engine_and_the_cost_of_each_model() {
        let dir = tempfile::tempdir().unwrap();
        let harness = Harness::open(
            HarnessConfig::new(dir.path().join("data")),
            Arc::new(StaticApprover(Decision::Allow)),
            Arc::new(NullSink),
        )
        .unwrap();
        let mut spend = Spend::default();
        spend.start_turn();
        let ids = ("u", "u");
        let source = json!({ "source": "engine", "engine": "termorcharness-claude" });
        let long = [usage("gpt-6.2-sol", 300_000, 0)];
        harness
            .count(ids, &mut spend, 1, source.clone(), &long)
            .unwrap();
        let mixed = [usage("gpt-6.2-sol", 0, 100_000), usage("local", 10, 0)];
        harness.count(ids, &mut spend, 1, source, &mixed).unwrap();
        let agent = vec![usage("claude-opus-5-5", 0, 1_000_000)];
        let agents = [("d1-1".to_owned(), "codex".to_owned(), Some(agent))];
        harness
            .count_agents(ids, &mut spend, 1, "d1", &agents)
            .unwrap();

        let written = usages(&harness, "u");
        assert_eq!(written.len(), 3);
        assert_eq!(written[0]["engine"], "termorcharness-claude");
        // The floor of the long request: 1.5 $, as the budget counted it.
        let models = &written[1]["models"];
        assert!((models[0]["usd"].as_f64().unwrap() - 1.5).abs() < 1e-9);
        assert_eq!(models[0]["estimated"], true);
        assert_eq!(models[0]["output"], 100_000);
        assert_eq!(models[1]["usd"], Value::Null);
        assert_eq!(models[1]["estimated"], false);
        assert_eq!(
            (written[2]["source"].as_str(), written[2]["engine"].as_str()),
            (Some("agent"), Some("codex"))
        );
        assert_eq!(written[2]["models"][0]["usd"], 20.0);
        // The sum of the models is what the task spent.
        let priced: f64 = written
            .iter()
            .flat_map(|payload| payload["models"].as_array().unwrap())
            .filter_map(|model| model["usd"].as_f64())
            .sum();
        assert!((priced - written[2]["usd"].as_f64().unwrap()).abs() < 1e-9);

        // What reads `budget.usage` reads it as before the fields were added.
        let events = harness.journal().task_events("u").unwrap();
        let reopened = Spend::journaled(&events);
        assert_eq!(reopened.tokens(), spend.tokens());
        assert_eq!(reopened.unpriced(), spend.unpriced());
        let models: Vec<TokenUsage> = serde_json::from_value(written[1]["models"].clone()).unwrap();
        assert_eq!(models, mixed);
    }
}
