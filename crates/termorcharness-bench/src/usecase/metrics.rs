//! What a run cost, read from its journal.
use serde_json::Value;
use std::collections::HashMap;
use termorcharness_store::journal::Event;

/// Figures read back from the journal, comparable across engines.
#[derive(Debug, Clone, Default)]
pub struct Metrics {
    pub seconds: f64,
    /// Compactions the harness ran (`runtime.compacted`, `runtime.context` only).
    pub compactions: usize,
    /// Compactions the engine ran on its own context and reported (`engine.claude.compacted`,
    /// `engine.codex.compacted`). Kept apart from [`Self::compactions`]: another mechanism.
    /// An auxiliary session's (`runtime.auxiliary_event`) and the workers' count too.
    pub engine_compactions: usize,
    pub resumes: usize,
    pub reconstructions: usize,
    /// Candidates verified (`verification.started`); kept under this name for older tables.
    pub reviews: usize,
    /// Reviewer sessions started (`runtime.auxiliary_started` with role `review`). A
    /// refused reviewer never starts one: fewer sessions than verifications under the
    /// trigger `always` means the review was not applied.
    pub review_sessions: usize,
    /// Review trigger configured last (`verification.configured`), `None` when never set.
    pub review_trigger: Option<String>,
    pub corrections: usize,
    pub completion: Option<String>,
    pub tokens: Option<u64>,
    /// Input tokens, cached ones included (Codex `inputTokens`; Claude: input,
    /// cache writes and cache reads).
    pub input_tokens: Option<u64>,
    pub cached_tokens: Option<u64>,
    /// Prompt tokens a request sends again after the previous request of the
    /// same conversation, and how many of them were read from the cache. A
    /// token sent for the first time cannot be cached; these can.
    pub resent_tokens: Option<u64>,
    pub reused_tokens: Option<u64>,
    /// Prompt tokens the first request of each conversation read from the cache:
    /// left there by an earlier run, they make this one cheaper than a cold start.
    pub carried_tokens: Option<u64>,
    /// Requests that read less from the cache than the previous request of their
    /// conversation had: a prefix once cached was lost (rewritten history, expiry).
    pub cache_breaks: Option<u64>,
    /// Prompt tokens of the run's first request: what the engine sends before any work.
    pub first_request_tokens: Option<u64>,
    /// [`Self::cost_usd`] as if the run had started with an empty cache: the carried
    /// tokens billed as cache writes rather than reads. `None` when a carried token's
    /// model or price is unknown.
    pub cold_cost_usd: Option<f64>,
    /// Harness `run_code` requests + native Codex commands and patches + native Claude tool calls.
    pub actions: usize,
    /// Failed cells + native commands with a non-zero exit code + Claude tool errors.
    pub failed_actions: usize,
    pub cards: usize,
    /// Models that answered, as reported by the engine (Claude: `modelUsage`).
    pub models: Vec<String>,
    /// Safety stops reported by Claude Code over the session.
    pub safety_stops: Option<u64>,
    /// Model refusals (`engine.claude.refusal`): category, and the fallback model if one answered instead.
    pub refusals: Vec<Value>,
    /// Claude: list price reported by Claude Code.
    pub cost_usd: Option<f64>,
    /// Whether termorcharness marked [`Self::cost_usd`] estimated (`budget.usage`): an
    /// upper bound, as when a long-context tier priced a report of several requests.
    pub cost_estimated: bool,
    /// Files changed since the base commit, and how many of them a journal
    /// event names as written (see [`traced_writes`]).
    pub changed_files: usize,
    pub traced_files: usize,
    /// Workers the coordinator started (`worker.spawned`, `--workers`): 0 when offered
    /// and never used. Their spending is added by [`super::add_workers`].
    pub workers: usize,
}

/// The prompt cache followed request by request (Codex `tokenUsage.last`,
/// `engine.claude.request`, the direct API engines' `usage`), per conversation.
#[derive(Debug, Default, PartialEq)]
pub(super) struct CacheTrace {
    /// What each prompt repeats of the previous one, and what of it came from the cache.
    pub resent: u64,
    pub reused: u64,
    /// Cache reads of each conversation's first request, by model when the event says.
    pub carried: Vec<(Option<String>, u64)>,
    pub breaks: u64,
    pub first_request: Option<u64>,
}

impl CacheTrace {
    fn carried_total(&self) -> u64 {
        self.carried.iter().map(|(_, n)| n).sum()
    }
}

