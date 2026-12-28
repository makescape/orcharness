//! Releasing the worktree of a closed session against a preview of it
//! (`harness_worktree_release_preview`, then `harness_worktree_release` with its token).
//!
//! Both methods are older than this: without a token, the second one answers as it always
//! did, and the first one answers these fields beside its `status`.

use serde::{Deserialize, Serialize};

/// Attested releases, announced in `harness_status`. An older host serves both methods but
/// ignores the token and removes what it finds: check this before sending one.
#[derive(Debug, Default, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct WorktreeReleaseCapabilities {
    /// Version 1: the preview gives a token, and a release under it holds the guarantees
    /// the preview names.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub worktree_release_protocol: Option<u32>,
}

/// `harness_worktree_release`.
#[derive(Debug, Clone, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct WorktreeReleaseCall {
    /// The session.
    pub task_id: String,
    /// The token of the preview the user confirmed. Absent: the release of an older client,
    /// checked when asked, tied to no preview.
    #[serde(default)]
    #[cfg_attr(test, ts(optional = nullable))]
    pub preview_token: Option<String>,
    /// The user gives up the ignored files the preview showed (`ignoredGroups`), but the
    /// private ones, which always keep the worktree. Only with `previewToken`. Absent: any
    /// ignored file keeps it.
    #[serde(default)]
    #[cfg_attr(test, ts(optional = nullable))]
    pub discard_ignored: Option<bool>,
}

/// What a release under a token guarantees.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct WorktreeReleaseGuarantees {
    /// The check and the removal run under one exclusive lock of the session and its project.
    pub exclusive: bool,
    /// The worktree is read again there and compared with the preview.
    pub revalidated: bool,
    /// Anything that differs keeps it.
    pub keeps_on_drift: bool,
}

/// A release that took place, the same at every reading.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct WorktreeReleaseReceipt {
    /// Its name.
    pub receipt: String,
    /// The folder that was removed.
    pub path: String,
    /// The commit the worktree is made again from when the session is reopened.
    pub checkpoint: String,
}

/// A point the session can come back to.
#[derive(Debug, Clone, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct WorktreeRecoveryPoint {
    /// Its name.
    pub name: String,
    /// Its changes are found out of the session: applied to the project, or on a branch.
    pub saved: bool,
}

/// The ignored files of one folder.
#[derive(Debug, Clone, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct WorktreeIgnoredGroup {
    /// The folder, with a final `/`; `./` for the worktree itself.
    pub path: String,
    /// The folder is ignored whole; otherwise, only the files counted here are.
    pub whole: bool,
    /// Files in it, at any depth.
    pub files: u64,
    /// The sum of their lengths, in bytes: what the disk gets back may differ (blocks, files
    /// shared by a package manager).
    pub bytes: u64,
}

/// A branch that holds the very files of the last checkpoint.
#[derive(Debug, Clone, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct WorktreePublication {
    /// The branch, local (`feature`) or remote-tracking (`origin/feature`).
    pub branch: String,
    /// The commit it reaches, with these files.
    pub commit: String,
}

/// What occupies the worktree.
#[derive(Debug, Clone, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct WorktreeActivity {
    /// `operation`: of git or of the harness. Other kinds may come: each one holds it.
    pub kind: &'static str,
    /// What to show.
    pub label: String,
}

/// The fields `harness_worktree_release_preview` answers beside `status`. A list holds 1,000
/// names at most, then a last entry that counts the others.
#[derive(Debug, Clone, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct WorktreeCopyView {
    /// The session.
    pub task_id: String,
    /// The folder.
    pub path: String,
    /// A worktree the harness made. `false`: a folder worked in place, never released, and
    /// whose files are not listed here.
    pub managed: bool,
    /// The session is closed.
    pub task_closed: bool,
    /// The branch checked out there; a session starts detached, without one.
    pub branch: Option<String>,
    /// The commit checked out there.
    pub head: Option<String>,
    /// Tracked files that differ from the last checkpoint, or whose staged version is nowhere
    /// else.
    pub tracked: Vec<String>,
    /// Untracked files.
    pub untracked: Vec<String>,
    /// Ignored files and folders, as git names them. They keep the worktree unless the release
    /// says `discardIgnored`.
    pub ignored: Vec<String>,
    /// The same files by folder, the largest first: what `discardIgnored` gives up.
    pub ignored_groups: Vec<WorktreeIgnoredGroup>,
    /// How many ignored files there are, all folders together.
    pub ignored_files: u64,
    /// The sum of their lengths, in bytes.
    pub ignored_bytes: u64,
    /// Ignored files that hold secrets (`.env`, keys): they keep the worktree, whatever the
    /// release says. Each is in `unrecoverable` too.
    pub ignored_private: Vec<String>,
    /// Submodules with anything in their folder.
    pub submodules: Vec<String>,
    /// Those of the tracked and untracked files that are symbolic links, with what they name.
    pub links: Vec<String>,
    /// What nothing else holds, and always keeps the worktree: commits without a ref, a nested
    /// repository, a folder that cannot be read, private files.
    pub unrecoverable: Vec<String>,
    /// The last checkpoint, and whether its changes are found out of the session.
    pub recovery: Vec<WorktreeRecoveryPoint>,
    /// The branch where these changes are, if one holds the very same files.
    pub published: Option<WorktreePublication>,
    /// What occupies it.
    pub activities: Vec<WorktreeActivity>,
    /// Other sessions that work in it.
    pub shared_with: Vec<String>,
    /// What a release leaves.
    pub kept: Vec<String>,
    /// It was released already: nothing above is left to lose.
    pub released: Option<WorktreeReleaseReceipt>,
    /// To give to `harness_worktree_release`; absent once released.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub preview_token: Option<String>,
    /// When the token ends, in Unix milliseconds.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub expires_at_ms: Option<i64>,
    /// What a release under the token holds.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub guarantees: Option<WorktreeReleaseGuarantees>,
}

/// Why a worktree was kept. Other values may come: each one means it is still there.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "snake_case")]
pub enum WorktreeKeptReason {
    /// It is not what the preview showed, or the token is of another session.
    Changed,
    /// Something is under way there, or on the session.
    Busy,
    /// Another session works in it.
    Shared,
    /// It is not a worktree of the harness.
    NotManaged,
    /// The session is open.
    NotClosed,
    /// The token ended, or this host does not know it (it stopped since).
    Expired,
    /// It holds something nothing else does.
    Unrecoverable,
}

/// The answer of `harness_worktree_release` under a token.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum WorktreeReleaseReply {
    /// The worktree is gone; asked again under the same token, the same receipt.
    Released(WorktreeReleaseReceipt),
    /// The worktree is there, untouched.
    Kept {
        /// Why.
        reason: WorktreeKeptReason,
        /// What was found, by name.
        detail: String,
    },
}
