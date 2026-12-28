//! Admission of automatic turns, keyed human turns and the readers of historical mail.
//! Coordination mail is retired: only old journals still hold `mail.sent` events,
//! and the wake path admits a task's own finished background commands (`kernel.jobs`).
use super::{Harness, HarnessError};
use orcharness_kernel_store::journal::Event;
use serde_json::json;
use std::collections::HashSet;

const WAKE_WINDOW_MS: i64 = 30 * 60 * 1000;
const MAX_WAKES: usize = 10;

/// Inclusion is not processing: failed turns count only after prompt acceptance.
pub(in crate::harness) fn processed(events: &[Event]) -> HashSet<String> {
    let ended: HashSet<_> = events
        .iter()
        .filter(|e| {
            e.kind == "turn.finished"
                || (e.kind == "turn.failed"
                    && events
                        .iter()
                        .any(|a| a.kind == "turn.prompt_accepted" && a.turn == e.turn))
        })
        .filter_map(|e| e.turn)
        .collect();
    let mut done = HashSet::new();
    for event in events {
        let ids = match event.kind.as_str() {
            "mail.done" | "mail.read" => event.payload["ids"].as_array(),
            "turn.started" if event.turn.is_some_and(|t| ended.contains(&t)) => {
                event.payload["mail"].as_array()
            }
            _ => None,
        };
        if let Some(ids) = ids {
            done.extend(ids.iter().filter_map(|id| id.as_str().map(str::to_owned)));
        }
    }
    done
}

fn wake_count(events: &[Event], now: i64) -> usize {
    events
        .iter()
        .filter(|e| e.kind == "mail.wake" && e.ts_ms > now - WAKE_WINDOW_MS)
        .count()
}

/// The admission closed by a dispatch or a settled failure, or taken back with the turn a
/// stop cut before its dispatch. Older journals consumed admissions at `turn.started`,
/// before a dispatch marker existed.
pub fn consumed_admission(event: &Event) -> Option<&str> {
    match event.kind.as_str() {
        "turn.admission_dispatched" | "turn.admission_failed" => {}
        "turn.started" if event.payload["admissionPending"] != true => {}
        "checkpoint.restored" => return event.payload["turnEdit"]["admissionId"].as_str(),
        _ => return None,
    }
    event.payload["admissionId"].as_str()
}

/// Turn preparation is visible in the transcript. A prepared message does not
/// enter the engine's past conversation until its dispatch is recorded.
pub(super) fn undispatched_turns(events: &[Event]) -> HashSet<u32> {
    let mut turns = HashSet::new();
    for event in events {
        let Some(turn) = event.turn else { continue };
        match event.kind.as_str() {
            "turn.started" if event.payload["admissionPending"] == true => {
                turns.insert(turn);
            }
            "turn.admission_dispatched" => {
                turns.remove(&turn);
            }
            _ => {}
        }
    }
    turns
}

impl Harness {
    /// A failed preparation settled the admission before its prompt could leave.
    /// Never replay it on reopen; retain the reason alongside its stable id.
    pub fn fail_queued_turn(&self, task: &str, id: &str, reason: &str) -> Result<(), HarnessError> {
        // The loser of a race to recover the same fresh message must not
        // declare it failed while another process is about to dispatch it.
        let _idle = if self.journal.fresh_admission(task)?.as_deref() == Some(id) {
            orcharness_kernel_git::validate_task_id(task)?;
            Some(
                super::turn::running::none_runs(&self.scratch(task)?)?.ok_or_else(|| {
                    HarnessError::Mail("another process is handling the fresh message".into())
                })?,
            )
        } else {
            None
        };
        let events = self.journal.task_events(task)?;
        if events.iter().any(|e| consumed_admission(e) == Some(id)) {
            return Ok(());
        }
        self.record(
            task,
            None,
            "turn.admission_failed",
            json!({
                "admissionId": id, "reason": reason
            }),
        )?;
        Ok(())
    }

