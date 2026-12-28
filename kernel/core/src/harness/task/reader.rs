//! A Plan chat has a private, empty session folder for its own checkpoints.
//! Only its read-only kernel sees the checkout being discussed. No path supplied
//! by a caller can become a grant, and the reader is never a second Git owner.

use super::{kernel_confined, Harness, HarnessError, Identity, Start, Task, SESSIONS};
use crate::permissions::PermissionMode;
use orcharness_kernel_platform::canonicalize;
use orcharness_kernel_sandbox as sandbox;
use serde::{Deserialize, Serialize};
use std::fs::File;
use std::path::{Path, PathBuf};

/// Receipt of the exact linked checkout a question was addressed to.
/// A recreated checkout needs a fresh chat, even at the same path.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct WorktreeReader {
    /// Owner of the checkout, distinct from the task asking the question.
    pub task_id: String,
    /// Creation of the owner's session.
    pub created: i64,
    /// Creation of the current checkout.
    pub generation: i64,
    /// Directory identity taken from the owner's checkout receipt.
    pub identity: String,
}

fn unavailable() -> HarnessError {
    HarnessError::Reopen(
        "The original worktree is no longer verified. Open a new side chat.".into(),
    )
}

impl WorktreeReader {
    /// Keep a reader across a turn, never for the lifetime of an idle chat. Take
    /// the lock first, then compare the receipt again: release may have won.
    pub(in crate::harness) fn acquire(
        &self,
        harness: &Harness,
        task: &str,
        private: &Path,
        mode: PermissionMode,
    ) -> Result<(PathBuf, File), HarnessError> {
        if !harness.worktree_reader_available()
            || mode != PermissionMode::Plan
            || self.task_id == task
            || self.identity.is_empty()
            || self.created <= 0
            || self.generation < self.created
        {
            return Err(unavailable());
        }
        let data = canonicalize(&harness.config.data_dir)?;
        if private != data.join(SESSIONS).join(task) || canonicalize(private)? != private {
            return Err(unavailable());
        }
        let checked = harness
            .checked_worktree(&self.task_id)
            .ok_or_else(unavailable)?;
        let folder = PathBuf::from(&checked.folder);
        if checked.created != self.created
            || checked.generation != self.generation
            || checked.identity != self.identity
        {
            return Err(unavailable());
        }
        let lease = File::open(&folder)?;
        lease.try_lock_shared().map_err(|_| unavailable())?;
        if harness.checked_worktree(&self.task_id) != Some(checked) {
            return Err(unavailable());
        }
        Ok((folder, lease))
    }
}

impl Harness {
    /// Only a confined local Plan kernel can honor a worktree receipt.
    pub fn worktree_reader_available(&self) -> bool {
        cfg!(unix)
            && kernel_confined(PermissionMode::Plan)
            && sandbox::host_reason().is_none()
            && sandbox::backend().is_some_and(|b| b != sandbox::CONTAINER)
    }

    /// Validate before admitting the first turn. Creating and reopening the
    /// task repeat this check, as do the turn and each cell.
    pub fn check_worktree_reader(
        &self,
        project: &Path,
        task: &str,
        reader: &WorktreeReader,
    ) -> Result<(), HarnessError> {
        reader
            .acquire(self, task, project, PermissionMode::Plan)
            .map(|_| ())
    }

    /// Open a new read-only conversation in its own session slot. Its working
    /// directory is derived from the owner's journal on this host alone.
    pub fn create_worktree_reader(
        &self,
        project: &Path,
        task_id: &str,
        identity: Identity,
        reader: WorktreeReader,
    ) -> Result<Task, HarnessError> {
        orcharness_kernel_git::validate_task_id(task_id)?;
        let mut start = Start::new(PermissionMode::Plan, identity);
        let _lease = reader.acquire(self, task_id, project, start.mode)?;
        start.held.reader = Some(reader);
        self.create_folder_start(project, task_id, start)
    }

    pub(in crate::harness) fn reading_worktree(
        &self,
        task: &Task,
    ) -> Result<Option<File>, HarnessError> {
        let Some(reader) = &task.reader else {
            return Ok(None);
        };
        let (folder, lease) = reader.acquire(self, &task.id, &task.worktree.path, task.mode)?;
        if folder != task.kernel.config.worktree || !task.kernel.config.read_only {
            return Err(unavailable());
        }
        Ok(Some(lease))
    }

    /// The project lock already serializes mutations. This second, non-blocking
    /// lock coordinates them with readers in this or another process.
    pub(in crate::harness) fn exclude_worktree_readers(
        &self,
        task_id: &str,
    ) -> Result<Option<File>, HarnessError> {
        let Some(checked) = self.checked_worktree(task_id) else {
            return Ok(None);
        };
        let file = File::open(&checked.folder)?;
        file.try_lock().map_err(|_| {
            HarnessError::Reopen(
                "A side chat is reading this worktree. Try again when the turn ends.".into(),
            )
        })?;
        if self.checked_worktree(task_id) != Some(checked) {
            return Err(unavailable());
        }
        Ok(Some(file))
    }
}
