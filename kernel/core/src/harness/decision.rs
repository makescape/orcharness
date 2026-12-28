//! What the operator decides for a session that is closed since: a proposed plan
//! ([`super::plan_approval`]) or a question the app stopped before it was answered.
//!
//! The decision is the admission of its turn (`turn.queued_by_user`, `decision`), journaled
//! before the session opens again. Should that turn never start, the decision is taken back
//! ([`Harness::withdraw_decision`]) and its subject waits for the operator as before.
//! A permission card is never decided this way: nothing is allowed by a reopening.

use super::mail::consumed_admission;
use super::resume::journaled_mode;
use super::{Harness, HarnessError};
use crate::permissions::PermissionMode;
use crate::questions::{QuestionAnswers, QuestionRequest};
use orcharness_kernel_store::journal::Event;
use serde_json::json;
use std::ops::RangeInclusive;

/// The user's own stop: what the turn was asking is over with it.
const STOPPED_BY_USER: &str = "stopped by the user";

/// What a decision is about.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DecisionSubject<'a> {
    /// The plan of this `planId`.
    Plan(&'a str),
    /// The question of this id.
    Question(&'a str),
}

impl DecisionSubject<'_> {
    /// Its mark on the admission.
    pub fn journal(self) -> serde_json::Value {
        match self {
            Self::Plan(id) => json!({ "plan": id }),
            Self::Question(id) => json!({ "question": id }),
        }
    }

    fn of(self, event: &Event) -> bool {
        event.kind == "turn.queued_by_user"
            && match self {
                Self::Plan(id) => event.payload["decision"]["plan"] == id,
                Self::Question(id) => event.payload["decision"]["question"] == id,
            }
    }
}

/// Where the admission of a decision stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DecisionState {
    /// Journaled, and its turn has not started.
    Waiting,
    /// Its turn started, or ended with it.
    Started,
    /// Taken back: its turn never started.
    Withdrawn,
}

fn state(events: &[Event], admission: &str) -> DecisionState {
    let consumed = events
        .iter()
        .find(|event| consumed_admission(event) == Some(admission));
    match consumed {
        None => DecisionState::Waiting,
        Some(event) if event.kind == "turn.admission_failed" => DecisionState::Withdrawn,
        Some(_) => DecisionState::Started,
    }
}

fn admission(event: &Event) -> Option<&str> {
    event.payload["admissionId"].as_str()
}

/// The parts of the journal between a decision taken back and its withdrawal: what they say of
/// the session (its change of mode, and the return) is as if it never was.
pub(super) fn undone(events: &[Event]) -> Vec<RangeInclusive<i64>> {
    events
        .iter()
        .filter(|event| {
            event.kind == "turn.queued_by_user" && event.payload["decision"].is_object()
        })
        .filter_map(|decided| {
            let id = admission(decided)?;
            let withdrawn = events
                .iter()
                .find(|e| e.kind == "turn.admission_failed" && admission(e) == Some(id))?;
            Some(decided.seq..=withdrawn.seq)
        })
        .collect()
}

/// The question the last turn was asking when orcharness stopped. A session closed on purpose
/// ends its turn, and the question with it.
pub(super) fn left_question(events: &[Event]) -> Option<QuestionRequest> {
    let started = events.iter().rev().find(|e| e.kind == "turn.started")?;
    let asked = events
        .iter()
        .rev()
        .find(|e| e.kind == "question.asked" && e.turn == started.turn && e.seq > started.seq)?;
    let id = asked.payload["id"].as_str()?;
    for event in events.iter().filter(|e| e.seq > asked.seq) {
        let about = event.payload["questionId"] == id;
        match event.kind.as_str() {
            "question.answered" if about => return None,
            "question.unanswered" if about && event.payload["skipped"] == true => return None,
            // Its folder or its conversation is no longer what the question was about.
            "checkpoint.restored" | "task.rebased" | "task.engine_changed" => return None,
            "turn.failed" if event.payload["error"] == STOPPED_BY_USER => return None,
            // The turn went on without the answer, or ended by itself.
            "engine.message" | "engine.plan" | "tool.requested" | "turn.finished"
                if event.turn == asked.turn =>
            {
                return None
            }
            _ => {}
        }
    }
    serde_json::from_value(asked.payload.clone()).ok()
}