    /// Keyed human admissions, persisted before the host returns success to the sender.
    /// Both digests are computed by the host before any request is persisted.
    pub fn queue_user_turn_idempotent(
        &self,
        task: &str,
        key_digest: &str,
        request_digest: &str,
        request: serde_json::Value,
    ) -> Result<(Event, bool), HarnessError> {
        self.queue_user_turn_at(task, key_digest, request_digest, request, None)
    }

    /// Admit just the new message of a verified closed session. Nothing older
    /// may be silently recovered ahead of it. The host checks the original
    /// binding and last turn under its session lock, then this transaction
    /// checks that the same snapshot still holds across journal connections.
    pub fn queue_closed_turn_at(
        &self,
        task: &str,
        key: &str,
        digest: &str,
        request: serde_json::Value,
        expected_seq: i64,
    ) -> Result<(Event, bool), HarnessError> {
        orcharness_kernel_git::validate_task_id(task)?;
        let changed =
            || HarnessError::Mail("session changed or busy: reload before resuming".into());
        if expected_seq <= 0
            || request["attended"] != true
            || request["permissionMode"] != "auto"
            || request["admissionId"].as_str().is_none_or(str::is_empty)
            || request["consigne"]
                .as_str()
                .is_none_or(|s| s.trim().is_empty())
            || self.journal.is_ephemeral(task)
            || self.shells().contains(task)
        {
            return Err(changed());
        }
        let events = self.journal.task_events(task)?;
        if events.last().is_none_or(|e| e.seq != expected_seq)
            || super::checkpoints::pending_restore(&events).is_some()
            || super::checkpoints::busy(&events).is_some()
            || super::goal::GoalState::fold(&events).is_some_and(|g| g.status.open())
            || super::decision::left_question(&events).is_some()
            || !super::rlm::pending_jobs(&events, false).is_empty()
            || events.iter().any(|e| {
                e.kind == "turn.queued_by_user"
                    && e.payload["admissionId"].as_str().is_none_or(str::is_empty)
            })
        {
            return Err(changed());
        }
        super::assembly_recovery::ensure_resolved(&events)?;
        let _idle = super::turn::running::none_runs(&self.scratch(task)?)?.ok_or_else(changed)?;
        self.queue_user_turn_at(task, key, digest, request, Some(expected_seq))
    }

    /// Whether `expected` is still the last turn of the thread (0: it has none), with no
    /// message waiting for its own; then the sequence of the last event this was read at.
    /// A turn taken back no longer counts.
    pub fn stands_at_turn(&self, task: &str, expected: u32) -> Result<Option<i64>, HarnessError> {
        let events = self.journal.task_events(task)?;
        let edits = orcharness_kernel_store::turn_edits::TurnEdits::read(&events);
        let last = events
            .iter()
            .rfind(|event| event.kind == "turn.started" && edits.keeps(event))
            .and_then(|event| event.turn)
            .unwrap_or(0);
        let consumed: HashSet<_> = events.iter().filter_map(consumed_admission).collect();
        let waiting = events.iter().any(|event| {
            event.kind == "turn.queued_by_user"
                && event.payload["admissionId"]
                    .as_str()
                    .is_none_or(|id| !consumed.contains(id))
        });
        let seq = events.last().map(|event| event.seq);
        Ok(seq.filter(|_| last == expected && !waiting))
    }

    /// [`Self::queue_user_turn_idempotent`] for a client that saw the thread up to the turn
    /// `expected`: `None`, with nothing admitted, when the thread went on since. An event
    /// that is no turn (a background command that ends) may come in between: read again.
    pub fn queue_turn_after(
        &self,
        task: &str,
        key_digest: &str,
        request_digest: &str,
        request: serde_json::Value,
        expected: u32,
    ) -> Result<Option<(Event, bool)>, HarnessError> {
        use orcharness_kernel_store::journal::JournalError;
        for _ in 0..8 {
            let Some(seq) = self.stands_at_turn(task, expected)? else {
                return Ok(None);
            };
            let request = request.clone();
            match self.queue_user_turn_at(task, key_digest, request_digest, request, Some(seq)) {
                Err(HarnessError::Journal(JournalError::AdmissionChanged)) => {}
                admitted => return admitted.map(Some),
            }
        }
        Ok(None)
    }

