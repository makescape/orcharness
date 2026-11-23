//! Factory reset of this machine. The desktop acknowledges its own storage separately.
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct FactoryReset {
    /// Must name the directory this host opened.
    pub data_dir: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct ResetReport {
    pub data_dir: String,
    pub quarantine: String,
    pub phases_done: Vec<String>,
    /// Named resources requiring manual cleanup; completion can be partial.
    pub leftovers: Vec<String>,
}
