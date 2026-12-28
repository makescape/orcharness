//! What a task changed: the diff between its base commit and its latest checkpoint.
use serde::{Deserialize, Serialize};

/// A checked linked worktree of a local Kernel task. Only the task ID is input.
/// An old checkout without a recorded identity cannot produce this answer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct WorktreeProof {
    /// Owner of the checkout.
    pub task_id: String,
    /// Sequence and timestamp of task.created.
    pub created: i64,
    /// Milliseconds since the Unix epoch.
    pub created_ms: i64,
    /// Sequence of the creation or most recent explicit recreation.
    pub generation: i64,
    /// Canonical path of the project.
    pub origin: String,
    /// Canonical path of this checkout.
    pub folder: String,
    /// Canonical Git administration directory of this checkout.
    pub admin_dir: String,
    /// Opaque directory identity, stable across ordinary edits.
    pub identity: String,
}

/// One line of a file's diff.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct DiffLine {
    /// Line number before / after; `None` on the side where it does not exist.
    pub a: Option<u32>,
    /// See `a`.
    pub b: Option<u32>,
    /// ` `, `+` or `-`.
    #[cfg_attr(test, ts(type = r#"" " | "+" | "-""#))]
    pub kind: String,
    /// The line's text, without its end-of-line.
    pub text: String,
}

/// One file the task changed.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct FileChange {
    /// Relative to the repository root, with `/`.
    pub path: String,
    /// Original path of a rename reported by Git. Omitted on older hosts and for other changes.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub old_path: Option<String>,
    /// `A`, `M`, `D` or `R`.
    #[cfg_attr(test, ts(type = r#""A" | "M" | "D" | "R""#))]
    pub status: String,
    /// Lines added.
    pub add: u32,
    /// Lines removed.
    pub del: u32,
    /// `true` for a binary file: `lines` is empty.
    pub binary: bool,
    /// The diff's lines, with their context.
    pub lines: Vec<DiffLine>,
}

#[test]
fn dev_ins_88_the_previous_path_is_an_optional_member() {
    use ts_rs::TS as _;
    let declaration = FileChange::decl(&ts_rs::Config::new());
    assert!(declaration.contains("oldPath?: string"), "{declaration}");
}

/// Whether the changes could be read. The two others are not errors: the window
/// says them once instead of retrying.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub enum ChangesState {
    /// The changes were read.
    Ready,
    /// The task is not in the journal yet: asked in the first instant of its
    /// start. `repo` and `base` are empty.
    Starting,
    /// The folder of the task is gone from the disk: nothing to read in it.
    FolderMissing,
}

/// An interrupted application whose outcome must be reconciled before another apply.
#[derive(Debug, Clone, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct ApplyRecovery {
    /// `before`, `after`, or `uncertain`; observation only, no patch is applied.
    #[cfg_attr(test, ts(type = r#""before" | "after" | "uncertain""#))]
    pub state: String,
    /// What the files on disk show, in a sentence.
    pub reason: String,
    /// What the user should do next, in a sentence.
    pub action: String,
    /// The checkpoint the interrupted apply was bringing in.
    pub checkpoint: Option<String>,
}

/// The answer of `harness_changes`: what a task changed against its base.
#[derive(Debug, Clone, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct Changes {
    /// Whether the changes could be read.
    pub state: ChangesState,
    /// The repository the task works on.
    pub repo: String,
    /// The commit the task started from. On Bash, the last one that came from elsewhere since
    /// (a pull), so that the changes are the session's; empty when there was none.
    pub base: String,
    /// `None` until the first checkpoint: nothing changed yet.
    pub checkpoint: Option<String>,
    /// The last checkpoint brought into the repository, if any.
    pub applied: Option<String>,
    /// Present when an apply was interrupted and must be reconciled first.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub apply_recovery: Option<ApplyRecovery>,
    /// The changed files.
    pub files: Vec<FileChange>,
    /// The list is not whole. More diff lines than the host sends (4,000): the last files are
    /// cut. On Bash, also commits of the session that nothing tells from those of others.
    pub truncated: bool,
    /// In a session with rights by folder, the additional folders: everything above is the
    /// project's alone (`primary`).
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub roots: Option<Vec<crate::roots::RootChanges>>,
}

/// Optional `turnChanges` of Bash's `harness_changes`. Only measured, visible
/// turns of this session. `latest` need not be available.
#[derive(Debug, PartialEq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct TurnChangesIndex {
    /// Sequence of the session creation event.
    pub created: u64,
    /// Timestamp of that event, in milliseconds.
    pub created_ms: u64,
    /// Visible measured turns, in ascending order.
    pub available: Vec<u32>,
    /// Last visible finished turn, even if it could not be measured.
    pub latest: Option<u32>,
    /// Present after the first retention decision. Otherwise revision zero.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub retention: Option<TurnRetentionState>,
}

/// Retention is separate from the conversation revision and never changes the project.
#[derive(Debug, PartialEq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct TurnRetentionState {
    /// Last retention decision, including one to forget a measurement.
    pub revision: u32,
    /// Visible retained turns in ascending order, a subset of `available`.
    pub retained: Vec<u32>,
}

/// An explicit user choice on a displayed measurement, only under turnRetentionProtocol 1.
#[derive(Debug, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TurnRetentionCall {
    /// ID of the original session.
    pub task_id: String,
    /// Physical turn displayed to the user.
    pub turn: u32,
    /// Sequence of the session creation event.
    pub created: u64,
    /// Timestamp of that event, in milliseconds.
    pub created_ms: u64,
    /// Revision from the index. A repeated decision never extends the original deadline.
    pub expected_revision: u32,
    /// Keep the report for at most 24 hours, or remove its private copy.
    pub retain: bool,
}

/// The committed decision for this exact session and turn.
#[derive(Debug, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct TurnRetentionReceipt {
    /// ID of the original session.
    pub task_id: String,
    /// Physical turn of the measurement.
    pub turn: u32,
    /// Sequence of the session creation event.
    pub created: u64,
    /// Timestamp of that event, in milliseconds.
    pub created_ms: u64,
    /// Committed retention revision.
    pub revision: u32,
    /// Whether this operation retained the measurement.
    pub retained: bool,
}

/// Read a measured Bash turn by its physical number and session creation.
/// There is deliberately no filesystem path, revision, or patch in this request.
#[derive(Debug, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TurnChangesCall {
    /// ID of the original session.
    pub task_id: String,
    /// Physical turn number (positive, never renumbered by a conversation edit).
    pub turn: u32,
    /// Sequence of the session creation event.
    pub created: u64,
    /// Timestamp of that event, in milliseconds.
    pub created_ms: u64,
}

/// Two observations around a turn, not a Git checkpoint. Concurrent
/// writes to the same folder can also be present. No restore is implied.
#[derive(Debug, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct TurnChanges {
    /// ID of the original session.
    pub task_id: String,
    /// Physical turn number (positive, never renumbered by a conversation edit).
    pub turn: u32,
    /// Sequence of the session creation event.
    pub created: u64,
    /// Timestamp of that event, in milliseconds.
    pub created_ms: u64,
    /// Verified session folder, which all file paths are relative to.
    pub repo: String,
    /// Differences between the two observations.
    pub files: Vec<FileChange>,
    /// Files whose two visible states could not be compared within bounds.
    pub omitted: u32,
}
