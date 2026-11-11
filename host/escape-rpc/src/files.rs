//! The files of a task beside the thread (preview, explorer) and the folders of a
//! remote machine, to choose a project from the app.
use serde::Serialize;

#[derive(Debug, Clone, PartialEq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct TaskFile {
    /// Relative to the task's folder.
    pub path: String,
    pub content: String,
    pub binary: bool,
    pub truncated: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "lowercase")]
#[cfg_attr(test, ts(rename = "DirEntryKind"))]
pub enum Kind {
    Dir,
    File,
    Symlink,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct DirEntry {
    pub name: String,
    /// Relative to the task's folder, with `/`.
    pub path: String,
    pub kind: Kind,
    /// Left out of git by a `.gitignore` or the user's global excludes.
    pub ignored: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct TaskDir {
    /// Relative to the task's folder, `""` for the folder itself.
    pub path: String,
    /// Folders first, then by name whatever its case.
    pub entries: Vec<DirEntry>,
    /// More than `MAX_ENTRIES`: the system's first ones are listed.
    pub truncated: bool,
}

#[derive(Debug, PartialEq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct BrowseEntry {
    pub name: String,
    pub path: String,
    pub git: bool,
}

#[derive(Debug, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct Browse {
    /// The folder read, an absolute path.
    pub parent: String,
    pub entries: Vec<BrowseEntry>,
}
