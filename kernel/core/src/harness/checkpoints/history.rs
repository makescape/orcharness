//! One turn the user named, taken out of the conversation or put back (`turnHistoryProtocol`).
//!
//! The turn is the one the client saw last: another one there, a turn that runs or a message
//! that waits refuses the change, and nothing is done. The files go back with the conversation
//! or stay as they are, as asked; in the user's own folder they stay unless the request says
//! otherwise, and then only those of the turn are written ([`super::in_place`]). The edit is
//! one journal event, `checkpoint.restored` with `turnEdit`: every reader of the history
//! ([`TurnEdits`]) then leaves the turn out, no engine session from before it is loaded again
//! (`native_session`), and its receipt is read back from it, after a restart too.

use super::fork::session_owned;
pub(super) use super::restore::prompt_of;
use super::restore::{before_turn, pending_restore, TurnEditState};
use super::{in_place, resolve, Known};
use crate::harness::mail::consumed_admission;
use crate::harness::resume::unfinished_turn;
use crate::harness::turn::running::{none_runs, TurnLock};
use crate::harness::{apply, Harness, HarnessError, Reopened, Task};
use orcharness_kernel_store::journal::{Event, JournalError};
use orcharness_kernel_store::turn_edits::{change, TurnEdits};
use serde_json::{json, Value};
use std::collections::HashSet;
use std::path::Path;

/// What becomes of the files, as asked.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TurnFiles {
    /// None is written or removed.
    Keep,
    /// They go back with the conversation.
    Restore,
}

/// What did become of them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TurnFilesEffect {
    /// None was written or removed.
    Kept,
    /// They are those of [`TurnHistoryReceipt::tree_after`].
    Restored,
}

/// A request a client can repeat: digests of its key and of what it asks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RequestKey {
    /// Digest of the client's key.
    pub key_digest: String,
    /// Digest of the request without its key.
    pub request_digest: String,
}

/// The change asked for.
#[derive(Debug, Clone)]
pub struct TurnChange {
    /// Put back rather than take back.
    pub redo: bool,
    /// The turn the client saw there.
    pub expected_turn: u32,
    /// What becomes of the files; not said, they stay in a folder of the user and go back in
    /// a copy the harness made.
    pub files: Option<TurnFiles>,
    /// Names the request, for its receipt.
    pub key: Option<RequestKey>,
}

/// What the journal keeps of the request with its edit.
pub(super) struct Asked {
    key: Option<RequestKey>,
    /// The message of the turn, when a stop cut it before it reached the engine: taken back
    /// with the turn, it is not sent again.
    admission: Option<String>,
}

impl Asked {
    pub(super) fn journal(
        &self,
        edit: &mut Value,
        files: TurnFilesEffect,
        before: &str,
        after: &str,
    ) {
        edit["files"] = json!(match files {
            TurnFilesEffect::Kept => KEPT,
            TurnFilesEffect::Restored => "restored",
        });
        edit["treeBefore"] = json!(before);
        edit["treeAfter"] = json!(after);
        if let Some(key) = &self.key {
            edit["idempotencyKeyDigest"] = json!(key.key_digest);
            edit["requestDigest"] = json!(key.request_digest);
        }
        if let Some(id) = &self.admission {
            edit["admissionId"] = json!(id);
        }
    }
}

const KEPT: &str = "kept";

/// `checkpoint.restored` of a turn taken back or put back with the files left as they were.
pub(in crate::harness) fn kept_files(event: &Event) -> bool {
    change(event).is_some() && event.payload["turnEdit"]["files"] == KEPT
}

/// What one change did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TurnHistoryReceipt {
    /// Put back rather than taken back.
    pub redo: bool,
    /// The turn.
    pub turn: u32,
    /// The message that started it.
    pub prompt: String,
    /// The turns of the conversation right after, in order.
    pub turns: Vec<u32>,
    /// What became of the files.
    pub files: TurnFilesEffect,
    /// The paths written or removed.
    pub changed_files: Vec<String>,
    /// The Git tree of the folder just before.
    pub tree_before: String,
    /// The same just after.
    pub tree_after: String,
    /// The checkpoint of the folder just before.
    pub backup: String,
    /// The files a stop of the application left to do and that were changed by hand before
    /// the change could be finished: they are as they were found.
    pub left: Vec<String>,
    /// The journal event.
    pub seq: i64,
}

