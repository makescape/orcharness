//! What a task changed: the diff between its base commit and its latest checkpoint.
use serde::Serialize;

/// One line of a file's diff.
#[derive(Debug, Clone, PartialEq, Serialize)]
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
#[derive(Debug, Clone, PartialEq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct FileChange {
    /// Relative to the repository root, with `/`.
    pub path: String,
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
    /// The commit the task started from.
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
    /// More diff lines than the host sends (4,000): the last files are cut.
    pub truncated: bool,
}
