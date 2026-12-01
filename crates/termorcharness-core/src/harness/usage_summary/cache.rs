//! The prompt cache followed request by request, from the engines' per-request usage
//! (`engine.codex.usage` `tokenUsage.last`, `engine.claude.request`, the direct API
//! engines' `usage`), per conversation: what the bench measures of a run
//! ([`cache_trace`]), and the misses of a real session as they happen ([`CacheWatch`],
//! journaled `cache.miss`).
use serde_json::{json, Value};
use std::collections::HashMap;
use termorcharness_store::journal::Event;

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
        "engine.openrouter.usage" | "engine.openai-compatible.usage" => {
            (&Value::Null, &event.payload["usage"], None)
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
    pub reused: u64,
    /// Cache reads of each conversation's first request, by model when the event says.
    pub carried: Vec<(Option<String>, u64)>,
    pub breaks: u64,
    pub first_request: Option<u64>,
}

impl CacheTrace {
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

/// A request that read from the cache less of the previous prompt than it could.
#[derive(Debug, Clone, PartialEq)]
pub struct CacheMiss {
    /// Tokens of the previous request's prompt sent again but not read from the cache.
    pub missed_tokens: u64,
    pub prompt_tokens: u64,
    pub cached_tokens: u64,
    /// The model is not the previous request's: its cache is another one.
    pub model_changed: bool,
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

/// The last request of a conversation: everything in its prompt should be cached.
struct Previous {
    prompt: u64,
    model: Option<String>,
    at: i64,
    /// Some request of the conversation reported cache activity: a request reading
    /// nothing is then a miss, not an engine that reports no cache at all.
    reported: bool,
}

/// The misses of a real session, request by request, across the tasks of a harness.
#[derive(Default)]
pub struct CacheWatch {
    previous: HashMap<String, Previous>,
}

impl CacheWatch {
    /// The miss `event` shows, if it is a request that missed more than
    /// [`NOISE_FLOOR_TOKENS`] of the previous prompt of its conversation. A compaction
    /// changes the context on purpose: the next request starts over.
    pub fn observe(&mut self, event: &Event) -> Option<CacheMiss> {
        if event.kind.ends_with(".compacted") {
            let prefix = format!("{}|", event.task_id);
            self.previous.retain(|key, _| !key.starts_with(&prefix));
            return None;
        }
        let request = request(event)?;
        let key = format!("{}|{}", event.task_id, request.conversation);
        let cache = request.cached + request.written > 0;
        let next = Previous {
            prompt: request.input,
            model: request.model.map(str::to_owned),
            at: event.ts_ms,
            reported: cache,
        };
        if request.input == 0 {
            return None;
        }
        let Some(before) = self.previous.insert(key.clone(), next) else {
            return None;
        };
        if before.reported {
            if let Some(now) = self.previous.get_mut(&key) {
                now.reported = true;
            }
        }
        if !cache && !before.reported {
            return None;
        }
        let missed = before
            .prompt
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
            idle_ms: (event.ts_ms - before.at).max(0),
        })
    }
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
        assert_eq!(found[0].missed_tokens, 31_000);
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