/// What became of a change asked for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TurnHistoryOutcome {
    /// Done now: the engine's conversation is over.
    Done(TurnHistoryReceipt),
    /// Done by an earlier request with the same key: nothing was done again.
    Repeated(TurnHistoryReceipt),
    /// Nothing was done.
    Refused(TurnHistoryRefused),
}

/// Why nothing was done.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TurnHistoryRefused {
    /// For the client.
    pub code: TurnHistoryRefusal,
    /// For the user.
    pub reason: String,
    /// The turn that could be named instead.
    pub top: Option<u32>,
    /// The files that refuse it.
    pub paths: Vec<String>,
}

/// The reasons the harness has; the host adds those of an open session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TurnHistoryRefusal {
    /// A turn runs, or an accepted message waits for its turn.
    TurnRunning,
    /// Another turn is there.
    TopChanged,
    /// No turn can be put back.
    RedoExpired,
    /// Files are no longer as the turn left them, in the user's own folder.
    FilesChanged,
    /// The turn changed files that are never written back in the user's own folder.
    FilesProtected,
    /// The files to bring back are gone.
    CheckpointMissing,
    /// The engine did not confirm that its tools stopped.
    EngineNotStopped,
    /// Another operation holds the task.
    Busy,
}

/// One turn, as the user sees it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TurnRef {
    /// Its number.
    pub turn: u32,
    /// The message that started it.
    pub prompt: String,
}

/// Where the history of a task stands.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TurnHistory {
    /// The journal says a turn runs or a message waits.
    pub busy: bool,
    /// The turns of the conversation, in order.
    pub turns: Vec<u32>,
    /// What an undo would take back.
    pub undo: Option<TurnRef>,
    /// What a redo would put back.
    pub redo: Option<TurnRef>,
    /// [`TurnFiles::Restore`] may be asked for.
    pub restorable: bool,
    /// What became of the request asked about.
    pub receipt: Option<TurnHistoryLookup>,
}

/// What became of the request a key names.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TurnHistoryLookup {
    /// Done.
    Done(TurnHistoryReceipt),
    /// Begun, its end not journaled.
    Pending,
    /// No change has this key.
    None,
}

impl Harness {
    /// Changes the history of an open task, on the thread that owns it: between two turns.
    /// Refused, nothing is done and its engine goes on; done, the caller ends the engine's
    /// conversation, which holds the turn taken back.
    pub fn change_turn(
        &self,
        task: &mut Task,
        asked: &TurnChange,
    ) -> Result<TurnHistoryOutcome, HarnessError> {
        self.change_turn_after(task, asked, None)
    }

