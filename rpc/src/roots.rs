//! A session that works in several folders, with rights folder by folder
//! (`rootAttributionProtocol: 1`). It is asked for at start (`rootAttribution: 1` beside
//! `extraDirectories`). The project is written as in any session. An additional folder is
//! only read by the task's processes: the host writes there, one file per approval, and
//! the card names the folder (`Card.root`). The approval names it back (`rootId` of
//! `harness_answer`), so an answer shown for one folder is never spent on another.
//!
//! `harness_changes.roots` has what the task did in each additional folder, from what the
//! host wrote: not a comparison of the folder, which its user keeps working in.
//!
//! A host that does not announce the protocol refuses neither `rootAttribution` nor
//! `rootId`: it ignores them. A client checks the announcement first.

use crate::changes::FileChange;
use serde::{Deserialize, Serialize};

/// Whether the folder a root was chosen as is still at its path.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub enum RootState {
    /// The one chosen when the session started.
    Present,
    /// Nothing is there: its cards are refused, the other folders go on.
    Missing,
    /// Another folder has its path: refused in the same way.
    Replaced,
}

/// A folder of the session.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct SessionRoot {
    /// `primary` for the project. Stable as long as the session lives, reopened included.
    pub root_id: String,
    /// Canonical path when the session started.
    pub path: String,
    /// The project of the session, its only folder that can be applied or published.
    pub primary: bool,
    /// Read now.
    pub state: RootState,
}

/// `harness_session_roots`.
#[derive(Debug, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SessionRootsCall {
    /// The session.
    pub task_id: String,
}

/// Its answer.
#[derive(Debug, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct SessionRoots {
    /// The project first. `None` for a session without rights by folder.
    pub roots: Option<Vec<SessionRoot>>,
}

/// What moved in an additional folder while an MCP server ran a call. The server runs outside
/// the sandbox with rights of its own: nobody knows whose a change is, and nothing takes it back.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct RootObserved {
    /// The MCP server.
    pub server: String,
    /// Its tool.
    pub tool: String,
    /// Made, changed or removed meanwhile, relative to the folder; `.git` for a repository.
    pub files: Vec<String>,
    /// Not all of it: too many files, or folders of dependencies left out.
    pub partial: bool,
}

/// What the task did in one additional folder.
#[derive(Debug, Clone, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct RootChanges {
    /// The folder.
    pub root: SessionRoot,
    /// Its files, from what was there before the task's first write to its last one.
    /// Paths are relative to the folder.
    pub files: Vec<FileChange>,
    /// Those of `files` that are no longer what the task wrote: nothing takes them back.
    pub drifted: Vec<String>,
    /// More diff lines than the host sends: the last files are cut.
    pub truncated: bool,
    /// `expectedSeq` of a restore asked for from this view.
    pub seq: i64,
    /// A restore was interrupted: asked again with its own key, it ends.
    pub restoring: bool,
    /// What moved there during MCP calls, oldest first: none of it is in `files`.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    #[cfg_attr(test, ts(as = "Option<Vec<RootObserved>>", optional))]
    pub observed: Vec<RootObserved>,
}

/// `harness_root_restore`: takes back everything the task did in one additional folder,
/// between two turns. All of its files, or none.
#[derive(Debug, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RootRestoreCall {
    /// The session.
    pub task_id: String,
    /// Never `primary`: the turns of the project are taken back with `harness_undo_turn`.
    pub root_id: String,
    /// `RootChanges.seq` as the user saw it.
    pub expected_seq: i64,
    /// The same key reads the same receipt, and does nothing twice.
    pub idempotency_key: String,
}

/// Why nothing was taken back.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub enum RootRestoreRefusal {
    /// No such additional folder in this session.
    UnknownRoot,
    /// The folder is gone.
    Missing,
    /// Another folder has its path.
    Replaced,
    /// The task wrote there since the user looked, or another restore is unfinished.
    Changed,
    /// Files changed since the task wrote them (`paths`).
    Drifted,
    /// The task has nothing there.
    Nothing,
    /// The earlier version of `paths` can no longer be read.
    Unreadable,
}

/// The answer of `harness_root_restore`.
#[derive(Debug, Clone, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(
    tag = "status",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum RootRestoreResult {
    /// Done now, or earlier under the same key.
    Restored {
        /// The folder.
        root_id: String,
        /// The files that went back.
        files: Vec<String>,
        /// The event that says so.
        seq: i64,
    },
    /// Nothing was written.
    Refused {
        /// What refused.
        code: RootRestoreRefusal,
        /// In a sentence.
        reason: String,
        /// The files it is about, if any.
        paths: Vec<String>,
    },
}
