//! Tokens an engine reports for a turn, in one shape for every provider: what the
//! budget of a task counts ([`crate::harness`], `budget/`). An engine only reports;
//! the rule of the budget is orcharness's.
use serde::{Deserialize, Serialize};

/// Tokens of one model, split as providers bill them. Each field counts tokens of
/// its own kind only: `input` excludes what was read from or written to the cache.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TokenUsage {
    /// The model that served the requests, as the provider names it; `None` when the
    /// engine does not say, and its price is then unknown. A fast tier is suffixed
    /// with [`FAST_SUFFIX`]: it is billed apart.
    pub model: Option<String>,
    /// Prompt tokens billed at the input price.
    pub input: u64,
    /// Prompt tokens read from the cache.
    pub cache_read: u64,
    /// Prompt tokens written to a 5 minute cache (Anthropic).
    pub cache_write: u64,
    /// Prompt tokens written to a one hour cache (Anthropic), or to a cache whose
    /// duration the engine does not say: the dearer price, rather than too little.
    pub cache_write_long: u64,
    /// Output tokens, reasoning included.
    pub output: u64,
    /// What these tokens cost in US dollars, as the engine's provider billed them (an
    /// ACP agent's `usage_update.cost`): the budget counts it instead of the price
    /// table. `None` when the engine does not say, or says it in another currency.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cost_usd: Option<f64>,
}

/// Appended to a model run in its fast tier: `claude-opus-5-5@fast`.
pub const FAST_SUFFIX: &str = "@fast";

/// Whether a report permits the Standard API reference rate. A null tier
/// clears a speed override. An unrecognized or malformed tier has no price.
pub fn standard_service_tier(report: &serde_json::Value) -> bool {
    ["serviceTier", "service_tier"].iter().all(|field| {
        report[field].is_null() || matches!(report[field].as_str(), Some("standard" | "default"))
    })
}

impl TokenUsage {
    /// Total input, cache and output tokens including all reported cache durations.
    pub fn total(&self) -> u64 {
        self.input + self.cache_read + self.cache_write + self.cache_write_long + self.output
    }

    /// Adds `other`'s tokens, whatever its model.
    pub fn add(&mut self, other: &TokenUsage) {
        self.input += other.input;
        self.cache_read += other.cache_read;
        self.cache_write += other.cache_write;
        self.cache_write_long += other.cache_write_long;
        self.output += other.output;
        self.cost_usd = match (self.cost_usd, other.cost_usd) {
            (Some(mine), Some(theirs)) => Some(mine + theirs),
            // Part of the tokens without a billed cost: the price table counts them all.
            _ => None,
        };
    }

    /// What `self` has more than `before`, field by field, never below zero: a
    /// report that went down (a new session of the engine) adds nothing.
    pub fn since(&self, before: &TokenUsage) -> TokenUsage {
        TokenUsage {
            model: self.model.clone(),
            input: self.input.saturating_sub(before.input),
            cache_read: self.cache_read.saturating_sub(before.cache_read),
            cache_write: self.cache_write.saturating_sub(before.cache_write),
            cache_write_long: self
                .cache_write_long
                .saturating_sub(before.cache_write_long),
            output: self.output.saturating_sub(before.output),
            cost_usd: self
                .cost_usd
                .map(|now| (now - before.cost_usd.unwrap_or(0.0)).max(0.0)),
        }
    }
}

/// Adds `usage` to the entry of its model in `list`, or a new one.
pub fn add_to(list: &mut Vec<TokenUsage>, usage: &TokenUsage) {
    match list.iter_mut().find(|u| u.model == usage.model) {
        Some(entry) => entry.add(usage),
        None => list.push(usage.clone()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn usage(model: &str, input: u64, output: u64) -> TokenUsage {
        TokenUsage {
            model: Some(model.into()),
            input,
            output,
            ..TokenUsage::default()
        }
    }

    #[test]
    fn usages_add_by_model_and_never_go_below_zero() {
        let mut list = Vec::new();
        add_to(&mut list, &usage("a", 10, 1));
        add_to(&mut list, &usage("b", 5, 0));
        add_to(&mut list, &usage("a", 1, 1));
        assert_eq!(list, vec![usage("a", 11, 2), usage("b", 5, 0)]);
        assert_eq!(list[0].total(), 13);
        assert_eq!(usage("a", 3, 9).since(&usage("a", 5, 4)), usage("a", 0, 5));
    }
}
