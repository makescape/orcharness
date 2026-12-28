//! Bash conversation-only undo and redo. There is no Git checkpoint or file operation.
//! The read request is [`crate::turn_history::TurnHistoryCall`]. Its optional `preview`
//! has no effect, as there are no files to preview.
use crate::turn_history::{TurnConversation, TurnHistoryAction, TurnHistoryEngine, TurnRef};
use serde::{Deserialize, Serialize};

/// Support announced by the session host in `harness_status`.
#[derive(Debug, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct ConversationHistoryCapabilities {
    /// Version 1: named edits on a revision, keeping files. The session must opt in too.
    pub conversation_history_protocol: u32,
    /// Engines that can restart from just the conversation that remains.
    pub conversation_history_engines: Vec<TurnHistoryEngine>,
}

/// Additional field on eligible Bash session views and message admissions.
#[derive(Debug, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct ConversationRevision {
    /// How many edits were applied. A new message does not change it.
    pub conversation_history_revision: u32,
}

/// Optional field of Bash `harness_resume` and `harness_send`.
#[derive(Debug, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct ExpectedConversationRevision {
    /// Required for the first new message after an edit. A stale revision refuses the message.
    #[cfg_attr(test, ts(optional = nullable))]
    pub expected_conversation_revision: Option<u32>,
}

/// `harness_undo_conversation_turn` or `harness_redo_conversation_turn`.
#[derive(Debug, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ConversationHistoryEdit {
    /// Session whose engine and history were checked.
    pub task_id: String,
    /// Number of the last visible turn, or the last one removed for redo.
    pub expected_turn: u32,
    /// Revision in the view, even when a pair of edits brought the same turn back.
    pub expected_revision: u32,
    /// Explicit, even though there is only one supported choice.
    pub files: ConversationFiles,
    /// True for undo and redo of a turn with original attachments. Send only to a
    /// Bash host with turnAttachmentsProtocol 1. Omission or false suffices for text.
    #[serde(default)]
    #[cfg_attr(test, ts(as = "Option<bool>", optional))]
    pub return_attachments: bool,
    /// 1 to 256 bytes. Only the same request can reuse a key after success.
    pub idempotency_key: String,
}

/// Bash only edits a conversation.
#[derive(Debug, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "snake_case")]
pub enum ConversationFiles {
    /// Do not write to the project folder.
    Keep,
}

/// What became of the files.
#[derive(Debug, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "snake_case")]
pub enum ConversationFilesEffect {
    /// No project file was written or removed.
    Kept,
}

/// `harness_conversation_history`, read with a `TurnHistoryCall`.
#[derive(Debug, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct ConversationHistoryView {
    /// A turn or an operation still holds the session.
    pub busy: bool,
    /// Visible turn numbers, in order. A turn number is never reused.
    pub turns: Vec<u32>,
    /// The turn at the end of the visible conversation.
    pub undo: Option<TurnRef>,
    /// The last turn removed, up to admission of a new message.
    pub redo: Option<TurnRef>,
    /// Only `keep`. Empty if this session cannot be edited.
    pub files: Vec<ConversationFiles>,
    /// Value to give as `expectedRevision`.
    pub revision: u32,
    /// Present when the caller supplied an idempotency key.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub receipt: Option<ConversationHistoryLookup>,
}

/// Disposition of one keyed edit. A read takes the same lock as the edit.
#[derive(Debug, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum ConversationHistoryLookup {
    /// The entire edit was committed with its receipt.
    Done(ConversationHistoryReceipt),
    /// No committed edit has this key.
    None,
}

/// What the host did with one edit.
#[derive(Debug, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum ConversationHistoryResult {
    /// The edit was applied exactly once.
    Done(ConversationHistoryReceipt),
    /// The edit did nothing and consumed no key.
    Refused(ConversationHistoryRefused),
}

/// The receipt of a committed conversation edit, also after a daemon restart.
#[derive(Debug, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct ConversationHistoryReceipt {
    /// Which way the history moved.
    pub action: TurnHistoryAction,
    /// The turn taken back or put back, including all its steering messages.
    pub turn: u32,
    /// The turn's first message.
    pub prompt: String,
    /// Visible turn numbers immediately after this edit.
    pub turns: Vec<u32>,
    /// Always `kept`.
    pub files: ConversationFilesEffect,
    /// Always empty.
    pub changed_files: Vec<String>,
    /// What a fresh engine session receives with the next message.
    pub conversation: TurnConversation,
    /// Sequence of the journal event and of `transcriptChanged`.
    pub seq: u64,
    /// Revision immediately after this edit.
    pub revision: u32,
}

/// No edit was made.
#[derive(Debug, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct ConversationHistoryRefused {
    /// Stable reason code.
    pub code: ConversationHistoryRefusal,
    /// A sentence for the user.
    pub reason: String,
    /// The turn eligible for this action now, if known.
    pub top: Option<u32>,
}

/// Reasons for a conversation-only edit to do nothing.
#[derive(Debug, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "snake_case")]
pub enum ConversationHistoryRefusal {
    /// Another turn is active.
    TurnRunning,
    /// The turn or the revision is no longer current.
    TopChanged,
    /// A new message superseded the removed turns, or none was removed.
    RedoExpired,
    /// A previous engine or its work may still be active.
    EngineNotStopped,
    /// Another operation holds the session.
    Busy,
    /// No proof that this session can be rebuilt without hidden messages.
    Unsupported,
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn conversation_edits_require_the_turn_revision_key_and_explicit_keep() {
        let valid = json!({"taskId":"t","expectedTurn":3,"files":"keep",
            "expectedRevision":0,"idempotencyKey":"undo-3"});
        let read = serde_json::from_value::<ConversationHistoryEdit>;
        assert!(!read(valid.clone()).unwrap().return_attachments);
        let mut joined = valid.clone();
        for value in [true, false] {
            joined["returnAttachments"] = json!(value);
            assert_eq!(read(joined.clone()).unwrap().return_attachments, value);
        }
        for invalid in [json!("true"), json!(1), json!(null)] {
            joined["returnAttachments"] = invalid;
            assert!(read(joined.clone()).is_err());
        }
        for key in [
            "taskId",
            "files",
            "expectedTurn",
            "expectedRevision",
            "idempotencyKey",
        ] {
            let mut missing = valid.clone();
            missing.as_object_mut().unwrap().remove(key);
            assert!(read(missing).is_err(), "{key}");
        }
        let mut restore = valid.clone();
        restore["files"] = json!("restore");
        assert!(read(restore).is_err());
        let mut extra = valid;
        extra["restore"] = json!(true);
        assert!(read(extra).is_err());
    }
}
