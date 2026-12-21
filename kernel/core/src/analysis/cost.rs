//! Cost of a task run by Claude Code, from its `engine.claude.usage` events.
//!
//! Claude Code reports `total_cost_usd` for the whole session. Since 31/10/2026
//! the engine journals the turn's share as `costUsd` and the running total as
//! `sessionCostUsd`; before, `costUsd` held the running total, so summing the
//! events of a multi-turn task counted the first turns again.
use serde_json::Value;

/// Accumulates Claude turn costs while recognizing legacy session-total events.
#[derive(Debug, Default, Clone, Copy)]
pub struct ClaudeCost {
    turns: f64,
    /// Last running total read from an event written before `sessionCostUsd`.
    legacy_session: Option<f64>,
    seen: bool,
}

impl ClaudeCost {
    /// Adds a usage record or updates its legacy running total, if it carries a cost.
    pub fn add(&mut self, usage: &Value) {
        let Some(cost) = usage.get("costUsd").and_then(Value::as_f64) else {
            return;
        };
        self.seen = true;
        if usage.get("sessionCostUsd").is_some() {
            self.turns += cost;
        } else {
            self.legacy_session = Some(cost);
        }
    }

    /// `None` when no event carried a cost.
    pub fn total(&self) -> Option<f64> {
        self.seen
            .then(|| self.turns + self.legacy_session.unwrap_or(0.0))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn total(events: &[Value]) -> Option<f64> {
        let mut cost = ClaudeCost::default();
        events.iter().for_each(|e| cost.add(e));
        cost.total()
    }

    #[test]
    fn turns_are_summed_and_legacy_running_totals_are_not() {
        assert_eq!(total(&[]), None);
        assert_eq!(total(&[json!({ "numTurns": 3 })]), None);
        let turns = [
            json!({ "costUsd": 0.5, "sessionCostUsd": 0.5 }),
            json!({ "costUsd": 0.25, "sessionCostUsd": 0.75 }),
        ];
        assert_eq!(total(&turns), Some(0.75));
        // Written before 31/10/2026: each event is the session total so far.
        let legacy = [json!({ "costUsd": 0.5 }), json!({ "costUsd": 0.75 })];
        assert_eq!(total(&legacy), Some(0.75));
    }
}
