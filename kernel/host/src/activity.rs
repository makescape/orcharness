//! What the journal says about past work, per engine account: turns and tokens
//! per day, turns per hour of the day. Counts only, never a consigne. Which event
//! counts the tokens of an engine, and how, is in its entry of the registry.
use crate::engines::{Entry, TokenReport, DECLARATIVE, ENGINES};
use orcharness_kernel_store::journal::{Event, Journal, JournalError};
use serde_json::Value;
use std::collections::{BTreeMap, HashMap, HashSet};

mod cost;

fn entries() -> impl Iterator<Item = &'static Entry> {
    ENGINES.iter().chain(std::iter::once(&*DECLARATIVE))
}

/// The only kinds [`summarize`] reads: the turns, then each engine's usage.
pub fn kinds() -> Vec<&'static str> {
    ["turn.started", "budget.usage"]
        .into_iter()
        .chain(entries().map(|entry| entry.usage.kind()))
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
            || ((event.kind == "turn.started"
                || (event.kind == "budget.usage" && event.payload["source"] == "engine"))
                && event.payload["engine"]
                    .as_str()
                    .is_some_and(|engine| engine_id(engine) == declarative.id))
    };
    if events.iter().any(ran) {
        engines.push(declarative);
    }
    engines
}

/// Codex journals the bare harness name in its default mode. Earlier releases
/// used their own harness names in the same position. Other drivers use a
/// prefixed registry id. A name merely containing an id belongs to neither.
fn engine_id(engine: &str) -> &str {
    let harness = |name: &str| {
        matches!(
            name,
            "orcharness" | "termorch" | "termorcharness" | "codeharness" | "escape"
        )
    };
    if harness(engine) {
        return "codex";
    }
    if let Some((_, id)) = engine.split_once('-').filter(|(prefix, _)| harness(prefix)) {
        return id;
    }
    match engine {
        "claude-bypass" | "claude@bypass" => "claude",
        _ => match engine.split_once('@') {
            Some((id, mode)) if harness(mode) || mode == "natif" => id,
            _ => engine,
        },
    }
}

/// The entry of a journaled engine name.
pub(crate) fn owner<'a>(engines: &[&'a Entry], engine: &str) -> Option<&'a Entry> {
    let id = engine_id(engine);
    engines.iter().copied().find(|entry| entry.id == id)
}

/// The provider of an engine named in the journal (`orcharness` of a turn, `codex`
/// of a sub-agent): the registry's entry, else the declarative driver's.
pub(crate) fn provider_of(engine: &str) -> Option<&'static str> {
    let id = engine_id(engine);
    entries()
        .find(|entry| entry.id == id)
        .map(|entry| entry.provider)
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
            cost_estimated: None,
        }
    }
}

/// Cached input and reasoning are already included in the two counters.
fn token_count(report: &Value) -> Option<u64> {
    report["totalTokens"].as_u64().or_else(|| {
        let input = report["inputTokens"].as_u64()?;
        let output = report["outputTokens"].as_u64()?;
        Some(input.saturating_add(output))
    })
}

#[derive(Default)]
struct Thread {
    seen: u64,
    absolute: bool,
}

