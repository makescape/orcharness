//! What a task spent against its budget: pure accounting, from the engine's reports
//! and the journal, without any I/O.
use super::prices::{prompt_tokens, Prices};
use crate::usage::TokenUsage;
use orcharness_kernel_store::journal::Event;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

/// Share of a limit at which `budget.warning` is journaled, once per limit.
pub const WARNING_RATIO: f64 = 0.8;

/// The limits of one task, each optional. Tokens count every kind (input, cache,
/// output); dollars are the API-equivalent cost of [`super::prices`].
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Budget {
    /// Maximum reported tokens allowed before refusing further turns.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tokens: Option<u64>,
    /// Maximum priced spend in US dollars, when model prices are known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usd: Option<f64>,
}

impl Budget {
    /// Whether neither a token limit nor a dollar limit is configured.
    pub fn is_empty(&self) -> bool {
        self.tokens.is_none() && self.usd.is_none()
    }

    /// A limit must be above zero: a budget of nothing would refuse every turn.
    pub fn check(&self) -> Result<(), String> {
        if self.tokens == Some(0) {
            return Err("token budget: a positive integer".into());
        }
        if self.usd.is_some_and(|usd| !usd.is_finite() || usd <= 0.0) {
            return Err("dollar budget: a positive amount".into());
        }
        Ok(())
    }
}

/// Which limit of a budget.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Limit {
    /// The measured token total reached a budget threshold.
    Tokens,
    /// The estimated dollar spend reached a budget threshold.
    Usd,
}

/// A limit reached: the share warned at, or the whole of it.
#[derive(Debug, Clone, PartialEq)]
pub struct Crossing {
    /// Budget dimension that reached the threshold.
    pub limit: Limit,
    /// Current usage in the units of the selected limit.
    pub used: f64,
    /// Configured ceiling in the same units as `used`.
    pub budget: f64,
}

impl Crossing {
    /// Serializes the crossing data for the journal.
    pub fn journal(&self) -> Value {
        json!({ "limit": self.limit, "used": self.used, "budget": self.budget })
    }

    /// For the user, in `turn.failed`.
    pub fn describe(&self) -> String {
        match self.limit {
            Limit::Tokens => format!(
                "{} tokens used for a budget of {}",
                self.used as u64, self.budget as u64
            ),
            Limit::Usd => format!(
                "${:.2} (equivalent API cost) for a budget of ${:.2}",
                self.used, self.budget
            ),
        }
    }
}

/// What one report added, for `budget.usage`.
#[derive(Debug, Clone, PartialEq)]
pub struct Added {
    pub tokens: u64,
    /// `None` when part of it has no price.
    pub usd: Option<f64>,
    /// The cost of the part that has a price.
    pub known_usd: f64,
    /// Whether part of the cost is estimated ([`super::Cost::estimated`]).
    pub estimated: bool,
    /// Models seen for the first time without a price ("?" for a model not named).
    pub unpriced: Vec<String>,
    /// The cost of each usage of the report, in its order, as counted above (its
    /// prompt floor included): `None` without a price, and whether it is estimated.
    pub per_model: Vec<(Option<f64>, bool)>,
}

/// A separate ceiling for one caller message. Engine restarts reset deltas
/// but cannot replenish this allowance or the durable task budget.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub(super) struct RequestLimit {
    pub(super) steps: Option<u32>,
    pub(super) cost: Option<f64>,
    charged: f64,
}

/// The spending of a task, over all its turns.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Spend {
    budget: Budget,
    pub(super) request: RequestLimit,
    // These sessions serialize their usage reports with a concurrent title receipt.
    pub(in crate::harness) title_possible: bool,
    tokens: u64,
    /// The cost of the tokens that have a price.
    usd: f64,
    /// Models without a price: while any, the budget in dollars does not apply.
    unpriced: Vec<String>,
    /// Whether part of the cost is estimated: an upper bound, never below the bill.
    estimated: bool,
    /// Limits already warned of under this budget.
    warned: Vec<Limit>,
    /// The engine's last report in the running turn, per model.
    turn: Vec<TokenUsage>,
    /// Whether the engine reported anything in the running turn.
    measured: bool,
    /// The largest prompt counted per model in the running turn: a later report of
    /// the same model is priced as if at least as large, as it may carry the output
    /// of that request (Claude Code reports a request's prompt, then the turn's output).
    turn_prompt: Vec<(Option<String>, u64)>,
}