impl Harness {
    /// The decisions journaled on this subject, first to last.
    pub fn decisions(
        &self,
        task_id: &str,
        subject: DecisionSubject,
    ) -> Result<Vec<DecisionState>, HarnessError> {
        let events = self.journal.task_events(task_id)?;
        Ok(events
            .iter()
            .filter(|event| subject.of(event))
            .filter_map(admission)
            .map(|id| state(&events, id))
            .collect())
    }

    /// Where an admission stands, whatever it carries.
    pub fn admission_state(
        &self,
        task_id: &str,
        admission: &str,
    ) -> Result<DecisionState, HarnessError> {
        Ok(state(&self.journal.task_events(task_id)?, admission))
    }

    /// The mode the session goes back to when the decision admitted as `id` cannot start.
    /// `None` for any other admission, and once its turn started.
    pub fn undecided_mode(
        &self,
        task_id: &str,
        id: &str,
    ) -> Result<Option<PermissionMode>, HarnessError> {
        let events = self.journal.task_events(task_id)?;
        let decided = events.iter().position(|event| {
            event.kind == "turn.queued_by_user"
                && event.payload["decision"].is_object()
                && admission(event) == Some(id)
        });
        Ok(decided
            .filter(|_| state(&events, id) == DecisionState::Waiting)
            .map(|at| journaled_mode(&events[..at])))
    }

    /// Takes back the decision whose turn never started, if a closed task has one: `reason`
    /// (its folder is gone, its engine does not start) is journaled with it, and the session
    /// is in the mode it had. Whether there was one.
    pub fn withdraw_decision(&self, task_id: &str, reason: &str) -> Result<bool, HarnessError> {
        let events = self.journal.task_events(task_id)?;
        let waiting = events.iter().rev().find_map(|event| {
            let id = admission(event).filter(|_| {
                event.kind == "turn.queued_by_user" && event.payload["decision"].is_object()
            })?;
            (state(&events, id) == DecisionState::Waiting).then_some(id)
        });
        let Some(id) = waiting else { return Ok(false) };
        let (from, to) = (journaled_mode(&events), self.undecided_mode(task_id, id)?);
        if let Some(to) = to.filter(|to| *to != from) {
            // No kernel runs: the task takes its mode, and the notes of it, when it reopens.
            self.record(
                task_id,
                None,
                "task.mode_changed",
                json!({ "from": from, "to": to, "kernelRestarted": false }),
            )?;
        }
        self.fail_queued_turn(task_id, id, reason)?;
        Ok(true)
    }

    /// The question a closed session is still waiting on: orcharness stopped, or closed it,
    /// before the operator answered, and nothing went on since.
    pub fn left_question(&self, task_id: &str) -> Result<Option<QuestionRequest>, HarnessError> {
        Ok(left_question(&self.journal.task_events(task_id)?))
    }

    /// The operator passes a question left by a closed session: it is not asked again.
    pub fn skip_question(&self, task_id: &str, question: &str) -> Result<(), HarnessError> {
        self.record(
            task_id,
            None,
            "question.unanswered",
            json!({
                "questionId": question, "skipped": true,
                "reason": "The user did not answer the question. Do not assume a choice was approved.",
            }),
        )?;
        Ok(())
    }
}

/// The message that brings the engine the answers to a question its stopped turn was asking.
pub fn left_question_prompt(request: &QuestionRequest, answers: &QuestionAnswers) -> String {
    let mut prompt = String::from(
        "You were asking the operator a question when orcharness stopped. Here is the answer: go \
         on with the request it was for. It answers the question only: it approves nothing else.\n",
    );
    for question in &request.questions {
        let answer = match answers.get(&question.id) {
            Some(values) => values.join(", "),
            None => "(not answered: do not assume a choice was approved)".into(),
        };
        prompt.push_str(&format!(
            "\nQuestion: {}\nAnswer: {answer}\n",
            question.question
        ));
    }
    prompt.truncate(prompt.trim_end().len());
    prompt
}

#[cfg(test)]
mod tests {
    use super::*;

    fn event(seq: i64, turn: Option<u32>, kind: &str, payload: serde_json::Value) -> Event {
        Event {
            seq,
            task_id: "t".into(),
            turn,
            ts_ms: seq,
            kind: kind.into(),
            payload,
        }
    }

