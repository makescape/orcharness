//! The history of a task's turns for a client that names the turn it saw
//! (`turnHistoryProtocol`): one turn taken back or put back, once, and where the history
//! stands. The rule is `orcharness-kernel-core`'s (`harness/checkpoints/history.rs`); here, the
//! task is held for the time of the change, as for a return to a checkpoint, and an open one
//! is changed by the thread that owns it.
//!
//! A refusal is an answer: nothing was done. An error may come after the effect (a closed
//! connection, a journal that could not be read again): `harness_turn_history` with the key
//! of the request says what became of it, and the same request again does nothing twice.

use crate::attachments::RequestIdentity;
use crate::hub::TaskState;
use crate::session::Session;
use crate::sessions::Hold;
use crate::HarnessHost;
use orcharness_kernel_core::harness as core;
use orcharness_rpc::turn_history as rpc;
use sha2::{Digest, Sha256};

#[cfg(all(test, unix))]
mod tests;

/// Announced in `harness_status`. Every engine the host starts goes on after a change in a
/// new conversation built from the journal, which holds no turn taken back
/// (`LiveEngine::end_conversation`, `renewed_recap`). A native agent keeps its own history
/// and tools: nothing is promised for it.
pub(crate) fn capabilities() -> rpc::TurnHistoryCapabilities {
    rpc::TurnHistoryCapabilities {
        turn_history_protocol: Some(1),
        turn_attachments_protocol: Some(1),
        turn_history_engines: crate::engines::ENGINE_IDS
            .iter()
            .filter(|id| {
                crate::engines::EngineChoice::parse(id).is_ok_and(|engine| !engine.is_native())
            })
            .map(|engine| rpc::TurnHistoryEngine {
                engine,
                conversation: rpc::TurnConversation::Recap,
            })
            .collect(),
    }
}

/// The digest a key is journaled under, as [`crate::rpc::request_identity`] makes it.
pub(crate) fn key_digest(key: &str) -> Result<String, String> {
    if key.is_empty() || key.len() > 256 {
        return Err("invalid idempotency key: 1 to 256 bytes expected".into());
    }
    Ok(format!("{:x}", Sha256::digest(key.as_bytes())))
}

fn busy(reason: String) -> core::TurnHistoryOutcome {
    refused(core::TurnHistoryRefusal::Busy, reason)
}

pub(crate) fn refused(code: core::TurnHistoryRefusal, reason: String) -> core::TurnHistoryOutcome {
    core::TurnHistoryOutcome::Refused(core::TurnHistoryRefused {
        code,
        reason,
        top: None,
        paths: Vec::new(),
    })
}

impl HarnessHost {
    /// Takes back or puts back the turn `call` names, unless another one is there, a turn
    /// runs or something else holds the task.
    pub(crate) fn change_turn(
        &self,
        task_id: &str,
        call: &rpc::TurnHistoryEdit,
        redo: bool,
        identity: Option<RequestIdentity>,
    ) -> Result<rpc::TurnHistoryResult, String> {
        let asked = core::TurnChange {
            redo,
            expected_turn: call.expected_turn,
            files: call.files.map(|files| match files {
                rpc::TurnFiles::Keep => core::TurnFiles::Keep,
                rpc::TurnFiles::Restore => core::TurnFiles::Restore,
            }),
            key: identity.map(|identity| core::RequestKey {
                key_digest: identity.key_digest,
                request_digest: identity.request_digest,
            }),
        };
        self.change_turn_held(task_id, asked).map(outcome)
    }

    fn change_turn_held(
        &self,
        task_id: &str,
        asked: core::TurnChange,
    ) -> Result<core::TurnHistoryOutcome, String> {
        let ready = self.ready_ref()?;
        let _work = ready.reset.enter()?;
        // Before the session is asked anything: a receipt is read back while a turn runs.
        let repeated = ready
            .harness
            .repeated_turn_change(task_id, &asked)
            .map_err(|e| e.to_string())?;
        if let Some(receipt) = repeated {
            return Ok(core::TurnHistoryOutcome::Repeated(receipt));
        }
        let ephemeral = || {
            self.sessions()
                .map(|sessions| sessions.get(task_id).is_some_and(Session::ephemeral))
        };
        let mut open = None;
        let mut refusal = None;
        let mut checked = false;
        let held = self.hold(task_id, Hold::Restore, |session| {
            checked = true;
            let Some(session) = session else {
                return Ok(());
            };
            let state = session.view().state;
            match state {
                TaskState::Running | TaskState::Starting => {
                    let reason = "the agent is still working: wait for the end of the turn to \
                                  change the conversation";
                    refusal = Some(refused(
                        core::TurnHistoryRefusal::TurnRunning,
                        reason.into(),
                    ));
                    Err(reason.into())
                }
                // Not accepted by its thread: nothing was asked of it.
                TaskState::Idle => match session.change_turn(asked.clone()) {
                    Ok(answer) => {
                        open = Some(answer);
                        Ok(())
                    }
                    Err(reason) => {
                        refusal = Some(busy(reason.clone()));
                        Err(reason)
                    }
                },
                TaskState::Closed | TaskState::Failed => Ok(()),
            }
        });
        let _held = match held {
            Ok(held) => held,
            Err(reason) => {
                return match refusal {
                    Some(refusal) => Ok(refusal),
                    // Held for something else, or a session that never takes one back.
                    None if !checked && !ephemeral()? => Ok(busy(reason)),
                    None => Err(reason),
                };
            }
        };
        match open {
            Some(answer) => answer.recv().map_err(|_| {
                "the task closed before the turn change was known: read its history again"
                    .to_string()
            })?,
            None => ready
                .harness
                .change_closed_turn(task_id, &asked)
                .map_err(|e| e.to_string()),
        }
    }

