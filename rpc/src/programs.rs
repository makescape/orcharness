//! What a machine says of an engine's program (`harness_engine_maintenance`) and of its
//! update (`harness_engine_update`): compatibility, the manifest in use, orcharness's copy,
//! where an update goes and what it did.
use serde::{Deserialize, Serialize};

/// How a program version stands with this orcharness.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "lowercase")]
#[cfg_attr(test, ts(rename = "CompatibilityStatus"))]
pub enum Status {
    /// Checked by a contract test: orcharness runs it.
    Supported,
    /// Runs, with part of what orcharness expects.
    Graceful,
    /// Out of the range this orcharness supports.
    Unsupported,
    /// Known not to work with this orcharness.
    Broken,
    /// Nobody checked it.
    Unknown,
}

/// What the window reads of a program's version.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct Compatibility {
    /// How the version stands.
    pub status: Status,
    /// Said to the user, in French; `None` for a supported version.
    pub message: Option<String>,
    /// The version to install for a supported run, when known.
    pub recommended_version: Option<String>,
    /// The range of versions this orcharness supports, as a semver range.
    pub recommended_range: Option<String>,
}

/// Where the manifest in use comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "lowercase")]
#[cfg_attr(test, ts(rename = "ManifestOrigin"))]
pub enum Origin {
    /// Built into this orcharness: the only origin since 0.2.13.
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
    /// orcharness's copy, in the data directory.
    Orcharness,
    /// None that orcharness runs: to install.
    Missing,
}

/// A program seen on the machine.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct ProgramView {
    /// Where the program is.
    pub path: String,
    /// Its version as it reports it; `None` when it gave none.
    pub version: Option<String>,
    /// How that version stands with this orcharness.
    pub compatibility: Compatibility,
}

/// orcharness's copy of the engine's validated version.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct ManagedView {
    /// orcharness installs this engine here (Codex, OpenCode); never Claude Code.
    pub available: bool,
    /// The copy is on disk.
    pub installed: bool,
    /// The version of the copy, installed or to install.
    pub version: Option<String>,
    /// Where it is, or would be.
    pub path: Option<String>,
}

/// The compatibility manifest in use.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct ManifestView {
    /// Its format version.
    pub version: u64,
    /// When it was last updated, as written in it.
    pub updated_at: Option<String>,
    /// Where it comes from.
    pub origin: Origin,
}

/// What orcharness runs of the engine once the update is over.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "snake_case")]
pub enum Afterwards {
    /// The updated program: a supported version, or an engine that runs any (Claude Code).
    Taken,
    /// orcharness stops taking the machine's program and runs its own copy.
    OrcharnessCopy,
    /// orcharness has no program of this engine on this machine any more.
    Nothing,
    /// orcharness did not take the machine's program and still does not: nothing changes.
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
    /// What orcharness runs of the engine afterwards.
    pub afterwards: Afterwards,
    /// Said before the click, in French; `None` when there is nothing to say.
    pub note: Option<String>,
    /// Not a plain action: orcharness will not take the program afterwards. The window asks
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
    /// See `before`.
    pub after: Option<String>,
    /// The end of what it printed, errors first, without colors nor secrets.
    pub output: String,
    /// Why the update failed, when it did.
    pub error: Option<String>,
}

/// Where an installed version stands against the last published one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "snake_case")]
#[cfg_attr(test, ts(rename = "UpdateAdvisory"))]
pub enum Advisory {
    /// A newer version is published.
    BehindLatest,
    /// The installed version is the last published one.
    Current,
    /// The last published version could not be read.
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
