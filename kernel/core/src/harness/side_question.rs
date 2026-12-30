//! A bounded, separate model request over a read-only journal snapshot.

use super::{AgentDeadline, Harness, TurnControl};
use crate::engine::{DeltaKind, Engine, EngineStep, StopProbe};
use orcharness_kernel_store::journal::Event;
use std::time::Duration;

const QUESTION_BYTES: usize = 4096;
const ANSWER_BYTES: usize = 32 * 1024;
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
        self.org_apart(engine).map_err(|error| error.to_string())?;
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
        let mut engine =
            self.connect_apart(Some(task_id), "side_question", || connect(&deadline))?;
        // Its context is the session's: an engine's error could quote it.
        let failed = |_: &str| "the side question request failed".to_owned();
        only_answer(&mut *engine, &prompt, &deadline, "side question", &failed)
            .map(|text| redact(&text))
    }

    /// The caller connects a fresh, tool-free engine for one text of the operator, away from
    /// any task: nothing is journaled, and a harness with a budget, which could not count the
    /// request, refuses it.
    pub fn rewrite_text(
        &self,
        engine: &str,
        prompt: &str,
        limit: Duration,
        connect: impl FnOnce(&AgentDeadline) -> Result<Box<dyn Engine>, String>,
    ) -> Result<String, String> {
        if !self.config.budget.is_empty() {
            return Err("text rewriting is unavailable under a budget".into());
        }
        self.org_apart(engine).map_err(|error| error.to_string())?;
        let deadline = AgentDeadline::with_timeout(limit, TurnControl::default());
        let mut engine = self.connect_apart(None, "rewrite", || connect(&deadline))?;
        only_answer(&mut *engine, prompt, &deadline, "text request", &|error| {
            format!("the text request failed: {error}")
        })
    }

    /// The engine of a request away from the turns, once the rules allow the login it is really
    /// on, and the audit log holds its kind.
    fn connect_apart(
        &self,
        task_id: Option<&str>,
        kind: &'static str,
        connect: impl FnOnce() -> Result<Box<dyn Engine>, String>,
    ) -> Result<Box<dyn Engine>, String> {
        let engine = connect()?;
        self.org_engine(engine.as_ref())?;
        #[cfg(unix)]
        self.audit_request(task_id, kind, engine.id())
            .map_err(|error| error.to_string())?;
        #[cfg(not(unix))]
        let _ = (task_id, kind);
        Ok(engine)
    }
}

/// The one answer of a tool-free engine, within `deadline`. `what` names the request, and
/// `failed` words what its engine reports.
fn only_answer(
    engine: &mut dyn Engine,
    prompt: &str,
    deadline: &AgentDeadline,
    what: &str,
    failed: &dyn Fn(&str) -> String,
) -> Result<String, String> {
    let stop = deadline.clone();
    engine.watch_stop(StopProbe::new(move || stop.remaining().err()));
    engine.set_request_trace(false);
    engine
        .start_turn(prompt)
        .map_err(|error| failed(&error.to_string()))?;
    let mut committed = Vec::new();
    let mut streamed = String::new();
    let mut bytes = 0;
    loop {
        deadline.remaining()?;
        match engine
            .next(None)
            .map_err(|error| failed(&error.to_string()))?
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
                    return Err(format!("the {what} returned no answer"));
                }
                return Ok(text);
            }
            _ => return Err(format!("a tool or interaction was refused in the {what}")),
        }
        if bytes > ANSWER_BYTES || streamed.len() > ANSWER_BYTES {
            return Err(format!("the {what} answer exceeded its output limit"));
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
