//! Taking back or putting back one named turn (`turnHistoryProtocol`): what
//! `harness_undo_turn` and `harness_redo_turn` take and answer once the call names
//! `expectedTurn`, and `harness_turn_history`, which reads the history and a receipt back.
//!
//! With `taskId` alone, both methods keep the call and the answer of `turnEditProtocol`
//! ([`crate::session::TurnTask`], [`crate::session::TurnEdit`]).
use serde::{Deserialize, Serialize};

/// Read the original files of a named user message with `harness_turn_attachments`.
/// The caller never supplies a file name or path.
#[derive(Debug, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TurnAttachmentsCall {
    /// The task the user sent the message to.
    pub task_id: String,
    /// The original turn number in that task.
    pub turn: u32,
}

/// One verified file, in submission order. Only an explicit request returns the data.
#[derive(Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct TurnAttachment {
    /// The safe single component name given to the file by the host.
    pub name: String,
    /// Number of bytes before encoding.
    pub size: u32,
    /// Standard base64 with padding.
    pub base64: String,
}

/// `harness_undo_turn` and `harness_redo_turn` on the turn the user saw. Send it only to a
/// host that announces `turnHistoryProtocol`: an older one refuses the call.
#[derive(Debug, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TurnHistoryEdit {
    /// The task.
    pub task_id: String,
    /// The turn to take back (the last one of the conversation), or to put back (the last
    /// one taken back). Another turn there refuses the call.
    pub expected_turn: u32,
    /// What becomes of the files; absent: `keep` in the user's own folder (`inPlace`), which
    /// is only written when asked, else `restore`, as with `taskId` alone.
    #[serde(default)]
    #[cfg_attr(test, ts(optional = nullable))]
    pub files: Option<TurnFiles>,
    /// 1 to 256 bytes chosen by the client: the same call with the same key gives the first
    /// receipt back and does nothing again. Another call with that key is an error.
    #[serde(default)]
    #[cfg_attr(test, ts(optional = nullable))]
    pub idempotency_key: Option<String>,
}

/// What the client asks for the files of the task.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "snake_case")]
pub enum TurnFiles {
    /// Only the conversation changes: no file of the task is written or removed.
    Keep,
    /// The files go back with the conversation. In the user's own folder, only those the turn
    /// changed, and only if each is still exactly as the turn left it.
    Restore,
}

/// What did happen to the files of the task.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "snake_case")]
pub enum TurnFilesEffect {
    /// None was written or removed.
    Kept,
    /// They are those of `treeAfter`; `changedFiles` were written or removed.
    Restored,
}

/// Which way the history moved.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "snake_case")]
pub enum TurnHistoryAction {
    /// The turn left the conversation.
    Undo,
    /// The turn came back.
    Redo,
}

/// What the engine reads of the turns that remain, with its next message.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "snake_case")]
pub enum TurnConversation {
    /// A new conversation of the engine, started from a bounded recap of these turns (their
    /// messages and last answers, shortened): nothing of a turn taken back, but not the
    /// verbatim conversation either.
    Recap,
}

/// The answer to a [`TurnHistoryEdit`].
#[derive(Debug, Clone, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum TurnHistoryResult {
    /// Done, now or by an earlier call with the same key.
    Done(TurnHistoryReceipt),
    /// Nothing was done.
    Refused(TurnHistoryRefused),
}

/// What one edit did, journaled with it: read again, it is the same.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct TurnHistoryReceipt {
    /// Which way.
    pub action: TurnHistoryAction,
    /// The turn taken back or put back.
    pub turn: u32,
    /// The message that started it.
    pub prompt: String,
    /// The turns of the conversation right after the edit, in order.
    pub turns: Vec<u32>,
    /// What happened to the files.
    pub files: TurnFilesEffect,
    /// The paths written or removed, relative to the task's folder; empty when `kept`.
    pub changed_files: Vec<String>,
    /// The Git tree of the task's folder just before, ignored files aside: its fingerprint.
    pub tree_before: String,
    /// The same just after; equal to `treeBefore` when `kept`.
    pub tree_after: String,
    /// The checkpoint of the folder just before, for `harness_restore_checkpoint`.
    pub backup: String,
    /// Paths of the turn left as they were found: the host stopped during the change, and they
    /// were changed by hand before it was finished. Absent when there is none.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    #[cfg_attr(test, ts(as = "Option<Vec<String>>", optional))]
    pub not_restored: Vec<String>,
    /// What the engine reads of `turns` with the next message.
    pub conversation: TurnConversation,
    /// The journal event of the edit, the `seq` of its `transcriptChanged`.
    pub seq: i64,
}

