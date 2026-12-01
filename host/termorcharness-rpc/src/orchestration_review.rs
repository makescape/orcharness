//! Human remarks attached to a worker's message or diff.
use serde::{Deserialize, Serialize};

#[derive(Debug, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ReviewRemark {
    pub task_id: String,
    pub anchor: ReviewAnchor,
    pub text: String,
}

#[derive(Debug, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ReviewAnchor {
    Message {
        seq: i64,
    },
    Diff {
        checkpoint: String,
        path: String,
        line: u32,
    },
}
