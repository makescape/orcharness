//! Past work per engine account, as `harness_activity` counts it from the journal.
use serde::Serialize;

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct DayActivity {
    /// Local day, counted from 1970-01-01.
    pub day: i64,
    pub turns: u32,
    pub tokens: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct ProviderActivity {
    pub provider: &'static str,
    pub tasks: u32,
    pub days: Vec<DayActivity>,
    /// Turns started at each local hour, 0 to 23.
    pub hours: [u32; 24],
    /// API-equivalent cost recorded in the selected period, never subscription billing.
    pub cost_usd: Option<f64>,
    pub cost_complete: bool,
}
