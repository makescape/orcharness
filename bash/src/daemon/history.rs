//! Conversation-only edits. A single session record contains the visible transcript, its
//! redo stack, the fresh native identity and the edit receipts. The runner's files and
//! physical turn numbers remain append-only. An older daemon reads just the visible entries.
mod fork;
mod fresh;
mod projection;

use super::*;
pub(super) use fresh::fresh_request;
use orcharness_rpc::conversation_history::{
    ConversationFiles, ConversationFilesEffect, ConversationHistoryCapabilities,
    ConversationHistoryEdit, ConversationHistoryLookup as Lookup,
    ConversationHistoryReceipt as Receipt, ConversationHistoryRefusal as Code,
    ConversationHistoryRefused as Refusal, ConversationHistoryResult as ResultOfEdit,
    ConversationHistoryView, ConversationRevision, ExpectedConversationRevision,
};
use orcharness_rpc::methods::{CONVERSATION_HISTORY, UNDO_CONVERSATION_TURN};
use orcharness_rpc::turn_history::{
    TurnConversation, TurnHistoryAction as Action, TurnHistoryCall, TurnHistoryEngine, TurnRef,
};
pub(super) use projection::History;

pub(super) fn visible_turns(entries: &[Value]) -> Vec<u32> {
    projection::turns(entries)
}

fn fresh_native_id(state: &State) -> Result<String, String> {
    let native_id = os::uuid().map_err(|error| error.to_string())?;
    if native_id.is_empty()
        || state.sessions.values().any(|other| {
            other.native_id == native_id
                || other
                    .runs
                    .file_name()
                    .is_some_and(|name| name == native_id.as_str())
                || other
                    .turn_events
                    .iter()
                    .any(|event| event["payload"]["nativeId"] == native_id)
                || other
                    .usage
                    .iter()
                    .any(|event| event["payload"]["providerCost"]["nativeId"] == native_id)
        })
    {
        return Err("Could not allocate a fresh Bash conversation identifier.".into());
    }
    Ok(native_id)
}

const EDIT: &str = "conversation.edited";
const CHANGED: &str = "Bash conversation changed. Reload the session before sending.";
const INVALID: &str = "Cannot verify the Bash conversation history.";
const UNSAFE: &str =
    "The previous Bash turn or its identity could not be verified. No change was made.";

/// A private handoff containing only messages in the current revision. It accompanies the
/// next user message once, never the system prompt or the task written in the turn journal.
pub(crate) const RECAP: &str = "ORCHARNESS_BASH_RECAP";

pub(super) fn capabilities() -> ConversationHistoryCapabilities {
    ConversationHistoryCapabilities {
        conversation_history_protocol: 1,
        conversation_history_engines: vec![TurnHistoryEngine {
            engine: ENGINE,
            conversation: TurnConversation::Recap,
        }],
    }
}

fn refused(code: Code, reason: &str, top: Option<u32>) -> Answer {
    Ok(json!(ResultOfEdit::Refused(Refusal {
        code,
        reason: reason.into(),
        top,
    })))
}

/// A lost response must replay the original revision, even if a later edit or an
/// interrupted engine made the session ineligible. Current state comes from subscribe.
pub(super) fn ack(state: &State, task: &str, first: bool, key: Option<&str>) -> Value {
    let mut response = json!({"taskId": task});
    if let Some(session) = state.sessions.get(task)
        && let Some(start) = session.turn_events.iter().rev().find(|event| {
            event["kind"] == "turn.started"
                && if first {
                    event["turn"] == 1
                } else {
                    key.is_none_or(|key| event["payload"]["idempotencyKeyDigest"] == key)
                }
        })
        && let Some(revision) = number(&start["payload"]["conversationHistoryRevision"])
    {
        response["conversationHistoryRevision"] = json!(revision);
    }
    response
}

impl Session {
    /// Physical turn numbers are never reused, including after a new branch.
    pub(super) fn original_start(&self, turn: u32) -> Option<&Value> {
        let mut starts = self
            .turn_events
            .iter()
            .filter(|row| row["kind"] == "turn.started" && row["turn"] == turn);
        let start = starts.next()?;
        starts.next().is_none().then_some(start)
    }

    fn original_prompt(&self, turn: u32) -> Option<&str> {
        let payload = &self.original_start(turn)?["payload"];
        match (
            payload.get("editorPrompt"),
            payload.get("editorAttachments"),
        ) {
            (Some(text), Some(_)) => text.as_str(),
            (None, None) => payload["consigne"].as_str(),
            _ => None,
        }
    }

    pub(super) fn tell_revision(&self, object: &mut Value) {
        if self.history.enabled && !self.history.blocked {
            let revision = ConversationRevision {
                conversation_history_revision: self.history.revision,
            };
            object["conversationHistoryRevision"] = json!(revision.conversation_history_revision);
        }
    }