impl Spend {
    pub(in crate::harness) fn request_limits(&self) -> Option<Value> {
        let mut limits = json!({});
        if let Some(steps) = self.request.steps {
            limits["maxSteps"] = json!(steps);
        }
        if let Some(usd) = self.request.cost {
            limits["maxCostUsd"] = json!(usd);
        }
        (self.request.steps.is_some() || self.requires_cost()).then_some(limits)
    }

    pub(in crate::harness) fn step_limit(&self, host: usize) -> usize {
        self.request
            .steps
            .map_or(host, |steps| host.min(steps as usize))
    }

    pub(in crate::harness) fn requires_cost(&self) -> bool {
        self.request.cost.is_some()
    }

    pub(super) fn charge_request(&mut self, added: &Added) -> Option<String> {
        let limit = self.request.cost?;
        let Some(cost) = added.usd else {
            return Some("cannot enforce maxCostUsd: a reported model has no price".into());
        };
        self.request.charged += cost;
        (self.request.charged >= limit).then(|| {
            format!(
                "maxCostUsd reached: {} USD reported for this turn (limit {limit} USD)",
                self.request.charged
            )
        })
    }

    /// Starts accounting with the supplied budget and no accrued usage.
    pub fn new(budget: Budget) -> Self {
        Self {
            budget,
            ..Self::default()
        }
    }

    /// The task's configured spending and token ceilings.
    pub fn budget(&self) -> &Budget {
        &self.budget
    }

    /// Tokens counted so far, excluding any unreported use.
    pub fn tokens(&self) -> u64 {
        self.tokens
    }

    /// The cost so far, `None` once a model without a price was used.
    pub fn usd(&self) -> Option<f64> {
        self.unpriced.is_empty().then_some(self.usd)
    }

    /// Models whose usage could not be priced.
    pub fn unpriced(&self) -> &[String] {
        &self.unpriced
    }

    /// Whether [`Self::usd`] is an estimate, possibly above the bill but never below.
    pub fn estimated(&self) -> bool {
        self.estimated
    }

    /// A new budget, warned of afresh; what was spent stays.
    pub fn set_budget(&mut self, budget: Budget) {
        self.budget = budget;
        self.warned.clear();
    }

    /// Clears turn-local reports when the engine starts a new turn.
    pub fn start_turn(&mut self) {
        self.turn.clear();
        self.measured = false;
        self.turn_prompt.clear();
    }

    /// Whether the engine reported tokens in the running turn.
    pub fn measured(&self) -> bool {
        self.measured
    }

    /// The engine's report of the turn so far: what it adds since its last one.
    pub fn report(&mut self, report: &[TokenUsage]) -> Vec<TokenUsage> {
        // An empty provider report contains no measurement, unlike an
        // explicit zero-valued usage record.
        self.measured |= !report.is_empty();
        let added = report
            .iter()
            .map(|now| {
                let before = self.turn.iter().find(|u| u.model == now.model);
                before.map_or_else(|| now.clone(), |before| now.since(before))
            })
            .filter(|usage| usage.total() > 0 || usage.cost_usd.is_some_and(|usd| usd > 0.0))
            .collect();
        for now in report {
            match self.turn.iter_mut().find(|u| u.model == now.model) {
                Some(entry) => *entry = now.clone(),
                None => self.turn.push(now.clone()),
            }
        }
        added
    }

    /// Counts `usages` (of the engine or of sub-agents) in the task.
    /// Each usage is priced as a whole: a tier applies when its prompt, or the
    /// largest prompt of its model earlier in the turn, is over the tier's threshold.
    pub fn add(&mut self, usages: &[TokenUsage]) -> Added {
        let mut added = Added {
            tokens: 0,
            usd: Some(0.0),
            known_usd: 0.0,
            estimated: false,
            unpriced: Vec::new(),
            per_model: Vec::new(),
        };
        for usage in usages {
            added.tokens += usage.total();
            let prompt = prompt_tokens(usage);
            let floor = match self.turn_prompt.iter_mut().find(|(m, _)| *m == usage.model) {
                Some((_, largest)) => std::mem::replace(largest, (*largest).max(prompt)),
                None => {
                    self.turn_prompt.push((usage.model.clone(), prompt));
                    0
                }
            };
            // What the provider billed, when the engine says it; else the price table. A
            // total that would not be a number counts as unknown: never journaled.
            let billed = usage
                .cost_usd
                .filter(|usd| usd.is_finite() && *usd >= 0.0)
                .map(|usd| super::Cost {
                    usd,
                    estimated: false,
                });
            let cost = billed
                .or_else(|| Prices::table().cost(usage, floor))
                .filter(|cost| (self.usd + cost.usd).is_finite());
            added.per_model.push(
                cost.as_ref()
                    .map_or((None, false), |c| (Some(c.usd), c.estimated)),
            );
            match cost {
                Some(cost) => {
                    self.usd += cost.usd;
                    self.estimated |= cost.estimated;
                    added.known_usd += cost.usd;
                    added.estimated |= cost.estimated;
                    added.usd = added.usd.map(|sum| sum + cost.usd);
                }
                None => {
                    added.usd = None;
                    let model = usage.model.clone().unwrap_or_else(|| "?".into());
                    if !self.unpriced.contains(&model) {
                        self.unpriced.push(model.clone());
                        added.unpriced.push(model);
                    }
                }
            }
        }
        self.tokens += added.tokens;
        added
    }

