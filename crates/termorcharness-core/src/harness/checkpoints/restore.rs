//! The folder of a task back to one of its checkpoints, between two turns.
//! A checkpoint of the folder as it is comes first: going back is undone by
//! restoring that backup. The kernel restarts, and the engine learns it with
//! its next message.

use super::{resolve, short};
use crate::harness::rebase::Bases;
use crate::harness::resume::unfinished_turn;
use crate::harness::{Harness, HarnessError, Reopened, Task};
use serde::Serialize;
use serde_json::json;
use termorcharness_git::FileChange;

/// What `checkpoint.restored` journals.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CheckpointRestored {
    /// The checkpoint the folder came back to.
    pub target: String,
    /// The turn it closed, 0 for the start of the task.
    pub turn: Option<u32>,
    /// The checkpoint of the folder just before: restoring it undoes this.
    pub backup: String,
    /// The checkpoint ref now, with the target's files.
    pub commit: String,
    /// Files the restore wrote or removed.
    pub files: Vec<FileChange>,
    /// What differs from the task base now.
    pub changes: Vec<FileChange>,
}

impl Harness {
    /// Brings the folder of `task` back to `checkpoint` (a turn, `base`, or a
    /// commit its journal names), after a checkpoint of the folder as it is.
    /// Between two turns only: holding the task, no turn of it runs here, and
    /// one the journal says is running elsewhere refuses it. The kernel stops
    /// (its state does not go back) and starts again with the next cell; the
    /// engine reads why with its next message.
    ///
    /// A folder worked in place is the user's own: its files go back too, like
    /// the turns wrote them. Ignored files stay, as checkpoints never had them.
    pub fn restore_checkpoint(
        &self,
        task: &mut Task,
        checkpoint: &str,
    ) -> Result<CheckpointRestored, HarnessError> {
        let project = (task.worktree.repo != task.worktree.path).then_some(&task.worktree.repo);
        let lock = project
            .map(|repo| super::super::apply::project_lock(repo))
            .transpose()?;
        let _project = lock
            .as_ref()
            .map(|lock| lock.lock().unwrap_or_else(|p| p.into_inner()));
        let _project_file = project
            .map(|repo| super::super::apply::project_file_lock(repo))
            .transpose()?;
        let events = self.journal.task_events(&task.id)?;
        super::super::apply::ensure_apply_resolved(&events)?;
        crate::harness::assembly_recovery::ensure_resolved(&events)?;
        if let Some(turn) = unfinished_turn(&events) {
            return Err(HarnessError::TurnRunning(turn));
        }
        let known = resolve(&events, checkpoint)?;
        self.stop_rlm_jobs(task)?;
        let label = known.label();
        let backup = task.worktree.checkpoint(
            &format!("termorcharness {} · avant le retour au {label}", task.id),
            &task.scratch,
        )?;
        let message = format!("termorcharness {} · retour au {label}", task.id);
        // A checkpoint made before or after a rebase counts from the base it was made on.
        let before = task.worktree.base.clone();
        let base = Bases::read(&events)
            .of(&known.commit)
            .map_or_else(|| before.clone(), str::to_owned);
        task.worktree.base.clone_from(&base);
        let done = task
            .worktree
            .restore(&known.commit, &backup.commit, &message, &task.scratch);
        let done = match done {
            Ok(done) => done,
            Err(error) => {
                task.worktree.base = before;
                let reason = error.to_string();
                // Best effort: the error is what the caller must hear.
                let _ = self.record(
                    &task.id,
                    None,
                    "checkpoint.restore_failed",
                    json!({ "target": known.commit, "backup": backup.commit, "error": reason }),
                );
                return Err(HarnessError::Restore(format!(
                    "{reason} (le checkpoint {} garde le dossier d'avant)",
                    short(&backup.commit)
                )));
            }
        };
        if task.worktree.base != before {
            self.follow_base(task);
        }
        // Variables of earlier cells describe files that went back: a new kernel.
        task.kernel.shutdown();
        // The next cell compares with the folder as it is now, not as the last cell left it.
        task.last_tree = None;
        let note = format!(
            "Between turns, the user restored the task folder to {}: what later turns changed \
             is gone from it ({} file(s) written or removed). The folder as it was is kept in \
             checkpoint {}. The kernel restarted: variables and imports of earlier cells are gone.",
            known.named(),
            done.files.len(),
            short(&backup.commit),
        );
        let restored = CheckpointRestored {
            target: known.commit,
            turn: known.turn,
            backup: backup.commit,
            commit: done.commit,
            files: done.files,
            changes: done.changes,
        };
        let mut payload = serde_json::to_value(&restored).unwrap_or_default();
        // Only when it moved: a journal without a rebase reads as it always did.
        if base != before {
            payload["base"] = json!(base);
        }
        payload["kernelRestarted"] = json!(true);
        payload["note"] = json!(note);
        let epoch = self
            .record(&task.id, None, "checkpoint.restored", payload)?
            .seq;
        self.invalidate_rlm_state(task, epoch)?;
        // The kept variables describe files that went back: none in the new kernel.
        task.rlm.variables.discard();
        task.add_note(note);
        Ok(restored)
    }

    /// The same for a task that is not open: reopened, restored, then closed.
    /// The engine that reopens it reads the restore in its recap.
    pub fn restore_task(
        &self,
        task_id: &str,
        checkpoint: &str,
    ) -> Result<CheckpointRestored, HarnessError> {
        let events = self.journal.task_events(task_id)?;
        super::super::apply::ensure_apply_resolved(&events)?;
        crate::harness::assembly_recovery::ensure_resolved(&events)?;
        // Before reopening, which would close that turn as interrupted.
        if let Some(turn) = unfinished_turn(&events) {
            return Err(HarnessError::TurnRunning(turn));
        }
        resolve(&events, checkpoint)?;
        let Reopened { mut task, .. } = self.reopen_task(task_id)?;
        let restored = self.restore_checkpoint(&mut task, checkpoint);
        self.close_task(task)?;
        restored
    }
}
