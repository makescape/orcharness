//! The files of a task beside the thread (preview, explorer) and the folders of a
//! remote machine, to choose a project from the app.
use serde::Serialize;

/// One file of a task's folder, read for a preview.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct TaskFile {
    /// Relative to the task's folder.
    pub path: String,
    /// The text read; empty for a binary file.
    pub content: String,
    /// `true` when the file is not text.
    pub binary: bool,
    /// The file is larger than 1 MiB: `content` holds its start only.
    pub truncated: bool,
}

/// What a folder entry is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "lowercase")]
#[cfg_attr(test, ts(rename = "DirEntryKind"))]
pub enum Kind {
    /// A folder.
    Dir,
    /// A regular file.
    File,
    /// A symbolic link, never followed.
    Symlink,
}

/// One entry of a task's folder.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct DirEntry {
    /// The entry's name.
    pub name: String,
    /// Relative to the task's folder, with `/`.
    pub path: String,
    /// What the entry is.
    pub kind: Kind,
    /// Left out of git by a `.gitignore` or the user's global excludes.
    pub ignored: bool,
}

/// One folder of a task, for the explorer.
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

/// One folder of a remote machine, offered as a project.
#[derive(Debug, PartialEq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct BrowseEntry {
    /// The folder's name.
    pub name: String,
    /// Its absolute path.
    pub path: String,
    /// `true` when it is a Git repository.
    pub git: bool,
}

/// The answer of `harness_browse`: the folders of one folder of a remote machine.
#[derive(Debug, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct Browse {
    /// The folder read, an absolute path.
    pub parent: String,
    /// Its subfolders.
    pub entries: Vec<BrowseEntry>,
}
