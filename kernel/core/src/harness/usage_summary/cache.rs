//! The prompt cache followed request by request, from the engines' per-request usage
//! (`engine.codex.usage` `tokenUsage.last`, `engine.claude.request`, the direct API
//! engines' `usage`), per conversation: what the bench measures of a run
//! ([`cache_trace`]), and the misses of a real session as they happen ([`CacheWatch`],
//! journaled `cache.miss`).
use orcharness_kernel_store::journal::Event;
use serde_json::{json, Value};
use std::collections::HashMap;

/// What a miss must be over: below it, the cache's breakpoints alone explain it.
pub const NOISE_FLOOR_TOKENS: u64 = 1024;
/// A miss after this long without a request is likely the cache's expiry (5 minutes,
/// Anthropic's default).
pub const CACHE_TTL_MS: i64 = 5 * 60 * 1000;

/// One request's prompt as an engine reported it.
struct Request<'a> {
    /// The conversation, within the task: requests of one follow each other.
    conversation: String,
    /// The whole prompt, cache reads and writes included.
    input: u64,
    cached: u64,
    /// Cache writes, when the engine reports them (Claude).
    written: u64,
    model: Option<&'a str>,
}

fn request(event: &Event) -> Option<Request<'_>> {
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
        "engine.openrouter.usage" | "engine.grok.usage" | "engine.openai-compatible.usage" => {
            let usage = &event.payload["usage"];
            // Additional streaming reports contain billing increments for
            // the same request, not the next prompt in the conversation.
            if usage["requestTokens"].is_u64() {
                return None;
            }
            (&Value::Null, usage, usage["model"].as_str())
        }
        _ => return None,
    };
    Some(Request {
        conversation: format!("{}|{conversation}", event.kind),
        input: usage["inputTokens"].as_u64()?,
        cached: usage["cachedInputTokens"].as_u64()?,
        written: usage["cacheWriteTokens"].as_u64().unwrap_or(0),
        model,
    })
}

/// The prompt cache of a run, for the bench.
#[derive(Debug, Default, PartialEq)]
pub struct CacheTrace {
    /// What each prompt repeats of the previous one, and what of it came from the cache.
    pub resent: u64,
    /// Resent prompt tokens that were served by the cache.
    pub reused: u64,
    /// Cache reads of each conversation's first request, by model when the event says.
    pub carried: Vec<(Option<String>, u64)>,
    /// Count of requests whose cache reuse decreased relative to the preceding request.
    pub breaks: u64,
    /// Prompt-token count of the first observed request in the trace.
    pub first_request: Option<u64>,
}

impl CacheTrace {
    /// Sums cached tokens carried in from earlier conversations or runs.
    pub fn carried_total(&self) -> u64 {
        self.carried.iter().map(|(_, n)| n).sum()
    }
}

/// `None` without per-request usage (older journals, engines that report per turn).
pub fn cache_trace(events: &[Event]) -> Option<CacheTrace> {
    // Per conversation: the prompt size and cache read of its last request.
    let mut previous: HashMap<String, (u64, u64)> = HashMap::new();
    let mut trace = CacheTrace::default();
    let mut seen = false;
    for event in events {
        let Some(request) = request(event) else {
            continue;
        };
        let (input, cached) = (request.input, request.cached);
        seen = true;
        trace.first_request.get_or_insert(input);
        match previous.insert(request.conversation, (input, cached)) {
            Some((before, before_cached)) => {
                let repeated = before.min(input);
                trace.resent += repeated;
                trace.reused += cached.min(repeated);
                if cached < before_cached {
                    trace.breaks += 1;
                }
            }
            None => trace
                .carried
                .push((request.model.map(str::to_owned), cached)),
        }
    }
    seen.then_some(trace)
}

/// A drop in reported cache reuse. Counters do not identify the provider's cause.
#[derive(Debug, Clone, PartialEq)]
pub struct CacheMiss {
    /// Tokens of the previous request's prompt sent again but not read from the cache.
    pub missed_tokens: u64,
    /// Total prompt tokens sent by the observed request.
    pub prompt_tokens: u64,
    /// Prompt tokens read from the cache by the observed request.
    pub cached_tokens: u64,
    /// The model is not the previous request's: its cache is another one.
    pub model_changed: bool,
    /// Model used for the observed request, if known.
    pub model: Option<String>,
    /// Since the previous request, which last refreshed the cache.
    pub idle_ms: i64,
}

