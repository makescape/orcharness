//! Admission of automatic turns, keyed human turns and the readers of historical mail.
//! Coordination mail is retired: only old journals still hold `mail.sent` events,
//! and the wake path admits a task's own finished background commands (`kernel.jobs`).
use super::{Harness, HarnessError, Task};
use serde_json::json;
use std::collections::HashSet;
use termorcharness_store::journal::Event;

const WAKE_WINDOW_MS: i64 = 30 * 60 * 1000;
const MAX_WAKES: usize = 10;

pub(super) type Notify = std::sync::Arc<dyn Fn(&str) + Send + Sync>;

/// Inclusion is not processing: failed turns count only after prompt acceptance.
fn processed(events: &[Event]) -> HashSet<String> {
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
impl Harness {
    /// A failed preparation consumed the admission even though no turn started.
    /// Never replay it on reopen; retain the reason alongside its stable id.
    pub fn fail_queued_turn(&self, task: &str, id: &str, reason: &str) -> Result<(), HarnessError> {
        let events = self.journal.task_events(task)?;
        if events.iter().any(|e| {
            matches!(e.kind.as_str(), "turn.started" | "turn.admission_failed")
                && e.payload["admissionId"] == id
        }) {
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
        mut request: serde_json::Value,
    ) -> Result<(Event, bool), HarnessError> {
        let valid = |digest: &str| {
            digest.len() == 64 && digest.bytes().all(|byte| byte.is_ascii_hexdigit())
        };
        if !valid(key_digest) || !valid(request_digest) {
            return Err(HarnessError::Mail("empreinte de demande invalide".into()));
        }
        // Images first, as in `record`: see there.
        termorcharness_store::redact::strip_images(&mut request);
        if let Some(values) = self.secret_values(task) {
            values.sanitize_value(&mut request);
        }
        let (event, created) =
            self.journal
                .append_idempotent_turn(task, key_digest, request_digest, request)?;
        if created {
            self.transcripts.append(&self.journal, &event);
            self.sink.publish(&event);
        }
        Ok((event, created))
    }

    /// RETIRED(wp6): nothing calls the notifier since coordination mail is gone; kept
    /// while the harness still holds its slot.
    pub fn set_mail_notifier(&self, notify: impl Fn(&str) + Send + Sync + 'static) {
        *self.mail_notify.lock().unwrap_or_else(|p| p.into_inner()) =
            Some(std::sync::Arc::new(notify));
    }

    /// RETIRED(wp6): no turn carries mail any more; kept while the turn still calls it.
    pub(in crate::harness) fn deliver_mail(
        &self,
        _task: &mut Task,
        consigne: &str,
    ) -> Result<(String, Vec<String>), HarnessError> {
        Ok((consigne.to_owned(), Vec::new()))
    }

    /// RETIRED(wp6): no mail narrows a worker any more; kept while the turn still calls it.
    pub(in crate::harness) fn enforce_mail_ceiling(
        &self,
        _task: &mut Task,
    ) -> Result<(), HarnessError> {
        Ok(())
    }

    /// RETIRED(wp6): no turn carries mail any more; kept while the turn still calls it.
    pub(super) fn finish_mail_turn(
        &self,
        _task: &Task,
        _ids: &[String],
    ) -> Result<(), HarnessError> {
        Ok(())
    }

    /// RETIRED(wp6): coordination mail is gone; always off until callers are swept.
    pub fn mail_enabled(&self) -> bool {
        false
    }

    /// RETIRED(wp6): coordinator wakes are gone; always off until callers are swept.
    pub fn wake_enabled(&self) -> bool {
        false
    }

    /// The opt-out for job wakes (`harness_wake_set`): `on: false` keeps the task's
    /// finished background commands from starting a turn on their own.
    pub fn set_wake(&self, task_id: &str, on: bool) -> Result<(), HarnessError> {
        if !self.jobs_enabled() {
            return Err(HarnessError::Mail(
                "les réveils sont désactivés sur cette machine".into(),
            ));
        }
        let _mail = self.mail.lock().unwrap_or_else(|p| p.into_inner());
        let events = self.journal.task_events(task_id)?;
        if !events.iter().any(|e| e.kind == "task.created") {
            return Err(HarnessError::Mail(format!("tâche {task_id} inconnue")));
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

/// Reconstructed history contains processed mail only. Pending mail is delivered
/// separately in full, so recap truncation can never acknowledge or replace it.
pub(in crate::harness) fn historical_request(events: &[Event], turn: &Event) -> String {
    let consigne = turn.payload["consigne"].as_str().unwrap_or_default();
    let mut text = historical_mail(events, turn);
    text.push_str(consigne);
    text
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