    /// The same, for a turn the application stopped during (`cut`).
    fn change_turn_after(
        &self,
        task: &mut Task,
        asked: &TurnChange,
        cut: Option<&Cut>,
    ) -> Result<TurnHistoryOutcome, HarnessError> {
        let events = self.journal.task_events(&task.id)?;
        if let Some(receipt) = repeated(&events, asked)? {
            return Ok(TurnHistoryOutcome::Repeated(receipt));
        }
        let data = &self.config.data_dir;
        let target = match select(data, &events, asked, cut) {
            Ok(target) => target,
            Err(refused) => return Ok(TurnHistoryOutcome::Refused(refused)),
        };
        let state = TurnEditState {
            turn: asked.expected_turn,
            reverted: !asked.redo,
            asked: Some(Asked {
                key: asked.key.clone(),
                admission: cut.and_then(|cut| cut.admission.clone()),
            }),
        };
        match target {
            Target::Checkpoint(known) => {
                let gone = task.worktree.commit_of(&known.commit).is_err();
                if gone {
                    return Ok(TurnHistoryOutcome::Refused(checkpoint_missing(asked)));
                }
                self.restore_selected(task, |_| Ok((known, Some(state))))?;
            }
            Target::Keep => self.change_turn_keeping_files(task, &events, state)?,
            Target::Folder => {
                self.settled(&events)?;
                let lock = apply::project_lock(&task.worktree.path)?;
                let _folder = lock.lock().unwrap_or_else(|p| p.into_inner());
                let plan = match self.plan_in_place(&task.id, &task.worktree, &events, asked)? {
                    Ok(plan) => plan,
                    Err(refused) => return Ok(TurnHistoryOutcome::Refused(refused)),
                };
                match plan {
                    Some(plan) => {
                        if let Some(refused) = self.restore_in_place(task, plan, state, asked)? {
                            return Ok(TurnHistoryOutcome::Refused(refused));
                        }
                    }
                    None => self.change_turn_keeping_files(task, &events, state)?,
                }
            }
        }
        // The thread owns the task: the last edit of its journal is this one.
        let events = self.journal.task_events(&task.id)?;
        let receipt = events
            .iter()
            .rposition(|event| change(event).is_some())
            .and_then(|at| receipt(&events[..=at]))
            .ok_or_else(|| HarnessError::Restore("the turn change left no receipt".into()))?;
        Ok(TurnHistoryOutcome::Done(receipt))
    }

    /// The same for a task no engine has open. A change a stop of the application cut is
    /// settled first, as at any reopening: its own request then finds its receipt. A turn it
    /// cut is over: it can be taken back like any other.
    pub fn change_closed_turn(
        &self,
        task_id: &str,
        asked: &TurnChange,
    ) -> Result<TurnHistoryOutcome, HarnessError> {
        let mut events = self.known_task(task_id)?;
        if let Some(receipt) = repeated(&events, asked)? {
            return Ok(TurnHistoryOutcome::Repeated(receipt));
        }
        let cut = self.cut_turn(task_id, &events)?;
        if cut.is_some() {
            // It may have ended just before nobody ran it.
            events = self.known_task(task_id)?;
        }
        let cut = cut.as_ref();
        // Before reopening, which would close a turn running elsewhere as interrupted.
        let refused = match pending_restore(&events) {
            Some(_) => running(&events, asked, cut),
            None => select(&self.config.data_dir, &events, asked, cut).err(),
        };
        if let Some(refused) = refused {
            return Ok(TurnHistoryOutcome::Refused(refused));
        }
        let Reopened { mut task, .. } = self.reopen_task(task_id)?;
        let changed = self.change_turn_after(&mut task, asked, cut);
        let closed = self.close_task(task);
        let changed = changed?;
        closed?;
        Ok(changed)
    }

    /// The receipt of a change already done under the key of `asked`, whatever the task does
    /// now. The same key on another request is an error.
    pub fn repeated_turn_change(
        &self,
        task_id: &str,
        asked: &TurnChange,
    ) -> Result<Option<TurnHistoryReceipt>, HarnessError> {
        match asked.key {
            Some(_) => repeated(&self.journal.task_events(task_id)?, asked),
            None => Ok(None),
        }
    }

    /// Where the history of `task_id` stands, read from its journal alone; with the digest of
    /// a request's key, what became of that request.
    pub fn turn_history(
        &self,
        task_id: &str,
        key_digest: Option<&str>,
    ) -> Result<TurnHistory, HarnessError> {
        let events = self.known_task(task_id)?;
        let named = |turn: u32| TurnRef {
            turn,
            prompt: prompt_of(&events, turn).unwrap_or_default().to_owned(),
        };
        let edits = TurnEdits::read(&events);
        let turns = turns(&events, &edits);
        Ok(TurnHistory {
            busy: running_reason(&events, self.cut_turn(task_id, &events)?.as_ref()).is_some(),
            undo: turns.last().copied().map(named),
            redo: edits.redo().map(|(turn, _)| named(turn)),
            restorable: restorable(&self.config.data_dir, &events, &edits, &turns),
            turns,
            receipt: key_digest.map(|key| lookup(&events, key)),
        })
    }

