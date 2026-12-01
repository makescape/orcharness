use crate::flags::Flag;
#[cfg(feature = "orchestration")]
use crate::harness::Task;
use crate::harness::{Harness, HarnessError};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeSet;
use termorcharness_store::journal::Event;

const MAX_TEXT: usize = 4_096;
const MAX_REMARKS: usize = 24;
#[cfg(feature = "orchestration")]
const DEFAULT_ROUNDS: usize = 3;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Anchor {
    Message {
        seq: i64,
    },
    Diff {
        checkpoint: String,
        path: String,
        line: u32,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Revision {
    pub by: String,
    pub round: usize,
    pub remarks: Vec<String>,
}

impl Harness {
    pub fn review_loop_enabled(&self) -> bool {
        self.mail_enabled() && self.config.flags.on(Flag::ReviewLoop)
    }

    pub fn add_worker_remark(
        &self,
        worker: &str,
        anchor: Anchor,
        text: &str,
    ) -> Result<Value, HarnessError> {
        if !self.review_loop_enabled() {
            return Err(invalid("Le flag review.loop est désactivé"));
        }
        let text = text.trim();
        if text.is_empty() || text.len() > MAX_TEXT {
            return Err(invalid("La remarque doit contenir entre 1 et 4 096 octets"));
        }
        let _lock = self
            .mail
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let events = self.journal.task_events(worker)?;
        if !events.iter().any(|event| {
            event.kind == "task.created" && event.payload["worker"]["coordinator"].is_string()
        }) {
            return Err(invalid("Cette session n’est pas un travailleur"));
        }
        check_anchor(&events, &anchor)?;
        if let Some(existing) = events.iter().rev().find(|event| {
            event.kind == "review.remark"
                && event.payload["anchor"] == json!(anchor)
                && event.payload["text"] == text
        }) {
            return Ok(existing.payload.clone());
        }
        if pending_remarks(&events).count() >= MAX_REMARKS {
            return Err(invalid("Trop de remarques attendent une réponse"));
        }
        let seq = self.journal.last_seq()?.unwrap_or(0) + 1;
        Ok(self.record(worker, None, "review.remark", json!({
            "id": format!("r-{worker}-{seq}"), "by": "human", "anchor": anchor, "text": text,
        }))?.payload)
    }

    #[cfg(feature = "orchestration")]
    pub(in crate::harness) fn prepare_revision(
        &self,
        task: &Task,
        worker: &str,
        events: &[Event],
        remarks: Option<Vec<String>>,
    ) -> Result<Option<Revision>, String> {
        let review = task
            .system
            .as_ref()
            .and_then(|system| system.manifest.delegation.review.as_ref());
        if !self.review_loop_enabled() {
            return if remarks.is_some() || review.is_some_and(|review| review.required) {
                Err("send_task: review.loop is off".into())
            } else {
                Ok(None)
            };
        }
        if events.iter().any(|event| event.kind == "review.blocked") {
            return Err("send_task: this worker is blocked for human review".into());
        }
        let available: BTreeSet<&str> = pending_remarks(events)
            .filter_map(|event| event.payload["id"].as_str())
            .collect();
        let Some(remarks) = remarks else {
            return if !available.is_empty() || review.is_some_and(|review| review.required) {
                Err("send_task: read result and include the pending human remarks".into())
            } else {
                Ok(None)
            };
        };
        let unique: BTreeSet<&str> = remarks.iter().map(String::as_str).collect();
        if unique.len() != remarks.len()
            || unique != available
            || (unique.is_empty() && !review.is_some_and(|review| review.required))
        {
            return Err("send_task: remarks must match the worker's pending human remarks".into());
        }
        let round = revisions(events, worker).count() + 1;
        let limit = review.map_or(DEFAULT_ROUNDS, |review| {
            review.max_rounds.min(DEFAULT_ROUNDS)
        });
        if round > limit {
            self.record(
                worker,
                None,
                "review.blocked",
                json!({
                    "round": round - 1, "maxRounds": limit, "by": "coordinator",
                }),
            )
            .map_err(|error| error.to_string())?;
            return Err(
                "send_task: the review round limit was reached; the worker waits for the user"
                    .into(),
            );
        }
        Ok(Some(Revision {
            by: "coordinator".into(),
            round,
            remarks,
        }))
    }

    #[cfg(feature = "orchestration")]
    pub(in crate::harness) fn worker_remarks(&self, events: &[Event]) -> Option<String> {
        if !self.review_loop_enabled() {
            return None;
        }
        let remarks: Vec<_> = pending_remarks(events)
            .map(|event| {
                format!(
                    "{} · {}\n{}",
                    event.payload["id"].as_str().unwrap_or_default(),
                    event.payload["anchor"],
                    event.payload["text"].as_str().unwrap_or_default()
                )
            })
            .collect();
        (!remarks.is_empty())
            .then(|| format!("--- remarks from the user ---\n{}", remarks.join("\n\n")))
    }
}

#[cfg(feature = "orchestration")]
fn revisions<'a>(events: &'a [Event], worker: &'a str) -> impl Iterator<Item = &'a Event> + 'a {
    events.iter().filter(move |event| {
        event.kind == "mail.sent"
            && event.payload["to"] == worker
            && event.payload["review"].is_object()
    })
}

fn pending_remarks(events: &[Event]) -> impl Iterator<Item = &Event> {
    let included: BTreeSet<_> = events
        .iter()
        .filter(|event| event.kind == "mail.sent" && event.payload["review"].is_object())
        .flat_map(|event| {
            event.payload["review"]["remarks"]
                .as_array()
                .into_iter()
                .flatten()
        })
        .filter_map(Value::as_str)
        .collect();
    events.iter().filter(move |event| {
        event.kind == "review.remark"
            && event.payload["id"]
                .as_str()
                .is_some_and(|id| !included.contains(id))
    })
}

fn check_anchor(events: &[Event], anchor: &Anchor) -> Result<(), HarnessError> {
    let exists = match anchor {
        Anchor::Message { seq } => events.iter().any(|event| {
            event.seq == *seq && matches!(event.kind.as_str(), "engine.message" | "turn.started")
        }),
        Anchor::Diff {
            checkpoint,
            path,
            line,
        } => {
            crate::permissions::validate_relative_path(path)
                .map_err(|_| invalid("Chemin de remarque invalide"))?;
            *line > 0
                && events.iter().any(|event| {
                    event.kind == "checkpoint.created"
                        && event.payload["commit"] == checkpoint.as_str()
                        && event.payload["changes"].as_array().is_some_and(|changes| {
                            changes.iter().any(|change| change["path"] == path.as_str())
                        })
                })
        }
    };
    if exists {
        Ok(())
    } else {
        Err(invalid("L’ancre ne correspond pas à cette mission"))
    }
}

fn invalid(reason: &str) -> HarnessError {
    HarnessError::ReviewRemark(reason.to_owned())
}
