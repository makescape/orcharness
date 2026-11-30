use super::{Harness, Message, Task};
use crate::harness::workers::{named, pending_card, Refusal, WorkerState};
use crate::taint::TaintSource;
use serde::Deserialize;
use serde_json::Value;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Send {
    task: String,
    message: String,
    remarks: Option<Vec<String>>,
}

impl Harness {
    pub(in crate::harness) fn send_task(
        &self,
        task: &Task,
        input: &Value,
    ) -> Result<(String, Vec<TaintSource>), Refusal> {
        if !self.mail_enabled() {
            return Err(Refusal::Model(
                "send_task: orchestration.mail is off".into(),
            ));
        }
        let send: Send = serde_json::from_value(input.clone())
            .map_err(|e| Refusal::Model(format!("send_task: invalid input: {e}")))?;
        if send.message.trim().is_empty() {
            return Err(Refusal::Model(
                "send_task: message must not be empty".into(),
            ));
        }
        let workers = self.workers_of(&task.id)?;
        let plans = self.plans_of(&task.id)?;
        let worker =
            named::named("send_task", &send.task, &workers, &plans).map_err(Refusal::Model)?;
        let source = task.workers.as_ref().expect("checked by the turn");
        let events = self
            .journal
            .task_events(&worker.task)
            .map_err(super::HarnessError::from)?;
        if !events.iter().any(|e| e.kind == "task.created") {
            return Err(Refusal::Model("send_task: this worker was deleted".into()));
        }
        if !matches!(
            source.state(&worker.task),
            WorkerState::Working | WorkerState::Idle
        ) {
            return Err(Refusal::Model(
                "send_task: this worker is closed; ask the user to resume it first".into(),
            ));
        }
        if pending_card(&events).is_some() {
            return Err(Refusal::Model(
                "send_task: this worker waits for a card; only the user can answer it".into(),
            ));
        }
        let mut sources = task.taint.sources().to_vec();
        // The recipient's values too, found in the same text: `record` masks them
        // again in the worker's journal, after this one's mask could have cut them.
        let sender = task.secrets.values();
        let recipient = self.secret_values(&worker.task);
        let mut registries = vec![sender.as_ref()];
        registries.extend(recipient.as_deref());
        let sanitized = crate::secret_values::sanitize_all(&registries, &send.message);
        let text = sanitized.text;
        sources.extend(
            sanitized
                .hits
                .iter()
                .map(|hit| TaintSource::masked("mail", None, hit)),
        );
        if sanitized.redacted {
            sources.push(TaintSource::redacted("mail", None));
        }
        {
            let _mail = self.mail.lock().unwrap_or_else(|p| p.into_inner());
            // Deletion shares this lock, so a late send cannot recreate its inbox.
            let events = self
                .journal
                .task_events(&worker.task)
                .map_err(super::HarnessError::from)?;
            if !events.iter().any(|e| e.kind == "task.created") {
                return Err(Refusal::Model("send_task: this worker was deleted".into()));
            }
            let review = self
                .prepare_revision(task, &worker.task, &events, send.remarks)
                .map_err(Refusal::Model)?;
            let seq = self
                .journal
                .last_seq()
                .map_err(super::HarnessError::from)?
                .unwrap_or(0)
                + 1;
            self.accept_mail(Message {
                id: format!("m-{}-{seq}", task.id),
                from: task.id.clone(),
                to: worker.task.clone(),
                kind: "message".into(),
                text,
                tainted: !sources.is_empty(),
                sources,
                expires_at: None,
                reply_to: None,
                turn: None,
                review,
            })?;
        }
        source.deliver(&worker.task);
        Ok((
            format!(
                "Message accepted for {}: delivered at its next turn.",
                worker.task
            ),
            Vec::new(),
        ))
    }
}