/// `None` without per-request usage (older journals, engines that report per turn).
pub(super) fn cache_trace(events: &[Event]) -> Option<CacheTrace> {
    // Per conversation: the prompt size and cache read of its last request.
    let mut previous: HashMap<String, (u64, u64)> = HashMap::new();
    let mut trace = CacheTrace::default();
    let mut seen = false;
    for event in events {
        let (conversation, usage, model) = match event.kind.as_str() {
            "engine.codex.usage" => (
                &event.payload["threadId"],
                &event.payload["tokenUsage"]["last"],
                None,
            ),
            "engine.claude.request" => (
                &event.payload["parent"],
                &event.payload,
                event.payload["model"].as_str(),
            ),
            "engine.openrouter.usage" | "engine.openai-compatible.usage" => {
                (&Value::Null, &event.payload["usage"], None)
            }
            _ => continue,
        };
        let (Some(input), Some(cached)) = (
            usage["inputTokens"].as_u64(),
            usage["cachedInputTokens"].as_u64(),
        ) else {
            continue;
        };
        seen = true;
        trace.first_request.get_or_insert(input);
        let key = format!("{}|{conversation}", event.kind);
        match previous.insert(key, (input, cached)) {
            Some((before, before_cached)) => {
                let repeated = before.min(input);
                trace.resent += repeated;
                trace.reused += cached.min(repeated);
                if cached < before_cached {
                    trace.breaks += 1;
                }
            }
            None => trace.carried.push((model.map(str::to_owned), cached)),
        }
    }
    seen.then_some(trace)
}

/// What a carried token would have cost more as a cache write than it did as a
/// read, for `model`: at the write duration the run used, else the 5 minute one; a
/// provider that bills no cache write (OpenAI) bills it as input.
fn cold_premium(model: &str, usages: &[termorcharness_core::usage::TokenUsage]) -> Option<f64> {
    let price = termorcharness_core::harness::price(model)?.standard;
    let of_model = || usages.iter().filter(|u| u.model.as_deref() == Some(model));
    let write = if of_model().any(|u| u.cache_write_long > 0) {
        price.cache_write_long
    } else {
        price.cache_write
    }
    .unwrap_or(price.input);
    Some((write - price.cache_read) / 1_000_000.0)
}

/// [`Metrics::cold_cost_usd`]: a carried token without a model is the run's when
/// it used one model only.
fn cold_cost(
    cost: Option<f64>,
    trace: &CacheTrace,
    usages: &[termorcharness_core::usage::TokenUsage],
    models: &[String],
) -> Option<f64> {
    let mut total = cost?;
    for (model, carried) in &trace.carried {
        if *carried == 0 {
            continue;
        }
        let model = match model {
            Some(model) => model.as_str(),
            None if models.len() == 1 => models[0].as_str(),
            None => return None,
        };
        total += *carried as f64 * cold_premium(model, usages)?;
    }
    Some(total)
}

