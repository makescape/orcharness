//! What the window reads of an engine's accounts and of setting one up: quota windows,
//! the end of a sign-in, a terminal login, an installation's progress.
use serde::Serialize;

#[derive(Debug, Clone, PartialEq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct UsageWindow {
    pub id: String,
    /// Limit name as the provider gives it (`codex`, `five_hour`…).
    pub limit: String,
    pub minutes: Option<i64>,
    /// Percent of the window used; `None` once the window has reset since.
    pub used: Option<f64>,
    pub resets_at_ms: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct ConfiguredView {
    pub providers: Vec<String>,
    pub file: String,
}

/// How a sign-in from the window ended. A cancel is the user's choice, not an error.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub enum LoginEnd {
    Connected,
    Cancelled,
}

/// A ChatGPT sign-in by device code (Linux): open `url` on any device and type `code`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct DeviceCode {
    pub url: String,
    pub code: String,
}

/// A login opened in a terminal, or the command to run it by hand.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct TerminalLogin {
    /// The terminal that opened it; `None`: none here, the window shows `command`.
    pub terminal: Option<String>,
    /// The same login, run by hand in any terminal.
    pub command: String,
    /// Why the terminal did not open, when it failed.
    pub error: Option<String>,
    /// The login script on its machine: what the window runs through `ssh -t` for a
    /// machine reached over SSH.
    pub script: String,
}

/// Where an installation stands; `total` is unknown without `Content-Length`.
#[derive(Debug, Clone, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct InstallProgress {
    pub received: u64,
    pub total: Option<u64>,
}
