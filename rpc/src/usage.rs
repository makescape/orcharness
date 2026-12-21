//! The usage of the journal over time, as `harness_usage_summary` counts it: tokens and
//! API-equivalent cost per 15-minute UTC slot, provider and model.
use serde::{Deserialize, Serialize};

/// A period `[sinceMs, untilMs)`, each bound a multiple of 15 minutes, 100 days at most.
#[derive(Debug, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct UsageSummaryCall {
    /// Start of the period, inclusive, in Unix milliseconds.
    pub since_ms: i64,
    /// End of the period, exclusive, in Unix milliseconds.
    pub until_ms: i64,
}

/// How the cost of a slot was split between its models.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum CostSplit {
    /// Each model reported its own cost.
    Exact,
    /// The total of several models was split in proportion to their prices.
    Proportional,
}

/// Tokens and cost of one provider and one model in one slot.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct UsageBucket {
    /// Start of the slot, a multiple of 15 minutes UTC.
    pub slot_start_ms: i64,
    /// The provider (`anthropic`, `openai`…); `None` when the report named none.
    pub provider: Option<String>,
    /// The model; `None` when the report named none.
    pub model: Option<String>,
    /// Input tokens read without the cache.
    pub input: u64,
    /// Input tokens read from the cache.
    pub cache_read: u64,
    /// Tokens written to the short-lived cache (5 minutes).
    pub cache_write: u64,
    /// Tokens written to the long-lived cache (1 hour).
    pub cache_write_long: u64,
    /// Output tokens.
    pub output: u64,
    /// API-equivalent cost, or null when the usage has no price.
    pub cost_usd: Option<f64>,
    /// True when the budget marked a cost estimated or older usage was priced at
    /// reference rates. Treat an absent flag as false.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub cost_estimated: Option<bool>,
    /// `proportional`: an older report of several models, its total exact, its split
    /// between them in proportion to their prices.
    #[cfg_attr(test, ts(type = r#""exact" | "proportional""#))]
    pub cost_split: CostSplit,
    /// Usage reports summed into this bucket.
    pub reports: u32,
}

/// Distinct tasks of one provider in the period.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct UsageProvider {
    /// The provider; `None` for reports that named none.
    pub provider: Option<String>,
    /// Distinct tasks that used it.
    pub tasks: u32,
}

/// The answer of `harness_usage_summary`.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct UsageSummary {
    /// The period asked, echoed.
    pub since_ms: i64,
    /// See `since_ms`.
    pub until_ms: i64,
    /// When the journal was read, in Unix milliseconds.
    pub read_at_ms: i64,
    /// The date of the price table the costs were counted with.
    pub prices_as_of: String,
    /// One bucket per slot, provider and model that had usage.
    pub buckets: Vec<UsageBucket>,
    /// Distinct tasks that used each provider in the period, deleted tasks included.
    #[cfg_attr(test, ts(inline))]
    pub providers: Vec<UsageProvider>,
}
