//! What the journal says about past work, per engine account: turns and tokens
//! per day, turns per hour of the day. Counts only, never a consigne. Which event
//! counts the tokens of an engine, and how, is in its entry of the registry.
use crate::engines::{Entry, TokenReport, DECLARATIVE, ENGINES};
use orcharness_kernel_store::journal::Event;
use serde_json::Value;
use std::collections::{BTreeMap, HashMap, HashSet};

mod cost;

/// The only kinds [`summarize`] reads: the turns, then each engine's usage.
pub fn kinds() -> Vec<&'static str> {
    std::iter::once("turn.started")
        .chain(std::iter::once("budget.usage"))
        .chain(ENGINES.iter().map(|entry| entry.usage.kind()))
        // The declarative instances' driver: none of its events without its flag.
        .chain(std::iter::once(DECLARATIVE.usage.kind()))
        .collect()
}

/// The entries counted: the registry's, then the declarative driver when the journal
/// has work of it (`providers.declarative`, now or once). Without any, the answer is the
/// registry's alone, as before that driver existed.
pub(crate) fn counted(events: &[Event]) -> Vec<&'static Entry> {
    let mut engines: Vec<&'static Entry> = ENGINES.iter().collect();
    let declarative: &'static Entry = &DECLARATIVE;
    let ran = |event: &Event| {
        event.kind == declarative.usage.kind()
            || (event.kind == "turn.started"
                && event.payload["engine"].as_str().is_some_and(|engine| {
                    owner(&engines, engine).is_none() && engine.contains(declarative.id)
                }))
    };
    if events.iter().any(ran) {
        engines.push(declarative);
    }
    engines
}

/// The entry whose engine `engine` (a `turn.started` name, `orcharness-codex`) is.
pub(crate) fn owner<'a>(engines: &[&'a Entry], engine: &str) -> Option<&'a Entry> {
    engines
        .iter()
        .copied()
        .find(|entry| engine.contains(entry.id))
}

/// The provider of an engine named in the journal (`orcharness-codex` of a turn, `codex`
/// of a sub-agent): the registry's entry, else the declarative driver's.
pub(crate) fn provider_of(engine: &str) -> Option<&'static str> {
    let mut engines: Vec<&'static Entry> = ENGINES.iter().collect();
    engines.push(&DECLARATIVE);
    owner(&engines, engine).map(|entry| entry.provider)
}

const DAY_MS: i64 = 86_400_000;
const HOUR_MS: i64 = 3_600_000;

pub use orcharness_rpc::activity::{DayActivity, ProviderActivity};

#[derive(Default)]
struct Totals {
    tasks: HashSet<String>,
    days: BTreeMap<i64, DayActivity>,
    hours: [u32; 24],
}

impl Totals {
    fn day(&mut self, day: i64) -> &mut DayActivity {
        self.days.entry(day).or_insert(DayActivity {
            day,
            ..DayActivity::default()
        })
    }

    fn view(self, provider: &'static str) -> ProviderActivity {
        ProviderActivity {
            provider,
            tasks: self.tasks.len() as u32,
            days: self.days.into_values().collect(),
            hours: self.hours,
            cost_usd: None,
            cost_complete: true,
        }
    }
}

fn tokens_at(payload: &Value, pointer: &str) -> u64 {
    payload
        .pointer(pointer)
        .and_then(Value::as_u64)
        .unwrap_or(0)
}