type Threads = HashMap<(&'static str, String, Option<String>), Thread>;

fn tokens_added(event: &Event, report: &TokenReport, threads: &mut Threads) -> u64 {
    match *report {
        TokenReport::PerTurn { tokens, .. } => event
            .payload
            .pointer(tokens)
            .and_then(Value::as_u64)
            .unwrap_or(0),
        TokenReport::RunningTotal {
            kind,
            thread,
            total,
            last,
        } => {
            let id = event.payload[thread].as_str().filter(|id| !id.is_empty());
            let counter = threads
                .entry((kind, event.task_id.clone(), id.map(str::to_owned)))
                .or_default();
            if let Some(total) = event.payload.pointer(total).and_then(token_count) {
                // As in the engine, a late or repeated notification never lowers
                // the watermark. A new thread starts its own counter.
                let added = total.saturating_sub(counter.seen);
                counter.seen = counter.seen.max(total);
                counter.absolute = true;
                added
            } else if !counter.absolute {
                let added = event
                    .payload
                    .pointer(last)
                    .and_then(token_count)
                    .unwrap_or(0);
                counter.seen = counter.seen.saturating_add(added);
                added
            } else {
                0
            }
        }
    }
}

pub(crate) fn read(
    journal: &Journal,
    since_ms: i64,
    utc_offset_minutes: i32,
) -> Result<Vec<ProviderActivity>, JournalError> {
    let running: Vec<_> = entries()
        .filter_map(|entry| match entry.usage {
            TokenReport::RunningTotal { kind, .. } => Some(kind),
            TokenReport::PerTurn { .. } => None,
        })
        .collect();
    let mut threads = Threads::new();
    let events = journal.activity_read(since_ms, &kinds(), &running, |event| {
        if let Some(entry) = entries().find(|entry| entry.usage.kind() == event.kind) {
            tokens_added(&event, &entry.usage, &mut threads);
        }
    })?;
    Ok(summarize_from(&events, utc_offset_minutes, threads))
}

/// One count per provider of the registry, in its order: engines of one provider add
/// up. `utc_offset_minutes` places events on the viewer's days and hours.
pub fn summarize(events: &[Event], utc_offset_minutes: i32) -> Vec<ProviderActivity> {
    summarize_from(events, utc_offset_minutes, Threads::new())
}

fn summarize_from(
    events: &[Event],
    utc_offset_minutes: i32,
    mut threads: Threads,
) -> Vec<ProviderActivity> {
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
    for event in events {
        let local = event.ts_ms.saturating_add(offset);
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
        let tokens = tokens_added(event, &entry.usage, &mut threads);
        if tokens != 0 {
            let day = totals[index].day(day);
            day.tokens = day.tokens.saturating_add(tokens);
        }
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
                view.cost_estimated = cost.estimated.then_some(true);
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
    fn provider_lookup_accepts_actual_modes_and_legacy_names_only() {
        use orcharness_kernel_engine_claude::Mode as Claude;
        use orcharness_kernel_engine_codex::Mode as Codex;
        for engine in [
            Codex::Orcharness.name(),
            Codex::Native.name(),
            "termorch",
            "termorcharness",
            "codeharness",
            "escape",
            "orcharness-codex",
            "codex@orcharness",
            "codex@natif",
        ] {
            assert_eq!(provider_of(engine), Some("chatgpt"), "{engine}");
            let events = [event(0, "a", "turn.started", json!({"engine":engine}))];
            assert_eq!(summarize(&events, 0)[0].tasks, 1, "{engine}");
        }
        for engine in [
            Claude::Orcharness.name(),
            Claude::Native.name(),
            Claude::Bypass.name(),
            "termorch-claude",
        ] {
            assert_eq!(provider_of(engine), Some("claude"), "{engine}");
        }
        for name in [
            "codex-other",
            "scripted-codex",
            "orcharness-codex-extra",
            "unknown@codex",
            "preclaude",
            "my-openai-compatible",
            "openai-compatible-debug",
            "fake-opencode",
            "",
        ] {
            assert_eq!(provider_of(name), None, "{name}");
            let events = [event(0, "a", "turn.started", json!({"engine": name}))];
            assert_eq!(summarize(&events, 0), summarize(&[], 0), "{name}");
        }
    }

    #[test]
    fn absolute_counters_ignore_repeats_and_lower_values_until_the_thread_changes() {
        let sample = |task: &str, thread: &str, total: u64| {
            event(
                0,
                task,
                "engine.codex.usage",
                json!({"threadId": thread, "tokenUsage":{"total":{"totalTokens":total}}}),
            )
        };
        let events = [
            sample("a", "thread", 100),
            sample("a", "thread", 100),
            sample("a", "thread", 0),
            sample("a", "thread", 80),
            sample("a", "thread", 120),
            sample("a", "new", 5),
            sample("b", "thread", 9),
        ];
        assert_eq!(summarize(&events, 0)[0].days[0].tokens, 134);
    }

    #[test]
    fn last_only_reports_then_absolute_totals_match_engine_accounting() {
        let sample = |usage| event(0, "a", "engine.codex.usage", json!({"tokenUsage":usage}));
        let last = json!({"inputTokens":12, "cachedInputTokens":5, "outputTokens":3, "reasoningOutputTokens":2});
        let events = [
            sample(json!({"last": last})),
            sample(json!({"total":{"inputTokens":20, "outputTokens":5}, "last":last})),
            sample(json!({"last": last})),
        ];
        assert_eq!(summarize(&events, 0)[0].days[0].tokens, 25);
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