impl CacheMiss {
    /// What `cache.miss` journals: counts and the model, never a prompt.
    pub fn payload(&self) -> Value {
        let reason = match (self.model_changed, self.idle_ms >= CACHE_TTL_MS) {
            (true, _) => "model_changed",
            (false, true) => "idle",
            (false, false) => "prefix_changed",
        };
        json!({
            "missedTokens": self.missed_tokens, "promptTokens": self.prompt_tokens,
            "cachedTokens": self.cached_tokens, "model": self.model,
            "modelChanged": self.model_changed, "idleMs": self.idle_ms, "reason": reason,
        })
    }
}

/// What resets every conversation of a task: its context changed on purpose (a
/// compaction, a rebuilt or resumed context, a turn taken back) or its engine is another process.
pub const RESETS: [&str; 7] = [
    "checkpoint.restored",
    "runtime.reconstructed",
    "runtime.resumed",
    "task.engine_exited",
    "task.engine_restarted",
    "task.engine_changed",
    "task.reopened",
];

/// The last request of a conversation.
struct Previous {
    /// The prefix it left in the cache: what it read from it and what it wrote.
    cached: u64,
    model: Option<String>,
    at: i64,
}

/// The misses of a real session, request by request, across the tasks of a harness.
#[derive(Default)]
pub struct CacheWatch {
    previous: HashMap<String, Previous>,
    /// Each task's Claude Code session (`engine.claude.init`): another one is another
    /// conversation, with its own cache.
    sessions: HashMap<String, String>,
}

impl CacheWatch {
    /// Whether an event of `kind` concerns the watch.
    pub fn watches(kind: &str) -> bool {
        kind.starts_with("engine.") || kind.ends_with(".compacted") || RESETS.contains(&kind)
    }

    /// The main Claude conversation's last observed prefix, if its model would change to `to`,
    /// named as the provider reports it.
    pub(in crate::harness) fn claude_model_change(
        &self,
        task: &str,
        to: &str,
    ) -> Option<(String, u64)> {
        let session = self.sessions.get(task).map_or("", String::as_str);
        let previous =
            self.previous
                .get(&cache_key(task, session, "engine.claude.request|null"))?;
        let from = previous.model.as_deref()?;
        (model_family(from) != model_family(to) && previous.cached > 0)
            .then(|| (from.to_owned(), previous.cached))
    }

    fn reset(&mut self, task: &str) {
        let prefix = format!("{task}|");
        self.previous.retain(|key, _| !key.starts_with(&prefix));
    }

    /// The miss `event` shows: a request that read from the cache more than
    /// [`NOISE_FLOOR_TOKENS`] fewer tokens than the prefix the previous request of its
    /// conversation (same task, Claude session or Codex thread, and parent) left there,
    /// as far as its own prompt goes. A request after one that cached nothing never is.
    pub fn observe(&mut self, event: &Event) -> Option<CacheMiss> {
        let task = event.task_id.as_str();
        if event.kind.ends_with(".compacted") || RESETS.contains(&event.kind.as_str()) {
            self.reset(task);
            return None;
        }
        if event.kind == "engine.claude.init" {
            let session = event.payload["sessionId"].as_str().unwrap_or_default();
            if self.sessions.get(task).map(String::as_str) != Some(session) {
                self.sessions.insert(task.to_owned(), session.to_owned());
                self.reset(task);
            }
            return None;
        }
        let request = request(event)?;
        // A report without its counters (read as zeros) is no request: it never
        // replaces the reference of the conversation.
        if request.input == 0 {
            return None;
        }
        let session = match event.kind.as_str() {
            "engine.claude.request" => self.sessions.get(task).map_or("", String::as_str),
            _ => "",
        };
        let key = cache_key(task, session, &request.conversation);
        // When the request left, which refreshed the cache: Claude's streamed requests say
        // (`startedAtMs`); the event itself is journaled when the answer is complete.
        let at = event.payload["startedAtMs"].as_i64().unwrap_or(event.ts_ms);
        let next = Previous {
            cached: request.cached + request.written,
            model: request.model.map(str::to_owned),
            at,
        };
        let before = self.previous.insert(key, next)?;
        let missed = before
            .cached
            .min(request.input)
            .saturating_sub(request.cached);
        if missed <= NOISE_FLOOR_TOKENS {
            return None;
        }
        Some(CacheMiss {
            missed_tokens: missed,
            prompt_tokens: request.input,
            cached_tokens: request.cached,
            model_changed: request.model.is_some()
                && before.model.is_some()
                && request.model != before.model.as_deref(),
            model: request.model.map(str::to_owned),
            idle_ms: (at - before.at).max(0),
        })
    }
}