pub(super) fn metrics(events: &[Event], seconds: f64) -> Metrics {
    // Codex reports the thread total. Claude Code reports the session total
    // per model (`session`), else only each turn's main requests (`total`).
    let usage = events.iter().rev().find(|e| e.kind == "engine.codex.usage");
    let claude: Vec<&Event> = events
        .iter()
        .filter(|e| e.kind == "engine.claude.usage")
        .collect();
    let total = |key: &str| {
        if let Some(last) = claude.last() {
            if let Some(value) = last.payload["session"][key].as_u64() {
                return Some(value);
            }
            return Some(
                claude
                    .iter()
                    .filter_map(|e| e.payload["total"][key].as_u64())
                    .sum(),
            );
        }
        usage
            .and_then(|e| e.payload.pointer(&format!("/tokenUsage/total/{key}")))
            .and_then(Value::as_u64)
    };
    let claude_tools = events
        .iter()
        .filter(|e| e.kind == "engine.claude.tool")
        .count();
    let claude_failed = events
        .iter()
        .filter(|e| e.kind == "engine.claude.tool_result" && e.payload["isError"] == true)
        .count();
    let native: Vec<&Event> = events
        .iter()
        .filter(|e| {
            e.kind == "engine.codex.item"
                && matches!(
                    e.payload["type"].as_str(),
                    Some("commandExecution" | "fileChange")
                )
        })
        .collect();
    let cells_failed = events
        .iter()
        .filter(|e| e.kind == "kernel.result" && e.payload["outcome"]["status"] != "ok")
        .count();
    let native_failed = native
        .iter()
        .filter(|e| {
            e.payload["item"]["exitCode"]
                .as_i64()
                .is_some_and(|c| c != 0)
                || e.payload["item"]["status"] == "failed"
        })
        .count();
    let mut models: Vec<String> = Vec::new();
    for event in events {
        let names: Vec<String> = match event.kind.as_str() {
            "engine.claude.usage" => event.payload["modelUsage"]
                .as_object()
                .map(|m| m.keys().cloned().collect())
                .unwrap_or_default(),
            "engine.claude.model" => event.payload["model"]
                .as_str()
                .map(|m| vec![m.to_owned()])
                .unwrap_or_default(),
            _ => Vec::new(),
        };
        for name in names {
            if !models.contains(&name) {
                models.push(name);
            }
        }
    }
    let safety: Vec<u64> = claude
        .iter()
        .filter_map(|e| e.payload["safetyStops"].as_u64())
        .collect();
    let trace = cache_trace(events);
    let mut cost = termorcharness_core::analysis::ClaudeCost::default();
    claude.iter().for_each(|e| cost.add(&e.payload));
    let normalized: Vec<_> = events.iter().filter(|e| e.kind == "budget.usage").collect();
    let measured = normalized.last();
    let usages: Vec<termorcharness_core::usage::TokenUsage> = normalized
        .iter()
        .flat_map(|e| e.payload["models"].as_array().into_iter().flatten())
        .filter_map(|v| serde_json::from_value(v.clone()).ok())
        .collect();
    for usage in &usages {
        if let Some(model) = &usage.model {
            if !models.contains(model) {
                models.push(model.clone());
            }
        }
    }
    let input = (!usages.is_empty()).then(|| {
        usages
            .iter()
            .map(|u| u.input + u.cache_read + u.cache_write + u.cache_write_long)
            .sum()
    });
    let cached = (!usages.is_empty()).then(|| usages.iter().map(|u| u.cache_read).sum());
    let mut metrics = Metrics {
        seconds,
        compactions: events
            .iter()
            .filter(|e| e.kind == "runtime.compacted")
            .count(),
        engine_compactions: events.iter().filter(|e| engine_compaction(e)).count(),
        resumes: events
            .iter()
            .filter(|e| e.kind == "runtime.resumed")
            .count(),
        reconstructions: events
            .iter()
            .filter(|e| e.kind == "runtime.reconstructed")
            .count(),
        reviews: events
            .iter()
            .filter(|e| e.kind == "verification.started")
            .count(),
        review_sessions: events
            .iter()
            .filter(|e| e.kind == "runtime.auxiliary_started" && e.payload["role"] == "review")
            .count(),
        review_trigger: events
            .iter()
            .rev()
            .find(|e| e.kind == "verification.configured")
            .and_then(|e| e.payload["trigger"].as_str())
            .map(str::to_owned),
        corrections: events
            .iter()
            .filter(|e| e.kind == "runtime.continued")
            .count(),
        completion: events
            .iter()
            .rev()
            .find(|e| e.kind == "turn.finished")
            .and_then(|e| e.payload["completion"].as_str())
            .map(str::to_owned),
        cost_usd: measured.map_or_else(
            || cost.total(),
            |e| {
                if e.payload["priced"] == true {
                    e.payload["usd"].as_f64()
                } else {
                    None
                }
            },
        ),
        cost_estimated: measured.is_some_and(|e| e.payload["estimated"] == true),
        changed_files: 0,
        traced_files: 0,
        workers: events.iter().filter(|e| e.kind == "worker.spawned").count(),
        models,
        safety_stops: (!safety.is_empty()).then(|| safety.iter().sum()),
        refusals: events
            .iter()
            .filter(|e| e.kind == "engine.claude.refusal")
            .map(|e| e.payload.clone())
            .collect(),
        tokens: measured
            .and_then(|e| e.payload["tokens"].as_u64())
            .or_else(|| total("totalTokens")),
        input_tokens: input.or_else(|| total("inputTokens")).filter(|n| *n > 0),
        cached_tokens: cached.or_else(|| total("cachedInputTokens")),
        resent_tokens: trace.as_ref().map(|t| t.resent),
        reused_tokens: trace.as_ref().map(|t| t.reused),
        carried_tokens: trace.as_ref().map(CacheTrace::carried_total),
        cache_breaks: trace.as_ref().map(|t| t.breaks),
        first_request_tokens: trace.as_ref().and_then(|t| t.first_request),
        cold_cost_usd: None,
        actions: events.iter().filter(|e| e.kind == "tool.requested").count()
            + native.len()
            + claude_tools
            + events
                .iter()
                .filter(|e| e.kind == "runtime.auxiliary_cell")
                .count(),
        failed_actions: cells_failed + native_failed + claude_failed,
        cards: events
            .iter()
            .filter(|e| e.kind == "permission.card")
            .count(),
    };
    // The cold cost is rebuilt at the standard rates: only for a run whose costs used
    // them exactly (no tier applied, `estimated` never set); else unknown.
    let compiled_standard = normalized.iter().all(|e| e.payload["estimated"] != true);
    metrics.cold_cost_usd = trace
        .as_ref()
        .filter(|_| compiled_standard)
        .and_then(|t| cold_cost(metrics.cost_usd, t, &usages, &metrics.models));
    metrics
}

