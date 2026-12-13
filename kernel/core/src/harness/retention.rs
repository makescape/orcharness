//! Explicit release of an inactive task's linked worktree, keeping its history.

use super::{Harness, HarnessError};
use crate::harness::{apply, rebase, resume::unfinished_turn};
use orcharness_kernel_git::{self as git, Worktree};
use orcharness_kernel_store::journal::Event;
use serde::Serialize;
use serde_json::json;
use std::path::Path;

#[derive(Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
/// Result of checking or releasing a linked worktree without deleting its session.
pub enum WorktreeRelease {
    /// Preview found no blocker.
    Ready {
        /// Commit that would be retained.
        checkpoint: String,
    },
    /// The folder must stay in place.
    Retained {
        /// Why the task cannot safely release its files.
        reason: String,
    },
    /// The checkout was removed and can be recreated.
    Released {
        /// Commit used for recreation.
        checkpoint: String,
    },
}

fn retained(reason: impl Into<String>) -> WorktreeRelease {
    WorktreeRelease::Retained {
        reason: reason.into(),
    }
}

pub(super) fn released_checkpoint(events: &[Event]) -> Option<&str> {
    events
        .iter()
        .rev()
        .find_map(|event| match event.kind.as_str() {
            "task.worktree_release_started" | "task.worktree_released" => {
                Some(event.payload["checkpoint"].as_str())
            }
            "task.worktree_recreated" | "task.worktree_release_cancelled" => Some(None),
            _ => None,
        })?
}

