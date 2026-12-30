//! Detached worktree per task and one checkpoint per turn, stored as a commit
//! under `refs/orcharness/checkpoints/<task>`. The user's branches, index and
//! working tree are never touched; repository hooks and fsmonitor never run.
//!
//! - [`files`]: what git sees in a worktree, for search (listings, blobs)
//! - `restore`, `fork`: back to a checkpoint, or a new task started from one
//! - `variant`: the files a new task starts from when the user keeps them
//! - `entries`: some files of a checkpoint, one by one
//! - `copies`: a linked worktree beside the user's checkout, with its files of now or then
//! - `rebase`: the work of a task replayed on the project's current commit
//! - `frozen`: the settings of a repository, read once for the commands that follow them
//! - `submodules`: the repositories beneath a work tree, which git never enters
//! - `inventory`, `ignored`: what removing a worktree would lose, and its removal in two steps
//! - [`publish`]: a task's change as one commit on a new branch pushed to `origin`
//! - [`fetch_tree`]: the files of a repository of anybody's, read as data and never checked out
#![deny(missing_docs)]

mod apply;
mod checkpoint;
mod command;
mod copies;
mod entries;
pub mod fetch_tree;
mod fork;
mod frozen;
mod ignored;
mod inventory;
mod limits;
mod merge_tree;
mod pair;
pub mod publish;
mod rebase;
mod remove;
mod reset;
mod restore;
mod submodules;
mod variant;
mod worktree;

pub use apply::{
    apply_changes, matches_apply_image, pin_apply_commits, pin_apply_images, prepare_apply,
    validate_apply_images, worker_diff_preview, ApplyError, ApplyImages,
};
pub use checkpoint::{
    read_history, read_history_bytes, read_history_prefix, Checkpoint, FileChange,
};
pub(crate) use command::resolved;
pub use command::{forget_separate, user_identity};
pub use copies::{
    in_copy, leave_beside, remove_copy, remove_cut_copy, Checkout, CopyFiles, CopyHolds, NoCheckout,
};
pub use entries::{Entry, Side};
pub use fork::export_tree;
pub use frozen::keep_settings_beneath;
pub use ignored::{Ignored, IgnoredDrift, IgnoredGroup};
pub use inventory::{branch_holding, Aside, Inventory};
pub use pair::diff_pair;
pub use rebase::{
    check_merge_tree, dirty_files, files_with_markers, merge_trees, project_head, LaidOut, Merged,
    MERGE_TREE_MIN,
};
pub use remove::{remove_checkpoints, remove_task};
pub use reset::reset_repository;
pub use restore::Restored;
pub use worktree::{
    common_dir, config_includes, current_branch, has_commit, is_repository, repository_root,
    validate_task_id, Includes, Worktree, GENERATED_FOLDERS,
};

use crate::command::{failed, git, git_raw};
use std::path::PathBuf;

pub mod files;

// U+017F (long s) case-folds to ASCII s on case-insensitive APFS. Git's
// icase pathspec does not fold it, so include the long-s spelling explicitly.
// Keep this list fixed: discovering names from the worktree would race writers.
pub(crate) const ATTACHMENT_NAMES: [&str; 6] = [
    ".orcharness-attachments",
    ".orcharness-attachmentſ",
    // Protect existing worktrees against accidentally publishing earlier attachments.
    ".termorch-attachments",
    ".termorch-attachmentſ",
    ".termorcharness-attachments",
    ".termorcharness-attachmentſ",
];

/// A host-owned attachment directory, independent of worktree ignore rules.
pub fn is_attachment_path(path: &str) -> bool {
    path.split('/').next().is_some_and(|part| {
        ATTACHMENT_NAMES
            .iter()
            .any(|reserved| part.eq_ignore_ascii_case(reserved))
    })
}

/// Failure of a local Git operation on a project or task checkout.
#[derive(Debug, thiserror::Error)]
pub enum GitError {
    /// Git could not be started.
    #[error("git not found: {0}")]
    Spawn(std::io::Error),
    /// Git exited unsuccessfully or its result violated the operation's requirements.
    #[error("git {command}: {stderr}")]
    Failed {
        /// Git operation or command that failed.
        command: String,
        /// Diagnostic from Git or the caller's validation.
        stderr: String,
    },
    /// The task identifier cannot safely name a checkout or ref.
    #[error("invalid task id: {0}")]
    InvalidTaskId(String),
    /// The task's starting tree already tracks paths reserved for attachments.
    #[error("the start commit tracks .orcharness-attachments: remove these files from the project's index before creating a checkpoint")]
    TrackedAttachments,
    /// The worktree could not be moved aside to be released: nothing of it changed.
    #[error("the folder cannot be moved, it may be in use: {0}")]
    InUse(std::io::Error),
    /// The named task file or directory could not be removed.
    #[error("removing {0}: {1}")]
    Remove(PathBuf, std::io::Error),
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::checkpoint::IDENTITY;
    use std::ffi::OsStr;
    use std::path::Path;

    pub fn init_repo(dir: &Path) -> PathBuf {
        let repo = dir.join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        let identity: Vec<(&str, &OsStr)> =
            IDENTITY.iter().map(|(k, v)| (*k, OsStr::new(*v))).collect();
        git(&repo, ["init", "-q", "-b", "main"], &[]).unwrap();
        // Whatever the machine says (Git for Windows sets it system-wide): the
        // tests compare the files of this checkout byte for byte.
        git(&repo, ["config", "core.autocrlf", "false"], &[]).unwrap();
        git(&repo, ["config", "core.eol", "lf"], &[]).unwrap();
        std::fs::write(repo.join("README.md"), "bonjour\n").unwrap();
        std::fs::write(repo.join(".gitignore"), "ignored/\n").unwrap();
        git(&repo, ["add", "."], &[]).unwrap();
        git(&repo, ["commit", "-q", "-m", "init"], &identity).unwrap();
        repo
    }
}