    /// Where the history of `task_id` stands; with the `key` of a change, what became of it;
    /// with `preview`, what a change would do to the files as they are.
    pub fn turn_history(
        &self,
        task_id: &str,
        key: Option<&str>,
        preview: bool,
    ) -> Result<rpc::TurnHistoryView, String> {
        let digest = key.map(key_digest).transpose()?;
        let ready = self.ready_ref()?;
        // Before the journal: a change that ends in between is then read there.
        let held = self.hold_of(task_id)?;
        let runs = self.sessions()?.get(task_id).is_some_and(|session| {
            matches!(
                session.view().state,
                TaskState::Running | TaskState::Starting
            )
        });
        let history = ready
            .harness
            .turn_history(task_id, digest.as_deref())
            .map_err(|e| e.to_string())?;
        let busy = held.is_some() || runs || history.busy;
        let preview = if preview && !busy {
            ready
                .harness
                .preview_turn_history(task_id, history.undo.as_ref(), history.redo.as_ref())
                .map_err(|e| e.to_string())?
                .map(previewed)
        } else {
            None
        };
        let named = |turn: core::TurnRef| rpc::TurnRef {
            turn: turn.turn,
            prompt: turn.prompt,
        };
        Ok(rpc::TurnHistoryView {
            busy,
            turns: history.turns,
            undo: history.undo.map(named),
            redo: history.redo.map(named),
            files: if history.restorable {
                vec![rpc::TurnFiles::Keep, rpc::TurnFiles::Restore]
            } else {
                vec![rpc::TurnFiles::Keep]
            },
            receipt: history.receipt.map(|found| match found {
                core::TurnHistoryLookup::Done(done) => rpc::TurnHistoryLookup::Done(receipt(done)),
                core::TurnHistoryLookup::Pending => rpc::TurnHistoryLookup::Pending,
                // It may be the change that holds the task, not in the journal yet.
                core::TurnHistoryLookup::None if held == Some(Hold::Restore) => {
                    rpc::TurnHistoryLookup::Pending
                }
                core::TurnHistoryLookup::None => rpc::TurnHistoryLookup::None,
            }),
            preview,
        })
    }
}

/// Files a preview names.
const PREVIEWED: usize = 500;

fn over(count: usize) -> u32 {
    u32::try_from(count.saturating_sub(PREVIEWED)).unwrap_or(u32::MAX)
}

fn previewed(found: core::HistoryPreview) -> rpc::TurnHistoryPreview {
    let restore = |preview: core::RestorePreview| rpc::RestorePreview {
        more_files: over(preview.files.len()),
        files: preview
            .files
            .into_iter()
            .take(PREVIEWED)
            .map(|(path, effect)| rpc::RestoredFile {
                path,
                effect: match effect {
                    core::FileEffect::Created => rpc::RestoredEffect::Created,
                    core::FileEffect::Rewritten => rpc::RestoredEffect::Rewritten,
                    core::FileEffect::Removed => rpc::RestoredEffect::Removed,
                },
            })
            .collect(),
        refused: preview.refused.map(wire),
    };
    let more_untracked = over(found.untracked.len());
    let mut untracked = found.untracked;
    untracked.truncate(PREVIEWED);
    rpc::TurnHistoryPreview {
        undo: found.undo.map(restore),
        redo: found.redo.map(restore),
        untracked,
        more_untracked,
        no_variant: found.no_variant.map(|(code, reason)| {
            orcharness_rpc::variant_fork::VariantRefused {
                code: crate::variant_fork::refusal(code),
                reason,
            }
        }),
    }
}

fn outcome(outcome: core::TurnHistoryOutcome) -> rpc::TurnHistoryResult {
    match outcome {
        core::TurnHistoryOutcome::Done(done) | core::TurnHistoryOutcome::Repeated(done) => {
            rpc::TurnHistoryResult::Done(receipt(done))
        }
        core::TurnHistoryOutcome::Refused(refused) => {
            rpc::TurnHistoryResult::Refused(wire(refused))
        }
    }
}

fn wire(refused: core::TurnHistoryRefused) -> rpc::TurnHistoryRefused {
    use core::TurnHistoryRefusal as Core;
    use rpc::TurnHistoryRefusal as Wire;
    rpc::TurnHistoryRefused {
        code: match refused.code {
            Core::TurnRunning => Wire::TurnRunning,
            Core::TopChanged => Wire::TopChanged,
            Core::RedoExpired => Wire::RedoExpired,
            Core::FilesChanged => Wire::FilesChanged,
            Core::FilesProtected => Wire::FilesProtected,
            Core::CheckpointMissing => Wire::CheckpointMissing,
            Core::EngineNotStopped => Wire::EngineNotStopped,
            Core::Busy => Wire::Busy,
        },
        reason: refused.reason,
        top: refused.top,
        paths: refused.paths,
    }
}

fn receipt(done: core::TurnHistoryReceipt) -> rpc::TurnHistoryReceipt {
    rpc::TurnHistoryReceipt {
        action: if done.redo {
            rpc::TurnHistoryAction::Redo
        } else {
            rpc::TurnHistoryAction::Undo
        },
        turn: done.turn,
        prompt: done.prompt,
        turns: done.turns,
        files: match done.files {
            core::TurnFilesEffect::Kept => rpc::TurnFilesEffect::Kept,
            core::TurnFilesEffect::Restored => rpc::TurnFilesEffect::Restored,
        },
        changed_files: done.changed_files,
        tree_before: done.tree_before,
        tree_after: done.tree_after,
        backup: done.backup,
        not_restored: done.left,
        conversation: rpc::TurnConversation::Recap,
        seq: done.seq,
    }
}
