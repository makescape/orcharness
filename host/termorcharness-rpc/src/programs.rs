//! What a machine says of an engine's program (`harness_engine_maintenance`) and of its
//! update (`harness_engine_update`): compatibility, the manifest in use, termorcharness's copy,
//! where an update goes and what it did.
use serde::{Deserialize, Serialize};

/// How a program version stands with this termorcharness.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "lowercase")]
#[cfg_attr(test, ts(rename = "CompatibilityStatus"))]
pub enum Status {
    /// Checked by a contract test: termorcharness runs it.
    Supported,
    /// Runs, with part of what termorcharness expects.
    Graceful,
    /// Out of the range this termorcharness supports.
    Unsupported,
    /// Known not to work with this termorcharness.
    Broken,
    /// Nobody checked it.
    Unknown,
}

/// What the window reads of a program's version.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct Compatibility {
    pub status: Status,
    /// Said to the user, in French; `None` for a supported version.
    pub message: Option<String>,
    pub recommended_version: Option<String>,
    pub recommended_range: Option<String>,
}

/// Where the manifest in use comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "lowercase")]
#[cfg_attr(test, ts(rename = "ManifestOrigin"))]
pub enum Origin {
    /// Built into this termorcharness: the only origin since 0.2.13.
    Embedded,
    /// Read online by this process; no longer produced since 0.2.13 (kept for the contract).
    Online,
    /// Read online before, kept in the data directory; no longer produced since 0.2.13.
    Cache,
}

/// Where the chosen program comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "lowercase")]
#[cfg_attr(test, ts(rename = "ProgramSource"))]
pub enum Source {
    /// The machine's own: along the PATH, or named by its variable.
    Machine,
    /// termorcharness's copy, in the data directory.
    Termorcharness,
    /// None that termorcharness runs: to install.
    Missing,
}

/// A program seen on the machine.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct ProgramView {
    pub path: String,
    pub version: Option<String>,
    pub compatibility: Compatibility,
}

/// termorcharness's copy of the engine's validated version.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct ManagedView {
    /// termorcharness installs this engine here (Codex, OpenCode); never Claude Code.
    pub available: bool,
    pub installed: bool,
    /// The version of the copy, installed or to install.
    pub version: Option<String>,
    /// Where it is, or would be.
    pub path: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct ManifestView {
    pub version: u64,
    pub updated_at: Option<String>,
    pub origin: Origin,
}

/// What termorcharness runs of the engine once the update is over.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "snake_case")]
pub enum Afterwards {
    /// The updated program: a supported version, or an engine that runs any (Claude Code).
    Taken,
    /// termorcharness stops taking the machine's program and runs its own copy.
    TermorcharnessCopy,
    /// termorcharness has no program of this engine on this machine any more.
    Nothing,
    /// termorcharness did not take the machine's program and still does not: nothing changes.
    Unchanged,
}

/// Where the update of the machine's program goes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
#[cfg_attr(test, ts(rename = "UpdateTarget"))]
pub struct Target {
    /// The version installed; `None` when the last published one is not known.
    pub version: Option<String>,
    /// The installer is asked for [`Self::version`], the recommended one, not for the latest.
    pub pinned: bool,
    pub afterwards: Afterwards,
    /// Said before the click, in French; `None` when there is nothing to say.
    pub note: Option<String>,
    /// Not a plain action: termorcharness will not take the program afterwards. The window asks
    /// again, and `harness_engine_update` refuses it without `confirmed`.
    pub confirm: bool,
}

/// What an update did, as `harness_engine_update` returns it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct UpdateOutcome {
    /// The command ended well.
    pub ok: bool,
    /// `x.y.z` read by `--version` before and after; `None` when it said none.
    pub before: Option<String>,
    pub after: Option<String>,
    /// The end of what it printed, errors first, without colors nor secrets.
    pub output: String,
    pub error: Option<String>,
}

/// Where an installed version stands against the last published one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "snake_case")]
#[cfg_attr(test, ts(rename = "UpdateAdvisory"))]
pub enum Advisory {
    BehindLatest,
    Current,
    Unknown,
}

/// A tool the owner's update goes through, never updated without it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub enum ManualVia {
    /// A version manager: its configuration pins the version.
    Mise,
    /// `claude update` from a WinGet install ends well without updating anything.
    Winget,
    /// Its folder is writable by administrators only.
    Chocolatey,
}