/// One count per provider of the registry, in its order: engines of one provider add
/// up. `utc_offset_minutes` places events on the viewer's days and hours.
pub fn summarize(events: &[Event], utc_offset_minutes: i32) -> Vec<ProviderActivity> {
    let engines = counted(events);
    let offset = i64::from(utc_offset_minutes) * 60_000;
    let mut providers: Vec<&'static str> = Vec::new();
    for entry in &engines {
        if !providers.contains(&entry.provider) {
            providers.push(entry.provider);
        }
    }
    let slot = |entry: &Entry| providers.iter().position(|p| *p == entry.provider);
    let mut totals: Vec<Totals> = providers.iter().map(|_| Totals::default()).collect();
    // A running total is per thread: each event adds what is new since the last one.
    let mut threads: HashMap<(&'static str, String), u64> = HashMap::new();
    for event in events {
        let local = event.ts_ms + offset;
        let day = local.div_euclid(DAY_MS);
        if event.kind == "turn.started" {
            // The account behind a turn; the scripted engine has none.
            let engine = event.payload.get("engine").and_then(Value::as_str);
            let Some(index) = engine
                .and_then(|engine| owner(&engines, engine))
                .and_then(slot)
            else {
                continue;
            };
            let total = &mut totals[index];
            total.tasks.insert(event.task_id.clone());
            total.day(day).turns += 1;
            total.hours[(local.div_euclid(HOUR_MS).rem_euclid(24)) as usize] += 1;
            continue;
        }
        let Some(entry) = engines.iter().find(|e| e.usage.kind() == event.kind) else {
            continue;
        };
        let Some(index) = slot(entry) else { continue };
        let tokens = match entry.usage {
            TokenReport::PerTurn { tokens, .. } => tokens_at(&event.payload, tokens),
            TokenReport::RunningTotal {
                kind,
                thread,
                tokens,
            } => {
                let thread = event
                    .payload
                    .get(thread)
                    .and_then(Value::as_str)
                    .unwrap_or(&event.task_id);
                let seen = threads.entry((kind, thread.to_owned())).or_default();
                let total = tokens_at(&event.payload, tokens);
                let added = total.saturating_sub(*seen);
                *seen = total.max(*seen);
                added
            }
        };
        totals[index].day(day).tokens += tokens;
    }
    let costs = cost::summarize(events, &engines);
    providers
        .into_iter()
        .zip(totals)
        .map(|(provider, total)| {
            let mut view = total.view(provider);
            if let Some(cost) = costs.get(provider) {
                view.cost_usd = cost.usd;
                view.cost_complete = cost.complete;
            }
            view
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn event(ts_ms: i64, task: &str, kind: &str, payload: Value) -> Event {
        Event {
            seq: 0,
            ts_ms,
            task_id: task.into(),
            turn: Some(1),
            kind: kind.into(),
            payload,
        }
    }

    #[test]
    fn the_journal_is_read_for_the_turns_and_the_usage_of_each_engine() {
        let mut expected = vec![
            "turn.started",
            "budget.usage",
            "engine.codex.usage",
            "engine.claude.usage",
            "engine.openrouter.usage",
            "engine.grok.usage",
            "engine.opencode.usage",
        ];
        if cfg!(feature = "agy") {
            expected.push("engine.agy.usage");
        }
        expected.push("engine.openai-compatible.usage");
        assert_eq!(kinds(), expected);
    }

    /// The declarative driver counts like OpenRouter, on the same path, and only when the
    /// journal has work of it: otherwise the answer is the registry's alone.
    #[test]
    fn declarative_instances_count_only_when_they_worked() {
        let others = [
            event(
                0,
                "a",
                "turn.started",
                json!({ "engine": "orcharness-codex" }),
            ),
            event(
                0,
                "a",
                "engine.codex.usage",
                json!({ "usage": { "totalTokens": 3 } }),
            ),
        ];
        let before = summarize(&others, 0);
        let mut providers: Vec<&str> = before.iter().map(|p| p.provider).collect();
        if cfg!(feature = "agy") {
            assert_eq!(providers.pop(), Some("agy"));
        }
        assert_eq!(
            providers,
            ["chatgpt", "claude", "openrouter", "grok", "opencode"]
        );
        let mut events = others.to_vec();
        events.push(event(
            DAY_MS,
            "b",
            "turn.started",
            json!({ "engine": "orcharness-openai-compatible" }),
        ));
        events.push(event(
            DAY_MS,
            "b",
            "engine.openai-compatible.usage",
            json!({ "usage": { "totalTokens": 40 } }),
        ));
        let after = summarize(&events, 0);
        let registry = before.len();
        assert_eq!(
            after[..registry],
            before[..],
            "the registry's rows unchanged"
        );
        let declarative = &after[registry];
        assert_eq!(declarative.provider, "openai-compatible");
        assert_eq!(declarative.tasks, 1);
        assert_eq!(declarative.days[0].turns, 1);
        assert_eq!(declarative.days[0].tokens, 40);
    }

    #[test]
    fn turns_land_on_the_local_day_and_hour_of_their_engine() {
        let events = [
            event(
                DAY_MS - HOUR_MS,
                "a",
                "turn.started",
                json!({ "engine": "orcharness-claude" }),
            ),
            event(
                DAY_MS,
                "b",
                "turn.started",
                json!({ "engine": "orcharness-codex" }),
            ),
            event(DAY_MS, "c", "turn.started", json!({ "engine": "scripted" })),
            // An ACP agent journals `orcharness-<id>`: its id alone names it.
            event(
                DAY_MS,
                "d",
                "turn.started",
                json!({ "engine": "orcharness-opencode" }),
            ),
        ];
        let [chatgpt, claude, _openrouter, _grok, opencode, ..] = &summarize(&events, 120)[..]
        else {
            panic!("one row per engine of the registry");
        };
        assert_eq!((claude.days[0].day, claude.days[0].turns), (1, 1));
        assert_eq!(claude.hours[1], 1);
        assert_eq!((chatgpt.days[0].day, chatgpt.tasks), (1, 1));
        assert_eq!(chatgpt.hours[2], 1);
        assert_eq!((opencode.provider, opencode.tasks), ("opencode", 1));
    }

    #[test]
    fn a_codex_thread_counts_what_each_report_adds_and_claude_each_turn() {
        let codex = |total: u64| json!({ "threadId": "x", "tokenUsage": { "total": { "totalTokens": total } } });
        let events = [
            event(0, "a", "engine.codex.usage", codex(10)),
            event(0, "a", "engine.codex.usage", codex(30)),
            event(0, "g", "turn.started", json!({"engine":"orcharness-grok"})),
            event(
                0,
                "g",
                "engine.grok.usage",
                json!({"usage":{"totalTokens":15}}),
            ),
            event(
                0,
                "g",
                "engine.grok.usage",
                json!({"usage":{"totalTokens":5}}),
            ),
            event(
                0,
                "a",
                "engine.claude.usage",
                json!({ "total": { "totalTokens": 7 } }),
            ),
            event(
                0,
                "a",
                "engine.claude.usage",
                json!({ "total": { "totalTokens": 5 } }),
            ),
            event(
                0,
                "b",
                "engine.opencode.usage",
                json!({ "measured": true, "usage": { "totalTokens": 9 } }),
            ),
        ];
        let [chatgpt, claude, _openrouter, grok, opencode, ..] = &summarize(&events, 0)[..] else {
            panic!("one row per engine of the registry");
        };
        assert_eq!(chatgpt.days[0].tokens, 30);
        assert_eq!(claude.days[0].tokens, 12);
        assert_eq!(
            (grok.provider, grok.tasks, grok.days[0].tokens),
            ("grok", 1, 20)
        );
        assert_eq!(opencode.days[0].tokens, 9);
    }
}
