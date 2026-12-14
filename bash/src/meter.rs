//! The meter, Freehand's third pillar (on by default, `--no-meter` turns it off):
//! one `[harness]` line added to the first tool result of each request, in
//! Freehand's format, so the model can pace itself. Every figure is measured or
//! reported: the context is the latest request's prompt as the engine counted it,
//! the window is the engine's when it says it, and the cost is the provider's when
//! it reports one, else the bench's fixed tariff for the model (Claude models
//! only); a cost neither gives is left out, never guessed.
use crate::agent::Totals;
use serde_json::{Value, json};
use std::time::Instant;

#[derive(Default)]
pub struct Meter {
    /// Request number and prompt tokens (input, cache read and write) of the latest request.
    latest: Option<(u32, u64, String)>,
    context_window: Option<u64>,
    /// Priced from the tariff, and reported by the provider, over the requests seen.
    estimate: f64,
    /// Summed over the requests whose cost the provider reported (`None`: none did).
    reported: Option<f64>,
    /// A request with tokens and neither a price nor a reported cost: the cost is unknown.
    unknown_rate: bool,
    sdk_cost: Option<f64>,
}

impl Meter {
    /// One request's usage as journaled (`old`: its previous line, already counted).
    /// `details`: its journal fields, with `context_window` and `cost_usd` (USD of this
    /// request) when the engine reports them.
    pub fn request(
        &mut self,
        turn: u32,
        model: &str,
        usage: &Value,
        old: &Value,
        ttl: &str,
        details: &Value,
    ) {
        let (window, cost) = (
            details["context_window"].as_u64(),
            details["cost_usd"].as_f64(),
        );
        let tokens = |k: &str| usage[k].as_u64().unwrap_or(0);
        if usage["input_tokens"].is_u64() {
            self.latest = Some((
                turn,
                tokens("input_tokens")
                    + tokens("cache_read_input_tokens")
                    + tokens("cache_creation_input_tokens"),
                model.to_owned(),
            ));
        }
        if let Some(window) = window.filter(|n| *n > 0) {
            self.context_window = Some(window);
        }
        if let Some(cost) = cost.filter(|c| *c >= 0.0) {
            *self.reported.get_or_insert(0.0) += cost;
            return;
        }
        let counts = counts(usage, ttl);
        if counts.iter().any(|&count| count > 0) {
            match rates(model) {
                Some(rates) => {
                    self.estimate +=
                        cost_of(counts, rates) - cost_of(self::counts(old, ttl), rates);
                }
                None => self.unknown_rate = true,
            }
        }
    }

    pub fn sdk_result(&mut self, result: &Value) {
        if let Some((_, _, model)) = &self.latest
            && let Some(window) = result["modelUsage"][model]["contextWindow"].as_u64()
        {
            self.context_window = Some(window);
        }
        self.sdk_cost = result["total_cost_usd"].as_f64().filter(|n| *n >= 0.0);
    }

    /// The cost of the requests so far, when every one of them has a price or a reported cost.
    fn cost(&self) -> Option<f64> {
        (self.latest.is_some() && !self.unknown_rate)
            .then_some(self.estimate + self.reported.unwrap_or(0.0))
    }

    /// `[harness] turn 3 | context 12,345 / 200,000 tokens | total in 40,000 (cached 30,000)
    /// out 900 | $0.0123 | 1.5 min elapsed`, without the window or the cost when unknown.
    pub fn text(&self, totals: &Totals, started: Instant) -> String {
        let context = match (&self.latest, self.context_window) {
            (Some((_, input, _)), Some(window)) => format!("context {input} / {window} tokens"),
            (Some((_, input, _)), None) => format!("context {input} tokens"),
            (None, _) => "context unknown".into(),
        };
        let input = totals.input_tokens + totals.cache_read_tokens + totals.cache_write_tokens;
        let cost = self
            .cost()
            .map_or_else(String::new, |cost| format!(" | ${cost:.4}"));
        format!(
            "\n[harness] turn {} | {context} | total in {input} (cached {}) out {}{cost} | {:.1} min elapsed",
            totals.turns,
            totals.cache_read_tokens,
            totals.output_tokens,
            started.elapsed().as_secs_f64() / 60.0
        )
    }

    pub fn summary(&self, started: Instant) -> Value {
        let latest = self.latest.as_ref();
        json!({
            "measured_on_turn": latest.map(|x| x.0),
            "measured_input_tokens": latest.map(|x| x.1),
            "context_window_tokens": self.context_window,
            "elapsed_s": started.elapsed().as_secs_f64(),
            "cost_usd": self.cost(),
            "observed_request_cost_estimate_usd": (latest.is_some() && !self.unknown_rate && self.reported.is_none())
                .then_some(self.estimate),
            "provider_reported_cost_usd": self.reported,
            "sdk_reported_cost_usd": self.sdk_cost,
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

fn cost_of(counts: [u64; 5], rates: [f64; 5]) -> f64 {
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

#[cfg(test)]
mod tests {
    use super::*;

    fn line(meter: &Meter, turns: u32) -> String {
        let mut totals = Totals::default();
        (totals.turns, totals.input_tokens) = (turns, 100);
        (totals.cache_read_tokens, totals.output_tokens) = (900, 10);
        meter.text(&totals, Instant::now())
    }

    #[test]
    fn the_cost_is_reported_priced_or_left_out_never_guessed() {
        let usage =
            json!({"input_tokens": 100, "cache_read_input_tokens": 900, "output_tokens": 10});
        // A provider's cost, with the window it gave.
        let mut reported = Meter::default();
        let details = json!({"context_window": 256000, "cost_usd": 0.5});
        reported.request(1, "grok-x", &usage, &Value::Null, "5m", &details);
        assert_eq!(
            line(&reported, 1),
            "\n[harness] turn 1 | context 1000 / 256000 tokens | total in 1000 (cached 900) out 10 | $0.5000 | 0.0 min elapsed"
        );
        // The fixed tariff of a Claude model: 100 x 4 + 900 x 0.2 + 10 x 20 per million.
        let mut priced = Meter::default();
        priced.request(1, "claude-opus-5-5", &usage, &Value::Null, "5m", &json!({}));
        assert!(line(&priced, 1).contains("| context 1000 tokens |"));
        assert!(line(&priced, 1).contains(" | $0.0008 | "));
        // Neither: no cost at all, and none in the summary.
        let mut unknown = Meter::default();
        unknown.request(1, "gpt-x", &usage, &Value::Null, "5m", &json!({}));
        assert!(!line(&unknown, 1).contains('$'));
        assert!(unknown.summary(Instant::now())["cost_usd"].is_null());
        // Nothing measured yet.
        assert!(line(&Meter::default(), 1).contains("| context unknown |"));
    }
}
