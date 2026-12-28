//! What a deleted session leaves on the disk: its answer, the list of those left by earlier
//! deletions, and their removal once the user gives them up. Orcharness Bash serves it; the Kernel
//! answers [`DeletedSession`] alone, whose `keptCopy` has the same shape here.

use serde::{Deserialize, Serialize};

use crate::variant_fork::{DeletedSession, KeptCopy};

/// Kept copies, announced in `harness_status`. A host without it ignores both `discard` fields:
/// check this before showing them.
#[derive(Debug, Default, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct KeptCopiesCapabilities {
    /// Version 1: `harness_delete` answers `keptCopies` and takes `discardCopies` and
    /// `discardWorktree`, and `harness_kept_copies` is served.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub kept_copies_protocol: Option<u32>,
}

/// `harness_delete`. Asked again of a session already deleted, it repeats the answer, less what
/// is gone since, and removes what it gives up.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct DeleteSession {
    /// The session.
    pub task_id: String,
    /// The user gives up the copies of its sub-agents, whatever they hold.
    #[serde(default)]
    #[cfg_attr(test, ts(as = "Option<bool>", optional))]
    pub discard_copies: bool,
    /// The user gives up the session's own worktree, whatever it holds.
    #[serde(default)]
    #[cfg_attr(test, ts(as = "Option<bool>", optional))]
    pub discard_worktree: bool,
}

/// Whose a copy was.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "snake_case")]
pub enum SessionCopyKind {
    /// A sub-agent's, removed with `discardCopies`.
    Agent,
    /// The session's own worktree, removed with `discardWorktree`.
    Session,
}

/// A worktree that a deleted session leaves.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct SessionCopy {
    /// Whose it was.
    pub kind: SessionCopyKind,
    /// Where it is, and why it stays.
    #[serde(flatten)]
    #[cfg_attr(test, ts(flatten))]
    pub copy: KeptCopy,
}

/// The answer of `harness_delete` under `keptCopiesProtocol`; `null` when nothing stays.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct DeletedSessionCopies {
    /// The first of them, for a client that reads one only.
    #[serde(flatten)]
    #[cfg_attr(test, ts(flatten))]
    pub first: DeletedSession,
    /// All of them.
    pub kept_copies: Vec<SessionCopy>,
}

/// One line of `harness_kept_copies {}`: a copy that a deletion left and that is still there. The
/// oldest deletion comes first.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct LeftCopy {
    /// The session, deleted: `harness_delete` still takes its id to remove the copy.
    pub task_id: String,
    /// The repository the copy is a worktree of.
    pub project: String,
    /// When the session was deleted, in milliseconds since the Unix epoch.
    pub deleted_at_ms: u64,
    /// The copy.
    #[serde(flatten)]
    #[cfg_attr(test, ts(flatten))]
    pub copy: SessionCopy,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::variant_fork::KeptCopyCode;
    use serde_json::json;

    fn copy() -> SessionCopy {
        SessionCopy {
            kind: SessionCopyKind::Agent,
            copy: KeptCopy {
                path: "/project.worktrees/bash-1-2".into(),
                code: KeptCopyCode::Files,
                reason: "it has files that Git ignores: .env".into(),
                files: vec![".env".into()],
            },
        }
    }

    /// A client that knows the Kernel's answer alone reads the first copy in it.
    #[test]
    fn the_answer_holds_the_one_of_a_variant() {
        let copy = copy();
        let kernel = DeletedSession {
            kept_copy: copy.copy.clone(),
        };
        let answer = serde_json::to_value(DeletedSessionCopies {
            first: kernel.clone(),
            kept_copies: vec![copy.clone()],
        })
        .unwrap();
        let row = json!({"kind": "agent", "path": "/project.worktrees/bash-1-2", "code": "files",
            "reason": "it has files that Git ignores: .env", "files": [".env"]});
        assert_eq!(
            answer["keptCopy"],
            serde_json::to_value(kernel).unwrap()["keptCopy"]
        );
        assert_eq!(answer["keptCopies"], json!([row]));
        let left = serde_json::to_value(LeftCopy {
            task_id: "desk-1".into(),
            project: "/project".into(),
            deleted_at_ms: 7,
            copy,
        })
        .unwrap();
        let mut told = row;
        for (key, value) in [
            ("taskId", json!("desk-1")),
            ("project", json!("/project")),
            ("deletedAtMs", json!(7)),
        ] {
            told[key] = value;
        }
        assert_eq!(left, told);
    }

    /// Nothing is given up unless the call says so.
    #[test]
    fn a_plain_deletion_gives_nothing_up() {
        let plain: DeleteSession = serde_json::from_value(json!({"taskId": "t"})).unwrap();
        assert!(!plain.discard_copies && !plain.discard_worktree);
        let call = json!({"taskId": "t", "discardWorktree": true});
        let call: DeleteSession = serde_json::from_value(call).unwrap();
        assert!(call.discard_worktree && !call.discard_copies);
        assert!(serde_json::from_value::<DeleteSession>(json!({"discardCopies": true})).is_err());
    }
}