    /// The turn the journal left open, when nothing runs it any more, in no process: the
    /// application stopped during it. It stays so for as long as this is held.
    pub(super) fn cut_turn(
        &self,
        task_id: &str,
        events: &[Event],
    ) -> Result<Option<Cut>, HarnessError> {
        let Some(turn) = unfinished_turn(events) else {
            return Ok(None);
        };
        // Without a lock to ask, the journal is believed: it runs.
        let Some(alone) = none_runs(&self.scratch(task_id)?).unwrap_or_default() else {
            return Ok(None);
        };
        let admission = events
            .iter()
            .rfind(|event| event.kind == "turn.started" && event.turn == Some(turn))
            .and_then(|event| event.payload["admissionId"].as_str())
            .filter(|id| !events.iter().any(|e| consumed_admission(e) == Some(*id)))
            .map(str::to_owned);
        Ok(Some(Cut {
            _alone: alone,
            admission,
        }))
    }

    pub(super) fn known_task(&self, task_id: &str) -> Result<Vec<Event>, HarnessError> {
        let events = self.journal.task_events(task_id)?;
        if events.iter().any(|event| event.kind == "task.created") {
            return Ok(events);
        }
        Err(HarnessError::Reopen(format!(
            "{task_id} is missing from the journal"
        )))
    }

    /// Nothing else of this task is left half done in the folder.
    fn settled(&self, events: &[Event]) -> Result<(), HarnessError> {
        if pending_restore(events).is_some() {
            return Err(unsettled());
        }
        apply::ensure_apply_resolved(events)?;
        crate::harness::assembly_recovery::ensure_resolved(events)
    }

    /// The conversation alone: the folder is read into a checkpoint, never written. The
    /// kernel ends all the same, since its variables may hold what the turn read.
    fn change_turn_keeping_files(
        &self,
        task: &mut Task,
        events: &[Event],
        edit: TurnEditState,
    ) -> Result<(), HarnessError> {
        if pending_restore(events).is_some() {
            return Err(unsettled());
        }
        self.stop_rlm_jobs(task)?;
        let turn = edit.turn;
        let backup = task.worktree.checkpoint(
            &format!(
                "orcharness {} · turn {turn} {}",
                task.id,
                if edit.reverted {
                    "taken back, files kept"
                } else {
                    "put back, files kept"
                }
            ),
            &task.scratch,
        )?;
        let tree = task.worktree.tree_of(&backup.commit)?;
        task.kernel.shutdown();
        task.kernel.discard_state();
        task.last_tree = None;
        let note = format!(
            "Between turns, the user {}. The files were left as they are: the task folder may \
             hold changes this conversation does not explain. The kernel restarted: variables \
             and imports of earlier cells are gone.",
            if edit.reverted {
                "took back the last turn and goes on from before it"
            } else {
                "put a turn taken back before into the conversation again"
            }
        );
        let mut journaled = json!({ "turn": turn, "reverted": edit.reverted });
        if let Some(asked) = edit.asked {
            asked.journal(&mut journaled, TurnFilesEffect::Kept, &tree, &tree);
        }
        self.record(
            &task.id,
            None,
            "checkpoint.restored",
            json!({
                "target": backup.commit, "turn": null, "backup": backup.commit,
                "commit": backup.commit, "files": [], "changes": backup.changes,
                "kernelRestarted": true, "turnEdit": journaled, "note": note,
            }),
        )?;
        task.add_note(note);
        Ok(())
    }
}

/// An interrupted restore left the folder and the conversation unsettled.
fn unsettled() -> HarnessError {
    HarnessError::Restore("reopen this task to reconcile its interrupted checkpoint restore".into())
}

/// The turns of the conversation, in order.
pub(super) fn turns(events: &[Event], edits: &TurnEdits) -> Vec<u32> {
    let mut turns = Vec::new();
    for turn in events
        .iter()
        .filter(|event| event.kind == "turn.started")
        .filter_map(|event| event.turn)
    {
        if !edits.is_reverted(turn) && !turns.contains(&turn) {
            turns.push(turn);
        }
    }
    turns
}