    /// The edit event carries no text. Its physical start event keeps the original message,
    /// even after a later message made the redo stack obsolete.
    fn edit_receipt(&self, event: &Value) -> Result<Receipt, String> {
        let payload = &event["payload"];
        let turn = number(&event["turn"]).ok_or(INVALID)?;
        Ok(Receipt {
            action: if payload["reverted"].as_bool().ok_or(INVALID)? {
                Action::Undo
            } else {
                Action::Redo
            },
            turn,
            prompt: self.original_prompt(turn).ok_or(INVALID)?.to_owned(),
            turns: serde_json::from_value(payload["turns"].clone()).map_err(|_| INVALID)?,
            files: ConversationFilesEffect::Kept,
            changed_files: Vec::new(),
            conversation: TurnConversation::Recap,
            seq: event["seq"].as_u64().ok_or(INVALID)?,
            revision: number(&payload["revision"]).ok_or(INVALID)?,
        })
    }

    fn receipt(&self, asked: &admission::Asked, verify: bool) -> Result<Option<Receipt>, String> {
        let found = self
            .turn_events
            .iter()
            .find(|event| event["payload"]["idempotencyKeyDigest"] == asked.key);
        match found {
            Some(event)
                if event["kind"] != EDIT
                    || (verify && event["payload"]["requestDigest"] != asked.request) =>
            {
                Err(admission::USED.into())
            }
            Some(event) => self.edit_receipt(event).map(Some),
            None => Ok(None),
        }
    }

    /// Do not turn a rename followed by a failed directory sync into a false refusal.
    /// No receipt is returned until the directory entry is known to be durable.
    pub(super) fn sync_edit(&self) -> Result<(), String> {
        if self.history.revision > 0 || self.history.origin.is_some() {
            os::sync_dir(&self.runs).map_err(|error| {
                format!("Cannot confirm the Bash conversation on disk: {error}")
            })?;
        }
        Ok(())
    }

    /// Never reuse a generation if the actual engine did not confirm the requested identity.
    /// A failed ordinary turn from before the first edit keeps its existing behavior.
    pub(super) fn verify_native(&mut self, finished: Option<&Finished>) {
        if self.engine == ENGINE
            && self.history.protected()
            && !finished.is_some_and(|turn| {
                !turn.restarted
                    && turn.protected
                    && turn.new_session == Some(!self.resumable)
                    && turn.native_id.as_deref() == Some(&self.native_id)
            })
        {
            self.history.blocked = true;
            if self.history.revision > 0 || self.history.origin.is_some() {
                self.resumable = false;
                return;
            }
        }
        self.resumable |= finished.is_some_and(|turn| turn.started);
    }
}

fn number(value: &Value) -> Option<u32> {
    u32::try_from(value.as_u64()?).ok()
}

