//! A variant of a session from one of its messages (`variantForkProtocol`), asked for by a
//! request that can be repeated. The rule is `orcharness-kernel-core`'s
//! (`harness/checkpoints/variant.rs`); here, the source is held as for any fork, and so is the
//! id of the new session, which nothing else may start meanwhile.

use crate::hub::TaskState;
use crate::session::Session;
use crate::sessions::Hold;
use crate::HarnessHost;
use orcharness_kernel_core::harness as core;
use orcharness_rpc::turn_history::{TurnConversation, TurnRef};
use orcharness_rpc::variant_fork as rpc;
use serde_json::json;
use sha2::{Digest, Sha256};

#[cfg(all(test, unix))]
mod tests;

/// Files a kept copy names.
const KEPT_NAMED: usize = 100;
const RUNNING: &str = "the agent is still working: wait for the end of the turn to go on from \
    one of its messages";

fn sha256(text: &str) -> String {
    format!("{:x}", Sha256::digest(text.as_bytes()))
}

fn key_digest(variant_id: &str) -> Result<String, String> {
    if variant_id.is_empty() || variant_id.len() > 256 {
        return Err("invalid variantId: 1 to 256 bytes expected".into());
    }
    Ok(sha256(variant_id))
}

fn refused(code: rpc::VariantRefusal, reason: String) -> rpc::VariantForkResult {
    rpc::VariantForkResult::Refused(rpc::VariantRefused { code, reason })
}

impl HarnessHost {
    /// Makes the variant `call` names, or gives it back when it is there. Its ids are checked.
    pub fn fork_variant(&self, call: &rpc::VariantFork) -> Result<rpc::VariantForkResult, String> {
        let (source, fork) = (call.task_id.as_str(), call.fork_id.as_str());
        if source == fork {
            return Err("a variant needs an id of its own".into());
        }
        let mut untracked = call.untracked.clone().unwrap_or_default();
        untracked.sort();
        untracked.dedup();
        let files = match call.files {
            rpc::VariantFiles::Keep => core::VariantFiles::Keep {
                untracked: untracked.clone(),
            },
            rpc::VariantFiles::FromPoint if untracked.is_empty() => core::VariantFiles::FromPoint,
            rpc::VariantFiles::FromPoint => {
                return Err("`untracked` goes with `files: keep`".into());
            }
        };
        // The request by its meaning: neither the order of its fields nor of the paths counts.
        let request = json!([source, fork, call.anchor_turn, call.files, untracked]);
        let asked = core::VariantFork {
            task_id: fork.to_owned(),
            anchor_turn: call.anchor_turn,
            files,
            key: core::RequestKey {
                key_digest: key_digest(&call.variant_id)?,
                request_digest: sha256(&request.to_string()),
            },
        };
        let ready = self.ready_ref()?;
        let _work = ready.reset.enter()?;
        let mut running = false;
        let mut checked = false;
        let held = self.hold(source, Hold::Fork, |session| {
            checked = true;
            running = session.is_some_and(|session| {
                matches!(
                    session.view().state,
                    TaskState::Running | TaskState::Starting
                )
            });
            // A variant already made is given back whatever its source does.
            Ok(())
        });
        let _source = match held {
            Ok(held) => held,
            Err(reason) => {
                let ephemeral = self.sessions()?.get(source).is_some_and(Session::ephemeral);
                if checked || ephemeral {
                    return Err(reason);
                }
                return Ok(refused(rpc::VariantRefusal::Busy, reason));
            }
        };
        if running {
            let found = ready
                .harness
                .variant(source, &asked.key.key_digest)
                .map_err(|e| e.to_string())?;
            if !matches!(
                found,
                core::VariantLookup::Done(_) | core::VariantLookup::Deleted
            ) {
                return Ok(refused(rpc::VariantRefusal::TurnRunning, RUNNING.into()));
            }
        }
        // Its own session may be open already: the variant is then there, and given back.
        let _fork = match self.hold(fork, Hold::Fork, |_| Ok(())) {
            Ok(held) => held,
            Err(reason) => return Ok(refused(rpc::VariantRefusal::Busy, reason)),
        };
        // The sandbox first, as for a new task: no worktree without it.
        orcharness_kernel_sandbox::require().map_err(|e| e.to_string())?;
        let made = ready
            .harness
            .fork_variant(source, &asked)
            .map_err(|e| e.to_string())?;
        Ok(match made {
            core::VariantOutcome::Done(done) => rpc::VariantForkResult::Done(receipt(*done).into()),
            core::VariantOutcome::Refused(code, reason) => refused(refusal(code), reason),
        })
    }