/// Why nothing was done.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct TurnHistoryRefused {
    /// For the client.
    pub code: TurnHistoryRefusal,
    /// For the user, in a sentence.
    pub reason: String,
    /// The turn that could be taken back (undo) or put back (redo) now, as far as the host
    /// read it; `null` when there is none, or when it was refused before reading.
    pub top: Option<u32>,
    /// The files `files_changed` and `files_protected` are about, relative to the task's
    /// folder, 100 at most. Absent for the other codes.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    #[cfg_attr(test, ts(as = "Option<Vec<String>>", optional))]
    pub paths: Vec<String>,
}

/// The reasons of a refusal.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "snake_case")]
pub enum TurnHistoryRefusal {
    /// A turn runs, or a message already accepted waits for its turn.
    TurnRunning,
    /// `expectedTurn` is not the turn an undo would take back, or a redo put back.
    TopChanged,
    /// Nothing can be put back: nothing was taken back, or a message was sent since.
    RedoExpired,
    /// `restore` in the user's own folder: these files are no longer as the turn left them, or
    /// another session was changing them meanwhile. Nothing was written.
    FilesChanged,
    /// `restore` in the user's own folder: the turn changed files that are never written back
    /// there (a link, a file that holds secrets, an ignored one, one under a Git filter).
    FilesProtected,
    /// The checkpoint `restore` needs is gone, or was never made (a turn cut before its end,
    /// in the user's own folder); `keep` does not need it.
    CheckpointMissing,
    /// The engine did not confirm that its tools stopped.
    EngineNotStopped,
    /// Another operation holds the task: ask again in a moment.
    Busy,
}

/// `harness_turn_history`: reads where the history of a task stands, and a receipt.
#[derive(Debug, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TurnHistoryCall {
    /// The task.
    pub task_id: String,
    /// The key of an edit whose answer was lost.
    #[serde(default)]
    #[cfg_attr(test, ts(optional = nullable))]
    pub idempotency_key: Option<String>,
    /// Reads the folder too: what `restore` would do to each file, and what a variant can
    /// take along ([`TurnHistoryView::preview`]).
    #[serde(default)]
    #[cfg_attr(test, ts(as = "Option<bool>", optional))]
    pub preview: bool,
}

/// Where the history of a task stands.
#[derive(Debug, Clone, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct TurnHistoryView {
    /// A turn runs, a message waits, or another operation holds the task.
    pub busy: bool,
    /// The turns of the conversation, in order.
    pub turns: Vec<u32>,
    /// The turn an undo would take back: its `expectedTurn`.
    pub undo: Option<TurnRef>,
    /// The turn a redo would put back: its `expectedTurn`.
    pub redo: Option<TurnRef>,
    /// What `files` may ask here: `keep` alone when the user's own folder holds no exact state
    /// of the turn. `restore` may still be refused, for the files as they are then.
    pub files: Vec<TurnFiles>,
    /// With an `idempotencyKey` only: what became of that edit.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub receipt: Option<TurnHistoryLookup>,
    /// With `preview` only, and never while `busy`.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub preview: Option<TurnHistoryPreview>,
}

/// What a change would do to the files as they are now. Nothing is promised: what is asked
/// then is checked again.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct TurnHistoryPreview {
    /// Taking `undo` back with `files: "restore"`.
    pub undo: Option<RestorePreview>,
    /// Putting `redo` back with `files: "restore"`.
    pub redo: Option<RestorePreview>,
    /// The files Git does not track that `untracked` of a variant may name, 500 at most.
    /// Private ones are not listed: they are never copied from the user's own folder.
    pub untracked: Vec<String>,
    /// Those over 500.
    pub more_untracked: u32,
    /// Why this session has no variant with its current files.
    pub no_variant: Option<crate::variant_fork::VariantRefused>,
}

/// What `files: "restore"` would do for one turn.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct RestorePreview {
    /// The files, by path, 500 at most.
    pub files: Vec<RestoredFile>,
    /// Those over 500.
    pub more_files: u32,
    /// It would be refused: `keep` alone is left.
    pub refused: Option<TurnHistoryRefused>,
}

/// One file of a [`RestorePreview`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct RestoredFile {
    /// Relative to the task's folder.
    pub path: String,
    /// What happens to it.
    pub effect: RestoredEffect,
}

/// What happens to a file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "snake_case")]
pub enum RestoredEffect {
    /// It is written where there is none.
    Created,
    /// Its content or its executable bit changes.
    Rewritten,
    /// It goes.
    Removed,
}

/// One turn, as the user sees it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct TurnRef {
    /// Its number.
    pub turn: u32,
    /// The message that started it.
    pub prompt: String,
}

