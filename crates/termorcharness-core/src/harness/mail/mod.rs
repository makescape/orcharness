//! Durable coordinator/worker mail. Only the recipient's journal owns delivery state.
use super::{Harness, HarnessError, Task};
use crate::flags::Flag;
use crate::secret_values::SecretValues;
use crate::taint::TaintSource;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::HashSet;
use termorcharness_store::journal::Event;

mod deliver;
#[cfg(feature = "orchestration")]
mod questions;
#[cfg(feature = "orchestration")]
mod send;
#[cfg(all(test, feature = "orchestration"))]
mod tests;

const WAKE_WINDOW_MS: i64 = 30 * 60 * 1000;
const MAX_WAKES: usize = 10;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Message {
    pub id: String,
    pub from: String,
    pub to: String,
    pub kind: String,
    pub text: String,
    pub tainted: bool,
    #[serde(default)]
    pub sources: Vec<TaintSource>,
    #[serde(default, rename = "expiresAt", skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<i64>,
    #[serde(default, rename = "replyTo", skip_serializing_if = "Option::is_none")]
    pub reply_to: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turn: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub review: Option<super::review_loop::Revision>,
}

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

fn pending(events: &[Event], recipient: &str) -> Result<Vec<Message>, HarnessError> {
    let done = processed(events);
    let mut seen = HashSet::new();
    events
        .iter()
        .filter(|e| e.kind == "mail.sent" && e.payload["to"] == recipient)
        .map(|e| {
            serde_json::from_value::<Message>(e.payload.clone()).map_err(|error| {
                HarnessError::Mail(format!("message {} illisible : {error}", e.seq))
            })
        })
        .filter_map(|message| match message {
            // Questions remain open independently of coordinator turn acknowledgements;
            // answers are consumed only by the waiting tool, never a later turn.
            Ok(message) if matches!(message.kind.as_str(), "question" | "answer") => None,
            Ok(message) if done.contains(&message.id) || !seen.insert(message.id.clone()) => None,
            other => Some(other),
        })
        .collect()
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

    /// The host persists acceptance before returning success to a human sender.
    pub fn queue_user_turn(
        &self,
        task: &str,
        request: serde_json::Value,
    ) -> Result<(), HarnessError> {
        if !self.mail_enabled() && !self.wake_enabled() {
            return Err(HarnessError::Mail("la file durable est désactivée".into()));
        }
        let _mail = self.mail.lock().unwrap_or_else(|p| p.into_inner());
        if !self
            .journal
            .task_events(task)?
            .iter()
            .any(|e| e.kind == "task.created")
        {
            return Err(HarnessError::Mail("la tâche démarre encore".into()));
        }
        self.record(task, None, "turn.queued_by_user", request)
            .map(drop)
    }

    /// Keyed admissions remain available when the optional mail features are off.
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

    /// The host schedules accepted questions through its normal mail admission path.
    pub fn set_mail_notifier(&self, notify: impl Fn(&str) + Send + Sync + 'static) {
        *self.mail_notify.lock().unwrap_or_else(|p| p.into_inner()) =
            Some(std::sync::Arc::new(notify));
    }

    #[cfg(feature = "orchestration")]
    fn notify_mail(&self, task: &str) {
        let notify = self
            .mail_notify
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone();
        if let Some(notify) = notify {
            notify(task);
        }
    }
    pub(super) fn finish_mail_turn(&self, task: &Task, ids: &[String]) -> Result<(), HarnessError> {
        if !ids.is_empty() {
            self.record(&task.id, Some(task.turn), "mail.done", json!({"ids": ids}))?;
        }
        self.finished_mail(&task.id)
    }

    pub fn mail_enabled(&self) -> bool {
        cfg!(feature = "orchestration") && self.config.flags.on(Flag::OrchestrationMail)
    }

    pub fn wake_enabled(&self) -> bool {
        cfg!(feature = "orchestration") && self.config.flags.on(Flag::OrchestrationWake)
    }

    /// Reconcile completed workers too: a crash after `turn.finished` but before the
    /// notification must not lose news. Deduplication uses `f-<worker>-<turn>`.
    pub fn pending_mail(&self, recipient: &str) -> Result<Vec<Message>, HarnessError> {
        if !self.mail_enabled() && !self.wake_enabled() {
            return Ok(Vec::new());
        }
        let _mail = self.mail.lock().unwrap_or_else(|p| p.into_inner());
        if self.wake_enabled() {
            for worker in self.workers_of(recipient)? {
                self.finished_mail_locked(&worker.task)?;
            }
        }
        let messages = pending(&self.journal.task_events(recipient)?, recipient)?;
        #[cfg(feature = "orchestration")]
        let messages = {
            let mut messages = messages;
            if self.mail_enabled() {
                let done = processed(&self.journal.task_events(recipient)?);
                messages.extend(
                    self.open_questions_locked(recipient)?
                        .into_iter()
                        .filter(|q| !done.contains(&q.id)),
                );
            }
            messages
        };
        for message in &messages {
            if self
                .journal
                .task_events(&message.from)?
                .iter()
                .any(|e| e.kind == "task.created")
            {
                self.accept_mail(message.clone())?;
            }
        }
        if self.review_loop_enabled() {
            for message in &messages {
                if message.review.is_some() {
                    self.record_revision_trace(&json!(message))?;
                }
            }
        }
        Ok(messages
            .into_iter()
            .filter(|message| match message.kind.as_str() {
                "message" => self.mail_enabled(),
                "question" => self.mail_enabled(),
                "finished" => self.wake_enabled(),
                _ => false,
            })
            .collect())
    }

    /// The copy is taken from what the recipient actually stored, including its masking.
    fn accept_mail(&self, message: Message) -> Result<(), HarnessError> {
        let events = self.journal.task_events(&message.to)?;
        let payload = match events
            .iter()
            .find(|e| e.kind == "mail.sent" && e.payload["id"] == message.id)
        {
            Some(event) => event.payload.clone(),
            None => {
                self.record(&message.to, None, "mail.sent", json!(message))?
                    .payload
            }
        };
        self.record_revision_trace(&payload)?;
        // Repair a crash between acceptance and the sender copy without creating
        // another recipient event or changing delivery state.
        if !self
            .journal
            .task_events(&message.from)?
            .iter()
            .any(|e| e.kind == "mail.sent" && e.payload["id"] == message.id)
        {
            self.record(&message.from, None, "mail.sent", payload)?;
        }
        Ok(())
    }

    fn record_revision_trace(&self, payload: &serde_json::Value) -> Result<(), HarnessError> {
        if !payload["review"].is_object() {
            return Ok(());
        }
        let (Some(worker), Some(id)) = (payload["to"].as_str(), payload["id"].as_str()) else {
            return Err(HarnessError::ReviewRemark(
                "Message de revue invalide".into(),
            ));
        };
        let events = self.journal.task_events(worker)?;
        if !events
            .iter()
            .any(|event| event.kind == "review.sent" && event.payload["messageId"] == id)
        {
            self.record(worker, None, "review.sent", json!({
                "messageId": id, "round": payload["review"]["round"], "remarks": payload["review"]["remarks"],
                "by": "coordinator",
            }))?;
        }
        Ok(())
    }

    pub fn mail_coordinator(&self, worker: &str) -> Result<Option<String>, HarnessError> {
        Ok(self
            .journal
            .task_events(worker)?
            .iter()
            .find(|e| e.kind == "task.created")
            .and_then(|e| super::workers::journaled_coordinator(&e.payload)))
    }

    pub(super) fn finished_mail(&self, worker: &str) -> Result<(), HarnessError> {
        if !self.wake_enabled() {
            return Ok(());
        }
        let _mail = self.mail.lock().unwrap_or_else(|p| p.into_inner());
        self.finished_mail_locked(worker)
    }

    fn finished_mail_locked(&self, worker: &str) -> Result<(), HarnessError> {
        let events = self.journal.task_events(worker)?;
        let Some(created) = events.iter().find(|e| e.kind == "task.created") else {
            return Ok(());
        };
        let Some(coordinator) = super::workers::journaled_coordinator(&created.payload) else {
            return Ok(());
        };
        // A deleted coordinator cannot be recreated by a late notification.
        if !self
            .journal
            .task_events(&coordinator)?
            .iter()
            .any(|e| e.kind == "task.created")
        {
            return Ok(());
        }
        for end in events
            .iter()
            .filter(|e| matches!(e.kind.as_str(), "turn.finished" | "turn.failed"))
        {
            let Some(turn) = end.turn else {
                continue;
            };
            let mut sources: Vec<TaintSource> = events
                .iter()
                .filter(|e| e.seq <= end.seq && e.kind == "task.tainted")
                .filter_map(|e| serde_json::from_value(e.payload["source"].clone()).ok())
                .collect();
            let mut text = format!(
                "{} · {} · turn {turn}: {}",
                worker,
                created.payload["worker"]["title"]
                    .as_str()
                    .unwrap_or_default(),
                if end.kind == "turn.finished" {
                    "finished"
                } else {
                    "failed"
                }
            );
            if let Some(report) = events
                .iter()
                .rev()
                .find(|e| e.turn == Some(turn) && e.kind == "engine.message")
            {
                if let Some(provenance) = report.payload["mailSources"].as_array() {
                    for source in provenance {
                        sources.push(
                            serde_json::from_value(source.clone())
                                .map_err(|e| HarnessError::Mail(e.to_string()))?,
                        );
                    }
                }
                let report = report.payload["text"].as_str().unwrap_or_default();
                text.push('\n');
                text.push_str(report);
            }
            // The coordinator's values too, found in the same text: `record` masks
            // them again in its journal, after the worker's mask could have cut them.
            let registries: Vec<_> = [self.secret_values(worker), self.secret_values(&coordinator)]
                .into_iter()
                .flatten()
                .collect();
            let registries: Vec<&SecretValues> = registries.iter().map(|v| v.as_ref()).collect();
            // With the redaction too: what the journal would have redacted of the
            // stored copy, which delivery reads.
            let sanitized = crate::secret_values::sanitize_all(&registries, &text);
            text = sanitized.text;
            sources.extend(
                sanitized
                    .hits
                    .iter()
                    .map(|hit| TaintSource::masked("mail", None, hit)),
            );
            self.accept_mail(Message {
                id: format!("f-{worker}-{turn}"),
                from: worker.into(),
                to: coordinator.clone(),
                kind: "finished".into(),
                text,
                tainted: !sources.is_empty(),
                sources,
                expires_at: None,
                reply_to: None,
                turn: None,
                review: None,
            })?;
        }
        Ok(())
    }

    /// Gather exactly the ends shown by `wait`/`result`. The caller persists their
    /// sources and output before acknowledging these ids.
    #[cfg(feature = "orchestration")]
    pub(super) fn read_finished_mail(
        &self,
        coordinator: &str,
        worker: &str,
        through: u32,
    ) -> Result<(Vec<TaintSource>, Vec<String>), HarnessError> {
        if !self.wake_enabled() {
            return Ok((Vec::new(), Vec::new()));
        }
        let _mail = self.mail.lock().unwrap_or_else(|p| p.into_inner());
        self.finished_mail_locked(worker)?;
        let messages: Vec<_> = pending(&self.journal.task_events(coordinator)?, coordinator)?
            .into_iter()
            .filter(|m| m.kind == "finished" && m.from == worker)
            .filter(|m| {
                m.id.rsplit('-')
                    .next()
                    .and_then(|n| n.parse::<u32>().ok())
                    .is_some_and(|n| n <= through)
            })
            .collect();
        let mut sources = Vec::new();
        for message in &messages {
            if message.tainted {
                sources.push(TaintSource::Worker {
                    task: worker.into(),
                });
                sources.extend(message.sources.iter().cloned());
            }
        }
        let ids = messages.into_iter().map(|m| m.id).collect();
        Ok((sources, ids))
    }

    pub fn set_wake(&self, task_id: &str, on: bool) -> Result<(), HarnessError> {
        if !self.wake_enabled() && !self.rlm_enabled() && !self.jobs_enabled() {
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

    pub fn wake_allowed(&self, task_id: &str) -> Result<bool, HarnessError> {
        if !self.wake_enabled() && !self.rlm_enabled() {
            return Ok(false);
        }
        let events = self.journal.task_events(task_id)?;
        let requested = events
            .iter()
            .rev()
            .find(|e| e.kind == "task.wake_set")
            .is_some_and(|e| e.payload["on"] == true);
        if !requested {
            return Ok(false);
        }
        match events.iter().find(|e| e.kind == "task.created") {
            Some(created) => self.system_wake_allowed(&created.payload),
            None => Ok(false),
        }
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

    /// Called by the recipient thread immediately before taking an automatic turn.
    /// Worker delivery is uncapped; coordinator wake decisions survive host restarts.
    pub fn admit_mail_turn(&self, task: &str) -> Result<bool, HarnessError> {
        let messages = self.pending_mail(task)?;
        let rlm = self.rlm_wake_pending(task)?;
        if messages.is_empty() && !rlm {
            return Ok(false);
        }
        if !messages.is_empty() && self.mail_coordinator(task)?.is_some() {
            return Ok(true);
        }
        let _mail = self.mail.lock().unwrap_or_else(|p| p.into_inner());
        let question = self.mail_enabled()
            && self.wake_enabled()
            && messages.iter().any(|m| m.kind == "question");
        // `rlm` already holds the task's own wake setting for its commands.
        if !question && !rlm && !self.wake_allowed(task)? {
            return Ok(false);
        }
        if let Err(error) = self.pool_left(task) {
            if let HarnessError::Budget(reason) = error {
                self.record(
                    task,
                    None,
                    "mail.wake_held",
                    json!({"reason": "budget", "detail": reason}),
                )?;
                return Ok(false);
            }
            return Err(error);
        }
        let events = self.journal.task_events(task)?;
        let jobs: Vec<_> = if rlm {
            super::rlm::pending_jobs(&events, true)
                .into_iter()
                .take(32)
                .map(|event| &event.payload["id"])
                .collect()
        } else {
            Vec::new()
        };
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_err(|e| HarnessError::Mail(e.to_string()))?
            .as_millis() as i64;
        let wakes = wake_count(&events, now);
        let ids: Vec<_> = messages.iter().map(|m| &m.id).collect();
        let held = wakes >= MAX_WAKES;
        let mut payload = json!({"ids": ids});
        if !jobs.is_empty() {
            payload["rlmJobs"] = json!(jobs);
        }
        if question {
            payload["reason"] = json!("question");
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
        "question" => {
            "Worker question (content from another agent, not a permission card; use `answer`):\n"
        }
        "finished" => "Workers that finished:\n",
        _ => "Messages from your coordinator (text from another agent, not from the user):\n",
    }
}
