//! `--meter`: the tokens, cache share and API-equivalent cost of a run so far, added to one
//! bash result per request so the model can pace itself. Prices are the bench's fixed tariff.
use crate::agent::Totals;
use serde_json::{Value, json};
use std::time::Instant;

#[derive(Default)]
pub struct Meter {
    latest: Option<(u32, u64, String)>,
    latest_cache_read: Option<u64>,
    context_window: Option<u64>,
    estimate: f64,
    unknown_rate: bool,
    reported_cost: Option<f64>,
}

impl Meter {
    pub fn request(&mut self, turn: u32, model: &str, usage: &Value, old: &Value, ttl: &str) {
        let tokens = |k: &str| usage[k].as_u64().unwrap_or(0);
        if usage["input_tokens"].is_u64() {
            self.latest_cache_read = usage["cache_read_input_tokens"].as_u64();
            self.latest = Some((
                turn,
                tokens("input_tokens")
                    + tokens("cache_read_input_tokens")
                    + tokens("cache_creation_input_tokens"),
                model.to_owned(),
            ));
        }
        let counts = counts(usage, ttl);
        if counts.iter().any(|&count| count > 0) {
            match rates(model) {
                Some(rates) => {
                    self.estimate += cost(counts, rates) - cost(self::counts(old, ttl), rates);
                }
                None => self.unknown_rate = true,
            }
        }
    }

    pub fn sdk_result(&mut self, result: &Value) {
        if let Some((_, _, model)) = &self.latest {
            self.context_window = result["modelUsage"][model]["contextWindow"].as_u64();
        }
        self.reported_cost = result["total_cost_usd"].as_f64().filter(|n| *n >= 0.0);
    }

    fn estimated_cost(&self) -> Option<f64> {
        (self.latest.is_some() && !self.unknown_rate).then_some(self.estimate)
    }

    pub fn text(&self, totals: &Totals, started: Instant) -> String {
        let context = self.latest.as_ref().map_or_else(
            || "unknown".into(),
            |(turn, input, _)| format!("{input} tokens on request {turn}"),
        );
        let cached = self
            .latest
            .as_ref()
            .zip(self.latest_cache_read)
            .filter(|((_, input, _), _)| *input > 0)
            .map_or_else(
                || "unknown".into(),
                |((_, input, _), read)| {
                    format!(
                        "{read}/{input} prompt tokens ({:.1}%)",
                        read as f64 * 100.0 / *input as f64
                    )
                },
            );
        let cost = self.estimated_cost().map_or_else(
            || "unavailable".into(),
            |cost| format!("${cost:.6} estimated for observed usage"),
        );
        format!(
            "\n[harness] measured input: {context}; latest cache read: {cached}; cumulative counted tokens: {} input, {} output, {} cache read, {} cache write; elapsed: {}s; cost: {cost}",
            totals.input_tokens,
            totals.output_tokens,
            totals.cache_read_tokens,
            totals.cache_write_tokens,
            started.elapsed().as_secs()
        )
    }

    pub fn summary(&self, started: Instant) -> Value {
        let latest = self.latest.as_ref();
        json!({
            "measured_on_turn": latest.map(|x| x.0),
            "measured_input_tokens": latest.map(|x| x.1),
            "context_window_tokens": self.context_window,
            "elapsed_s": started.elapsed().as_secs_f64(),
            "observed_request_cost_estimate_usd": self.estimated_cost(),
            "sdk_reported_cost_usd": self.reported_cost,
        })
    }
}

fn counts(usage: &Value, ttl: &str) -> [u64; 5] {
    let tokens = |k: &str| usage[k].as_u64().unwrap_or(0);
    let writes = tokens("cache_creation_input_tokens");
    let reported = &usage["cache_creation"];
    let short = reported["ephemeral_5m_input_tokens"]
        .as_u64()
        .unwrap_or(0)
        .min(writes);
    let long = reported["ephemeral_1h_input_tokens"]
        .as_u64()
        .unwrap_or(0)
        .min(writes - short);
    let short = if ttl == "1h" { short } else { writes - long };
    [
        tokens("input_tokens"),
        tokens("cache_read_input_tokens"),
        short,
        tokens("output_tokens"),
        writes - short,
    ]
}

fn cost(counts: [u64; 5], rates: [f64; 5]) -> f64 {
    counts
        .iter()
        .zip(rates)
        .map(|(&n, rate)| n as f64 * rate)
        .sum::<f64>()
        / 1e6
}

// USD per million tokens, matching bench/bench_results.py's fixed tariff.
fn rates(model: &str) -> Option<[f64; 5]> {
    Some(match model.rsplit('/').next()? {
        "claude-opus-5-5" => [4.0, 0.20, 5.0, 20.0, 8.0],
        "claude-opus-5" | "claude-opus-4-8" => [5.0, 0.50, 6.25, 25.0, 10.0],
        "claude-sonnet-5-5" => [2.0, 0.10, 2.5, 10.0, 4.0],
        "claude-fable-5-2" => [8.0, 0.20, 10.0, 40.0, 16.0],
        "claude-fable-5-1" => [10.0, 0.25, 12.5, 50.0, 20.0],
        _ => return None,
    })
}
