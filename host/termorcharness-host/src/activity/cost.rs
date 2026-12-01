//! Sum only journaled cost increments. Cumulative task totals would count earlier
//! turns again and include work outside the requested time window.
use crate::engines::Entry;
use serde_json::Value;
use std::collections::HashMap;
use termorcharness_store::journal::Event;

pub(super) struct Cost {
    pub usd: Option<f64>,
    pub complete: bool,
}

#[derive(Default)]
struct Turn<'a> {
    provider: Option<&'a str>,
    usd: Option<f64>,
    usage: bool,
    engine_priced: bool,
    unpriced: bool,
}

pub(super) fn summarize(
    events: &[Event],
    engines: &[&'static Entry],
) -> HashMap<&'static str, Cost> {
    let mut turns = HashMap::new();
    for event in events {
        let turn = turns
            .entry((&event.task_id, event.turn))
            .or_insert_with(Turn::default);
        if event.kind == "turn.started" {
            turn.usage = true;
            turn.provider = event.payload["engine"]
                .as_str()
                .and_then(|engine| super::owner(engines, engine))
                .map(|entry| entry.provider);
        } else if event.kind == "budget.usage" {
            let usd = event
                .payload
                .pointer("/added/usd")
                .and_then(Value::as_f64)
                .filter(|usd| usd.is_finite() && *usd >= 0.0);
            match usd {
                Some(usd) => {
                    *turn.usd.get_or_insert(0.0) += usd;
                    if event.payload["source"] == "engine" {
                        turn.engine_priced = true;
                    }
                }
                None => turn.unpriced = true,
            }
        } else if let Some(entry) = engines
            .iter()
            .find(|entry| entry.usage.kind() == event.kind)
        {
            // Also identifies a turn started before the requested period.
            turn.provider = Some(entry.provider);
            turn.usage = true;
        }
    }
    let mut costs = HashMap::new();
    for turn in turns.into_values() {
        let Some(provider) = turn.provider else {
            continue;
        };
        let cost = costs.entry(provider).or_insert(Cost {
            usd: None,
            complete: true,
        });
        if let Some(usd) = turn.usd {
            *cost.usd.get_or_insert(0.0) += usd;
        }
        cost.complete &= !turn.unpriced && (!turn.usage || turn.engine_priced);
    }
    costs
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn event(task: &str, turn: u32, kind: &str, payload: Value) -> Event {
        Event {
            seq: 0,
            ts_ms: 0,
            task_id: task.into(),
            turn: Some(turn),
            kind: kind.into(),
            payload,
        }
    }

    #[test]
    fn increments_include_agents_without_summing_task_totals() {
        let events = [
            event(
                "a",
                1,
                "turn.started",
                json!({"engine": "termorcharness-codex"}),
            ),
            event("a", 1, "engine.codex.usage", json!({})),
            event(
                "a",
                1,
                "budget.usage",
                json!({"source": "engine", "usd": 20, "added": {"usd": 0.25}}),
            ),
            event(
                "a",
                1,
                "budget.usage",
                json!({"source": "agent", "usd": 21, "added": {"usd": 0.5}}),
            ),
            event(
                "a",
                2,
                "turn.started",
                json!({"engine": "termorcharness-claude"}),
            ),
            event(
                "a",
                2,
                "budget.usage",
                json!({"source": "engine", "usd": 22, "added": {"usd": 0.125}}),
            ),
        ];
        let costs = summarize(&events, &crate::activity::counted(&events));
        assert_eq!(costs["chatgpt"].usd, Some(0.75));
        assert!(costs["chatgpt"].complete);
        assert_eq!(costs["claude"].usd, Some(0.125));
    }

    #[test]
    fn missing_history_and_unknown_prices_are_not_zero_dollars() {
        let events = [
            event("old", 1, "engine.codex.usage", json!({})),
            event("new", 1, "engine.codex.usage", json!({})),
            event(
                "new",
                1,
                "budget.usage",
                json!({"source": "engine", "added": {"usd": 1}}),
            ),
            event("unknown", 1, "engine.claude.usage", json!({})),
            event(
                "unknown",
                1,
                "budget.usage",
                json!({"source": "engine", "added": {"usd": null}}),
            ),
        ];
        let costs = summarize(&events, &crate::activity::counted(&events));
        assert_eq!(costs["chatgpt"].usd, Some(1.0));
        assert!(!costs["chatgpt"].complete);
        assert_eq!(costs["claude"].usd, None);
        assert!(!costs["claude"].complete);
    }

    #[test]
    fn invalid_amounts_are_unpriced_and_zero_is_a_known_amount() {
        for usd in [json!(-1), json!("1"), Value::Null, json!(0)] {
            let events = [
                event("a", 1, "engine.codex.usage", json!({})),
                event(
                    "a",
                    1,
                    "budget.usage",
                    json!({"source": "engine", "added": {"usd": usd}}),
                ),
            ];
            let costs = summarize(&events, &crate::activity::counted(&events));
            assert_eq!(costs["chatgpt"].complete, usd == json!(0));
            assert_eq!(costs["chatgpt"].usd, (usd == json!(0)).then_some(0.0));
        }
    }

    /// `engine` and the cost of each model, added to `budget.usage` for the usage page,
    /// change nothing here: the activity reads its turn's engine and `added.usd` as before.
    #[test]
    fn a_report_with_its_engine_and_the_cost_of_each_model_counts_as_before() {
        let report = |enriched: bool| {
            let mut payload = json!({
                "source": "agent", "added": {"usd": 0.5},
                "models": [{"model": "claude-opus-5-5", "input": 1, "cacheRead": 0,
                    "cacheWrite": 0, "cacheWriteLong": 0, "output": 1}],
            });
            if enriched {
                payload["engine"] = json!("claude");
                payload["models"][0]["usd"] = json!(0.5);
                payload["models"][0]["estimated"] = json!(false);
            }
            [
                event(
                    "a",
                    1,
                    "turn.started",
                    json!({"engine": "termorcharness-codex"}),
                ),
                event("a", 1, "budget.usage", payload),
            ]
        };
        let before = report(false);
        let after = report(true);
        let costs = |events: &[Event]| {
            let costs = summarize(events, &crate::activity::counted(events));
            costs
                .into_iter()
                .map(|(p, c)| (p, c.usd, c.complete))
                .collect::<Vec<_>>()
        };
        assert_eq!(costs(&after), costs(&before));
        assert_eq!(costs(&after), [("chatgpt", Some(0.5), false)]);
    }
}
