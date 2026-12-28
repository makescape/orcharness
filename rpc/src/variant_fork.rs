//! A new session that goes on from a message of another one (`variantForkProtocol`): what
//! `harness_fork_task` takes and answers once the call names `variantId`, and
//! `harness_fork_receipt`, which reads what became of it.
//!
//! Without `variantId`, the method keeps its call (`taskId`, `checkpoint`, `forkId`) and its
//! answer ([`crate::session::ForkView`]).
use crate::turn_history::{TurnConversation, TurnRef};
use serde::{Deserialize, Serialize};

/// `harness_fork_task` for a variant. Send it only to a host that announces
/// `variantForkProtocol`: an older one refuses the call, which has no `checkpoint`.
#[derive(Debug, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct VariantFork {
    /// The source. It is never modified.
    pub task_id: String,
    /// The id of the new session, chosen by the client as for any session.
    pub fork_id: String,
    /// 1 to 256 bytes chosen by the client. The same call with the same id gives the same
    /// variant back, or finishes one that was cut; it never makes a second one. Another call
    /// with that id is an error.
    pub variant_id: String,
    /// The last turn the variant keeps: the one before the chosen message, 0 before the first.
    pub anchor_turn: u32,
    /// The files it starts with.
    pub files: VariantFiles,
    /// With `keep`, the files Git does not track to copy too, relative to the source's folder.
    /// The others stay in the source alone (`leftOut`). Ignored files are never copied.
    #[serde(default)]
    #[cfg_attr(test, ts(optional = nullable))]
    pub untracked: Option<Vec<String>>,
}

/// The files a variant starts with.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub enum VariantFiles {
    /// A copy of the source's current files.
    Keep,
    /// The files as they were just before the message after `anchorTurn`.
    FromPoint,
}

/// The answer to a [`VariantFork`].
#[derive(Debug, Clone, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum VariantForkResult {
    /// The variant is there, made now or by an earlier call with the same `variantId`.
    Done(Box<VariantReceipt>),
    /// Nothing was made.
    Refused(VariantRefused),
}

/// The variant: a session closed until its first message (`harness_resume` with `taskId`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct VariantReceipt {
    /// The new session: the `forkId` asked for.
    pub task_id: String,
    /// The session it comes from.
    pub source: String,
    /// The last turn it keeps, 0 for none.
    pub anchor_turn: u32,
    /// The turns it keeps, in order.
    pub prefix: Vec<TurnRef>,
    /// SHA-256 of the JSON `[[turn, prompt], …]` of `prefix`, without spaces.
    pub prefix_digest: String,
    /// The files it started with.
    pub files: VariantFiles,
    /// The Git tree of these files.
    pub tree_digest: String,
    /// The commit that holds them.
    pub checkpoint: String,
    /// The untracked files copied.
    pub copied: Vec<String>,
    /// The untracked files that stayed in the source alone.
    pub left_out: Vec<String>,
    /// The repository of a worktree; its own folder for a session without a project.
    pub repo: String,
    /// It works in a worktree.
    pub worktree: bool,
    /// For a source in the user's own folder: where the variant works, in a worktree made for it
    /// in `<repository>.worktrees/`. Its session is `inPlace` there. Absent otherwise.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub folder: Option<String>,
    /// What the engine reads of `prefix` with the first message.
    pub conversation: TurnConversation,
}

/// Why nothing was made.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct VariantRefused {
    /// For the client.
    pub code: VariantRefusal,
    /// For the user, in a sentence.
    pub reason: String,
}

