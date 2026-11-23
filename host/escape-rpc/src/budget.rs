//! Coordinator-owned budget controls.
use serde::{Deserialize, Serialize};

#[derive(Debug, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct BudgetSet {
    pub task_id: String,
    pub tokens: Option<u64>,
    pub usd: Option<f64>,
    pub shared: bool,
}

#[derive(Debug, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct PoolView {
    pub tokens: Option<u64>,
    pub usd: Option<f64>,
    pub known_tokens: u64,
    pub known_usd: f64,
    pub tokens_complete: bool,
    pub usd_complete: bool,
}
