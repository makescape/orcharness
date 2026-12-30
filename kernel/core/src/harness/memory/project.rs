//! The project a note belongs to: one answer for a folder, whichever harness works in it, and
//! whether in place or in a worktree. Read from the folders alone: git is not run in one a
//! kernel writes.
use super::MemoryError;
use crate::harness::placement::SESSIONS;
use crate::harness::{Harness, Task};
use orcharness_kernel_sandbox::{linked_repository, GIT_ENTRY};
use std::path::{Path, PathBuf};

impl Harness {
    /// The repository `folder` is in, all its worktrees being one project, else the folder.
    /// `None`: it is the folder of a session without a project.
    pub fn memory_project(&self, folder: &Path) -> Result<Option<PathBuf>, MemoryError> {
        let missing = MemoryError::Invalid("no folder at this path");
        if !folder.is_absolute() {
            return Err(MemoryError::Invalid("the folder needs an absolute path"));
        }
        let folder = orcharness_kernel_platform::canonicalize(folder)
            .ok()
            .filter(|folder| folder.is_dir())
            .ok_or(missing)?;
        let sessions =
            orcharness_kernel_platform::canonicalize(self.config.data_dir.join(SESSIONS));
        if sessions.is_ok_and(|sessions| folder.starts_with(sessions)) {
            return Ok(None);
        }
        Ok(Some(project_of(&folder)))
    }

    /// The project of a session: that of the folder the user opened, never of its copy.
    pub(in crate::harness) fn memory_project_of_task(&self, task: &Task) -> Option<PathBuf> {
        let folder = task.copied_from.as_deref().unwrap_or(&task.worktree.repo);
        self.memory_project(folder).ok().flatten()
    }
}

/// `folder` resolved. A `.git` file is followed only to a repository that names this very
/// checkout as one of its worktrees: another one would lend the notes of its project.
fn project_of(folder: &Path) -> PathBuf {
    for root in folder.ancestors() {
        let entry = root.join(GIT_ENTRY);
        let Ok(meta) = entry.symlink_metadata() else {
            continue;
        };
        if meta.is_dir() && entry.join("HEAD").exists() {
            return root.to_path_buf();
        }
        if meta.is_file() {
            return match linked_repository(root) {
                Some(common) if common.ends_with(GIT_ENTRY) => {
                    common.parent().unwrap_or(root).to_path_buf()
                }
                // Worktrees of a bare repository.
                Some(common) => common,
                None => root.to_path_buf(),
            };
        }
    }
    folder.to_path_buf()
}
