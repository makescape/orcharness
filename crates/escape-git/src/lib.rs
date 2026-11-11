//! Detached worktree per task and one checkpoint per turn, stored as a commit
//! under `refs/escape/checkpoints/<task>`. The user's branches, index and
//! working tree are never touched; repository hooks and fsmonitor never run.
//!
//! - [`files`]: what git sees in a worktree, for search (listings, blobs)
//! - `restore`, `fork`: back to a checkpoint, or a new task started from one

mod apply;
mod checkpoint;
mod command;
mod fork;
mod remove;
mod restore;
mod worktree;

pub use apply::{apply_changes, ApplyError};
pub use checkpoint::{read_history, Checkpoint, FileChange};
pub use command::forget_separate;
pub(crate) use command::resolved;
pub use fork::export_tree;
pub use remove::{remove_checkpoints, remove_task};
pub use restore::Restored;
pub use worktree::{common_dir, current_branch, has_commit, validate_task_id, Worktree};

use crate::command::{command, failed, git, git_raw};
use std::path::PathBuf;

pub mod files;

#[derive(Debug, thiserror::Error)]
pub enum GitError {
    #[error("git introuvable : {0}")]
    Spawn(std::io::Error),
    #[error("git {command} : {stderr}")]
    Failed { command: String, stderr: String },
    #[error("identifiant de tâche invalide : {0}")]
    InvalidTaskId(String),
    #[error("suppression de {0} : {1}")]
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
        std::fs::write(repo.join("README.md"), "bonjour\n").unwrap();
        std::fs::write(repo.join(".gitignore"), "ignored/\n").unwrap();
        git(&repo, ["add", "."], &[]).unwrap();
        git(&repo, ["commit", "-q", "-m", "init"], &identity).unwrap();
        repo
    }
}
