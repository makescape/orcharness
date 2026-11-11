//! What a task changed: the diff between its base commit and its latest checkpoint.
use serde::Serialize;

#[derive(Debug, Clone, PartialEq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct DiffLine {
    /// Line number before / after; `None` on the side where it does not exist.
    pub a: Option<u32>,
    pub b: Option<u32>,
    /// ` `, `+` or `-`.
    #[cfg_attr(test, ts(type = r#"" " | "+" | "-""#))]
    pub kind: String,
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct FileChange {
    pub path: String,
    /// `A`, `M`, `D` or `R`.
    #[cfg_attr(test, ts(type = r#""A" | "M" | "D" | "R""#))]
    pub status: String,
    pub add: u32,
    pub del: u32,
    pub binary: bool,
    pub lines: Vec<DiffLine>,
}

/// Whether the changes could be read. The two others are not errors: the window
/// says them once instead of retrying.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub enum ChangesState {
    Ready,
    /// The task is not in the journal yet: asked in the first instant of its
    /// start. `repo` and `base` are empty.
    Starting,
    /// The folder of the task is gone from the disk: nothing to read in it.
    FolderMissing,
}

#[derive(Debug, Clone, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct Changes {
    pub state: ChangesState,
    pub repo: String,
    pub base: String,
    /// `None` until the first checkpoint: nothing changed yet.
    pub checkpoint: Option<String>,
    /// The last checkpoint brought into the repository, if any.
    pub applied: Option<String>,
    pub files: Vec<FileChange>,
    pub truncated: bool,
}
