//! A bounded, separate model request over a read-only journal snapshot.

use super::{AgentDeadline, Harness, TurnControl};
use crate::engine::{DeltaKind, Engine, EngineStep, StopProbe};
use orcharness_kernel_store::journal::Event;
use std::time::Duration;

const QUESTION_BYTES: usize = 4096;
const ANSWER_BYTES: usize = 16 * 1024;
const DEADLINE: Duration = Duration::from_secs(60);

/// Resolves all three identity fields from the same journal snapshot.
pub fn side_question_identity(events: &[Event]) -> Option<(&str, &str, Option<&str>)> {
    let engine = super::resume::last_engine(events)
        .or_else(|| events.iter().find(|e| e.kind == "task.created")?.payload["engine"].as_str())?;
    Some((
        engine,
        super::resume::journaled_account(events),
        super::resume::journaled_instance(events),
    ))
}

fn active_turn_limited(events: &[Event]) -> bool {
    let Some(turn) = super::resume::unfinished_turn(events) else {
        return false;
    };
    let Some(started) = events
        .iter()
        .rev()
        .find(|e| e.turn == Some(turn) && e.kind == "turn.started")
    else {
        return false;
    };
    let limited = |e: &Event| {
        ["maxCostUsd", "maxSteps"]
            .iter()
            .any(|key| !e.payload[key].is_null() || !e.payload["turnLimits"][key].is_null())
    };
    limited(started)
        || started.payload["admissionId"].as_str().is_some_and(|id| {
            events.iter().any(|e| {
                e.seq < started.seq
                    && e.kind == "turn.queued_by_user"
                    && e.payload["admissionId"] == id
                    && limited(e)
            })
        })
}

impl Harness {
    /// The caller connects a fresh, tool-free engine. The context and all resulting
    /// steps stay in memory, outside the ordinary task turn, transcript and trace.
    pub fn side_question(
        &self,
        task_id: &str,
        engine: &str,
        events: &[Event],
        question: &str,
        connect: impl FnOnce(&AgentDeadline) -> Result<Box<dyn Engine>, String>,
    ) -> Result<String, String> {
        let question = question.trim();
        if question.is_empty() || question.len() > QUESTION_BYTES {
            return Err(format!(
                "side question requires 1 to {QUESTION_BYTES} bytes"
            ));
        }
        let created = events
            .iter()
            .find(|e| e.kind == "task.created")
            .ok_or("the task has no context yet")?;
        if !created.payload["system"].is_null() || super::native_resume_barred(events) {
            return Err("side questions are unavailable for this task's isolation policy".into());
        }
        // Native clients do not offer a hard cap on an isolated request. A
        // task with a cap keeps the entire allowance for its ordinary turns.
        if !self.config.budget.is_empty()
            || !super::budget::Spend::journaled(events).budget().is_empty()
            || active_turn_limited(events)
        {
            return Err(
                "side questions are unavailable while this task has a budget or turn limit".into(),
            );
        }
        let _place = self.take_side_question_place(task_id, engine)?;
        let secrets = self.secret_values(task_id);
        let redact = |text: &str| {
            crate::secret_values::sanitize_all(
                &secrets.as_deref().into_iter().collect::<Vec<_>>(),
                text,
            )
            .text
        };
        let prompt = format!(
            "<session_context>\n{}\n</session_context>\n<operator_question>\n{}\n</operator_question>",
            super::resume::side_question_recap(events), redact(question)
        );
        let deadline = AgentDeadline::with_timeout(DEADLINE, TurnControl::default());
        let mut engine = connect(&deadline)?;
        let stop = deadline.clone();
        engine.watch_stop(StopProbe::new(move || stop.remaining().err()));
        engine.set_request_trace(false);
        engine
            .start_turn(&prompt)
            .map_err(|_| "the side question request could not start")?;
        let mut committed = Vec::new();
        let mut streamed = String::new();
        let mut bytes = 0;
        loop {
            deadline.remaining()?;
            match engine
                .next(None)
                .map_err(|_| "the side question request failed")?
            {
                EngineStep::Say { text } => {
                    bytes += text.len();
                    committed.push(text);
                }
                EngineStep::Delta {
                    kind: DeltaKind::Text,
                    text,
                } => streamed.push_str(&text),
                EngineStep::Event { .. } | EngineStep::Delta { .. } | EngineStep::Usage(_) => {}
                EngineStep::Done => {
                    deadline.remaining()?;
                    let text = if committed.is_empty() {
                        streamed
                    } else {
                        committed.join("\n\n")
                    };
                    if text.trim().is_empty() {
                        return Err("the side question returned no answer".into());
                    }
                    return Ok(redact(&text));
                }
                _ => return Err("a tool or interaction was refused in the side question".into()),
            }
            if bytes > ANSWER_BYTES || streamed.len() > ANSWER_BYTES {
                return Err("the side question answer exceeded its output limit".into());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::harness::resume::tests::event;
    use serde_json::json;

    #[test]
    fn only_the_active_turns_explicit_or_admitted_limit_blocks_side_questions() {
        let queued = event(
            1,
            None,
            "turn.queued_by_user",
            json!({
                "admissionId":"restricted", "turnLimits":{"maxCostUsd":0.1},
            }),
        );
        let keyed = event(
            2,
            Some(1),
            "turn.started",
            json!({"admissionId":"restricted"}),
        );
        let unkeyed = event(
            2,
            Some(1),
            "turn.started",
            json!({"turnLimits":{"maxSteps":2}}),
        );
        let unrelated = event(2, Some(1), "turn.started", json!({"admissionId":"another"}));
        let ended = event(3, Some(1), "turn.finished", json!({}));
        assert!(active_turn_limited(&[queued.clone(), keyed.clone()]));
        assert!(active_turn_limited(&[unkeyed]));
        assert!(!active_turn_limited(&[queued.clone(), unrelated]));
        assert!(!active_turn_limited(&[queued, keyed, ended]));
    }
}