/// What became of the edit a key names.
#[derive(Debug, Clone, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum TurnHistoryLookup {
    /// Done: its receipt.
    Done(TurnHistoryReceipt),
    /// It may still run, or the host stopped during it. The same call with the same key
    /// settles it.
    Pending,
    /// No edit has this key: never received, or refused.
    None,
}

/// Support announced in `harness_status`. Absent on older hosts.
#[derive(Debug, Default, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct TurnHistoryCapabilities {
    /// Version 1: `expectedTurn`, `files` and `idempotencyKey` of `harness_undo_turn` and
    /// `harness_redo_turn`, and `harness_turn_history`.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub turn_history_protocol: Option<u32>,
    /// Version 1: `harness_turn_attachments` verifies every original file of a message.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub turn_attachments_protocol: Option<u32>,
    /// What each engine reads of the turns that remain after an edit. An engine absent from
    /// the list promises nothing.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    #[cfg_attr(test, ts(as = "Option<Vec<TurnHistoryEngine>>", optional))]
    pub turn_history_engines: Vec<TurnHistoryEngine>,
}

/// One engine of [`TurnHistoryCapabilities`].
#[derive(Debug, Clone, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct TurnHistoryEngine {
    /// Its id, as `harness_engines` names it.
    pub engine: &'static str,
    /// What it reads.
    pub conversation: TurnConversation,
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// The wire a client is written against, field by field.
    #[test]
    fn the_answers_are_told_apart_by_their_status() {
        let receipt = TurnHistoryReceipt {
            action: TurnHistoryAction::Undo,
            turn: 3,
            prompt: "Third".into(),
            turns: vec![1, 2],
            files: TurnFilesEffect::Kept,
            changed_files: Vec::new(),
            tree_before: "t".into(),
            tree_after: "t".into(),
            backup: "b".into(),
            not_restored: Vec::new(),
            conversation: TurnConversation::Recap,
            seq: 42,
        };
        let expected = json!({
            "status": "done", "action": "undo", "turn": 3, "prompt": "Third", "turns": [1, 2],
            "files": "kept", "changedFiles": [], "treeBefore": "t", "treeAfter": "t",
            "backup": "b", "conversation": "recap", "seq": 42,
        });
        let done = TurnHistoryResult::Done(receipt.clone());
        assert_eq!(serde_json::to_value(done).unwrap(), expected);
        let found = TurnHistoryLookup::Done(receipt);
        assert_eq!(serde_json::to_value(found).unwrap(), expected);
        assert_eq!(
            serde_json::to_value(TurnHistoryLookup::None).unwrap(),
            json!({ "status": "none" })
        );
        let refused = TurnHistoryResult::Refused(TurnHistoryRefused {
            code: TurnHistoryRefusal::TopChanged,
            reason: "turn 4 came since".into(),
            top: Some(4),
            paths: Vec::new(),
        });
        assert_eq!(
            serde_json::to_value(refused).unwrap(),
            json!({ "status": "refused", "code": "top_changed", "reason": "turn 4 came since", "top": 4 })
        );
        let changed = TurnHistoryRefused {
            code: TurnHistoryRefusal::FilesChanged,
            reason: "changed".into(),
            top: Some(3),
            paths: vec!["a.txt".into()],
        };
        assert_eq!(
            serde_json::to_value(changed).unwrap(),
            json!({ "code": "files_changed", "reason": "changed", "top": 3, "paths": ["a.txt"] })
        );
        assert_eq!(
            serde_json::to_value(TurnHistoryCapabilities::default()).unwrap(),
            json!({}),
            "a host that cannot do it announces nothing"
        );
    }

    #[test]
    fn an_edit_names_its_turn_and_a_field_it_does_not_know_is_refused() {
        let read = |value| serde_json::from_value::<TurnHistoryEdit>(value);
        let edit = read(json!({ "taskId": "desk-1", "expectedTurn": 3 })).unwrap();
        assert_eq!((edit.expected_turn, edit.files), (3, None));
        let keep = read(json!({ "taskId": "desk-1", "expectedTurn": 3, "files": "keep" }));
        assert_eq!(keep.unwrap().files, Some(TurnFiles::Keep));
        for wrong in [
            json!({ "taskId": "desk-1", "files": "keep" }),
            json!({ "taskId": "desk-1", "expectedTurn": null }),
            json!({ "taskId": "desk-1", "expectedTurn": 3, "files": "kept" }),
            json!({ "taskId": "desk-1", "expectedTurn": 3, "file": "keep" }),
        ] {
            assert!(read(wrong.clone()).is_err(), "{wrong}");
        }
    }
}