/// A model's name without its context variant (`[1m]`) nor its date (`-20260101`): a catalog and
/// an answer name the same model with or without them.
fn model_family(name: &str) -> &str {
    let base = name.split('[').next().unwrap_or(name);
    match base.rsplit_once('-') {
        Some((family, date)) if date.len() == 8 && date.bytes().all(|b| b.is_ascii_digit()) => {
            family
        }
        _ => base,
    }
}

fn cache_key(task: &str, session: &str, conversation: &str) -> String {
    format!("{task}|{session}|{conversation}")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn event(ts_ms: i64, kind: &str, payload: Value) -> Event {
        Event {
            seq: ts_ms,
            ts_ms,
            task_id: "t".into(),
            turn: Some(1),
            kind: kind.into(),
            payload,
        }
    }

    fn claude(ts: i64, model: &str, input: u64, cached: u64, written: u64) -> Event {
        event(
            ts,
            "engine.claude.request",
            json!({ "id": format!("m{ts}"), "parent": null, "model": model,
                "inputTokens": input, "cachedInputTokens": cached, "cacheWriteTokens": written }),
        )
    }

    fn codex(ts: i64, input: u64, cached: u64) -> Event {
        event(
            ts,
            "engine.codex.usage",
            json!({ "threadId": "th", "tokenUsage": { "last": {
                "inputTokens": input, "cachedInputTokens": cached } } }),
        )
    }

    fn misses(events: &[Event]) -> Vec<CacheMiss> {
        let mut watch = CacheWatch::default();
        events.iter().filter_map(|e| watch.observe(e)).collect()
    }

    #[test]
    fn grok_and_other_direct_drivers_have_distinct_prompt_histories() {
        let usage =
            |input, cached| json!({"usage":{"inputTokens":input, "cachedInputTokens":cached}});
        let trace = cache_trace(&[
            event(0, "engine.grok.usage", usage(4000, 0)),
            event(1, "engine.openrouter.usage", usage(11000, 0)),
            event(2, "engine.grok.usage", usage(5000, 3500)),
        ])
        .unwrap();
        assert_eq!((trace.resent, trace.reused), (4000, 3500));
    }

    #[test]
    fn direct_cache_comparisons_ignore_partial_reports_and_recognize_the_selected_model() {
        for driver in ["grok", "openrouter", "openai-compatible"] {
            let kind = format!("engine.{driver}.usage");
            let request = |seq, usage| event(seq, &kind, json!({"usage":usage}));
            let observed = misses(&[
                request(
                    1,
                    json!({"model":"a","inputTokens":7172,"cachedInputTokens":4864}),
                ),
                request(
                    2,
                    json!({"model":"a","inputTokens":5000,"requestTokens":12172,"cachedInputTokens":0}),
                ),
                request(
                    3,
                    json!({"model":"a","inputTokens":7267,"cachedInputTokens":1152}),
                ),
                request(
                    4,
                    json!({"model":"b","inputTokens":8200,"cachedInputTokens":0}),
                ),
            ]);
            assert_eq!(observed.len(), 2);
            assert_eq!(observed[0].missed_tokens, 3712);
            assert!(!observed[0].model_changed);
            assert_eq!(observed[1].missed_tokens, 1152);
            assert_eq!(observed[1].payload()["reason"], "model_changed");
        }
    }

    #[test]
    fn a_model_change_is_one_miss_and_nothing_under_1024_tokens_counts() {
        let found = misses(&[
            claude(0, "claude-opus-5-5", 20_000, 0, 20_000),
            // Reads all of the last prompt: no miss.
            claude(1_000, "claude-opus-5-5", 22_000, 20_000, 2_000),
            // 1 000 tokens short of the previous prompt: under the floor.
            claude(2_000, "claude-opus-5-5", 23_000, 21_000, 2_000),
            // Another model: its cache is cold, the whole prompt is sent again.
            claude(3_000, "claude-sonnet-5-5", 24_000, 0, 24_000),
            claude(4_000, "claude-sonnet-5-5", 25_000, 24_000, 1_000),
        ]);
        assert_eq!(found.len(), 1, "{found:?}");
        assert!(found[0].model_changed);
        assert_eq!(found[0].missed_tokens, 23_000);
        assert_eq!(found[0].payload()["reason"], "model_changed");

        // Codex: a request that reads nothing after cache reads is a miss; a short
        // prompt never is.
        let found = misses(&[
            codex(0, 900, 0),
            codex(1_000, 1_000, 0),
            codex(2_000, 30_000, 0),
            codex(3_000, 31_000, 29_000),
            codex(CACHE_TTL_MS + 10_000, 32_000, 0),
        ]);
        assert_eq!(found.len(), 1, "{found:?}");
        // What the previous request left in the cache, not its whole prompt.
        assert_eq!(found[0].missed_tokens, 29_000);
        assert!(!found[0].model_changed);
        assert_eq!(found[0].payload()["reason"], "idle");

        // An engine that never reports a cache has no miss; a compaction starts over.
        assert!(misses(&[codex(0, 30_000, 0), codex(1, 31_000, 0)]).is_empty());
        let compacted = event(2, "engine.claude.compacted", json!({}));
        assert!(misses(&[
            claude(0, "m", 30_000, 0, 30_000),
            compacted,
            claude(3, "m", 5_000, 0, 5_000),
        ])
        .is_empty());
    }

    /// The idle time runs from the previous request's start: a long answer journals its
    /// request when it ends, and the gap between two journal times hid an expired cache.
    #[test]
    fn idle_time_runs_between_request_starts() {
        let started = |ts: i64, start: i64, cached: u64, written: u64| {
            let mut event = claude(ts, "claude-opus-5-5", 47_000, cached, written);
            event.payload["startedAtMs"] = json!(start);
            event
        };
        // Started 341 s apart, journaled 147 s apart: the cache expired.
        let found = misses(&[
            started(1_000_000, 800_000, 20_726, 1_703),
            started(1_147_411, 1_141_000, 0, 46_973),
        ]);
        assert_eq!(found.len(), 1, "{found:?}");
        assert_eq!(found[0].idle_ms, 341_000);
        assert_eq!(found[0].payload()["reason"], "idle");
        // Without `startedAtMs` (older journals), the journal times still count.
        let found = misses(&[
            claude(0, "m", 30_000, 0, 30_000),
            claude(1_000, "m", 31_000, 0, 31_000),
        ]);
        assert_eq!(found[0].payload()["reason"], "prefix_changed");
    }

    /// `opus` is `claude-opus-5-6`: choosing it by its alias changes nothing. A turn taken back
    /// starts another conversation, where no prefix is left to lose.
    #[test]
    fn a_change_is_told_by_the_model_not_by_its_name() {
        let watch = |events: &[Event]| {
            let mut watch = CacheWatch::default();
            for event in events {
                watch.observe(event);
            }
            watch
        };
        let ran = claude(0, "claude-opus-5-6", 11_000, 0, 10_082);
        let opus = watch(std::slice::from_ref(&ran));
        for same in [
            "claude-opus-5-6",
            "claude-opus-5-6[1m]",
            "claude-opus-5-6-20261101",
        ] {
            assert_eq!(opus.claude_model_change("t", same), None, "{same}");
        }
        for other in ["claude-opus-5-5", "claude-sonnet-5-6"] {
            let from = ("claude-opus-5-6".to_owned(), 10_082);
            assert_eq!(opus.claude_model_change("t", other), Some(from), "{other}");
        }
        let undone = event(1, "checkpoint.restored", json!({}));
        assert_eq!(
            watch(&[ran, undone]).claude_model_change("t", "claude-sonnet-5-6"),
            None
        );
    }

    #[test]
    fn a_session_journals_its_misses() {
        use crate::harness::{Harness, HarnessConfig, NullSink};
        use crate::permissions::{Decision, StaticApprover};
        let dir = tempfile::tempdir().unwrap();
        let config = HarnessConfig::new(dir.path().join("data"));
        let approver = std::sync::Arc::new(StaticApprover(Decision::Allow));
        let harness = Harness::open(config, approver, std::sync::Arc::new(NullSink)).unwrap();
        for (model, cached) in [("claude-opus-5-5", 0), ("claude-sonnet-5-5", 0)] {
            let request = json!({ "parent": null, "model": model, "inputTokens": 20_000,
                "cachedInputTokens": cached, "cacheWriteTokens": 20_000 });
            harness
                .record_engine_fact("t", "claude", "request", request)
                .unwrap();
        }
        let events = harness.journal().task_events("t").unwrap();
        let misses: Vec<&Event> = events.iter().filter(|e| e.kind == "cache.miss").collect();
        assert_eq!(misses.len(), 1);
        assert_eq!(misses[0].payload["missedTokens"], 20_000);
        assert_eq!(misses[0].payload["reason"], "model_changed");
    }

    #[test]
    fn only_a_drop_below_the_previous_cached_prefix_is_a_miss() {
        // The same 12 000 tokens read again, 8 000 sent each time without the cache:
        // the prefix was read whole, no miss.
        assert!(misses(&[
            claude(0, "m", 20_000, 12_000, 0),
            claude(1, "m", 20_000, 12_000, 0),
            codex(2, 20_000, 12_000),
            codex(3, 20_000, 12_000),
        ])
        .is_empty());
        // A first write after a request that left nothing in the cache: no miss.
        assert!(misses(&[
            claude(0, "m", 20_000, 0, 0),
            claude(1, "m", 21_000, 0, 20_000)
        ])
        .is_empty());
        // What was written is the prefix to read next: reading less of it is a miss.
        let found = misses(&[
            claude(0, "m", 20_000, 0, 20_000),
            claude(1, "m", 21_000, 5_000, 16_000),
        ]);
        assert_eq!(found[0].missed_tokens, 15_000);
        // Another Claude Code session, a restart or a rebuilt context: another conversation.
        let init = |ts, id: &str| event(ts, "engine.claude.init", json!({ "sessionId": id }));
        assert!(misses(&[
            init(0, "s1"),
            claude(1, "m", 20_000, 0, 20_000),
            init(2, "s2"),
            claude(3, "m", 20_000, 0, 20_000),
            event(4, "task.engine_restarted", json!({})),
            claude(5, "m", 20_000, 0, 20_000),
            event(6, "runtime.reconstructed", json!({})),
            codex(7, 20_000, 0),
        ])
        .is_empty());
        assert!(!misses(&[
            init(0, "s1"),
            claude(1, "m", 20_000, 0, 20_000),
            init(2, "s1"),
            claude(3, "m", 20_000, 0, 20_000)
        ])
        .is_empty());
    }

    #[test]
    fn an_empty_report_keeps_the_reference_and_a_rebuilt_context_resets_it() {
        // Counters absent: the next request is still compared with the 20 000 written.
        let found = misses(&[
            claude(0, "m", 20_000, 0, 20_000),
            claude(1, "m", 0, 0, 0),
            claude(2, "m", 21_000, 0, 21_000),
        ]);
        assert_eq!(found.len(), 1, "{found:?}");
        assert_eq!(found[0].missed_tokens, 20_000);
        // Claude to Claude across a rebuilt context: a new conversation, no miss.
        assert!(misses(&[
            claude(0, "m", 20_000, 0, 20_000),
            event(1, "runtime.reconstructed", json!({})),
            claude(2, "m", 20_000, 0, 20_000),
        ])
        .is_empty());
    }

    #[test]
    fn the_trace_follows_each_conversation() {
        let trace = cache_trace(&[
            claude(0, "m", 10_000, 4_000, 6_000),
            claude(1, "m", 12_000, 9_000, 3_000),
            claude(2, "m", 13_000, 0, 13_000),
        ])
        .unwrap();
        assert_eq!(trace.carried, [(Some("m".to_owned()), 4_000)]);
        assert_eq!(trace.first_request, Some(10_000));
        assert_eq!(
            (trace.resent, trace.reused, trace.breaks),
            (22_000, 9_000, 1)
        );
        assert_eq!(cache_trace(&[]), None);
    }
}
