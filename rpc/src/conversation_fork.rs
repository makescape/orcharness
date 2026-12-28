//! Bash-only continuation after a visible reply, with the original project shared.
use crate::conversation_history::ConversationHistoryRefused;
use crate::turn_history::TurnConversation;
use serde::{Deserialize, Serialize};

/// Additional field in the Bash session host's status, alongside conversation history.
#[derive(Debug, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct ConversationForkCapabilities {
    /// Version 1: a fresh conversation from a quoted recap, no filesystem snapshot.
    pub conversation_fork_protocol: u32,
}

/// The folder is never copied, released or reverted by this request.
#[derive(Debug, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "snake_case")]
pub enum SharedFiles {
    /// Both sessions work in the same project. Changes by either are visible to both.
    Shared,
}

/// `harness_fork_conversation`, only after explicit confirmation of the shared folder.
#[derive(Debug, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ConversationFork {
    /// Source session.
    pub task_id: String,
    /// New session chosen by the client.
    pub fork_id: String,
    /// Last visible reply to include.
    pub anchor_turn: u32,
    /// Latest visible turn at confirmation.
    pub expected_turn: u32,
    /// Edit revision of the visible transcript.
    pub expected_revision: u32,
    /// Creation sequence from the verified session folder.
    pub expected_created: u64,
    /// Creation time from the same proof.
    pub expected_created_ms: u64,
    /// Original project identity from the same proof. Never a path to open.
    pub expected_folder_identity: String,
    /// Lowercase hex SHA-256 of the displayed final reply's UTF-8 bytes.
    pub response_digest: String,
    /// Explicit acknowledgement of shared files.
    pub files: SharedFiles,
    /// 1 to 256 bytes. Reuse only with this exact request.
    pub idempotency_key: String,
}

/// `harness_conversation_fork_receipt`, including after reconnecting.
#[derive(Debug, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ConversationForkLookup {
    /// Original session.
    pub task_id: String,
    /// Expected new session.
    pub fork_id: String,
    /// The original request's key.
    pub idempotency_key: String,
}

/// A stopped session, before its first explicit message. No text or credentials.
#[derive(Debug, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct ConversationForkReceipt {
    /// New session.
    pub task_id: String,
    /// Originating session.
    pub source: String,
    /// Last reply included.
    pub anchor_turn: u32,
    /// Original session's revision.
    pub source_revision: u32,
    /// Latest visible turn at creation.
    pub source_top: u32,
    /// Source session creation sequence.
    pub source_created: u64,
    /// Source creation time in milliseconds.
    pub source_created_ms: u64,
    /// New session creation sequence.
    pub created: u64,
    /// New session creation time in milliseconds.
    pub created_ms: u64,
    /// Same project as the source.
    pub repo: String,
    /// Same engine.
    pub engine: String,
    /// Same account identifier, without login data.
    pub account: String,
    /// Initial revision of the child, zero.
    pub conversation_history_revision: u32,
    /// Always shared.
    pub files: SharedFiles,
    /// Always a recap.
    pub conversation: TurnConversation,
}

/// Result of a creation or receipt lookup.
#[derive(Debug, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum ConversationForkResult {
    /// Created once, even if the answer was lost.
    Done(ConversationForkReceipt),
    /// No new session. The key was not consumed.
    Refused(ConversationHistoryRefused),
    /// No such key at lookup.
    None,
    /// The reservation exists but its child is gone or could not be committed.
    Retired,
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn shared_files_and_identity_are_required_and_a_path_is_never_an_input() {
        let call = json!({
            "taskId":"t","forkId":"fork","anchorTurn":1,"expectedTurn":2,
            "expectedRevision":0,"files":"shared","idempotencyKey":"key",
            "expectedCreated":1,"expectedCreatedMs":42,"expectedFolderIdentity":"original",
            "responseDigest":"recorded"
        });
        let parse = serde_json::from_value::<ConversationFork>;
        parse(call.clone()).unwrap();
        for field in call.as_object().unwrap().keys() {
            let mut changed = call.clone();
            changed.as_object_mut().unwrap().remove(field);
            assert!(parse(changed).is_err(), "{field}");
        }
        for field in ["repo", "files", "prompt", "accountHome", "permissionMode"] {
            let mut changed = call.clone();
            changed[field] = json!("other");
            assert!(parse(changed).is_err(), "{field}");
        }
    }
}
