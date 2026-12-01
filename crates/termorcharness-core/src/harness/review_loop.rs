//! RETIRED(wp6): the worker review loop (`review.loop`) is gone. What stays is the
//! surface the RPC layer still names until the sweep removes it; it refuses every call.
use crate::harness::{Harness, HarnessError};
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// RETIRED(wp6): kept while `harness_review_remark` still parses it.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Anchor {
    Message {
        seq: i64,
    },
    Diff {
        checkpoint: String,
        path: String,
        line: u32,
    },
}

impl Harness {
    /// RETIRED(wp6): always off.
    pub fn review_loop_enabled(&self) -> bool {
        false
    }

    /// RETIRED(wp6): refuses, the review loop is gone.
    pub fn add_worker_remark(
        &self,
        _worker: &str,
        _anchor: Anchor,
        _text: &str,
    ) -> Result<Value, HarnessError> {
        Err(HarnessError::ReviewRemark(
            "La boucle de revue n’existe plus".into(),
        ))
    }
}
