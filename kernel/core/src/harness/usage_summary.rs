//! The usage of the journal over time, for `harness_usage_summary`: tokens and cost
//! per 15-minute UTC slot, engine (then provider) and model. Pure: the caller reads the
//! events, this module only counts them. Every real time zone is a whole number of
//! quarter hours from UTC, so a window regroups the slots exactly into its own hours
//! and days.
//!
//! What counts is each `budget.usage` of a task, as the budget counted it:
//! - its engine: `engine` of the report, else the `agent.started` of its sub-agent,
//!   else the `turn.started` of its turn, else the engine whose usage event the turn has;
//! - the cost of each model: `models[i].usd`, journaled since this module exists; for an
//!   older report, its `added.usd` when it has one model, else that total split in
//!   proportion to each model's price (`proportional`), or to its tokens when one of its
//!   models has no price now. When no cost was recorded, a model with a known
//!   reference rate and measured usage can contribute a read-only estimate.
//!
//! A sub-agent's report without `engine` falls back to its turn's engine only once its
//! `agent.started`, however old, was looked for ([`unresolved_tasks`]).
//!
//! `budget.pool_usage` repeats the reports of workers: never counted. A deleted task
//! leaves its slots in a `usage.retained` ([`rollup`]), read like the others.
pub mod cache;

use super::budget::cost;
use crate::usage::{standard_service_tier, TokenUsage};
use orcharness_kernel_store::journal::Event;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet, HashMap};

/// The length of a slot: a quarter hour, of which every UTC offset is a multiple.
pub const SLOT_MS: i64 = 900_000;
/// The kind of the event that keeps the usage of a deleted task.
pub const RETAINED: &str = "usage.retained";
/// The reports counted.
pub const USAGE: &str = "budget.usage";
/// What says which engine ran a turn or a sub-agent, besides each engine's usage kind.
pub const STARTS: [&str; 2] = ["turn.started", "agent.started"];

/// How the cost of a slot was split between its models.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum CostSplit {
    /// Each model's own cost, as the budget counted it.
    #[default]
    Exact,
    /// An older report of several models: its total is exact, its split between them
    /// is in proportion to their prices.
    Proportional,
}

/// Tokens and cost of one slot of one engine or provider and one model.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Counts {
    /// Uncached prompt tokens reported in this slot.
    pub input: u64,
    /// Prompt tokens read from a provider cache.
    pub cache_read: u64,
    /// Prompt tokens written using the provider's short cache duration.
    pub cache_write: u64,
    /// Prompt tokens written using its long or unspecified cache duration.
    pub cache_write_long: u64,
    /// Output tokens recorded for this slot, including applicable reasoning tokens.
    pub output: u64,
    /// API-equivalent cost; `None`: these tokens have no price.
    pub cost_usd: Option<f64>,
    /// Includes a tier estimate or a price reconstructed from token counts.
    #[serde(default)]
    pub cost_estimated: bool,
    /// Whether each model's cost was measured separately or allocated proportionally.
    pub cost_split: CostSplit,
    /// The reports counted in it.
    pub reports: u32,
}

impl Counts {
    fn add(&mut self, other: &Counts) {
        self.input += other.input;
        self.cache_read += other.cache_read;
        self.cache_write += other.cache_write;
        self.cache_write_long += other.cache_write_long;
        self.output += other.output;
        self.cost_usd = match (self.cost_usd, other.cost_usd) {
            (Some(a), Some(b)) => Some(a + b),
            (a, b) => a.or(b),
        };
        self.cost_estimated |= other.cost_estimated;
        if other.cost_split == CostSplit::Proportional {
            self.cost_split = CostSplit::Proportional;
        }
        self.reports += other.reports;
    }
}

/// A slot of one engine, as `usage.retained` keeps it: the engine's name, as journaled
/// (`orcharness-claude`, `codex`), so that it maps to its provider when read.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EngineBucket {
    /// Start of the slot, a multiple of [`SLOT_MS`].
    pub slot_start_ms: i64,
    /// Engine registry ID for this slot, when recorded.
    pub engine: Option<String>,
    /// Model name for this slot, when recorded.
    pub model: Option<String>,
    /// Token counts and cost accumulated for the engine and model in this slot.
    #[serde(flatten)]
    pub counts: Counts,
}

/// A slot of one provider, as `harness_usage_summary` answers it.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderBucket {
    /// UTC slot start as Unix milliseconds, aligned to the slot duration.
    pub slot_start_ms: i64,
    /// Provider identifier derived from the usage, when known.
    pub provider: Option<String>,
    /// Model named by the usage reports, when known.
    pub model: Option<String>,
    /// Token counts and cost accumulated for the provider and model in this slot.
    #[serde(flatten)]
    pub counts: Counts,
}

/// Distinct tasks that used a provider in the period, deleted ones included.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ProviderTasks {
    /// Provider identifier, absent when it could not be determined.
    pub provider: Option<String>,
    /// Number of distinct tasks that contributed usage for the provider.
    pub tasks: u32,
}