pub(super) fn tokens(n: Option<u64>) -> String {
    n.map_or("?".into(), |n| format!("{:.1} k", n as f64 / 1000.0))
}

impl Metrics {
    /// Share of input tokens read from the prompt cache.
    pub fn cache_rate(&self) -> Option<f64> {
        let input = self.input_tokens.filter(|n| *n > 0)?;
        Some(self.cached_tokens? as f64 / input as f64)
    }

    /// Share of the tokens sent again that the cache served: 100 % when no
    /// request ever loses the cache.
    pub fn reuse_rate(&self) -> Option<f64> {
        let resent = self.resent_tokens.filter(|n| *n > 0)?;
        Some(self.reused_tokens? as f64 / resent as f64)
    }
}

pub(super) fn percent(rate: Option<f64>) -> String {
    rate.map_or("—".into(), |r| format!("{:.0} %", r * 100.0))
}

/// A compaction the engine reported, in the task's own session or nested in an auxiliary
/// one (reviewer, summary), which journals its engine events without the `engine.` prefix.
fn engine_compaction(e: &Event) -> bool {
    let kind = match e.kind.as_str() {
        "runtime.auxiliary_event" => e.payload["kind"].as_str().unwrap_or_default(),
        kind => kind.strip_prefix("engine.").unwrap_or_default(),
    };
    matches!(kind, "claude.compacted" | "codex.compacted")
}

/// One decimal, rounded down: 99.96 % must not read as 100 %.
pub(super) fn percent_tenth(rate: Option<f64>) -> String {
    rate.map_or("—".into(), |r| {
        format!("{:.1} %", (r * 1000.0).floor() / 10.0).replace('.', ",")
    })
}

impl Metrics {
    /// Adds what a worker of this run spent: tokens, cost and actions. A cost stays
    /// known only while every worker that used tokens priced them; a worker that
    /// reported nothing adds nothing.
    pub fn add_worker(&mut self, worker: &Metrics) {
        fn sum<T: std::ops::Add<Output = T>>(own: Option<T>, other: Option<T>) -> Option<T> {
            match (own, other) {
                (Some(a), Some(b)) => Some(a + b),
                (own, None) => own,
                (None, Some(_)) => None,
            }
        }
        let unpriced = worker.tokens.is_some_and(|t| t > 0) && worker.cost_usd.is_none();
        self.cost_usd = if unpriced {
            None
        } else {
            sum(self.cost_usd, worker.cost_usd)
        };
        self.cost_estimated |= worker.cost_estimated;
        self.tokens = sum(self.tokens, worker.tokens);
        self.input_tokens = sum(self.input_tokens, worker.input_tokens);
        self.cached_tokens = sum(self.cached_tokens, worker.cached_tokens);
        self.carried_tokens = sum(self.carried_tokens, worker.carried_tokens);
        self.cache_breaks = sum(self.cache_breaks, worker.cache_breaks);
        // A worker's cold cost is known only when its cost is: summed like the cost.
        self.cold_cost_usd =
            if unpriced || (worker.cost_usd.is_some() && worker.cold_cost_usd.is_none()) {
                None
            } else {
                sum(self.cold_cost_usd, worker.cold_cost_usd)
            };
        self.engine_compactions += worker.engine_compactions;
        self.actions += worker.actions;
        self.failed_actions += worker.failed_actions;
        self.cards += worker.cards;
        for model in &worker.models {
            if !self.models.contains(model) {
                self.models.push(model.clone());
            }
        }
    }
}