impl Daemon {
    pub(super) fn conversation(&self, method: &str, params: &Value) -> Answer {
        let task = task_id(params)?;
        let key = admission::Asked::read(method, params)?;
        let mut state = self.state.lock().unwrap();
        let session = state.sessions.get(task).ok_or("Unknown Bash session")?;
        session.sync_edit()?;
        let running = session.state == "running";
        let held = state.shutdown
            || self.ending.load(Ordering::Acquire)
            || state.is_making(task)
            || state
                .cards
                .values()
                .any(|pending| pending.card["taskId"] == task)
            || state.titles.get(task).is_some_and(title::Job::pending);
        let busy = running || held;
        let history = &session.history;
        let mut turns = projection::turns(&session.entries);
        let available = history.enabled
            && !history.blocked
            && session.copies_clear()
            && session.login.home.as_deref().is_none_or(Path::is_dir);
        let undo = projection::latest(session, session.context_entries());
        let redo = history
            .redo
            .last()
            .and_then(|entries| projection::latest(session, entries));

        if method == CONVERSATION_HISTORY {
            let _: TurnHistoryCall =
                serde_json::from_value(params.clone()).map_err(|error| error.to_string())?;
            let receipt = key
                .map(|asked| session.receipt(&asked, false))
                .transpose()?
                .map(|receipt| receipt.map_or(Lookup::None, Lookup::Done));
            return Ok(json!(ConversationHistoryView {
                busy,
                turns,
                undo: undo.filter(|_| available),
                redo: redo.filter(|_| available),
                files: if available {
                    vec![ConversationFiles::Keep]
                } else {
                    vec![]
                },
                revision: history.revision,
                receipt,
            }));
        }
        let call: ConversationHistoryEdit =
            serde_json::from_value(params.clone()).map_err(|error| error.to_string())?;
        let key = key.ok_or("Bash conversation edits need an idempotency key")?;
        if let Some(receipt) = session.receipt(&key, true)? {
            return Ok(json!(ResultOfEdit::Done(receipt)));
        }
        let removing = method == UNDO_CONVERSATION_TURN;
        let top = if removing { undo } else { redo }.map(|entry| entry.turn);
        if running {
            return refused(Code::TurnRunning, "A Bash turn is still running.", top);
        }
        if held {
            return refused(
                Code::Busy,
                "The Bash session is busy. Try again shortly.",
                top,
            );
        }
        if history.blocked {
            return refused(Code::EngineNotStopped, UNSAFE, top);
        }
        if !available {
            return refused(
                Code::Unsupported,
                "This Bash session cannot safely restart from a recap.",
                None,
            );
        }
        if !removing && top.is_none() {
            return refused(Code::RedoExpired, "No turn can be put back.", None);
        }
        if top != Some(call.expected_turn) || history.revision != call.expected_revision {
            return refused(
                Code::TopChanged,
                "The conversation changed. Reload it before editing.",
                top,
            );
        }

        // A text-only client cannot promise to restore the original files to
        // its draft. Refuse before consuming its key, for undo and redo alike.
        let start = session.original_start(call.expected_turn).ok_or(INVALID)?;
        if start["payload"].get("editorAttachments").is_some() && !call.return_attachments {
            return refused(
                Code::Unsupported,
                "Update the client to edit a Bash message with attachments.",
                top,
            );
        }
        // Every edit replaces the engine identity, even a redo to the same visible prefix.
        // No CLI, Git operation or model request runs here.
        let native_id = fresh_native_id(&state)?;
        let turn = call.expected_turn;
        let mut next = history.clone();
        let mut record = session.record_for_save(task);
        let entries = record["entries"].as_array_mut().ok_or(INVALID)?;
        if removing {
            let index = entries
                .iter()
                .position(|row| row["turn"] == turn)
                .ok_or(INVALID)?;
            let suffix = entries.split_off(index);
            if suffix.iter().any(|row| row["turn"] != turn) || turns.pop() != Some(turn) {
                return Err(INVALID.into());
            }
            next.redo.push(suffix);
        } else {
            entries.extend(next.redo.pop().ok_or(INVALID)?);
            turns.push(turn);
        }
        next.revision = next.revision.checked_add(1).ok_or(INVALID)?;
        next.pending = true;
        let seq = state.sequence.checked_add(1).ok_or(INVALID)?;
        let mut event = json!({
            "taskId":task, "kind":EDIT, "turn":turn, "seq":seq, "tsMs":now_millis(),
            "payload":{"revision":next.revision, "reverted":removing, "turns":turns, "nativeId":native_id}
        });
        key.keep(&mut event["payload"]);
        let receipt = session.edit_receipt(&event)?;
        record["conversationHistory"] = next.record(&session.login);
        record["nativeId"] = json!(native_id);
        record["handoff"] = Value::Null;
        record["resumable"] = json!(false);
        record["turnEvents"]
            .as_array_mut()
            .ok_or(INVALID)?
            .push(event.clone());
        session.commit(&record).map_err(|error| error.to_string())?;

        // The atomic rename succeeded. Even if the directory sync needs another try, this
        // generation is now the only one that any reader or message admission may use.
        state.sequence = seq;
        let session = state.sessions.get_mut(task).expect("held Bash session");
        session.entries =
            std::mem::take(record["entries"].as_array_mut().expect("prepared entries"));
        session.history = next;
        session.native_id = native_id;
        session.active_handoff = None;
        session.resumable = false;
        session.turn_events.push(event);
        let synced = session.sync_edit();
        emit(
            &state,
            json!({"type":"transcriptChanged","taskId":task,"seq":seq,
            "turn":turn,"reverted":removing,"conversationHistoryRevision":receipt.revision}),
        );
        synced?;
        Ok(json!(ResultOfEdit::Done(receipt)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_confirmed_protected_generation_is_resumable_after_an_edit() {
        for attempt in [
            "confirmed",
            "foreign",
            "missing_policy",
            "resumed",
            "restarted",
        ] {
            let (mut session, _guard) = fixture_session("proof");
            session.history.enabled = true;
            session.history.revision = 1;
            let turn = Finished {
                started: true,
                protected: attempt != "missing_policy",
                new_session: Some(attempt != "resumed"),
                native_id: Some(if attempt == "foreign" {
                    "wrong-native-id".into()
                } else {
                    session.native_id.clone()
                }),
                restarted: attempt == "restarted",
                ..Finished::default()
            };
            session.verify_native(Some(&turn));
            assert_eq!(session.resumable, attempt == "confirmed", "{attempt}");
            assert_eq!(session.history.blocked, attempt != "confirmed", "{attempt}");
        }
    }
}