/// The task works in a folder of the user, not in a copy the harness made: a worktree, or the
/// folder of a session without a project. In doubt (a folder that cannot be read), it does.
pub(super) fn in_user_folder(data: &Path, events: &[Event]) -> bool {
    let Some(created) = events.iter().find(|event| event.kind == "task.created") else {
        return true;
    };
    let p = &created.payload;
    match p["gitDir"].as_str().filter(|dir| !dir.is_empty()) {
        Some(_) => !p["worktree"]
            .as_str()
            .is_some_and(|folder| session_owned(data, Path::new(folder))),
        None => p["inPlace"] == true,
    }
}

/// Whether the files can go back with the turn at the top of either list. In a folder of the
/// user, that takes both checkpoints of the turn; no turn there yet says nothing against it.
fn restorable(data: &Path, events: &[Event], edits: &TurnEdits, turns: &[u32]) -> bool {
    let mut tops = turns
        .last()
        .copied()
        .into_iter()
        .chain(edits.redo().map(|(turn, _)| turn))
        .peekable();
    !in_user_folder(data, events)
        || tops.peek().is_none()
        || tops.any(|turn| in_place::told_apart(events, turn))
}

/// A turn the application stopped during ([`Harness::cut_turn`]).
pub(super) struct Cut {
    /// No turn of the task starts anywhere meanwhile.
    _alone: TurnLock,
    /// Its message, when it had not reached the engine: a reopened session sends it again.
    admission: Option<String>,
}

pub(super) fn running_reason(events: &[Event], cut: Option<&Cut>) -> Option<String> {
    if let Some(turn) = unfinished_turn(events).filter(|_| cut.is_none()) {
        return Some(HarnessError::TurnRunning(turn).to_string());
    }
    let mut consumed: HashSet<_> = events.iter().filter_map(consumed_admission).collect();
    consumed.extend(cut.and_then(|cut| cut.admission.as_deref()));
    let waits = events.iter().any(|event| {
        event.kind == "turn.queued_by_user"
            && event.payload["admissionId"]
                .as_str()
                .is_some_and(|id| !consumed.contains(id))
    });
    waits.then(|| "a message already accepted waits for its turn in this session".to_owned())
}

/// The turn the change would act on now.
fn top(events: &[Event], redo: bool) -> Option<u32> {
    let edits = TurnEdits::read(events);
    if redo {
        edits.redo().map(|(turn, _)| turn)
    } else {
        turns(events, &edits).last().copied()
    }
}

fn running(events: &[Event], asked: &TurnChange, cut: Option<&Cut>) -> Option<TurnHistoryRefused> {
    running_reason(events, cut).map(|reason| TurnHistoryRefused {
        code: TurnHistoryRefusal::TurnRunning,
        reason,
        top: top(events, asked.redo),
        paths: Vec::new(),
    })
}

fn checkpoint_missing(asked: &TurnChange) -> TurnHistoryRefused {
    TurnHistoryRefused {
        code: TurnHistoryRefusal::CheckpointMissing,
        reason: "the files of that point of the conversation are gone: they can only be kept \
                 as they are"
            .into(),
        top: Some(asked.expected_turn),
        paths: Vec::new(),
    }
}

/// What becomes of the files.
pub(super) enum Target {
    /// They stay.
    Keep,
    /// The whole folder, which the harness made, goes back there.
    Checkpoint(Known),
    /// Those of the turn go back, one by one, in the folder of the user.
    Folder,
}

