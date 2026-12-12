//! What the window reads of an engine's accounts and of setting one up: quota windows,
//! the end of a sign-in, a terminal login, an installation's progress.
use serde::Serialize;

/// One quota window of an engine account, as its provider reports it.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct UsageWindow {
    /// Stable key of the window in the view: `<limit>-<slot>` (`codex-primary`…).
    pub id: String,
    /// Limit name as the provider gives it (`codex`, `five_hour`…).
    pub limit: String,
    /// Length of the window in minutes, when the provider gives it.
    pub minutes: Option<i64>,
    /// Percent of the window used; `None` once the window has reset since.
    pub used: Option<f64>,
    /// When the window resets, in Unix milliseconds.
    pub resets_at_ms: Option<i64>,
}

/// Providers declared in the agent's own configuration file but not connected yet.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct ConfiguredView {
    /// Identifiers of those providers.
    pub providers: Vec<String>,
    /// The configuration file that declares them, as a path.
    pub file: String,
}

/// How a sign-in from the window ended. A cancel is the user's choice, not an error.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub enum LoginEnd {
    /// The account is signed in.
    Connected,
    /// The user closed the sign-in before it ended.
    Cancelled,
}

/// An explicit ChatGPT sign-in method from the engine's `loginMethods` list.
/// Omit `loginMethod` on `harness_login` for the daemon's platform default.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, serde::Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub enum LoginMethod {
    /// Ask the official CLI to handle its local browser callback.
    Browser,
    /// Display a link and a one-time code, including from another machine.
    Device,
}

/// A ChatGPT sign-in by device code: open `url` on any device and type `code`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct DeviceCode {
    /// The page to open.
    pub url: String,
    /// The code to type on that page.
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
    /// Bytes received so far.
    pub received: u64,
    /// Size of the download, when the server announced it.
    pub total: Option<u64>,
}
