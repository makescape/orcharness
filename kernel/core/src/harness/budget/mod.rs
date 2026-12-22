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
mod prices;
mod spend;

pub use prices::{cost, price, Cost, Price, Rates, Tier, PRICES_AS_OF};
pub use spend::{Budget, Crossing, Limit, Spend, WARNING_RATIO};

use super::{Harness, HarnessError, Task};
use crate::usage::TokenUsage;
use serde_json::{json, Value};

/// What one sub-agent of a `delegate` call used: its id, its engine (`launch.engine`, as
/// in `agent.started`), and its usage, `None` when its engine reported nothing.
pub(super) type AgentUsage = (String, String, Option<Vec<TokenUsage>>);

impl Task {
    /// Apply caller ceilings to this message only. The task ledger survives
    /// both success and failure, while later messages get their own limits.
    pub fn with_turn_limits<T>(
        &mut self,
        steps: Option<u32>,
        cost: Option<f64>,
        run: impl FnOnce(&mut Self) -> Result<T, HarnessError>,
    ) -> Result<T, HarnessError> {
        if steps == Some(0) || cost.is_some_and(|usd| usd <= 0.0 || !usd.is_finite()) {
            return Err(HarnessError::InvalidBudget(
                "turn limits must be positive and finite".into(),
            ));
        }
        let previous = std::mem::take(&mut self.spend.request);
        self.spend.request.steps = steps;
        self.spend.request.cost = cost;
        let result = run(self);
        self.spend.request = previous;
        result
    }
}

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
            &task.id,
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
        if !receipt.complete && !task.spend.measured() {
            self.note_unmeasured(task, turn, engine.name())?;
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
        task: &str,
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
            match usage.as_ref().filter(|usage| !usage.is_empty()) {
                Some(usage) => stop = self.count(task, spend, turn, source, usage)?.or(stop),
                None if !spend.budget().is_empty() || spend.requires_cost() => {
                    self.record(task, Some(turn), "budget.unmeasured", source)?;
                    if spend.requires_cost() {
                        stop = Some(HarnessError::Budget(
                            "cannot enforce maxCostUsd: missing sub-agent usage".into(),
                        ));
                    }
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
        if task.spend.measured() {
            return Ok(());
        }
        self.note_unmeasured(task, turn, engine)?;
        if task.spend.requires_cost() {
            return Err(HarnessError::Budget(
                "cannot enforce maxCostUsd: missing engine usage".into(),
            ));
        }
        Ok(())
    }

    fn note_unmeasured(&self, task: &Task, turn: u32, engine: &str) -> Result<(), HarnessError> {
        if task.spend.budget().is_empty() && !task.spend.requires_cost() {
            return Ok(());
        }
        let source = json!({ "source": "engine", "engine": engine });
        self.record(&task.id, Some(turn), "budget.unmeasured", source)?;
        Ok(())
    }

    /// Serialize publication of the background title receipt with the turn's own
    /// usage. Only the displayed session totals include the title; its spending
    /// cannot consume the turn's allowance or change its result.
    fn record_budget_usage(
        &self,
        task: &str,
        turn: u32,
        mut payload: Value,
        title_usage: Option<(u64, f64)>,
    ) -> Result<(), HarnessError> {
        let _guard = self.budget_usage.lock().unwrap_or_else(|p| p.into_inner());
        let previous = self.journal.latest_task_kind(task, "budget.usage")?;
        let previous = previous
            .as_ref()
            .map_or(&Value::Null, |event| &event.payload);
        if let Some((tokens, usd)) = title_usage {
            payload["titleUsage"] = json!({ "tokens": tokens, "usd": usd });
            payload["tokens"] = json!(previous["tokens"].as_u64().unwrap_or(0) + tokens);
            payload["usd"] = json!(previous["usd"].as_f64().unwrap_or(0.0) + usd);
        } else if let Some(title) = previous["titleUsage"].as_object() {
            payload["titleUsage"] = previous["titleUsage"].clone();
            payload["tokens"] = json!(
                payload["tokens"].as_u64().unwrap_or(0)
                    + title.get("tokens").and_then(Value::as_u64).unwrap_or(0)
            );
            payload["usd"] = json!(
                payload["usd"].as_f64().unwrap_or(0.0)
                    + title.get("usd").and_then(Value::as_f64).unwrap_or(0.0)
            );
        }
        self.record(task, Some(turn), "budget.usage", payload)?;
        Ok(())
    }

    pub(super) fn record_title_usage(
        &self,
        task: &str,
        turn: u32,
        engine: &str,
        usage: TokenUsage,
    ) -> Result<(), HarnessError> {
        let mut spend = Spend::default();
        let added = spend.add(std::slice::from_ref(&usage));
        let mut model = json!(usage);
        model["usd"] = json!(added.usd);
        model["estimated"] = json!(added.estimated);
        // Keep the usage on the model, with no last-request token sample for the context gauge.
        self.record_budget_usage(
            task,
            turn,
            json!({
                "source": "session_title", "engine": engine, "models": [model],
                "added": {"usd": added.usd, "estimated": added.estimated},
            }),
            Some((added.tokens, added.known_usd)),
        )
    }

    fn count(
        &self,
        task: &str,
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
                task,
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
        if spend.title_possible {
            self.record_budget_usage(task, turn, payload, None)?;
        } else {
            self.record(task, Some(turn), "budget.usage", payload)?;
        }
        let (warnings, exceeded) = spend.crossings();
        for warning in warnings {
            let mut payload = warning.journal();
            payload["ratio"] = json!(WARNING_RATIO);
            self.record(task, Some(turn), "budget.warning", payload)?;
        }
        let request_stop = spend.charge_request(&added);
        if let Some(reason) = &request_stop {
            self.record(
                task,
                Some(turn),
                "budget.turn_exceeded",
                json!({
                    "maxCostUsd":spend.request.cost, "reason":reason
                }),
            )?;
        }
        let Some(exceeded) = exceeded else {
            return Ok(request_stop.map(HarnessError::Budget));
        };
        if !spent_before {
            self.record(task, Some(turn), "budget.exceeded", exceeded.journal())?;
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
        let source = json!({ "source": "engine", "engine": "orcharness-claude" });
        let long = [usage("gpt-6.2-sol", 300_000, 0)];
        harness
            .count("u", &mut spend, 1, source.clone(), &long)
            .unwrap();
        let mixed = [usage("gpt-6.2-sol", 0, 100_000), usage("local", 10, 0)];
        harness.count("u", &mut spend, 1, source, &mixed).unwrap();
        let agent = vec![usage("claude-opus-5-5", 0, 1_000_000)];
        let agents = [("d1-1".to_owned(), "codex".to_owned(), Some(agent))];
        harness
            .count_agents("u", &mut spend, 1, "d1", &agents)
            .unwrap();

        let written = usages(&harness, "u");
        assert_eq!(written.len(), 3);
        assert_eq!(written[0]["engine"], "orcharness-claude");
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
    #[test]
    fn title_usage_increases_session_totals_without_charging_the_turn() {
        let dir = tempfile::tempdir().unwrap();
        let harness = Harness::open(
            HarnessConfig::new(dir.path()),
            Arc::new(StaticApprover(Decision::Allow)),
            Arc::new(NullSink),
        )
        .unwrap();
        let budget = Budget {
            tokens: Some(50),
            usd: Some(0.01),
        };
        let mut spend = Spend::new(budget.clone());
        harness
            .record("t", None, "budget.set", json!(budget))
            .unwrap();
        let source = json!({"source": "engine", "engine": "orcharness-claude"});
        let mut main = usage("claude-opus-5-5", 10, 5);
        main.cost_usd = Some(0.005);
        let mut title = usage("claude-haiku-5-5", 80, 5);
        title.cost_usd = Some(0.001);
        assert!(harness
            .count(
                "t",
                &mut spend,
                1,
                source.clone(),
                std::slice::from_ref(&main)
            )
            .unwrap()
            .is_none());
        spend.title_possible = true;
        harness
            .record_title_usage("t", 1, "orcharness-claude", title)
            .unwrap();
        assert!(harness
            .count("t", &mut spend, 1, source, &[main])
            .unwrap()
            .is_some());
        let rows = usages(&harness, "t");
        assert_eq!(rows[1]["tokens"], 100);
        assert!(rows[1]["added"]["tokens"].is_null());
        assert_eq!(rows[2]["tokens"], 115);
        assert_eq!(rows[2]["added"]["tokens"], 15);
        assert!((rows[2]["usd"].as_f64().unwrap() - spend.usd().unwrap() - 0.001).abs() < 1e-9);
        let reopened = Spend::journaled(&harness.journal().task_events("t").unwrap());
        assert_eq!(reopened.tokens(), 30);
        assert_eq!(reopened.usd(), Some(0.01));
        assert!(reopened.exceeded().is_some());
    }
}