/// What becomes of the files, or why nothing is done.
pub(super) fn select(
    data: &Path,
    events: &[Event],
    asked: &TurnChange,
    cut: Option<&Cut>,
) -> Result<Target, TurnHistoryRefused> {
    if let Some(refused) = running(events, asked, cut) {
        return Err(refused);
    }
    let top = top(events, asked.redo);
    if top != Some(asked.expected_turn) {
        let (code, reason) = match (asked.redo, top) {
            (true, None) => (
                TurnHistoryRefusal::RedoExpired,
                "no turn can be put back: none was taken back, or a message was sent since"
                    .to_owned(),
            ),
            (false, None) => (
                TurnHistoryRefusal::TopChanged,
                "this conversation has no turn to take back".to_owned(),
            ),
            (true, Some(turn)) => (
                TurnHistoryRefusal::TopChanged,
                format!(
                    "the turn to put back is turn {turn}, not turn {}",
                    asked.expected_turn
                ),
            ),
            (false, Some(turn)) => (
                TurnHistoryRefusal::TopChanged,
                format!(
                    "the last turn of this conversation is turn {turn}, not turn {}",
                    asked.expected_turn
                ),
            ),
        };
        return Err(TurnHistoryRefused {
            code,
            reason,
            top,
            paths: Vec::new(),
        });
    }
    let in_place = in_user_folder(data, events);
    match (asked.files, in_place) {
        (Some(TurnFiles::Keep), _) | (None, true) => return Ok(Target::Keep),
        // Only a request that says so writes there.
        (Some(TurnFiles::Restore), true) => return Ok(Target::Folder),
        (_, false) => {}
    }
    let known = if asked.redo {
        let edits = TurnEdits::read(events);
        edits
            .redo()
            .and_then(|(_, backup)| resolve(events, backup).ok())
    } else {
        before_turn(events, asked.expected_turn).ok()
    };
    known
        .map(Target::Checkpoint)
        .ok_or_else(|| checkpoint_missing(asked))
}

fn repeated(
    events: &[Event],
    asked: &TurnChange,
) -> Result<Option<TurnHistoryReceipt>, HarnessError> {
    let Some(key) = &asked.key else {
        return Ok(None);
    };
    let Some(at) = keyed(events, &key.key_digest) else {
        return Ok(None);
    };
    if events[at].payload["turnEdit"]["requestDigest"] != key.request_digest.as_str() {
        return Err(JournalError::IdempotencyConflict.into());
    }
    Ok(receipt(&events[..=at]))
}

fn keyed(events: &[Event], key_digest: &str) -> Option<usize> {
    events.iter().position(|event| {
        change(event).is_some() && event.payload["turnEdit"]["idempotencyKeyDigest"] == key_digest
    })
}

fn lookup(events: &[Event], key_digest: &str) -> TurnHistoryLookup {
    if let Some(receipt) = keyed(events, key_digest).and_then(|at| receipt(&events[..=at])) {
        return TurnHistoryLookup::Done(receipt);
    }
    let begun = pending_restore(events)
        .is_some_and(|intent| intent.payload["turnEdit"]["idempotencyKeyDigest"] == key_digest);
    if begun {
        TurnHistoryLookup::Pending
    } else {
        TurnHistoryLookup::None
    }
}

/// The receipt of the edit that ends `events`: only what came before it counts, so that it
/// reads the same later. `None` for an edit made without naming its turn.
fn receipt(events: &[Event]) -> Option<TurnHistoryReceipt> {
    let event = events.last()?;
    let (turn, reverted) = change(event)?;
    let (p, edit) = (&event.payload, &event.payload["turnEdit"]);
    let text = |value: &Value| value.as_str().map(str::to_owned);
    Some(TurnHistoryReceipt {
        redo: !reverted,
        turn,
        prompt: prompt_of(events, turn).unwrap_or_default().to_owned(),
        turns: turns(events, &TurnEdits::read(events)),
        files: match edit["files"].as_str()? {
            KEPT => TurnFilesEffect::Kept,
            _ => TurnFilesEffect::Restored,
        },
        changed_files: p["files"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|file| text(&file["path"]))
            .collect(),
        tree_before: text(&edit["treeBefore"])?,
        tree_after: text(&edit["treeAfter"])?,
        backup: text(&p["backup"])?,
        left: p["left"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(text)
            .collect(),
        seq: event.seq,
    })
}
