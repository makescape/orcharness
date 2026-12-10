//! The usage of the journal over time, as `harness_usage_summary` counts it: tokens and
//! API-equivalent cost per 15-minute UTC slot, provider and model.
use serde::{Deserialize, Serialize};

/// A period `[sinceMs, untilMs)`, each bound a multiple of 15 minutes, 100 days at most.
#[derive(Debug, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct UsageSummaryCall {
    pub since_ms: i64,
    pub until_ms: i64,
}

/// How the cost of a slot was split between its models.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum CostSplit {
    Exact,
    Proportional,
}

/// Tokens and cost of one provider and one model in one slot.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct UsageBucket {
    /// Start of the slot, a multiple of 15 minutes UTC.
    pub slot_start_ms: i64,
    pub provider: Option<String>,
    pub model: Option<String>,
    pub input: u64,
    pub cache_read: u64,
    pub cache_write: u64,
    pub cache_write_long: u64,
    pub output: u64,
    /// API-equivalent cost as the budget counted it; null: without a price.
    pub cost_usd: Option<f64>,
    /// `proportional`: an older report of several models, its total exact, its split
    /// between them in proportion to their prices.
    #[cfg_attr(test, ts(type = r#""exact" | "proportional""#))]
    pub cost_split: CostSplit,
    pub reports: u32,
}

/// Distinct tasks of one provider in the period.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct UsageProvider {
    pub provider: Option<String>,
    pub tasks: u32,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct UsageSummary {
    pub since_ms: i64,
    pub until_ms: i64,
    pub read_at_ms: i64,
    /// The date of the price table the costs were counted with.
    pub prices_as_of: String,
    pub buckets: Vec<UsageBucket>,
    /// Distinct tasks that used each provider in the period, deleted tasks included.
    #[cfg_attr(test, ts(inline))]
    pub providers: Vec<UsageProvider>,
}