    /// The limits crossed since the last call: each warning once, then the first
    /// limit wholly spent, if any.
    pub fn crossings(&mut self) -> (Vec<Crossing>, Option<Crossing>) {
        let mut warnings = Vec::new();
        for crossing in self.levels() {
            if crossing.used >= crossing.budget * WARNING_RATIO
                && !self.warned.contains(&crossing.limit)
            {
                self.warned.push(crossing.limit);
                warnings.push(crossing);
            }
        }
        (warnings, self.exceeded())
    }

    /// Each limit that applies and is used to [`WARNING_RATIO`] or more now, whether or
    /// not its `budget.warning` was journaled: what the model is told of (`turn/mod.rs`).
    pub fn near_limits(&self) -> Vec<Crossing> {
        self.levels()
            .into_iter()
            .filter(|c| c.used >= c.budget * WARNING_RATIO)
            .collect()
    }

    /// The first limit wholly spent: no turn starts, and a running one stops.
    pub fn exceeded(&self) -> Option<Crossing> {
        self.levels().into_iter().find(|c| c.used >= c.budget)
    }

    /// Each limit that applies, with what was used of it. The budget in dollars
    /// does not apply while a model has no price.
    fn levels(&self) -> Vec<Crossing> {
        let tokens = self.budget.tokens.map(|budget| Crossing {
            limit: Limit::Tokens,
            used: self.tokens as f64,
            budget: budget as f64,
        });
        let usd = self.budget.usd.filter(|_| self.unpriced.is_empty());
        let usd = usd.map(|budget| Crossing {
            limit: Limit::Usd,
            used: self.usd,
            budget,
        });
        tokens.into_iter().chain(usd).collect()
    }

    /// The payload of `budget.usage`, read back by [`Self::journaled`].
    pub fn journal(&self, added: &Added) -> Value {
        json!({
            "tokens": self.tokens, "usd": self.usd, "priced": self.unpriced.is_empty(),
            "chargeable": { "tokens": self.tokens, "usd": self.usd },
            "unpriced": self.unpriced, "estimated": self.estimated,
            "added": { "tokens": added.tokens, "usd": added.usd, "estimated": added.estimated },
            "budget": self.budget,
        })
    }

