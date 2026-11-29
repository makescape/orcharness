//! Content questions share the mailbox lock with answers, expiry and deletion.
//! The coordinator's journal owns their state; answers never enter turn delivery.
use super::{Harness, HarnessError, Message, Task};
use crate::engine_tools::MAX_WAIT_SECS;
use crate::harness::workers::{named, Refusal, WorkerReply};
use crate::secret_values::SecretValues;
use crate::taint::TaintSource;
use serde::Deserialize;
use serde_json::{json, Value};
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Ask {
    question: String,
    timeout_secs: Option<u64>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Answer {
    task: String,
    text: String,
}

fn now_ms() -> Result<i64, HarnessError> {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .map_err(|e| HarnessError::Mail(e.to_string()))
}

fn stopped(task: &Task) -> bool {
    task.turn_control.interrupted()
        || task.turn_control.stopped().is_some()
        || task.agents_stop.load(Ordering::SeqCst)
}

/// With the recipient's values too, found in the same text before any is masked.
fn masked(
    task: &Task,
    text: String,
    recipient: Option<Arc<SecretValues>>,
) -> (String, Vec<TaintSource>) {
    let mut sources = task.taint.sources().to_vec();
    let sender = task.secrets.values();
    let mut registries = vec![sender.as_ref()];
    registries.extend(recipient.as_deref());
    let sanitized = crate::secret_values::sanitize_all(&registries, &text);
    sources.extend(
        sanitized
            .hits
            .iter()
            .map(|hit| TaintSource::masked("mail", None, hit)),
    );
    if sanitized.redacted {
        sources.push(TaintSource::redacted("mail", None));
    }
    (sanitized.text, sources)
}

pub(super) fn sources(message: &Message, worker: bool) -> Vec<TaintSource> {
    if !message.tainted {
        return Vec::new();
    }
    let mut sources = vec![if worker {
        TaintSource::Worker {
            task: message.from.clone(),
        }
    } else {
        TaintSource::Coordinator {
            task: message.from.clone(),
        }
    }];
    sources.extend(message.sources.iter().cloned());
    sources
}

impl Harness {
    fn close_question(&self, question: &Message, kind: &str) -> Result<(), HarnessError> {
        // Deletion shares the mailbox lock. A late cancellation must not recreate
        // either task's journal after it was deleted.
        if self
            .journal
            .task_events(&question.to)?
            .iter()
            .any(|e| e.kind == "task.created")
        {
            self.record(&question.to, None, kind, json!({"id": question.id}))?;
        }
        if self
            .journal
            .task_events(&question.from)?
            .iter()
            .any(|e| e.kind == "task.created")
        {
            self.record(
                &question.from,
                question.turn,
                kind,
                json!({"id": question.id}),
            )?;
        }
        Ok(())
    }

    /// Caller holds `mail`. Read-time reconciliation closes questions left by a
    /// crash, interrupted turn, or elapsed deadline before admitting a late answer.
    pub(super) fn open_questions_locked(
        &self,
        coordinator: &str,
    ) -> Result<Vec<Message>, HarnessError> {
        let events = self.journal.task_events(coordinator)?;
        let now = now_ms()?;
        let mut questions = Vec::new();
        for event in events.iter().filter(|e| {
            e.kind == "mail.sent"
                && e.payload["kind"] == "question"
                && e.payload["to"] == coordinator
        }) {
            let question: Message = serde_json::from_value(event.payload.clone()).map_err(|e| {
                HarnessError::Mail(format!("question {} illisible : {e}", event.seq))
            })?;
            if events.iter().any(|e| {
                (matches!(e.kind.as_str(), "mail.expired" | "mail.cancelled")
                    && e.payload["id"] == question.id)
                    || (e.kind == "mail.sent"
                        && e.payload["kind"] == "answer"
                        && e.payload["replyTo"] == question.id)
            }) {
                continue;
            }
            let worker = self.journal.task_events(&question.from)?;
            if let Some(answer) = worker.iter().find(|e| {
                e.kind == "mail.sent"
                    && e.payload["kind"] == "answer"
                    && e.payload["replyTo"] == question.id
            }) {
                // Recover a crash between recipient acceptance and sender copy.
                let answer: Message = serde_json::from_value(answer.payload.clone())
                    .map_err(|e| HarnessError::Mail(e.to_string()))?;
                self.accept_mail(answer)?;
                continue;
            }
            let cancelled = !worker.iter().any(|e| e.kind == "task.created")
                || worker.iter().any(|e| {
                    (e.turn == question.turn
                        && matches!(
                            e.kind.as_str(),
                            "turn.finished" | "turn.failed" | "turn.interrupted"
                        ))
                        || (e.kind == "turn.started" && e.turn > question.turn)
                });
            if cancelled {
                self.close_question(&question, "mail.cancelled")?;
            } else if question.expires_at.is_none_or(|expires| expires <= now) {
                self.close_question(&question, "mail.expired")?;
            } else {
                questions.push(question);
            }
        }
        Ok(questions)
    }

    pub(in crate::harness) fn question_lines(
        &self,
        coordinator: &str,
    ) -> Result<WorkerReply, HarnessError> {
        if !self.mail_enabled() {
            return Ok(WorkerReply::default());
        }
        let _mail = self.mail.lock().unwrap_or_else(|p| p.into_inner());
        let questions = self.open_questions_locked(coordinator)?;
        let lines = questions
            .iter()
            .map(|q| {
                format!(
                    "- {}: question [{}]: {} (use `answer`)",
                    q.from, q.id, q.text
                )
            })
            .collect::<Vec<_>>();
        let taint = questions.iter().flat_map(|q| sources(q, true)).collect();
        Ok(WorkerReply {
            text: lines.join("\n"),
            sources: taint,
            read: questions.into_iter().map(|q| q.id).collect(),
            ..WorkerReply::default()
        })
    }

    pub(in crate::harness) fn answer_question(
        &self,
        task: &Task,
        input: &Value,
    ) -> Result<(String, Vec<TaintSource>), Refusal> {
        let answer: Answer = serde_json::from_value(input.clone())
            .map_err(|e| Refusal::Model(format!("answer: invalid input: {e}")))?;
        if answer.text.trim().is_empty() {
            return Err(Refusal::Model("answer: text must not be empty".into()));
        }
        let workers = self.workers_of(&task.id)?;
        let plans = self.plans_of(&task.id)?;
        let _mail = self.mail.lock().unwrap_or_else(|p| p.into_inner());
        // Card ids are never aliases for tasks, even if an id collides with a node.
        for id in std::iter::once(task.id.as_str()).chain(workers.iter().map(|w| w.task.as_str())) {
            if self
                .journal
                .task_events(id)
                .map_err(HarnessError::from)?
                .iter()
                .any(|e| {
                    matches!(e.kind.as_str(), "permission.card" | "project.trust_asked")
                        && e.payload["id"] == answer.task
                })
            {
                return Err(Refusal::Model(
                    "answer: card ids are refused; only the user can answer a permission card"
                        .into(),
                ));
            }
        }
        let worker =
            named::named("answer", &answer.task, &workers, &plans).map_err(Refusal::Model)?;
        let question = self.open_questions_locked(&task.id)?.into_iter().find(|q| q.from == worker.task)
            .ok_or_else(|| Refusal::Model("answer: no open question (already answered, expired or cancelled); permission cards belong to the user".into()))?;
        let (text, sources) = masked(task, answer.text, self.secret_values(&worker.task));
        let seq = self
            .journal
            .last_seq()
            .map_err(HarnessError::from)?
            .unwrap_or(0)
            + 1;
        self.accept_mail(Message {
            id: format!("a-{}-{seq}", task.id),
            from: task.id.clone(),
            to: worker.task.clone(),
            kind: "answer".into(),
            text,
            tainted: !sources.is_empty(),
            sources,
            reply_to: Some(question.id.clone()),
            expires_at: None,
            turn: None,
            review: None,
        })?;
        Ok((
            format!("Answer accepted for {} ({}).", worker.task, question.id),
            Vec::new(),
        ))
    }

    pub(in crate::harness) fn ask_coordinator(
        &self,
        task: &mut Task,
        input: &Value,
    ) -> Result<WorkerReply, Refusal> {
        let ask: Ask = serde_json::from_value(input.clone())
            .map_err(|e| Refusal::Model(format!("ask_coordinator: invalid input: {e}")))?;
        if ask.question.trim().is_empty() {
            return Err(Refusal::Model(
                "ask_coordinator: question must not be empty".into(),
            ));
        }
        if stopped(task) {
            return Err(Refusal::Model(
                "ask_coordinator: interrupted; end your turn".into(),
            ));
        }
        let coordinator = task.coordinator.clone().expect("checked by the turn");
        let timeout = Duration::from_secs(ask.timeout_secs.unwrap_or(120).clamp(1, MAX_WAIT_SECS));
        let deadline = Instant::now() + timeout;
        let question = {
            let _mail = self.mail.lock().unwrap_or_else(|p| p.into_inner());
            let events = self
                .journal
                .task_events(&task.id)
                .map_err(HarnessError::from)?;
            let count = events
                .iter()
                .filter(|e| {
                    e.kind == "mail.sent"
                        && e.payload["kind"] == "question"
                        && e.payload["from"] == task.id
                        && e.payload["turn"] == task.turn
                })
                .count();
            if count >= 3 {
                return Err(Refusal::Model("ask_coordinator: three questions this turn; end your turn with the question for the user".into()));
            }
            if !self
                .journal
                .task_events(&coordinator)
                .map_err(HarnessError::from)?
                .iter()
                .any(|e| e.kind == "task.created")
            {
                return Err(Refusal::Model(
                    "ask_coordinator: coordinator was deleted".into(),
                ));
            }
            let seq = self
                .journal
                .last_seq()
                .map_err(HarnessError::from)?
                .unwrap_or(0)
                + 1;
            let (text, sources) = masked(task, ask.question, self.secret_values(&coordinator));
            let question = Message {
                id: format!("q-{}-{seq}", task.id),
                from: task.id.clone(),
                to: coordinator.clone(),
                kind: "question".into(),
                text,
                tainted: !sources.is_empty(),
                sources,
                reply_to: None,
                expires_at: Some(now_ms()? + timeout.as_millis() as i64),
                turn: Some(task.turn),
                review: None,
            };
            self.accept_mail(question.clone())?;
            question
        };
        // Lend before scheduling: an idle coordinator may need this very place.
        let lent = self.lend_place(task);
        self.notify_mail(&coordinator);
        let waited = self.wait_for_answer(task, &question, deadline);
        // Always restore ownership or end the turn, including journal failures.
        self.take_back_mail_place(task, lent, deadline)?;
        // Cancellation and expiry can also return to the engine. Every hand-back
        // observes the coordinator's current ceiling, including model refusals.
        self.enforce_mail_ceiling(task)?;
        let Some(answer) = waited? else {
            return Ok(WorkerReply::from((
                "ask_coordinator: no answer (question expired or cancelled).".into(),
                Vec::new(),
            )));
        };
        let sources = sources(&answer, false);
        Ok(WorkerReply {
            text: answer.text,
            sources,
            done: vec![answer.id],
            ..WorkerReply::default()
        })
    }

    fn wait_for_answer(
        &self,
        task: &Task,
        question: &Message,
        deadline: Instant,
    ) -> Result<Option<Message>, Refusal> {
        loop {
            {
                let _mail = self.mail.lock().unwrap_or_else(|p| p.into_inner());
                if stopped(task) {
                    self.close_question(question, "mail.cancelled")?;
                    return Err(Refusal::Model(
                        "ask_coordinator: interrupted; no answer".into(),
                    ));
                }
                let events = self
                    .journal
                    .task_events(&task.id)
                    .map_err(HarnessError::from)?;
                if let Some(event) = events.iter().find(|e| {
                    e.kind == "mail.sent"
                        && e.payload["kind"] == "answer"
                        && e.payload["to"] == task.id
                        && e.payload["replyTo"] == question.id
                }) {
                    let answer: Message = serde_json::from_value(event.payload.clone())
                        .map_err(|e| HarnessError::Mail(e.to_string()))?;
                    return Ok(Some(answer));
                }
                let open = self.open_questions_locked(&question.to)?;
                if !open.iter().any(|q| q.id == question.id) {
                    return Ok(None);
                }
                if Instant::now() >= deadline {
                    self.close_question(question, "mail.expired")?;
                    return Ok(None);
                }
            }
            std::thread::sleep(
                Duration::from_millis(50).min(deadline.saturating_duration_since(Instant::now())),
            );
        }
    }
}