    fn asked() -> Vec<Event> {
        let question = json!({
            "id": "question-7", "taskId": "t", "turn": 2, "questions": [{
                "id": "db", "header": "Base", "question": "Which one?", "multiSelect": false,
                "options": [{"label": "SQLite", "description": ""}],
            }],
        });
        vec![
            event(1, Some(1), "turn.started", json!({})),
            event(2, Some(1), "turn.finished", json!({})),
            event(3, Some(2), "turn.started", json!({})),
            event(4, Some(2), "question.asked", question),
        ]
    }

    /// A stop at once leaves nothing after the question; an orderly one says it was not
    /// answered, then ends the turn. Both leave it to the operator.
    #[test]
    fn a_question_is_left_by_a_stop_and_by_nothing_else() {
        let left = |after: &[(Option<u32>, &str, serde_json::Value)]| {
            let mut events = asked();
            for (seq, (turn, kind, payload)) in (5..).zip(after) {
                events.push(event(seq, *turn, kind, payload.clone()));
            }
            left_question(&events).map(|request| request.id)
        };
        let some = Some("question-7".to_owned());
        let unanswered = json!({"questionId": "question-7", "reason": "stopped"});
        assert_eq!(left(&[]), some);
        assert_eq!(
            left(&[
                (Some(2), "question.unanswered", unanswered.clone()),
                (Some(2), "turn.failed", json!({"error": "the task closed"})),
                (None, "task.closed", json!({})),
            ]),
            some
        );
        // Reopened for nothing: the cut turn is closed, no other started.
        assert_eq!(
            left(&[
                (Some(2), "turn.interrupted", json!({})),
                (None, "task.reopened", json!({})),
            ]),
            some
        );
        let answered = json!({"questionId": "question-7", "answers": {"db": ["SQLite"]}});
        let skipped = json!({"questionId": "question-7", "skipped": true});
        for over in [
            (Some(2), "question.answered", answered),
            (None, "question.unanswered", skipped),
            (Some(2), "turn.failed", json!({"error": STOPPED_BY_USER})),
            // Nobody answered in time: the model went on.
            (Some(2), "tool.requested", json!({})),
            (Some(2), "turn.finished", json!({})),
            (Some(3), "turn.started", json!({})),
            (None, "checkpoint.restored", json!({})),
        ] {
            assert_eq!(left(std::slice::from_ref(&over)), None, "{}", over.1);
        }
        assert_eq!(left_question(&asked()[..3]), None, "nothing was asked");
    }

    #[test]
    fn the_answer_names_each_question_and_approves_nothing() {
        let request = left_question(&asked()).unwrap();
        let answers = QuestionAnswers::from([("db".to_owned(), vec!["SQLite".to_owned()])]);
        let prompt = left_question_prompt(&request, &answers);
        assert!(prompt.ends_with("Question: Which one?\nAnswer: SQLite"));
        assert!(prompt.contains("approves nothing else"));
        let none = left_question_prompt(&request, &QuestionAnswers::new());
        assert!(none.contains("not answered"));
    }

    /// What a decision changed while it could not start does not count against its plan.
    #[test]
    fn a_decision_taken_back_leaves_the_session_as_it_was() {
        let decided = json!({"admissionId": "aa", "decision": {"plan": "plan-1"}});
        let mut events = vec![
            event(1, None, "task.created", json!({"permissionMode": "plan"})),
            event(2, None, "turn.queued_by_user", decided),
            event(3, None, "task.mode_changed", json!({"to": "auto"})),
        ];
        assert_eq!(state(&events, "aa"), DecisionState::Waiting);
        assert!(undone(&events).is_empty());
        events.push(event(4, None, "task.mode_changed", json!({"to": "plan"})));
        events.push(event(
            5,
            None,
            "turn.admission_failed",
            json!({"admissionId": "aa"}),
        ));
        assert_eq!(state(&events, "aa"), DecisionState::Withdrawn);
        assert_eq!(undone(&events), vec![2..=5]);
        assert!(DecisionSubject::Plan("plan-1").of(&events[1]));
        assert!(!DecisionSubject::Question("plan-1").of(&events[1]));
    }
}