    /// The spending of a task as its journal tells it, for a reopened task: the last
    /// budget set (`budget.set`), the totals of the last `budget.usage`, and the
    /// warnings journaled since that budget.
    pub fn journaled(events: &[Event]) -> Self {
        let mut spend = Self::default();
        for event in events {
            let p = &event.payload;
            match event.kind.as_str() {
                "budget.set" => {
                    spend.set_budget(serde_json::from_value(p.clone()).unwrap_or_default())
                }
                "budget.usage" => {
                    spend.title_possible |= p["titleUsage"].is_object();
                    if p["source"] == "session_title" {
                        continue;
                    }
                    if let Some(tokens) = p["chargeable"]["tokens"].as_u64() {
                        spend.tokens = tokens;
                    } else if let Some(tokens) = p["tokens"].as_u64() {
                        spend.tokens =
                            tokens.saturating_sub(p["titleUsage"]["tokens"].as_u64().unwrap_or(0));
                    }
                    if let Some(usd) = p["chargeable"]["usd"].as_f64() {
                        spend.usd = usd;
                    } else if let Some(usd) = p["usd"].as_f64() {
                        spend.usd = (usd - p["titleUsage"]["usd"].as_f64().unwrap_or(0.0)).max(0.0);
                    }
                    spend.estimated = p["estimated"].as_bool().unwrap_or(spend.estimated);
                    if let Some(models) = p["unpriced"].as_array() {
                        spend.unpriced = models
                            .iter()
                            .filter_map(|m| m.as_str().map(str::to_owned))
                            .collect();
                    }
                }
                "budget.warning" => {
                    if let Ok(limit) = serde_json::from_value(p["limit"].clone()) {
                        spend.warned.push(limit);
                    }
                }
                _ => {}
            }
        }
        spend
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn usage(model: Option<&str>, input: u64, output: u64) -> TokenUsage {
        TokenUsage {
            model: model.map(str::to_owned),
            input,
            output,
            ..TokenUsage::default()
        }
    }

    /// A cost the provider billed (an ACP agent's `usage_update.cost` in USD) counts in
    /// place of the price table, for a model without a price too: the budget in dollars
    /// then applies. Reports are cumulative within a turn, so is their cost.
    #[test]
    fn a_billed_cost_counts_instead_of_the_price_table() {
        let mut spend = Spend::new(Budget {
            tokens: None,
            usd: Some(1.0),
        });
        let billed = |input: u64, usd: f64| TokenUsage {
            cost_usd: Some(usd),
            ..usage(Some("local/unpriced-model"), input, 0)
        };
        spend.start_turn();
        let added = {
            let added = spend.report(&[billed(100, 0.25)]);
            spend.add(&added)
        };
        assert_eq!((added.usd, added.estimated), (Some(0.25), false));
        let added = {
            let added = spend.report(&[billed(300, 0.875)]);
            spend.add(&added)
        };
        assert_eq!(added.usd, Some(0.625));
        assert_eq!(spend.usd(), Some(0.875));
        assert!(spend.unpriced().is_empty());
        let (warnings, exceeded) = spend.crossings();
        assert_eq!(warnings.len(), 1);
        assert!(exceeded.is_none());
        {
            let added = spend.report(&[billed(300, 1.0)]);
            spend.add(&added)
        };
        assert_eq!(spend.exceeded().map(|c| c.limit), Some(Limit::Usd));
        // Without it, the same model has no price and the budget in dollars stops applying.
        let mut unbilled = Spend::default();
        unbilled.start_turn();
        let added = {
            let added = unbilled.report(&[usage(Some("local/unpriced-model"), 9, 0)]);
            unbilled.add(&added)
        };
        assert_eq!(added.usd, None);
        assert_eq!(unbilled.unpriced(), ["local/unpriced-model"]);
    }

    fn tokens(n: u64) -> Budget {
        Budget {
            tokens: Some(n),
            usd: None,
        }
    }

    #[test]
    fn an_empty_report_is_not_a_measurement_but_an_explicit_zero_is() {
        let mut spend = Spend::new(Budget::default());
        assert!(spend.report(&[]).is_empty());
        assert!(!spend.measured());
        assert!(spend.report(&[usage(Some("model"), 0, 0)]).is_empty());
        assert!(spend.measured());
    }

    #[test]
    fn a_report_replaces_the_one_before_and_adds_only_what_is_new() {
        let mut spend = Spend::new(Budget::default());
        spend.start_turn();
        let first = spend.report(&[usage(Some("a"), 100, 0)]);
        spend.add(&first);
        let second = spend.report(&[usage(Some("a"), 150, 20), usage(Some("b"), 5, 0)]);
        assert_eq!(
            second,
            vec![usage(Some("a"), 50, 20), usage(Some("b"), 5, 0)]
        );
        spend.add(&second);
        assert_eq!(spend.tokens(), 175);
        // Same report again: nothing new.
        assert!(spend
            .report(&[usage(Some("a"), 150, 20), usage(Some("b"), 5, 0)])
            .is_empty());
        // A new turn starts from nothing: its report is all new, added to the total.
        spend.start_turn();
        assert!(!spend.measured());
        let next = spend.report(&[usage(Some("a"), 10, 0)]);
        spend.add(&next);
        assert_eq!(spend.tokens(), 185);
    }

    #[test]
    fn eighty_percent_warns_once_and_the_whole_budget_stops() {
        let mut spend = Spend::new(tokens(1000));
        spend.add(&[usage(None, 700, 0)]);
        assert_eq!(spend.crossings(), (vec![], None));
        spend.add(&[usage(None, 100, 0)]);
        let (warnings, exceeded) = spend.crossings();
        assert_eq!(warnings.len(), 1);
        assert_eq!(warnings[0].limit, Limit::Tokens);
        assert_eq!(exceeded, None);
        spend.add(&[usage(None, 150, 0)]);
        assert_eq!(spend.crossings(), (vec![], None), "warned once");
        spend.add(&[usage(None, 50, 0)]);
        let (warnings, exceeded) = spend.crossings();
        assert!(warnings.is_empty());
        let exceeded = exceeded.unwrap();
        assert_eq!((exceeded.used, exceeded.budget), (1000.0, 1000.0));
        assert!(exceeded.describe().contains("1000 tokens"));
    }

    #[test]
    fn a_jump_past_the_limit_warns_then_stops() {
        let mut spend = Spend::new(tokens(100));
        spend.add(&[usage(None, 500, 0)]);
        let (warnings, exceeded) = spend.crossings();
        assert_eq!(warnings.len(), 1);
        assert!(exceeded.is_some());
    }

    #[test]
    fn an_unknown_price_suspends_the_budget_in_dollars_not_the_tokens() {
        let mut spend = Spend::new(Budget {
            tokens: Some(10_000_000),
            usd: Some(1.0),
        });
        // 1 M output tokens of Opus 5.5: 20 $.
        let added = spend.add(&[usage(Some("claude-opus-5-5"), 0, 1_000_000)]);
        assert_eq!(added.usd, Some(20.0));
        assert_eq!(spend.exceeded().unwrap().limit, Limit::Usd);

        let mut spend = Spend::new(Budget {
            tokens: Some(100),
            usd: Some(1.0),
        });
        let added = spend.add(&[usage(Some("local"), 10, 0), usage(None, 10, 0)]);
        assert_eq!(added.usd, None);
        assert_eq!(added.unpriced, vec!["local".to_owned(), "?".to_owned()]);
        assert_eq!(spend.usd(), None);
        spend.add(&[usage(Some("claude-opus-5-5"), 0, 1_000_000)]);
        // 20 $ spent on a 1 $ budget, but not every token has a price: only tokens count.
        assert_eq!(spend.exceeded().unwrap().limit, Limit::Tokens);
        let unpriced = spend.add(&[usage(Some("local"), 1, 0)]).unpriced;
        assert!(unpriced.is_empty(), "said once per model");
    }

    #[test]
    fn a_reopened_task_reads_its_spending_from_the_journal() {
        let mut spend = Spend::new(tokens(1000));
        let added = spend.add(&[usage(Some("claude-opus-5-5"), 850, 0)]);
        let (warnings, _) = spend.crossings();
        let event = |kind: &str, payload: Value| Event {
            seq: 0,
            ts_ms: 0,
            task_id: "t".into(),
            turn: Some(1),
            kind: kind.into(),
            payload,
        };
        let events = vec![
            event("budget.set", json!({ "tokens": 1000 })),
            event("budget.usage", spend.journal(&added)),
            event("budget.warning", warnings[0].journal()),
        ];
        let mut reopened = Spend::journaled(&events);
        assert_eq!(reopened.tokens(), 850);
        assert!((reopened.usd().unwrap() - 0.0034).abs() < 1e-12);
        assert_eq!(reopened.budget(), &tokens(1000));
        // Cumulated over turns: warned already, so the next report only stops.
        reopened.start_turn();
        let more = reopened.report(&[usage(Some("claude-opus-5-5"), 200, 0)]);
        reopened.add(&more);
        let (warnings, exceeded) = reopened.crossings();
        assert!(warnings.is_empty());
        assert_eq!(exceeded.unwrap().used, 1050.0);
        // A new budget warns afresh.
        let events = [events, vec![event("budget.set", json!({ "tokens": 5000 }))]].concat();
        assert!(Spend::journaled(&events).warned.is_empty());
    }

    #[test]
    fn the_dollar_limit_still_holds_after_a_haiku_report() {
        // Claude Code runs Haiku besides the session's model: without its price, the
        // whole task lost its dollar limit (parity #15).
        let mut spend = Spend::new(Budget {
            tokens: None,
            usd: Some(1.0),
        });
        spend.start_turn();
        let added = spend.add(&[usage(Some("claude-haiku-5-5"), 50_000, 1_000)]);
        assert!(added.unpriced.is_empty(), "{added:?}");
        assert!((spend.usd().unwrap() - 0.0055).abs() < 1e-12);
        // 1 M output tokens of Opus 5.5 afterwards: 20 $, over the 1 $ limit.
        spend.add(&[usage(Some("claude-opus-5-5"), 0, 1_000_000)]);
        assert_eq!(spend.exceeded().unwrap().limit, Limit::Usd);
    }

    #[test]
    fn a_request_over_the_long_context_threshold_crosses_a_dollar_limit() {
        let budget = Budget {
            tokens: None,
            usd: Some(1.0),
        };
        // 300 000 uncached input tokens of GPT-6.2 Sol: 0.60 $ at the standard rate,
        // under the limit; 1.20 $ at the long-context rate, over it.
        let mut spend = Spend::new(budget.clone());
        spend.start_turn();
        let added = spend.add(&[usage(Some("gpt-6.2-sol"), 300_000, 0)]);
        assert!((added.usd.unwrap() - 1.2).abs() < 1e-9, "{added:?}");
        assert!(added.estimated && spend.estimated());
        assert_eq!(spend.exceeded().unwrap().limit, Limit::Usd);
        // The same tokens in two requests under the threshold: exact, under the limit.
        let mut spend = Spend::new(budget);
        spend.start_turn();
        for _ in 0..2 {
            spend.add(&[usage(Some("gpt-6.2-sol"), 150_000, 0)]);
        }
        assert!((spend.usd().unwrap() - 0.6).abs() < 1e-9);
        assert!(!spend.estimated());
        assert_eq!(spend.exceeded(), None);
    }

    #[test]
    fn the_output_reported_after_a_long_request_keeps_its_tier() {
        let mut spend = Spend::new(Budget::default());
        spend.start_turn();
        // The request's prompt, then the turn's output in a report of its own.
        let report = spend.report(&[usage(Some("gpt-6.2-sol"), 300_000, 0)]);
        spend.add(&report);
        let report = spend.report(&[usage(Some("gpt-6.2-sol"), 300_000, 100_000)]);
        let added = spend.add(&report);
        // 0.1 × 15, not 0.1 × 10.
        assert!((added.usd.unwrap() - 1.5).abs() < 1e-9, "{added:?}");
        // A new turn starts without the floor.
        spend.start_turn();
        let added = spend.add(&[usage(Some("gpt-6.2-sol"), 0, 100_000)]);
        assert!((added.usd.unwrap() - 1.0).abs() < 1e-9, "{added:?}");
        assert!(!added.estimated);
        // The task's cost stays estimated, also when reopened from its journal.
        let event = Event {
            seq: 0,
            ts_ms: 0,
            task_id: "t".into(),
            turn: Some(1),
            kind: "budget.usage".into(),
            payload: spend.journal(&added),
        };
        assert_eq!(event.payload["estimated"], true);
        assert_eq!(event.payload["added"]["estimated"], false);
        assert!(Spend::journaled(&[event]).estimated());
    }

    #[test]
    fn each_model_carries_its_cost_as_counted_its_floor_included() {
        let mut spend = Spend::new(Budget::default());
        spend.start_turn();
        let report = spend.report(&[usage(Some("gpt-6.2-sol"), 300_000, 0)]);
        spend.add(&report);
        // The output after a long request keeps its tier: 1.5 $, not 1 $.
        let added = spend.add(&[
            usage(Some("gpt-6.2-sol"), 0, 100_000),
            usage(Some("claude-opus-5-5"), 0, 1_000_000),
            usage(Some("local"), 10, 0),
        ]);
        assert_eq!(added.per_model.len(), 3);
        let (usd, estimated) = added.per_model[0];
        assert!((usd.unwrap() - 1.5).abs() < 1e-9, "{added:?}");
        assert!(estimated);
        assert_eq!(added.per_model[1], (Some(20.0), false));
        assert_eq!(added.per_model[2], (None, false));
        assert_eq!(
            added.known_usd,
            added
                .per_model
                .iter()
                .filter_map(|(usd, _)| *usd)
                .sum::<f64>()
        );
    }

    #[test]
    fn a_budget_of_nothing_is_refused() {
        assert!(tokens(0).check().is_err());
        assert!(Budget {
            tokens: None,
            usd: Some(-1.0)
        }
        .check()
        .is_err());
        assert!(Budget::default().check().is_ok());
        assert!(Budget::default().is_empty());
    }
}
