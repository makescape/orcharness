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
use termorcharness_store::{journal::Event, turn_edits::TurnEdits};

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TurnEdit {
    pub turn: u32,
    pub prompt: String,
}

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
        self.restore_selected(task, |events| Ok((resolve(events, checkpoint)?, None)))
    }

    fn restore_selected(
        &self,
        task: &mut Task,
        select: impl FnOnce(&[Event]) -> Result<(super::Known, Option<TurnEditState>), HarnessError>,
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
        let (known, edit) = select(&events)?;
        if edit.is_some() {
            task.worktree.commit_of(&known.commit).map_err(|_| {
                HarnessError::UnknownCheckpoint("the turn's checkpoint is gone".into())
            })?;
        }
        self.stop_rlm_jobs(task)?;
        let label = known.label();
        let backup = task.worktree.checkpoint(
            &format!(
                "termorcharness {} · before going back to the {label}",
                task.id
            ),
            &task.scratch,
        )?;
        let message = format!("termorcharness {} · back to the {label}", task.id);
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
                    "{reason} (checkpoint {} keeps the folder from before)",
                    short(&backup.commit)
                )));
            }
        };
        if task.worktree.base != before {
            self.follow_base(task);
        }
        // Variables of earlier cells describe files that went back: a new kernel, and
        // none of them comes back at a reopening.
        task.kernel.shutdown();
        task.kernel.discard_state();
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
        if let Some(edit) = edit {
            payload["turnEdit"] = json!({"turn":edit.turn, "reverted":edit.reverted});
        }
        payload["note"] = json!(note);
        self.record(&task.id, None, "checkpoint.restored", payload)?;
        task.add_note(note);
        Ok(restored)
    }

    /// Accepting an unkeyed replacement also clears redo if its engine setup later fails.
    pub fn expire_turn_redo(&self, task_id: &str) -> Result<(), HarnessError> {
        let events = self.journal.task_kinds(
            &[task_id],
            &[
                "checkpoint.restored",
                "turn.started",
                "turn.queued_by_user",
                "turn.redo_expired",
            ],
        )?;
        if TurnEdits::read(&events).redo().is_some() {
            self.record(task_id, None, "turn.redo_expired", json!({}))?;
        }
        Ok(())
    }

    /// Edits an idle task on its owning thread using the checkpoint restore.
    pub fn edit_turn(&self, task: &mut Task, redo: bool) -> Result<TurnEdit, HarnessError> {
        let mut edit = None;
        self.restore_selected(task, |events| {
            let (known, result) = select_turn(events, redo)?;
            let turn = result.turn;
            edit = Some(result);
            Ok((
                known,
                Some(TurnEditState {
                    turn,
                    reverted: !redo,
                }),
            ))
        })?;
        Ok(edit.expect("a restored turn has a result"))
    }

    /// Edits a closed task without opening an engine.
    pub fn edit_closed_turn(&self, task_id: &str, redo: bool) -> Result<TurnEdit, HarnessError> {
        let events = self.journal.task_events(task_id)?;
        if let Some(turn) = unfinished_turn(&events) {
            return Err(HarnessError::TurnRunning(turn));
        }
        select_turn(&events, redo)?;
        let Reopened { mut task, .. } = self.reopen_task(task_id)?;
        let edited = self.edit_turn(&mut task, redo);
        let closed = self.close_task(task);
        let edited = edited?;
        closed?;
        Ok(edited)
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

struct TurnEditState {
    turn: u32,
    reverted: bool,
}

fn select_turn(events: &[Event], redo: bool) -> Result<(super::Known, TurnEdit), HarnessError> {
    let edits = TurnEdits::read(events);
    let no_checkpoint = || HarnessError::UnknownCheckpoint("the turn's checkpoint is gone".into());
    let (turn, known) = if redo {
        let (turn, backup) = edits
            .redo()
            .ok_or_else(|| HarnessError::Restore("no turn to redo".into()))?;
        (turn, resolve(events, backup).map_err(|_| no_checkpoint())?)
    } else {
        let turn = events
            .iter()
            .rev()
            .filter(|event| event.kind == "turn.finished")
            .filter_map(|event| event.turn)
            .find(|&turn| !edits.is_reverted(turn))
            .ok_or_else(|| HarnessError::Restore("no finished turn to undo".into()))?;
        let started = events
            .iter()
            .find(|event| event.kind == "turn.started" && event.turn == Some(turn))
            .ok_or_else(no_checkpoint)?;
        // Older tasks only have the base and checkpoints after turns.
        let prior = events
            .iter()
            .rev()
            .filter(|event| event.seq < started.seq)
            .find_map(|event| match event.kind.as_str() {
                "checkpoint.before_turn" if event.turn == Some(turn) => {
                    event.payload["commit"].as_str()
                }
                "checkpoint.created" | "checkpoint.restored" | "task.rebased" => {
                    event.payload["commit"].as_str()
                }
                "task.created" => event.payload["base"].as_str(),
                _ => None,
            })
            .ok_or_else(no_checkpoint)?;
        (turn, resolve(events, prior).map_err(|_| no_checkpoint())?)
    };
    let prompt = events
        .iter()
        .find(|event| event.kind == "turn.started" && event.turn == Some(turn))
        .and_then(|event| {
            event.payload["editorPrompt"]
                .as_str()
                .or_else(|| event.payload["consigne"].as_str())
        })
        .ok_or_else(|| {
            HarnessError::Restore("the turn's message is missing from the journal".into())
        })?;
    Ok((
        known,
        TurnEdit {
            turn,
            prompt: prompt.to_owned(),
        },
    ))
}