/// Usage grouped into time slots and distinct task counts per provider.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct Summary {
    /// Provider and model totals for each usage slot.
    pub buckets: Vec<ProviderBucket>,
    /// Distinct task counts by provider.
    pub providers: Vec<ProviderTasks>,
}

/// Slot, engine, model, and whether it has a price: tokens without one stay apart.
type Key = (i64, Option<String>, Option<String>, bool);

#[derive(Default)]
struct ByEngine {
    buckets: BTreeMap<Key, Counts>,
    tasks: BTreeMap<Option<String>, BTreeSet<String>>,
}

impl ByEngine {
    fn add(&mut self, slot: i64, engine: Option<String>, model: Option<String>, counts: &Counts) {
        let key = (slot, engine, model, counts.cost_usd.is_some());
        self.buckets.entry(key).or_default().add(counts);
    }

    fn into_buckets(self) -> Vec<EngineBucket> {
        self.buckets
            .into_iter()
            .map(|((slot_start_ms, engine, model, _), counts)| EngineBucket {
                slot_start_ms,
                engine,
                model,
                counts,
            })
            .collect()
    }
}

/// Which engine ran each turn and sub-agent, from the events read.
#[derive(Default)]
struct Engines<'a> {
    turns: HashMap<(&'a str, u32), &'a str>,
    agents: HashMap<(&'a str, &'a str), &'a str>,
    reported: HashMap<(&'a str, u32), &'a str>,
}

impl<'a> Engines<'a> {
    fn of(events: &'a [Event]) -> Self {
        let mut engines = Self::default();
        for event in events {
            let engine = event.payload.get("engine").and_then(Value::as_str);
            match (event.kind.as_str(), event.turn, engine) {
                ("turn.started", Some(turn), Some(engine)) => {
                    engines.turns.insert((&event.task_id, turn), engine);
                }
                ("agent.started", _, Some(engine)) => {
                    if let Some(agent) = event.payload.get("agentId").and_then(Value::as_str) {
                        engines.agents.insert((&event.task_id, agent), engine);
                    }
                }
                (kind, Some(turn), _) => {
                    if let Some(engine) = engine_usage_kind(kind) {
                        engines.reported.insert((&event.task_id, turn), engine);
                    }
                }
                _ => {}
            }
        }
        engines
    }

    /// The engine of a report as the events say it, in the order of the module's doc:
    /// a sub-agent's from its `agent.started` only. `None`: what started its turn or its
    /// sub-agent is not among them.
    fn said(&self, event: &'a Event) -> Option<&'a str> {
        let payload = &event.payload;
        if let Some(engine) = payload.get("engine").and_then(Value::as_str) {
            return Some(engine);
        }
        if payload.get("source").and_then(Value::as_str) == Some("agent") {
            let agent = payload.get("agentId").and_then(Value::as_str)?;
            return self.agents.get(&(event.task_id.as_str(), agent)).copied();
        }
        self.of_turn(event)
    }

    fn of_turn(&self, event: &'a Event) -> Option<&'a str> {
        let key = (event.task_id.as_str(), event.turn?);
        self.turns
            .get(&key)
            .or_else(|| self.reported.get(&key))
            .copied()
    }

    /// [`Self::said`]; for a sub-agent whose `agent.started` the journal lost, the engine
    /// of its turn. `None` only for a journal that lost what started its turn.
    fn resolve(&self, event: &'a Event) -> Option<&'a str> {
        self.said(event).or_else(|| self.of_turn(event))
    }
}

/// `x` of `engine.x.usage`.
fn engine_usage_kind(kind: &str) -> Option<&str> {
    kind.strip_prefix("engine.")?
        .strip_suffix(".usage")
        .filter(|engine| !engine.is_empty())
}

fn counted(event: &Event) -> bool {
    event.kind == USAGE && !event.task_id.is_empty()
}

/// The tasks of reports of the period whose engine the events do not say: their turn
/// or sub-agent started before it. The caller reads what started them
/// (`Journal::usage_read`) and adds it to the events; only then does a sub-agent's
/// report fall back to the engine of its turn.
pub fn unresolved_tasks(events: &[Event], since_ms: i64, until_ms: i64) -> Vec<String> {
    let engines = Engines::of(events);
    let tasks: BTreeSet<&str> = events
        .iter()
        .filter(|event| counted(event) && (since_ms..until_ms).contains(&event.ts_ms))
        .filter(|event| engines.said(event).is_none())
        .map(|event| event.task_id.as_str())
        .collect();
    tasks.into_iter().map(str::to_owned).collect()
}

/// The tokens of an entry of `models`; a field it lacks counts nothing.
fn tokens(model: &Value) -> TokenUsage {
    let at = |field: &str| model.get(field).and_then(Value::as_u64).unwrap_or(0);
    TokenUsage {
        model: model
            .get("model")
            .and_then(Value::as_str)
            .map(str::to_owned),
        input: at("input"),
        cache_read: at("cacheRead"),
        cache_write: at("cacheWrite"),
        cache_write_long: at("cacheWriteLong"),
        output: at("output"),
        cost_usd: None,
    }
}

fn dollars(value: Option<&Value>) -> Option<f64> {
    value
        .and_then(Value::as_f64)
        .filter(|usd| usd.is_finite() && *usd >= 0.0)
}

struct ModelCost {
    usage: TokenUsage,
    usd: Option<f64>,
    estimated: bool,
    split: CostSplit,
}

/// A report with no price may predate the model's addition to the table.
/// Only measured tokens with a known tier can be valued. Invalid dollar amounts
/// are not missing prices. Never apply this fallback to the task's budget.
fn reference_price(payload: &Value, entry: &Value, usage: &TokenUsage) -> Option<f64> {
    if !standard_service_tier(payload) || !standard_service_tier(entry) {
        return None;
    }
    let fields = [
        "input",
        "cacheRead",
        "cacheWrite",
        "cacheWriteLong",
        "output",
    ];
    if fields
        .iter()
        .any(|field| entry.get(field).is_some_and(|v| !v.is_u64()))
        || !fields
            .iter()
            .any(|field| entry[field].as_u64().is_some_and(|n| n > 0))
    {
        return None;
    }
    cost(usage)
}

/// Each model of a report with its tokens, its cost and how that cost was found.
fn models(payload: &Value) -> Vec<ModelCost> {
    let entries: &[Value] = payload
        .get("models")
        .and_then(Value::as_array)
        .map_or(&[], Vec::as_slice);
    let estimated = payload["added"]["estimated"] == true;
    let mut models: Vec<_> = entries
        .iter()
        .map(|entry| {
            let usd = dollars(entry.get("usd")).or_else(|| dollars(entry.get("costUsd")));
            ModelCost {
                usage: tokens(entry),
                usd,
                estimated: usd.is_some() && entry["estimated"].as_bool().unwrap_or(estimated),
                split: CostSplit::Exact,
            }
        })
        .collect();
    let Some(total) = dollars(payload.pointer("/added/usd")) else {
        for (model, entry) in models.iter_mut().zip(entries) {
            if model.usd.is_none()
                && payload["added"]["usd"].is_null()
                && entry["usd"].is_null()
                && entry["costUsd"].is_null()
            {
                model.usd = reference_price(payload, entry, &model.usage);
                model.estimated = model.usd.is_some();
            }
        }
        return models;
    };
    // Keep every journaled model amount. Only the remainder needs allocating.
    let remaining = total - models.iter().filter_map(|m| m.usd).sum::<f64>();
    let mut missing: Vec<_> = models
        .iter_mut()
        .zip(entries)
        .filter(|(m, _)| m.usd.is_none())
        .collect();
    if missing.is_empty() || remaining < 0.0 {
        return models;
    }
    if let [(model, _)] = missing.as_mut_slice() {
        model.usd = Some(remaining);
        model.estimated = estimated;
        return models;
    }
    let prices: Vec<_> = missing
        .iter()
        .map(|(m, entry)| reference_price(payload, entry, &m.usage))
        .collect();
    let weights: Vec<f64> = prices.iter().map(|price| price.unwrap_or(0.0)).collect();
    let mut sum: f64 = weights.iter().sum();
    let weights = if sum > 0.0 && prices.iter().all(Option::is_some) {
        weights
    } else {
        // A model without a price now (gone from the table, or never in it) would get
        // nothing of a total it shared: in proportion to the tokens.
        let tokens: Vec<f64> = missing
            .iter()
            .map(|(m, _)| m.usage.total() as f64)
            .collect();
        sum = tokens.iter().sum();
        if sum > 0.0 {
            tokens
        } else {
            sum = missing.len() as f64;
            vec![1.0; missing.len()]
        }
    };
    for ((model, _), weight) in missing.into_iter().zip(weights) {
        model.usd = Some(remaining * (weight / sum));
        model.estimated = estimated;
        model.split = CostSplit::Proportional;
    }
    models
}

/// The priced part of one `budget.usage` report, excluding cumulative task totals.
#[derive(Debug, PartialEq)]
pub struct ReportCost {
    /// Known cost, including zero. Absent when nothing could be priced.
    pub usd: Option<f64>,
    /// Whether the entire increment has a price.
    pub complete: bool,
    /// Whether any contribution is an estimate.
    pub estimated: bool,
}

/// The increment used by the activity view. A recorded total wins over allocation,
/// including for reports that predate per-model costs.
pub fn report_cost(payload: &Value) -> ReportCost {
    if let Some(usd) = dollars(payload.pointer("/added/usd")) {
        return ReportCost {
            usd: Some(usd),
            complete: true,
            estimated: payload["added"]["estimated"] == true
                || payload["models"]
                    .as_array()
                    .is_some_and(|entries| entries.iter().any(|entry| entry["estimated"] == true)),
        };
    }
    let models = models(payload);
    let usd = models
        .iter()
        .filter_map(|m| m.usd)
        .reduce(|a, b| a + b)
        .filter(|n| n.is_finite());
    ReportCost {
        usd,
        complete: usd.is_some() && models.iter().all(|m| m.usd.is_some()),
        estimated: models.iter().any(|m| m.estimated),
    }
}

/// The reports of `events` in `[since_ms, until_ms)`, by engine.
fn by_engine(events: &[Event], since_ms: i64, until_ms: i64) -> ByEngine {
    let engines = Engines::of(events);
    let mut out = ByEngine::default();
    for event in events {
        if !counted(event) || !(since_ms..until_ms).contains(&event.ts_ms) {
            continue;
        }
        let slot = event.ts_ms.div_euclid(SLOT_MS) * SLOT_MS;
        let engine = engines.resolve(event).map(str::to_owned);
        for model in models(&event.payload) {
            let usage = model.usage;
            let counts = Counts {
                input: usage.input,
                cache_read: usage.cache_read,
                cache_write: usage.cache_write,
                cache_write_long: usage.cache_write_long,
                output: usage.output,
                cost_usd: model.usd,
                cost_estimated: model.estimated,
                cost_split: model.split,
                reports: 1,
            };
            out.add(slot, engine.clone(), usage.model, &counts);
        }
        out.tasks
            .entry(engine)
            .or_default()
            .insert(event.task_id.clone());
    }
    out
}

/// The `usage.retained` payload of a task about to be deleted: its slots, numbers and
/// model names only. `None` when the task never reported any usage.
pub fn rollup(task_id: &str, events: &[Event]) -> Option<Value> {
    let events: Vec<Event> = events
        .iter()
        .filter(|event| event.task_id == task_id)
        .cloned()
        .collect();
    let counted = by_engine(&events, i64::MIN, i64::MAX);
    if counted.tasks.is_empty() {
        return None;
    }
    Some(json!({ "deletedTask": task_id, "buckets": counted.into_buckets() }))
}

/// The usage of `[since_ms, until_ms)`: the reports of `events` there, the slots of the
/// `usage.retained` among them that fall in it, each engine mapped to its provider.
pub fn summarize(
    events: &[Event],
    since_ms: i64,
    until_ms: i64,
    provider: impl Fn(&str) -> Option<String>,
) -> Summary {
    let mut counted = by_engine(events, since_ms, until_ms);
    for event in events.iter().filter(|event| event.kind == RETAINED) {
        let Some(task) = event.payload.get("deletedTask").and_then(Value::as_str) else {
            continue;
        };
        let buckets = event.payload.get("buckets").cloned().unwrap_or(Value::Null);
        let Ok(buckets) = serde_json::from_value::<Vec<EngineBucket>>(buckets) else {
            continue;
        };
        for bucket in buckets {
            if !(since_ms..until_ms).contains(&bucket.slot_start_ms) {
                continue;
            }
            let engine = bucket.engine.clone();
            counted.add(
                bucket.slot_start_ms,
                bucket.engine,
                bucket.model,
                &bucket.counts,
            );
            counted
                .tasks
                .entry(engine)
                .or_default()
                .insert(format!("deleted:{task}"));
        }
    }
    let owner = |engine: &Option<String>| engine.as_deref().and_then(&provider);
    let mut buckets: BTreeMap<Key, Counts> = BTreeMap::new();
    for ((slot, engine, model, priced), counts) in counted.buckets {
        let key = (slot, owner(&engine), model, priced);
        buckets.entry(key).or_default().add(&counts);
    }
    let mut tasks: BTreeMap<Option<String>, BTreeSet<String>> = BTreeMap::new();
    for (engine, ids) in counted.tasks {
        tasks.entry(owner(&engine)).or_default().extend(ids);
    }
    Summary {
        buckets: buckets
            .into_iter()
            .map(
                |((slot_start_ms, provider, model, _), counts)| ProviderBucket {
                    slot_start_ms,
                    provider,
                    model,
                    counts,
                },
            )
            .collect(),
        providers: tasks
            .into_iter()
            .map(|(provider, ids)| ProviderTasks {
                provider,
                tasks: ids.len() as u32,
            })
            .collect(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const HOUR: i64 = 3_600_000;

    fn event(ts_ms: i64, task: &str, turn: Option<u32>, kind: &str, payload: Value) -> Event {
        Event {
            seq: 0,
            ts_ms,
            task_id: task.into(),
            turn,
            kind: kind.into(),
            payload,
        }
    }

    fn model(name: Option<&str>, input: u64, output: u64, usd: Option<Option<f64>>) -> Value {
        let mut entry = json!({
            "model": name, "input": input, "cacheRead": 0, "cacheWrite": 0,
            "cacheWriteLong": 0, "output": output,
        });
        if let Some(usd) = usd {
            entry["usd"] = json!(usd);
            entry["estimated"] = json!(false);
        }
        entry
    }

    /// A report as written now: its engine and the cost of each model.
    fn usage(ts_ms: i64, task: &str, engine: &str, models: Vec<Value>) -> Event {
        let payload = json!({ "source": "engine", "engine": engine, "models": models });
        event(ts_ms, task, Some(1), "budget.usage", payload)
    }

    fn started(ts_ms: i64, task: &str, turn: u32, engine: &str) -> Event {
        let payload = json!({ "engine": engine, "consigne": "secret" });
        event(ts_ms, task, Some(turn), "turn.started", payload)
    }

    fn provider(engine: &str) -> Option<String> {
        [("claude", "claude"), ("codex", "chatgpt")]
            .into_iter()
            .find(|(id, _)| engine.contains(id))
            .map(|(_, provider)| provider.to_owned())
    }

    fn summary(events: &[Event], since: i64, until: i64) -> Summary {
        summarize(events, since, until, provider)
    }

    fn bucket<'a>(summary: &'a Summary, provider: Option<&str>, model: &str) -> &'a Counts {
        &summary
            .buckets
            .iter()
            .find(|b| b.provider.as_deref() == provider && b.model.as_deref() == Some(model))
            .unwrap_or_else(|| panic!("{provider:?} {model}: {summary:?}"))
            .counts
    }

    fn tasks(summary: &Summary) -> Vec<(Option<&str>, u32)> {
        summary
            .providers
            .iter()
            .map(|p| (p.provider.as_deref(), p.tasks))
            .collect()
    }

    #[test]
    fn reports_fall_in_quarter_hours_of_utc() {
        let opus = || vec![model(Some("claude-opus-5-5"), 10, 1, Some(Some(0.5)))];
        let events = [
            usage(HOUR - 1, "a", "orcharness-claude", opus()),
            usage(HOUR, "a", "orcharness-claude", opus()),
            usage(HOUR + SLOT_MS - 1, "a", "orcharness-claude", opus()),
            usage(HOUR + SLOT_MS, "a", "orcharness-claude", opus()),
            // Outside `[since, until)`.
            usage(0, "a", "orcharness-claude", opus()),
            usage(2 * HOUR, "a", "orcharness-claude", opus()),
        ];
        let read = summary(&events, SLOT_MS, 2 * HOUR);
        let slots: Vec<(i64, u32)> = read
            .buckets
            .iter()
            .map(|b| (b.slot_start_ms, b.counts.reports))
            .collect();
        assert_eq!(slots, [(HOUR - SLOT_MS, 1), (HOUR, 2), (HOUR + SLOT_MS, 1)]);
        assert!(read.buckets.iter().all(|b| b.slot_start_ms % SLOT_MS == 0));
        let hour = &read.buckets[1].counts;
        assert_eq!((hour.input, hour.output, hour.cost_usd), (20, 2, Some(1.0)));
        assert_eq!(tasks(&read), [(Some("claude"), 1)]);
    }

    #[test]
    fn worker_pool_copies_and_events_without_a_task_are_not_counted() {
        let opus = vec![model(Some("claude-opus-5-5"), 10, 0, Some(Some(1.0)))];
        let mut pool = usage(0, "coordinator", "orcharness-claude", opus.clone());
        pool.kind = "budget.pool_usage".into();
        let events = [
            usage(0, "worker", "orcharness-claude", opus.clone()),
            pool,
            usage(0, "", "orcharness-claude", opus),
        ];
        let read = summary(&events, 0, HOUR);
        assert_eq!(read.buckets.len(), 1);
        assert_eq!(read.buckets[0].counts.cost_usd, Some(1.0));
        assert_eq!(tasks(&read), [(Some("claude"), 1)]);
    }

    #[test]
    fn a_sub_agent_counts_under_its_own_engine() {
        let gpt = || vec![model(Some("gpt-6.2-sol"), 100, 10, Some(Some(0.25)))];
        let agent = |engine: Option<&str>, id: &str| {
            let mut payload = json!({ "source": "agent", "agentId": id, "models": gpt() });
            if let Some(engine) = engine {
                payload["engine"] = json!(engine);
            }
            event(10, "a", Some(1), "budget.usage", payload)
        };
        let opus = vec![model(Some("claude-opus-5-5"), 1, 1, Some(Some(0.1)))];
        let events = [
            started(0, "a", 1, "orcharness-claude"),
            // Journaled with its engine.
            agent(Some("codex"), "d1-1"),
            // Older: its engine from `agent.started`, not from the turn.
            event(
                5,
                "a",
                Some(1),
                "agent.started",
                json!({ "agentId": "d1-2", "engine": "codex" }),
            ),
            agent(None, "d1-2"),
            usage(20, "a", "orcharness-claude", opus),
        ];
        let read = summary(&events, 0, HOUR);
        let gpt = bucket(&read, Some("chatgpt"), "gpt-6.2-sol");
        assert_eq!((gpt.input, gpt.reports, gpt.cost_usd), (200, 2, Some(0.5)));
        assert_eq!(bucket(&read, Some("claude"), "claude-opus-5-5").reports, 1);
        assert_eq!(tasks(&read), [(Some("chatgpt"), 1), (Some("claude"), 1)]);
    }

    #[test]
    fn an_older_report_finds_its_engine_from_a_turn_started_before_the_period() {
        let old = |turn: u32| {
            let payload = json!({
                "source": "engine", "added": { "usd": 0.75 },
                "models": [model(Some("claude-opus-5-5"), 5, 5, None)],
            });
            event(HOUR, "a", Some(turn), "budget.usage", payload)
        };
        let in_period = [old(1)];
        assert_eq!(unresolved_tasks(&in_period, HOUR, 2 * HOUR), ["a"]);
        // What `task_kinds` adds: the turn started an hour before the period.
        let events = [started(0, "a", 1, "orcharness-claude"), old(1)];
        assert!(unresolved_tasks(&events, HOUR, 2 * HOUR).is_empty());
        let read = summary(&events, HOUR, 2 * HOUR);
        let counts = bucket(&read, Some("claude"), "claude-opus-5-5");
        assert_eq!(
            (counts.cost_usd, counts.cost_split),
            (Some(0.75), CostSplit::Exact)
        );
        // The engine's own usage event of the turn, when nothing else says it.
        let events = [
            event(HOUR, "a", Some(2), "engine.codex.usage", json!({})),
            old(2),
        ];
        let read = summary(&events, HOUR, 2 * HOUR);
        assert_eq!(read.buckets[0].provider.as_deref(), Some("chatgpt"));
        // Nothing at all: an unknown provider, its tokens still counted.
        let read = summary(&in_period, HOUR, 2 * HOUR);
        assert_eq!(read.buckets[0].provider, None);
        assert_eq!(read.buckets[0].counts.input, 5);
        assert_eq!(tasks(&read), [(None, 1)]);
    }

    #[test]
    fn a_model_not_named_and_a_model_without_a_price_keep_their_tokens() {
        let events = [usage(
            0,
            "a",
            "orcharness-codex",
            vec![
                model(None, 7, 0, Some(None)),
                model(Some("local"), 3, 4, Some(None)),
                model(Some("gpt-6.2-sol"), 1, 0, Some(Some(0.01))),
            ],
        )];
        let read = summary(&events, 0, HOUR);
        let unnamed = read.buckets.iter().find(|b| b.model.is_none()).unwrap();
        assert_eq!((unnamed.counts.input, unnamed.counts.cost_usd), (7, None));
        let local = bucket(&read, Some("chatgpt"), "local");
        assert_eq!((local.input, local.output, local.cost_usd), (3, 4, None));
        let priced = bucket(&read, Some("chatgpt"), "gpt-6.2-sol");
        assert_eq!(priced.cost_usd, Some(0.01));
        // A model priced in one report and not in another stays in two slots.
        let events = [
            usage(0, "a", "codex", vec![model(Some("m"), 1, 0, Some(None))]),
            usage(
                1,
                "a",
                "codex",
                vec![model(Some("m"), 2, 0, Some(Some(0.5)))],
            ),
        ];
        let read = summary(&events, 0, HOUR);
        let costs: Vec<_> = read
            .buckets
            .iter()
            .map(|b| (b.counts.input, b.counts.cost_usd))
            .collect();
        assert_eq!(costs, [(1, None), (2, Some(0.5))]);
    }

    #[test]
    fn historical_estimates_survive_a_rollup_and_never_change_a_reopened_budget() {
        let payload = json!({
            "source":"engine", "engine":"codex", "usd":0.0, "tokens":300_000,
            "priced":false, "unpriced":["gpt-6.3-astra"], "added":{"usd":null},
            "models":[model(Some("gpt-6.3-astra"), 300_000, 0, Some(None))]
        });
        let events = [event(0, "t", Some(1), USAGE, payload)];
        let before = summary(&events, 0, HOUR);
        let counts = bucket(&before, Some("chatgpt"), "gpt-6.3-astra");
        assert_eq!(counts.cost_usd, Some(4.8));
        assert!(counts.cost_estimated);
        let retained = rollup("t", &events).unwrap();
        let deleted = [event(2 * HOUR, "", None, RETAINED, retained)];
        assert_eq!(summary(&deleted, 0, HOUR), before);
        let spend = crate::harness::Spend::journaled(&events);
        assert_eq!(spend.usd(), None);
        assert_eq!(spend.unpriced(), ["gpt-6.3-astra"]);
        assert!(!spend.estimated());
    }

    #[test]
    fn reference_prices_require_token_counts_and_a_supported_service_tier() {
        let entry = model(Some("gpt-6.3-astra"), 1_000, 0, None);
        let mut payload = json!({"models":[entry]});
        for tier in [Value::Null, json!("standard"), json!("default")] {
            payload["serviceTier"] = tier;
            assert_eq!(
                report_cost(&payload),
                ReportCost {
                    usd: Some(0.008),
                    complete: true,
                    estimated: true
                }
            );
        }
        for tier in [json!("priority"), json!("other"), json!("fast"), json!(42)] {
            payload["serviceTier"] = tier;
            assert_eq!(report_cost(&payload).usd, None);
            assert!(!report_cost(&payload).complete);
        }
        for malformed in [
            json!({"service_tier":"other"}),
            json!({"input":-1}),
            json!({"input":"12"}),
            json!({"input":0}),
            json!({"usd":-1}),
            json!({"usd":"0"}),
            json!({"model":"gpt-6.3-astra@fast"}),
            json!({"model":"unknown"}),
            json!({"model":"gpt-6.1-sol","cacheWriteLong":1}),
        ] {
            let mut candidate = entry.clone();
            candidate
                .as_object_mut()
                .unwrap()
                .extend(malformed.as_object().unwrap().clone());
            assert_eq!(
                report_cost(&json!({"models":[candidate]})),
                ReportCost {
                    usd: None,
                    complete: false,
                    estimated: false
                },
                "{candidate}"
            );
        }
    }

    #[test]
    fn recorded_prices_and_zero_win_before_reference_prices_or_splitting() {
        let exact = model(Some("gpt-6.3-astra"), 12, 0, Some(Some(0.5)));
        let missing = model(Some("gpt-6.2-sol"), 30, 0, None);
        let payload = json!({
            "engine":"codex", "source":"engine", "added":{"usd":0.75, "estimated":true},
            "models":[exact,missing]
        });
        let events = [event(0, "t", Some(1), USAGE, payload)];
        let read = summary(&events, 0, HOUR);
        let first = bucket(&read, Some("chatgpt"), "gpt-6.3-astra");
        let second = bucket(&read, Some("chatgpt"), "gpt-6.2-sol");
        assert_eq!(first.cost_usd, Some(0.5));
        assert!(!first.cost_estimated);
        assert_eq!(second.cost_usd, Some(0.25));
        assert!(second.cost_estimated);
        let mut old = json!({"models":[missing],"added":{"usd":0}});
        assert_eq!(models(&old)[0].usd, Some(0.0));
        assert!(!models(&old)[0].estimated);
        old["added"]["usd"] = Value::Null;
        old["models"][0]["costUsd"] = json!(0.0);
        assert_eq!(report_cost(&old).usd, Some(0.0));
        assert!(!report_cost(&old).estimated);
    }

    #[test]
    fn retained_counts_from_an_older_build_default_to_no_estimate() {
        let mut retained = rollup(
            "t",
            &[usage(
                0,
                "t",
                "codex",
                vec![model(Some("gpt-6.2-sol"), 1, 0, Some(Some(1.0)))],
            )],
        )
        .unwrap();
        retained["buckets"][0]
            .as_object_mut()
            .unwrap()
            .remove("costEstimated");
        let read = summary(&[event(HOUR, "", None, RETAINED, retained)], 0, HOUR);
        let counts = bucket(&read, Some("chatgpt"), "gpt-6.2-sol");
        assert_eq!(counts.cost_usd, Some(1.0));
        assert!(!counts.cost_estimated);
    }

    #[test]
    fn an_older_report_of_several_models_splits_its_exact_total_in_proportion() {
        let opus = model(Some("claude-opus-5-5"), 0, 1_000_000, None);
        let sonnet = model(Some("claude-sonnet-5-5"), 0, 1_000_000, None);
        let payload = json!({
            "source": "engine", "engine": "orcharness-claude", "added": { "usd": 3.0 },
            "models": [opus, sonnet],
        });
        let events = [event(0, "a", Some(1), "budget.usage", payload)];
        let read = summary(&events, 0, HOUR);
        let total: f64 = read.buckets.iter().filter_map(|b| b.counts.cost_usd).sum();
        assert!((total - 3.0).abs() < 1e-9, "{read:?}");
        assert!(read
            .buckets
            .iter()
            .all(|b| b.counts.cost_split == CostSplit::Proportional));
        let (opus, sonnet) = (
            cost(&tokens(&opus)).unwrap(),
            cost(&tokens(&sonnet)).unwrap(),
        );
        let share = bucket(&read, Some("claude"), "claude-opus-5-5")
            .cost_usd
            .unwrap();
        assert!((share - 3.0 * opus / (opus + sonnet)).abs() < 1e-9);
        // Now journaled per model: exact, whatever the number of models.
        let events = [usage(
            0,
            "a",
            "orcharness-claude",
            vec![
                model(Some("claude-opus-5-5"), 0, 1, Some(Some(1.0))),
                model(Some("claude-sonnet-5-5"), 0, 1, Some(Some(2.0))),
            ],
        )];
        let read = summary(&events, 0, HOUR);
        assert!(read
            .buckets
            .iter()
            .all(|b| b.counts.cost_split == CostSplit::Exact));
    }

    #[test]
    fn an_older_report_with_a_model_no_longer_priced_splits_by_tokens() {
        let payload = json!({
            "source": "engine", "engine": "orcharness-claude", "added": { "usd": 3.0 },
            "models": [
                model(Some("claude-opus-5-5"), 1_000, 0, None),
                model(Some("claude-retired-1"), 3_000, 0, None),
            ],
        });
        let events = [event(0, "a", Some(1), "budget.usage", payload)];
        let read = summary(&events, 0, HOUR);
        let opus = bucket(&read, Some("claude"), "claude-opus-5-5");
        let retired = bucket(&read, Some("claude"), "claude-retired-1");
        assert_eq!(opus.cost_split, CostSplit::Proportional);
        assert_eq!(retired.cost_split, CostSplit::Proportional);
        assert!((opus.cost_usd.unwrap() - 0.75).abs() < 1e-9, "{read:?}");
        assert!((retired.cost_usd.unwrap() - 2.25).abs() < 1e-9, "{read:?}");
    }

    #[test]
    fn an_older_sub_agent_report_looks_for_its_agent_started_before_the_turn() {
        let report = || {
            let payload = json!({
                "source": "agent", "agentId": "d1-1",
                "models": [model(Some("gpt-6.2-sol"), 10, 0, Some(Some(0.5)))],
            });
            event(HOUR + 10, "a", Some(1), "budget.usage", payload)
        };
        // The coordinator's turn in the period, its sub-agent started before it.
        let in_period = [started(HOUR, "a", 1, "orcharness-claude"), report()];
        assert_eq!(unresolved_tasks(&in_period, HOUR, 2 * HOUR), ["a"]);
        let agent = json!({ "agentId": "d1-1", "engine": "codex" });
        let events = [
            event(0, "a", Some(1), "agent.started", agent),
            started(HOUR, "a", 1, "orcharness-claude"),
            report(),
        ];
        assert!(unresolved_tasks(&events, HOUR, 2 * HOUR).is_empty());
        let read = summary(&events, HOUR, 2 * HOUR);
        assert_eq!(bucket(&read, Some("chatgpt"), "gpt-6.2-sol").reports, 1);
        // Looked for and lost: the engine of its turn, rather than none.
        let read = summary(&in_period, HOUR, 2 * HOUR);
        assert_eq!(bucket(&read, Some("claude"), "gpt-6.2-sol").reports, 1);
    }

    #[test]
    fn distinct_tasks_per_provider() {
        let opus = || vec![model(Some("claude-opus-5-5"), 1, 0, Some(Some(0.0)))];
        let events = [
            usage(0, "a", "orcharness-claude", opus()),
            usage(SLOT_MS, "a", "orcharness-claude", opus()),
            usage(0, "b", "claude", opus()),
            usage(0, "c", "orcharness-codex", opus()),
        ];
        let read = summary(&events, 0, HOUR);
        assert_eq!(tasks(&read), [(Some("chatgpt"), 1), (Some("claude"), 2)]);
    }

    #[test]
    fn a_deleted_task_counts_as_before_within_the_period() {
        let opus = |usd| vec![model(Some("claude-opus-5-5"), 10, 2, Some(Some(usd)))];
        let kept = || usage(2 * HOUR + 1, "kept", "orcharness-claude", opus(1.0));
        let task = [
            started(0, "gone", 1, "orcharness-claude"),
            usage(10, "gone", "orcharness-claude", opus(0.25)),
            usage(2 * HOUR, "gone", "orcharness-claude", opus(0.5)),
            kept(),
        ];
        let before = summary(&task, 0, 3 * HOUR);
        let retained = rollup("gone", &task).unwrap();
        assert!(!retained.to_string().contains("secret"));
        assert_eq!(retained["deletedTask"], "gone");
        let after = [kept(), event(4 * HOUR, "", None, RETAINED, retained)];
        assert_eq!(summary(&after, 0, 3 * HOUR), before);
        // Only its slots in the period count, and the task with them.
        let late = summary(&after, HOUR, 3 * HOUR);
        let counts = bucket(&late, Some("claude"), "claude-opus-5-5");
        assert_eq!(counts.cost_usd, Some(1.5));
        assert_eq!(tasks(&late), [(Some("claude"), 2)]);
        let early = summary(&after, 0, HOUR);
        let counts = bucket(&early, Some("claude"), "claude-opus-5-5");
        assert_eq!(counts.cost_usd, Some(0.25));
        assert_eq!(tasks(&early), [(Some("claude"), 1)]);
        assert!(summary(&after, 3 * HOUR, 5 * HOUR).buckets.is_empty());
        // Nothing to keep of a task that never reported usage.
        assert_eq!(rollup("none", &task), None);
    }
}