    pub(super) fn queue_user_turn_at(
        &self,
        task: &str,
        key_digest: &str,
        request_digest: &str,
        mut request: serde_json::Value,
        expected_seq: Option<i64>,
    ) -> Result<(Event, bool), HarnessError> {
        let valid = |digest: &str| {
            digest.len() == 64 && digest.bytes().all(|byte| byte.is_ascii_hexdigit())
        };
        if !valid(key_digest) || !valid(request_digest) {
            return Err(HarnessError::Mail("invalid request hash".into()));
        }
        // Images first, as in `record`: see there.
        orcharness_kernel_store::redact::strip_images(&mut request);
        if let Some(values) = self.secret_values(task) {
            values.sanitize_value(&mut request);
        }
        let (event, created) = self.journal.append_idempotent_turn_at(
            task,
            key_digest,
            request_digest,
            request,
            expected_seq,
        )?;
        if created {
            self.transcripts.append(&self.journal, &event);
            self.sink.publish(&event);
        }
        Ok((event, created))
    }

    /// The opt-out for job wakes (`harness_wake_set`): `on: false` keeps the task's
    /// finished background commands from starting a turn on their own.
    pub fn set_wake(&self, task_id: &str, on: bool) -> Result<(), HarnessError> {
        if !self.jobs_enabled() {
            return Err(HarnessError::Mail("wakes are off on this machine".into()));
        }
        let _mail = self.mail.lock().unwrap_or_else(|p| p.into_inner());
        let events = self.journal.task_events(task_id)?;
        if !events.iter().any(|e| e.kind == "task.created") {
            return Err(HarnessError::Mail(format!("unknown task {task_id}")));
        }
        self.record(task_id, None, "task.wake_set", json!({"on": on}))?;
        Ok(())
    }

    /// Whether the task's own background commands may wake it. On unless the session
    /// turned wakes off (`task.wake_set`): the commands are the task's own work, which it
    /// started and asked to hear about, unlike a coordinator's mail.
    pub fn job_wake_allowed(&self, task_id: &str) -> Result<bool, HarnessError> {
        let events = self.journal.task_events(task_id)?;
        let refused = events
            .iter()
            .rev()
            .find(|e| e.kind == "task.wake_set")
            .is_some_and(|e| e.payload["on"] == false);
        if refused {
            return Ok(false);
        }
        match events.iter().find(|e| e.kind == "task.created") {
            Some(created) => self.system_wake_allowed(&created.payload),
            None => Ok(false),
        }
    }
    /// Called by the task's thread immediately before taking an automatic turn for its
    /// finished background commands. Wake decisions survive host restarts.
    pub fn admit_mail_turn(&self, task: &str) -> Result<bool, HarnessError> {
        // `rlm_wake_pending` already holds the task's own wake setting for its commands.
        if !self.rlm_wake_pending(task)? {
            return Ok(false);
        }
        let _mail = self.mail.lock().unwrap_or_else(|p| p.into_inner());
        let events = self.journal.task_events(task)?;
        let jobs: Vec<_> = super::rlm::pending_jobs(&events, true)
            .into_iter()
            .take(32)
            .map(|event| &event.payload["id"])
            .collect();
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_err(|e| HarnessError::Mail(e.to_string()))?
            .as_millis() as i64;
        let held = wake_count(&events, now) >= MAX_WAKES;
        // `ids` stays in the payload: journals keep one shape for every `mail.wake`.
        let mut payload = json!({"ids": []});
        if !jobs.is_empty() {
            payload["rlmJobs"] = json!(jobs);
        }
        self.record(
            task,
            None,
            if held { "mail.wake_held" } else { "mail.wake" },
            payload,
        )?;
        Ok(!held)
    }
}

/// Reconstructed history contains processed mail only. Mail still pending is never
/// delivered any more: the recap names it without its text ([`undelivered_mail`]).
pub(in crate::harness) fn historical_request(events: &[Event], turn: &Event) -> String {
    let consigne = turn.payload["consigne"].as_str().unwrap_or_default();
    let mut text = historical_mail(events, turn);
    text.push_str(consigne);
    text
}

