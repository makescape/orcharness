//! The note a kernel result carries once per model reply: elapsed time always, and with
//! `runtime.meter` the context used, cache reads, the task's usage and its cost.
use super::Spend;
use serde_json::Value;
use std::time::Instant;

/// The note each completed kernel result carries, once per model reply. Every turn gets the
/// elapsed time (a real signal the model paces itself on); `runtime.meter` adds context,
/// cache reads, task usage and cost.
pub(super) struct Meter {
    full: bool,
    started: Instant,
    context: Option<u64>,
    cached: Option<u64>,
    response: Option<String>,
    reported: Option<String>,
}

impl Meter {
    pub(super) fn new(full: bool) -> Self {
        Self {
            full,
            started: Instant::now(),
            context: None,
            cached: None,
            response: None,
            reported: None,
        }
    }

    pub(super) fn observe(&mut self, kind: &str, payload: &Value) {
        let (context, response) = match kind {
            "claude.request" if payload["parent"].is_null() => (
                payload["inputTokens"].as_u64().filter(|tokens| *tokens > 0),
                payload["id"].as_str().map(str::to_owned),
            ),
            "claude.context" => (
                payload["usedTokens"]
                    .as_u64()
                    .or_else(|| payload["totalTokens"].as_u64()),
                None,
            ),
            "codex.usage" => (
                payload
                    .pointer("/tokenUsage/last/inputTokens")
                    .and_then(Value::as_u64),
                payload
                    .pointer("/tokenUsage/total/totalTokens")
                    .and_then(Value::as_u64)
                    .map(|total| total.to_string()),
            ),
            kind if kind.ends_with(".response_usage") => (
                payload["inputTokens"].as_u64(),
                payload["responseIndex"]
                    .as_u64()
                    .map(|index| index.to_string()),
            ),
            kind if kind.ends_with(".context") && payload["measured"] == true => {
                (payload["used"].as_u64(), None)
            }
            _ => return,
        };
        if let Some(context) = context {
            self.context = Some(context);
            self.cached = match kind {
                "codex.usage" => payload.pointer("/tokenUsage/last/cachedInputTokens"),
                "claude.request" => payload.get("cachedInputTokens"),
                kind if kind.ends_with(".response_usage") => payload.get("cachedInputTokens"),
                _ => None,
            }
            .and_then(Value::as_u64)
            .filter(|cached| *cached <= context);
        }
        if response.is_some() {
            self.response = response;
        }
    }

    pub(super) fn note(&mut self, spend: &Spend) -> Option<String> {
        if self.response.is_some() && self.response == self.reported {
            return None;
        }
        self.reported.clone_from(&self.response);
        let elapsed = self.started.elapsed().as_secs();
        if !self.full {
            return Some(format!("[orcharness] Turn elapsed: {elapsed}s."));
        }
        let context = self
            .context
            .map_or_else(|| "unknown".into(), |n| n.to_string());
        let cache = self
            .context
            .zip(self.cached)
            .filter(|(input, _)| *input > 0)
            .map_or_else(
                || "unknown".into(),
                |(input, cached)| {
                    format!(
                        "{cached}/{input} prompt tokens ({:.1}%)",
                        cached as f64 * 100.0 / input as f64
                    )
                },
            );
        let measured = spend.measured() || spend.tokens() > 0;
        let tokens = if measured {
            spend.tokens().to_string()
        } else {
            "unknown".into()
        };
        let cost = spend
            .usd()
            .filter(|_| measured)
            .map_or_else(|| "unknown".into(), |usd| format!("{usd:.4} USD"));
        Some(format!("[orcharness] Latest measured context: {context} tokens. Latest cache read: {cache}. Task total: {tokens} tokens. Estimated task cost: {cost}. Turn elapsed: {elapsed}s."))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::usage::TokenUsage;
    use serde_json::json;

    #[test]
    fn meter_separates_measured_prompt_from_cumulative_spend_and_groups_responses() {
        let mut meter = Meter::new(true);
        let mut spend = Spend::default();
        let first = meter.note(&spend).unwrap();
        assert!(first.contains("context: unknown tokens"));
        assert!(first.contains("cost: unknown"));
        for (index, input, total) in [(1, 200, 200), (2, 75, 275)] {
            let usage = spend.report(&[TokenUsage {
                model: Some("gpt-5.2".into()),
                input: total,
                ..Default::default()
            }]);
            spend.add(&usage);
            meter.observe(
                "fixture.response_usage",
                &json!({"inputTokens":input,"cachedInputTokens":input / 5,"responseIndex":index}),
            );
            let note = meter.note(&spend).unwrap();
            assert!(note.contains(&format!("context: {input} tokens")));
            assert!(note.contains(&format!("Task total: {total} tokens")));
            assert!(note.contains("20.0%"));
            assert!(note.contains("Turn elapsed:"));
            meter.observe(
                "fixture.response_usage",
                &json!({"inputTokens":input,"responseIndex":index}),
            );
            assert_eq!(meter.note(&spend), None);
        }
    }
}