/// The reasons of a refusal.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "snake_case")]
pub enum VariantRefusal {
    /// A turn of the source runs, or a message already accepted waits for its turn.
    TurnRunning,
    /// The source's conversation has no turn `anchorTurn` (never had it, or it was taken back).
    AnchorUnknown,
    /// The source works in a folder of the user (`inPlace`) that is in no Git repository, or in
    /// one that appeared once a session had worked there: no copy can be made of it.
    NoRepository,
    /// The repository of that folder has no commit yet.
    NoCommit,
    /// The files `fromPoint` needs are gone; `keep` does not need them.
    CheckpointMissing,
    /// The folder of the source is gone; `fromPoint` does not need it.
    SourceMissing,
    /// A path of `untracked` is not an untracked file of the source any more.
    UntrackedChanged,
    /// Another session has the id `forkId`.
    TaskExists,
    /// This variant was made, then deleted: use a new `variantId`.
    VariantDeleted,
    /// Another operation holds the source: ask again in a moment.
    Busy,
}

/// `harness_fork_receipt`: what became of a variant whose answer was lost.
#[derive(Debug, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct VariantReceiptCall {
    /// The source.
    pub task_id: String,
    /// The variant, as the lost call named it.
    pub variant_id: String,
}

/// What became of the variant.
#[derive(Debug, Clone, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum VariantLookup {
    /// It is there.
    Done(Box<VariantReceipt>),
    /// It may still be made, or the host stopped meanwhile. The same call with the same
    /// `variantId` finishes it.
    Pending,
    /// It was made, then deleted.
    Deleted,
    /// No variant has this id: never received, or refused.
    None,
}

/// The answer of `harness_delete` when the session leaves something behind it; `null`
/// otherwise, as on an older host.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct DeletedSession {
    /// The copy made for a variant ([`VariantReceipt::folder`]), which holds more than it
    /// started with, or which something else uses.
    pub kept_copy: KeptCopy,
}

/// A worktree that stays, with its session deleted.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct KeptCopy {
    /// Its root.
    pub path: String,
    /// Why, for the client.
    pub code: KeptCopyCode,
    /// Why, for the user.
    pub reason: String,
    /// With `files`: those only it has or that it lost, 100 at most.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    #[cfg_attr(test, ts(as = "Option<Vec<String>>", optional))]
    pub files: Vec<String>,
}

/// Why a copy stays.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "snake_case")]
pub enum KeptCopyCode {
    /// It holds files that nothing else has, or lost some it started with.
    Files,
    /// It holds commits on no branch.
    Commits,
    /// Git locked it.
    Locked,
    /// A rebase, a merge or a cherry-pick did not end there.
    Operation,
    /// Another session works in it.
    Shared,
    /// Something else is in its place, or its repository does not know it any more.
    Detached,
    /// Its repository is gone.
    RepositoryGone,
    /// Git could not say what it holds.
    Unknown,
}

/// Support announced in `harness_status`. Absent on older hosts.
#[derive(Debug, Default, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct VariantForkCapabilities {
    /// Version 1: `variantId` of `harness_fork_task`, and `harness_fork_receipt`. What each
    /// engine reads of the turns kept is that of `turnHistoryEngines`.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub variant_fork_protocol: Option<u32>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_variant_names_its_point_and_its_files() {
        let call = |files: &str| {
            serde_json::from_value::<VariantFork>(json!({
                "taskId": "desk-1", "forkId": "desk-2", "variantId": "v", "anchorTurn": 1,
                "files": files, "untracked": ["notes.txt"],
            }))
        };
        assert_eq!(call("keep").unwrap().files, VariantFiles::Keep);
        assert_eq!(call("fromPoint").unwrap().files, VariantFiles::FromPoint);
        assert!(call("from_point").is_err());
        let refused = VariantForkResult::Refused(VariantRefused {
            code: VariantRefusal::AnchorUnknown,
            reason: "no turn 9".into(),
        });
        assert_eq!(
            serde_json::to_value(refused).unwrap(),
            json!({ "status": "refused", "code": "anchor_unknown", "reason": "no turn 9" })
        );
        let status = serde_json::to_value(VariantLookup::Deleted).unwrap();
        assert_eq!(status, json!({ "status": "deleted" }));
    }
}