/// Messages an earlier version sent to the task that it never processed: a question
/// nobody answered, an answer never acknowledged, a message or a worker's end.
/// Coordination mail is removed, so they
/// will never arrive. `(kind, id, from)` each, oldest first.
pub(in crate::harness) fn undelivered_mail(events: &[Event]) -> Vec<(String, String, String)> {
    let Some(task) = events.first().map(|e| e.task_id.as_str()) else {
        return Vec::new();
    };
    let done = processed(events);
    let closed = |id: &serde_json::Value| {
        events.iter().any(|e| {
            (matches!(e.kind.as_str(), "mail.expired" | "mail.cancelled") && e.payload["id"] == *id)
                || (e.kind == "mail.sent"
                    && e.payload["kind"] == "answer"
                    && e.payload["replyTo"] == *id)
        })
    };
    let mut seen = HashSet::new();
    events
        .iter()
        .filter(|e| e.kind == "mail.sent" && e.payload["to"] == task)
        // An answer is kept too: one the worker never acknowledged (`mail.done`) before
        // the stop was never read.
        .filter(|e| !closed(&e.payload["id"]))
        .filter_map(|e| {
            let field = |name: &str| e.payload[name].as_str().unwrap_or_default().to_owned();
            let id = field("id");
            (!done.contains(&id) && seen.insert(id.clone()))
                .then(|| (field("kind"), id, field("from")))
        })
        .collect()
}

pub(in crate::harness) fn historical_mail(events: &[Event], turn: &Event) -> String {
    if !turn.payload["mail"].is_array() {
        return String::new();
    }
    let done = processed(events);
    let mut text = String::new();
    let ended = events.iter().any(|e| {
        e.turn == turn.turn
            && (e.kind == "turn.finished"
                || (e.kind == "turn.failed"
                    && events
                        .iter()
                        .any(|a| a.turn == turn.turn && a.kind == "turn.prompt_accepted")))
    });
    if let Some(ids) = turn.payload["mail"].as_array().filter(|_| ended) {
        for id in ids
            .iter()
            .filter_map(|id| id.as_str())
            .filter(|id| done.contains(*id))
        {
            if let Some(message) = events.iter().find(|e| {
                e.kind == "mail.sent" && e.payload["id"] == id && e.payload["to"] == turn.task_id
            }) {
                text.push_str(heading(
                    message.payload["kind"].as_str().unwrap_or_default(),
                ));
                text.push_str(&format!(
                    "[{} from {}]\n{}\n\n",
                    id,
                    message.payload["from"].as_str().unwrap_or_default(),
                    message.payload["text"].as_str().unwrap_or_default()
                ));
            }
        }
    }
    text
}

/// Messaging results acknowledged independently of turn prompt delivery must
/// remain visible after an engine loses its conversation. Receipts follow the
/// masked, tainted tool output, including in journals written before this reader.
pub(in crate::harness) fn historical_tool_result(
    events: &[Event],
    result: &Event,
) -> Option<String> {
    let tool = events.iter().rev().find(|e| {
        e.seq < result.seq
            && e.turn == result.turn
            && e.kind == "tool.requested"
            && e.payload["toolId"] == result.payload["toolId"]
    })?;
    let name = tool.payload["name"].as_str()?;
    if !matches!(name, "wait" | "result" | "ask_coordinator") {
        return None;
    }
    let acknowledged = events
        .iter()
        .filter(|e| e.seq > result.seq && e.turn == result.turn)
        .take_while(|e| !matches!(e.kind.as_str(), "tool.requested" | "tool.result"))
        .any(|e| {
            matches!(e.kind.as_str(), "mail.read" | "mail.done")
                && e.payload["ids"]
                    .as_array()
                    .is_some_and(|ids| !ids.is_empty())
        });
    acknowledged.then(|| {
        format!(
            "{name}: {}",
            result.payload["output"].as_str().unwrap_or_default()
        )
    })
}

fn heading(kind: &str) -> &'static str {
    match kind {
        "question" => "Worker question (content from another agent, not a permission card):\n",
        "finished" => "Workers that finished:\n",
        _ => "Messages from your coordinator (text from another agent, not from the user):\n",
    }
}
