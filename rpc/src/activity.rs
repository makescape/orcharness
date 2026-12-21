//! Past work per engine account, as `harness_activity` counts it from the journal.
use serde::Serialize;

/// Work of one local day.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct DayActivity {
    /// Local day, counted from 1970-01-01.
    pub day: i64,
    /// Turns started that day.
    pub turns: u32,
    /// Tokens those turns used.
    pub tokens: u64,
}

/// Past work of one engine account over the selected period.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct ProviderActivity {
    /// The engine's provider (`claude`, `codex`…).
    pub provider: &'static str,
    /// Tasks that ran at least one turn on it.
    pub tasks: u32,
    /// One entry per local day with work, oldest first.
    pub days: Vec<DayActivity>,
    /// Turns started at each local hour, 0 to 23.
    pub hours: [u32; 24],
    /// API-equivalent cost in the selected period, independent of subscription billing.
    pub cost_usd: Option<f64>,
    /// `false` when some turns had no known price, so `cost_usd` counts only the priced ones.
    pub cost_complete: bool,
    /// True when a prompt tier or a Standard-rate estimate for older usage contributed.
    /// Treat an absent flag as false. Coverage is reported separately by `costComplete`.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub cost_estimated: Option<bool>,
}