impl Harness {
    /// The caller holds and has stopped the task. Preview checks the same constraints
    /// as release, without writing the journal or updating any ref.
    pub fn release_worktree(
        &self,
        task_id: &str,
        preview: bool,
    ) -> Result<WorktreeRelease, HarnessError> {
        git::validate_task_id(task_id)?;
        let events = self.journal.task_events(task_id)?;
        let created = events
            .iter()
            .find(|event| event.kind == "task.created")
            .ok_or_else(|| {
                HarnessError::Reopen(format!("{task_id} is missing from the journal"))
            })?;
        let p = &created.payload;
        if p["inPlace"].as_bool() == Some(true)
            || p["gitDir"].as_str().is_some_and(|s| !s.is_empty())
        {
            return Ok(retained(
                "the task works in a folder without a linked worktree",
            ));
        }
        let repo = p["repo"]
            .as_str()
            .map(Path::new)
            .ok_or_else(|| HarnessError::Reopen("task.created without repo".into()))?;
        let lock = apply::project_lock(repo)?;
        let _project = lock.lock().unwrap_or_else(|p| p.into_inner());
        let _project_file = apply::project_file_lock(repo)?;
        let events = self.journal.task_events(task_id)?;
        if !events
            .iter()
            .any(|e| e.seq == created.seq && e.kind == "task.created")
        {
            return Err(HarnessError::Reopen(
                "the task changed during worktree release".into(),
            ));
        }
        if unfinished_turn(&events).is_some() {
            return Ok(retained("the task has an unfinished turn"));
        }
        if !matches!(apply::pending_apply(&events), Ok(None)) {
            return Ok(retained("the task has an unresolved apply"));
        }
        if super::checkpoints::pending_restore(&events).is_some()
            || super::assembly_recovery::ensure_resolved(&events).is_err()
        {
            return Ok(retained("the task has an interrupted file operation"));
        }
        let slot = self.config.data_dir.join("worktrees").join(task_id);
        let path = Path::new(
            p["worktree"]
                .as_str()
                .ok_or_else(|| HarnessError::Reopen("task.created without worktree".into()))?,
        );
        match std::fs::symlink_metadata(&slot) {
            Ok(meta) if meta.is_dir() && !meta.file_type().is_symlink() => {}
            Ok(_) => return Ok(retained("the task worktree was replaced")),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return released_checkpoint(&events)
                    .map(|checkpoint| WorktreeRelease::Released {
                        checkpoint: checkpoint.to_owned(),
                    })
                    .ok_or_else(|| HarnessError::FolderGone(slot));
            }
            Err(error) => return Err(error.into()),
        }
        let slot = orcharness_kernel_platform::canonicalize(slot)?;
        if orcharness_kernel_platform::canonicalize(path)? != slot {
            return Ok(retained(
                "the task worktree does not match its journaled location",
            ));
        }
        let base = rebase::task_base(&events)
            .ok_or_else(|| HarnessError::Reopen("task.created without base".into()))?;
        let worktree = Worktree::reopen(repo, &slot, task_id, &base)?;
        if let Some(reason) = rebase::unresolved_rebase(&events, repo, &worktree.checkpoint_ref)? {
            return Ok(retained(reason));
        }
        let checkpoint = worktree.commit_of(&worktree.checkpoint_ref).unwrap_or(base);
        let applied = apply::last_applied(&events).unwrap_or(&worktree.base);
        if worktree.tree_of(applied)? != worktree.tree_of(&checkpoint)? {
            return Ok(retained("the task has unapplied checkpoint changes"));
        }
        let index = tempfile::tempdir()?;
        if !worktree.clean_at_checkpoint(&checkpoint, &index.path().join("index"))? {
            return Ok(retained(
                "the worktree has local or ignored files, or a Git lock",
            ));
        }
        if preview {
            return Ok(WorktreeRelease::Ready { checkpoint });
        }
        worktree.pin_checkpoint_if_absent(&checkpoint)?;
        let payload = json!({ "checkpoint": checkpoint });
        self.record(
            task_id,
            None,
            "task.worktree_release_started",
            payload.clone(),
        )?;
        if let Err(error) = worktree.remove() {
            if slot.exists() {
                self.record(task_id, None, "task.worktree_release_cancelled", json!({}))?;
            }
            return Err(error.into());
        }
        self.record(task_id, None, "task.worktree_released", payload)?;
        Ok(WorktreeRelease::Released { checkpoint })
    }

    pub(super) fn reopen_linked_worktree(
        &self,
        task_id: &str,
        repo: &Path,
        folder: &Path,
        base: &str,
        events: &[Event],
    ) -> Result<Worktree, HarnessError> {
        let Some(checkpoint) = released_checkpoint(events) else {
            return Ok(Worktree::reopen(repo, folder, task_id, base)?);
        };
        match folder.symlink_metadata() {
            Ok(_) => {
                let worktree = Worktree::reopen(repo, folder, task_id, base)?;
                if worktree.commit_of(&worktree.checkpoint_ref).as_deref().ok() == Some(checkpoint)
                {
                    self.record(task_id, None, "task.worktree_release_cancelled", json!({}))?;
                }
                return Ok(worktree);
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
        let slot = self.config.data_dir.join("worktrees").join(task_id);
        let resolve = |path: &Path| {
            orcharness_kernel_sandbox::resolve_existing(path)
                .map_err(|error| HarnessError::Reopen(error.to_string()))
        };
        if resolve(&slot)? != resolve(folder)? {
            return Err(HarnessError::Reopen(
                "the released worktree location changed".into(),
            ));
        }
        let lock = apply::project_lock(repo)?;
        let _project = lock.lock().unwrap_or_else(|p| p.into_inner());
        let _project_file = apply::project_file_lock(repo)?;
        let ref_name = format!("refs/orcharness/checkpoints/{task_id}");
        let pinned = git::read_history(repo, None, &["rev-parse", "--verify", &ref_name])?;
        if pinned.trim() != checkpoint {
            return Err(HarnessError::Reopen(
                "the released worktree checkpoint changed".into(),
            ));
        }
        let worktree = Worktree::create_at(repo, &slot, task_id, base, Some(checkpoint))?;
        self.record(
            task_id,
            None,
            "task.worktree_recreated",
            json!({ "checkpoint": checkpoint }),
        )?;
        Ok(worktree)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::harness::resume::tests::repo;
    use crate::harness::{HarnessConfig, NullSink};
    use crate::permissions::{Decision, StaticApprover};
    use std::sync::Arc;

    #[test]
    fn closing_ten_tasks_does_not_release_any_until_explicitly_requested() {
        if orcharness_kernel_sandbox::testing::backend_or_skip().is_none()
            || orcharness_kernel_python::find_python().is_none()
        {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let repo = repo(dir.path());
        let data = dir.path().join("data");
        let open = || {
            Harness::open(
                HarnessConfig::new(&data),
                Arc::new(StaticApprover(Decision::Allow)),
                Arc::new(NullSink),
            )
            .unwrap()
        };
        let harness = open();
        for i in 0..10 {
            let task = harness
                .create_task(&repo, &format!("retention-{i}"), "HEAD")
                .unwrap();
            harness.close_task(task).unwrap();
        }
        drop(harness);
        let harness = open();
        let count = || {
            git::read_history(&repo, None, &["worktree", "list", "--porcelain"])
                .unwrap()
                .lines()
                .filter(|line| line.starts_with("worktree ") && line.contains("retention-"))
                .count()
        };
        assert_eq!(count(), 10);
        assert!(matches!(
            harness.release_worktree("retention-3", true).unwrap(),
            WorktreeRelease::Ready { .. }
        ));
        assert_eq!(count(), 10);
        assert!(matches!(
            harness.release_worktree("retention-3", false).unwrap(),
            WorktreeRelease::Released { .. }
        ));
        assert_eq!(count(), 9);
    }
}
