//! Budgets of a task (DEV-ESC-32): tokens and API-equivalent dollars, counted from
//! what its engine reports ([`crate::engine::EngineStep::Usage`]) and from its
//! sub-agents, journaled at each report (`budget.usage`) and read again when the
//! task is reopened. The engine never knows the rule.
//!
//! - [`prices`]: the one table of prices per model, with the date it was read
//! - [`spend`]: what a task spent, warnings at 80 % and the limit, pure
//!
//! At 80 % of a limit, `budget.warning`; at 100 %, `budget.exceeded`, and the turn
//! stops after its checkpoint with `turn.failed` (`reason: budget`); no turn starts
//! again until the budget is raised ([`Harness::set_budget`]). A model without a
//! price is said once (`budget.unpriced`), and the budget in dollars then no longer
//! applies to the task: only its tokens count.
mod prices;
mod spend;

pub use prices::{cost, price, Price, PRICES_AS_OF};
pub use spend::{Budget, Crossing, Limit, Spend, WARNING_RATIO};

use super::{Harness, HarnessError, Task};
use crate::usage::TokenUsage;
use serde_json::{json, Value};

/// What one sub-agent of a `delegate` call used; `None` when its engine reported nothing.
pub(super) type AgentUsage = (String, Option<Vec<TokenUsage>>);

impl Harness {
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
        match task.spend.exceeded() {
            Some(crossing) => Err(HarnessError::Budget(crossing.describe())),
            None => Ok(()),
        }
    }

    /// The engine's report of the running turn. Returns why the turn stops, when its
    /// budget is now spent.
    pub(super) fn engine_usage(
        &self,
        task: &mut Task,
        turn: u32,
        report: &[TokenUsage],
    ) -> Result<Option<HarnessError>, HarnessError> {
        let added = task.spend.report(report);
        self.count(task, turn, json!({ "source": "engine" }), &added)
    }

    /// What the sub-agents of one `delegate` call used, counted in the task that
    /// called them. A sub-agent whose engine reported nothing is said, when the task
    /// has a budget: its tokens escape it.
    pub(super) fn agents_usage(
        &self,
        task: &mut Task,
        turn: u32,
        tool_id: &str,
        usages: &[AgentUsage],
    ) -> Result<Option<HarnessError>, HarnessError> {
        let mut stop = None;
        for (agent, usage) in usages {
            match usage {
                Some(usage) => {
                    let source = json!({ "source": "agent", "toolId": tool_id, "agentId": agent });
                    stop = self.count(task, turn, source, usage)?.or(stop);
                }
                None if !task.spend.budget().is_empty() => {
                    self.record(
                        &task.id,
                        Some(turn),
                        "budget.unmeasured",
                        json!({ "source": "agent", "toolId": tool_id, "agentId": agent }),
                    )?;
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
        if task.spend.measured() || task.spend.budget().is_empty() {
            return Ok(());
        }
        self.record(
            &task.id,
            Some(turn),
            "budget.unmeasured",
            json!({ "source": "engine", "engine": engine }),
        )
        .map(drop)
    }

    fn count(
        &self,
        task: &mut Task,
        turn: u32,
        source: Value,
        usages: &[TokenUsage],
    ) -> Result<Option<HarnessError>, HarnessError> {
        if usages.is_empty() {
            return Ok(None);
        }
        let spent_before = task.spend.exceeded().is_some();
        let added = task.spend.add(usages);
        for model in &added.unpriced {
            self.record(
                &task.id,
                Some(turn),
                "budget.unpriced",
                json!({
                    "model": model, "pricesAsOf": PRICES_AS_OF,
                    "usdApplies": false, "usdBudget": task.spend.budget().usd,
                }),
            )?;
        }
        let mut payload = task.spend.journal(&added);
        if let (Some(payload), Some(source)) = (payload.as_object_mut(), source.as_object()) {
            payload.extend(source.clone());
        }
        payload["models"] = json!(usages);
        self.record(&task.id, Some(turn), "budget.usage", payload)?;
        let (warnings, exceeded) = task.spend.crossings();
        for warning in warnings {
            let mut payload = warning.journal();
            payload["ratio"] = json!(WARNING_RATIO);
            self.record(&task.id, Some(turn), "budget.warning", payload)?;
        }
        let Some(exceeded) = exceeded else {
            return Ok(None);
        };
        if !spent_before {
            self.record(&task.id, Some(turn), "budget.exceeded", exceeded.journal())?;
        }
        Ok(Some(HarnessError::Budget(exceeded.describe())))
    }
}