    /// What became of the variant `variant_id` of `source`.
    pub fn fork_receipt(
        &self,
        source: &str,
        variant_id: &str,
    ) -> Result<rpc::VariantLookup, String> {
        let digest = key_digest(variant_id)?;
        // Before the journal: a fork that ends in between is then read there.
        let forking = self.hold_of(source)? == Some(Hold::Fork);
        let found = self
            .ready_ref()?
            .harness
            .variant(source, &digest)
            .map_err(|e| e.to_string())?;
        Ok(match found {
            core::VariantLookup::Done(done) => rpc::VariantLookup::Done(receipt(*done).into()),
            core::VariantLookup::Pending => rpc::VariantLookup::Pending,
            core::VariantLookup::Deleted => rpc::VariantLookup::Deleted,
            // It may be the fork under way, not in the journal yet.
            core::VariantLookup::None if forking => rpc::VariantLookup::Pending,
            core::VariantLookup::None => rpc::VariantLookup::None,
        })
    }
}

/// For the answer to a deletion.
pub(crate) fn kept_copy(kept: core::KeptCopy) -> rpc::DeletedSession {
    use core::CopyKept;
    use orcharness_kernel_git::CopyHolds;
    let mut files = Vec::new();
    let reason = kept.why.to_string();
    let code = match kept.why {
        CopyKept::Shared => rpc::KeptCopyCode::Shared,
        CopyKept::Holds(more) => match more {
            CopyHolds::Files(held) => {
                files = held;
                files.truncate(KEPT_NAMED);
                rpc::KeptCopyCode::Files
            }
            CopyHolds::Commits => rpc::KeptCopyCode::Commits,
            CopyHolds::Locked => rpc::KeptCopyCode::Locked,
            CopyHolds::Operation => rpc::KeptCopyCode::Operation,
            CopyHolds::Detached => rpc::KeptCopyCode::Detached,
            CopyHolds::RepositoryGone => rpc::KeptCopyCode::RepositoryGone,
            CopyHolds::Unknown(_) => rpc::KeptCopyCode::Unknown,
        },
    };
    rpc::DeletedSession {
        kept_copy: rpc::KeptCopy {
            path: kept.path.display().to_string(),
            code,
            reason,
            files,
        },
    }
}

pub(crate) fn refusal(code: core::VariantRefusal) -> rpc::VariantRefusal {
    use core::VariantRefusal as Core;
    use rpc::VariantRefusal as Wire;
    match code {
        Core::TurnRunning => Wire::TurnRunning,
        Core::AnchorUnknown => Wire::AnchorUnknown,
        Core::NoRepository => Wire::NoRepository,
        Core::NoCommit => Wire::NoCommit,
        Core::CheckpointMissing => Wire::CheckpointMissing,
        Core::SourceMissing => Wire::SourceMissing,
        Core::UntrackedChanged => Wire::UntrackedChanged,
        Core::TaskExists => Wire::TaskExists,
        Core::VariantDeleted => Wire::VariantDeleted,
    }
}

fn receipt(done: core::VariantReceipt) -> rpc::VariantReceipt {
    let prefix: Vec<TurnRef> = done
        .prefix
        .into_iter()
        .map(|turn| TurnRef {
            turn: turn.turn,
            prompt: turn.prompt,
        })
        .collect();
    let pairs: Vec<_> = prefix
        .iter()
        .map(|turn| (turn.turn, &turn.prompt))
        .collect();
    rpc::VariantReceipt {
        task_id: done.task_id,
        source: done.source,
        anchor_turn: done.anchor_turn,
        prefix_digest: sha256(&json!(pairs).to_string()),
        prefix,
        files: match done.files {
            core::TurnFilesEffect::Kept => rpc::VariantFiles::Keep,
            core::TurnFilesEffect::Restored => rpc::VariantFiles::FromPoint,
        },
        tree_digest: done.tree,
        checkpoint: done.checkpoint,
        copied: done.copied,
        left_out: done.left_out,
        repo: done.repo.display().to_string(),
        worktree: done.worktree,
        folder: done.folder.map(|folder| folder.display().to_string()),
        conversation: TurnConversation::Recap,
    }
}
