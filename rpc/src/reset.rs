//! Factory reset of this machine. The desktop acknowledges its own storage separately.
use serde::{Deserialize, Serialize};

/// The request of `harness_factory_reset`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct FactoryReset {
    /// Must name the directory this host opened.
    pub data_dir: String,
}

/// Where a factory reset stands; a reset interrupted halfway resumes from it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct ResetReport {
    /// The data directory that is reset.
    pub data_dir: String,
    /// Where its content was moved before being purged.
    pub quarantine: String,
    /// The phases done, in order (`gate`, `sessions`, `claude_logout`, `keychain`, `git`, `quarantine`, `purge`).
    pub phases_done: Vec<String>,
    /// Named resources requiring manual cleanup; completion can be partial.
    pub leftovers: Vec<String>,
}
