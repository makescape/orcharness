//! The folder of a task back to one of its checkpoints, between two turns.
//! A checkpoint of the folder as it is comes first: going back is undone by
//! restoring that backup. The kernel restarts, and the engine learns it with
//! its next message.

use super::history::{Asked, TurnFilesEffect};
use super::{resolve, short};
use crate::harness::rebase::Bases;
use crate::harness::resume::unfinished_turn;
use crate::harness::{Harness, HarnessError, Reopened, Task};
use orcharness_kernel_git::{FileChange, Worktree};
use orcharness_kernel_store::{journal::Event, turn_edits::TurnEdits};
use serde::Serialize;
use serde_json::{json, Value};
use std::path::Path;

pub(in crate::harness) fn pending_restore(events: &[Event]) -> Option<&Event> {
    events
        .iter()
        .rev()
        .find_map(|event| match event.kind.as_str() {
            "checkpoint.restore_started" => Some(Some(event)),
            "checkpoint.restored" | "checkpoint.restore_failed" => Some(None),
            _ => None,
        })?
}

/// Reverted or redone turn identified for the client's transcript.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TurnEdit {
    /// Turn number affected by the edit.
    pub turn: u32,
    /// Original user prompt for the affected turn.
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

    pub(super) fn restore_selected(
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
        if pending_restore(&events).is_some() {
            return Err(HarnessError::Restore(
                "reopen this task to reconcile its interrupted checkpoint restore".into(),
            ));
        }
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
            &format!("orcharness {} · before going back to the {label}", task.id),
            &task.scratch,
        )?;
        let message = format!("orcharness {} · back to the {label}", task.id);
        // A checkpoint made before or after a rebase counts from the base it was made on.
        let before = task.worktree.base.clone();
        let base = Bases::read(&events)
            .of(&known.commit)
            .map_or_else(|| before.clone(), str::to_owned);
        let mut intent = json!({
            "target": known.commit, "backup": backup.commit, "turn": known.turn,
            "previousBase": before, "targetBase": base,
        });
        if let Some(edit) = edit {
            intent["turnEdit"] = json!({"turn":edit.turn, "reverted":edit.reverted});
            if let Some(asked) = edit.asked {
                let before = task.worktree.tree_of(&backup.commit)?;
                let after = task.worktree.tree_of(&known.commit)?;
                asked.journal(
                    &mut intent["turnEdit"],
                    TurnFilesEffect::Restored,
                    &before,
                    &after,
                );
            }
        }
        self.record(&task.id, None, "checkpoint.restore_started", intent.clone())?;
        task.worktree.base.clone_from(&base);
        let done = task
            .worktree
            .restore(&known.commit, &backup.commit, &message, &task.scratch);
        let done = match done {
            Ok(done) => done,
            Err(error) => {
                task.worktree.base = before;
                let reason = error.to_string();
                // If Git left the files partly rewritten, the intent stays open.
                // The original Git error is still what the caller must hear.
                let _ = self.recover_checkpoint_restore(
                    &task.id,
                    &task.worktree,
                    &task.scratch,
                    &intent,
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
        self.record_restore(&task.id, &restored, &intent, &note)?;
        task.add_note(note);
        Ok(restored)
    }

    fn record_restore(
        &self,
        task_id: &str,
        restored: &CheckpointRestored,
        intent: &Value,
        note: &str,
    ) -> Result<(), HarnessError> {
        let mut payload = serde_json::to_value(restored).unwrap_or_default();
        if intent["targetBase"] != intent["previousBase"] {
            payload["base"] = intent["targetBase"].clone();
        }
        payload["kernelRestarted"] = json!(true);
        if let Some(edit) = intent.get("turnEdit") {
            payload["turnEdit"] = edit.clone();
        }
        payload["note"] = json!(note);
        self.record(task_id, None, "checkpoint.restored", payload)?;
        Ok(())
    }

    /// Recover from the checkpoint ref while holding the same project locks as restore.
    pub(in crate::harness) fn recover_checkpoint_restore(
        &self,
        task_id: &str,
        worktree: &Worktree,
        scratch: &Path,
        intent: &Value,
    ) -> Result<(), HarnessError> {
        // Some files of the user's folder, not the whole of it.
        if intent["plan"].is_array() {
            return self.settle_in_place(task_id, worktree, scratch, intent);
        }
        let field = |key: &str| {
            intent[key].as_str().ok_or_else(|| {
                HarnessError::Restore(format!("checkpoint.restore_started without {key}"))
            })
        };
        let (target, backup) = (field("target")?, field("backup")?);
        let tree = |commit: &str| worktree.tree_of(commit);
        let (target_tree, backup_tree) = (tree(target)?, tree(backup)?);
        let commit = worktree
            .commit_of(&worktree.checkpoint_ref)
            .unwrap_or_else(|_| worktree.base.clone());
        if commit == backup && target_tree != backup_tree {
            let current = worktree.freeze_now("orcharness · check interrupted restore", scratch)?;
            if tree(&current)? != backup_tree {
                return Err(HarnessError::Restore(format!(
                    "the folder changed before Git recorded the restore; checkpoint {} still keeps the earlier files",
                    short(backup)
                )));
            }
            self.record(task_id, None, "checkpoint.restore_failed", json!({
                "target": target, "backup": backup, "error": "Git did not advance the checkpoint ref",
            }))?;
            return Ok(());
        }
        if tree(&commit)? != target_tree
            || (commit != backup && worktree.commit_of(&format!("{commit}^"))?.as_str() != backup)
        {
            return Err(HarnessError::Restore(
                "the checkpoint ref no longer identifies the interrupted restore".into(),
            ));
        }
        let files = worktree.diff(backup, target)?;
        let changes = worktree.diff(field("targetBase")?, target)?;
        let turn = intent["turn"].as_u64().and_then(|n| u32::try_from(n).ok());
        self.record_restore(
            task_id,
            &CheckpointRestored { target: target.into(), turn, backup: backup.into(), commit, files, changes },
            intent,
            &format!("The task folder was restored to checkpoint {} before the application stopped. Checkpoint {} keeps its earlier files.", short(target), short(backup)),
        )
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
                    asked: None,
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
        if pending_restore(&events).is_none() {
            resolve(&events, checkpoint)?;
        }
        let Reopened { mut task, .. } = self.reopen_task(task_id)?;
        let restored = self.restore_checkpoint(&mut task, checkpoint);
        self.close_task(task)?;
        restored
    }
}

pub(super) struct TurnEditState {
    pub turn: u32,
    pub reverted: bool,
    /// The client named the turn (`history`): its receipt is journaled with the edit.
    pub asked: Option<Asked>,
}

fn select_turn(events: &[Event], redo: bool) -> Result<(super::Known, TurnEdit), HarnessError> {
    let edits = TurnEdits::read(events);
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
        (turn, before_turn(events, turn)?)
    };
    let prompt = prompt_of(events, turn).ok_or_else(|| {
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

fn no_checkpoint() -> HarnessError {
    HarnessError::UnknownCheckpoint("the turn's checkpoint is gone".into())
}

/// The folder as `turn` found it.
pub(super) fn before_turn(events: &[Event], turn: u32) -> Result<super::Known, HarnessError> {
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
    resolve(events, prior).map_err(|_| no_checkpoint())
}

/// The message that started `turn`, as the user typed it.
pub(super) fn prompt_of(events: &[Event], turn: u32) -> Option<&str> {
    events
        .iter()
        .find(|event| event.kind == "turn.started" && event.turn == Some(turn))
        .and_then(|event| {
            event.payload["editorPrompt"]
                .as_str()
                .or_else(|| event.payload["consigne"].as_str())
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::harness::resume::tests::repo;
    use crate::harness::{HarnessConfig, NullSink};
    use crate::permissions::{Decision, StaticApprover};
    use std::sync::Arc;

    #[test]
    fn a_restored_checkpoint_is_recovered_if_its_outcome_cannot_be_journaled() {
        if orcharness_kernel_sandbox::testing::backend_or_skip().is_none()
            || orcharness_kernel_python::find_python().is_none()
        {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let repo = repo(dir.path());
        let data = dir.path().join("data");
        let harness = Harness::open(
            HarnessConfig::new(data.clone()),
            Arc::new(StaticApprover(Decision::Allow)),
            Arc::new(NullSink),
        )
        .unwrap();
        let mut task = harness
            .create_task(&repo, "recover-restore", "HEAD")
            .unwrap();
        let file = task.worktree.path.join("edits.txt");
        std::fs::write(&file, "keep this edit").unwrap();
        harness
            .record(
                &task.id,
                None,
                "engine.claude.session",
                json!({ "sessionId": "before-restore" }),
            )
            .unwrap();
        let db = rusqlite::Connection::open(data.join("journal.sqlite3")).unwrap();
        db.execute_batch(
            "CREATE TRIGGER reject_outcome BEFORE INSERT ON events
             WHEN NEW.kind = 'checkpoint.restored'
             BEGIN SELECT RAISE(FAIL, 'injected checkpoint.restored refusal'); END;",
        )
        .unwrap();
        let failure = harness.restore_checkpoint(&mut task, "base").unwrap_err();
        assert!(failure
            .to_string()
            .contains("injected checkpoint.restored refusal"));
        assert!(!file.exists(), "Git has already finished the restore");
        let events = harness.journal.task_events(&task.id).unwrap();
        assert!(!events.iter().any(|e| e.kind == "checkpoint.restored"));
        let backup = task
            .worktree
            .commit_of("refs/orcharness/checkpoints/recover-restore^")
            .unwrap();
        harness.close_task(task).unwrap();

        db.execute_batch("DROP TRIGGER reject_outcome").unwrap();
        let Reopened { mut task, .. } = harness.reopen_task("recover-restore").unwrap();
        let events = harness.journal.task_events(&task.id).unwrap();
        assert!(crate::harness::native_session(&events, "claude").is_none());
        harness.restore_checkpoint(&mut task, &backup).unwrap();
        assert_eq!(std::fs::read_to_string(file).unwrap(), "keep this edit");
    }
}
