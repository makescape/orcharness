//! What the operator decides on a session, open or closed: its proposed plan, the question of
//! its engine. Closed, the session is opened again for it, as a message would
//! ([`HarnessHost::reopen_as_it_was`]), and the decision is that message: journaled before the
//! turn it starts, once (`turn.queued_by_user`, `decision`).
//!
//! A permission card is not decided here: it dies with the turn that asked. The engine asks
//! again if it still needs to.
use crate::attachments::{RequestIdentity, Turn};
use crate::session::queue::Queue;
use crate::sessions::Opening;
use crate::HarnessHost;
use orcharness_kernel_core::harness::{left_question_prompt, DecisionState, DecisionSubject};
use orcharness_kernel_core::permissions::PermissionMode;
use orcharness_kernel_core::questions::QuestionRequest;
use orcharness_kernel_core::Harness;
use orcharness_rpc::session::{AnswerQuestion, ProposedPlanDecisionCall};
use sha2::{Digest, Sha256};
use std::sync::Arc;

/// The identity of a decision on `subject`: the same choice sent twice is one decision, another
/// choice is refused. One taken back because its turn never started counts no more.
fn identity(
    harness: &Harness,
    task_id: &str,
    subject: DecisionSubject,
    request: &[u8],
) -> Result<RequestIdentity, String> {
    let taken_back = harness
        .decisions(task_id, subject)
        .map_err(|error| error.to_string())?
        .into_iter()
        .filter(|state| *state == DecisionState::Withdrawn)
        .count();
    // RPC request keys are UTF-8: this prefix reserves the key for a decision.
    let mut key = Sha256::new();
    match subject {
        DecisionSubject::Plan(id) => {
            key.update(b"\xfforcharness-plan-decision\0");
            key.update(format!("{task_id}\0{id}"));
        }
        DecisionSubject::Question(id) => {
            key.update(b"\xfforcharness-question-answer\0");
            key.update(format!("{task_id}\0{id}"));
        }
    }
    if taken_back > 0 {
        key.update(format!("\0{taken_back}"));
    }
    Ok(RequestIdentity {
        key_digest: format!("{:x}", key.finalize()),
        request_digest: format!("{:x}", Sha256::digest(request)),
        expected_turn: None,
        decision: Some(subject.journal()),
    })
}

pub(crate) fn of_plan(
    harness: &Harness,
    call: &ProposedPlanDecisionCall,
) -> Result<RequestIdentity, String> {
    // Who answers the cards is no part of what was decided.
    let decided = ProposedPlanDecisionCall {
        attended: None,
        ..call.clone()
    };
    let request = serde_json::to_vec(&decided).map_err(|error| error.to_string())?;
    let subject = DecisionSubject::Plan(&call.plan_id);
    identity(harness, &call.task_id, subject, &request)
}

/// The turn a decision starts, once its plan is checked to be the current one.
pub(crate) fn plan_turn(
    harness: &Harness,
    call: &ProposedPlanDecisionCall,
    mode: PermissionMode,
) -> Result<Turn, String> {
    let prompt = harness
        .plan_decision_prompt(&call.task_id, &call.plan_id, mode, call.note.as_deref())
        .map_err(|error| error.to_string())?;
    Ok(Turn {
        consigne: prompt,
        permission_mode: Some(mode),
        attended: call.attended.unwrap_or_default(),
        ..Turn::mail()
    })
}

fn unknown(id: &str) -> String {
    format!("question {id} already handled or unknown")
}

impl HarnessHost {
    /// Approves the proposed plan, or keeps planning with a note.
    pub(crate) fn decide_plan(
        &self,
        call: &ProposedPlanDecisionCall,
        mode: PermissionMode,
    ) -> Result<(), String> {
        let ready = self.ready_ref()?;
        let _work = ready.reset.enter()?;
        let mut sessions = self.sessions()?;
        self.refuse_held(&call.task_id)?;
        self.refuse_prepared(&call.task_id)?;
        if let Some(session) = sessions.get(&call.task_id).filter(|s| !s.stopped()) {
            self.refuse_during_update(session.view().engine)?;
            self.admit_org_open(&session.view(), Some(mode))?;
            return session.decide_plan(call, mode);
        }
        self.decide_closed(
            &mut sessions,
            &call.task_id,
            call.attended.unwrap_or_default(),
            || of_plan(&ready.harness, call),
            || plan_turn(&ready.harness, call, mode),
        )
    }

    /// Journals a decision on a closed session and opens it for the turn that follows.
    ///
    /// Under the lock of the sessions, so a second click finds the session open. `turn` checks
    /// the subject first: refused, nothing is journaled. The same decision found waiting (a stop
    /// came before its turn) goes on; another one takes its place, since nothing ran.
    fn decide_closed(
        &self,
        sessions: &mut std::collections::HashMap<String, crate::session::Session>,
        task_id: &str,
        attended: bool,
        identity: impl Fn() -> Result<RequestIdentity, String>,
        turn: impl FnOnce() -> Result<Turn, String>,
    ) -> Result<(), String> {
        let ready = self.ready_ref()?;
        let queue = Queue {
            harness: Arc::clone(&ready.harness),
            dir: ready.data_dir.clone(),
        };
        let mut identity_now = identity()?;
        let waiting = match queue.lookup(task_id, &identity_now) {
            Ok(None) => false,
            Ok(Some(admission)) => {
                let state = ready.harness.admission_state(task_id, &admission);
                if state.map_err(|error| error.to_string())? != DecisionState::Waiting {
                    return Ok(());
                }
                true
            }
            Err(taken) => {
                let withdrawn = ready
                    .harness
                    .withdraw_decision(task_id, "replaced by another decision");
                if !withdrawn.map_err(|error| error.to_string())? {
                    return Err(taken);
                }
                identity_now = identity()?;
                false
            }
        };
        let turn = if waiting {
            // The admission holds its message.
            Turn {
                attended,
                ..Turn::mail()
            }
        } else {
            turn()?
        };
        let opening = Opening::Message(Box::new(turn), Some(&identity_now));
        self.reopen_as_it_was(sessions, task_id, opening).map(drop)
    }

    /// The question a closed session is still waiting on. An open one tells its own to the
    /// clients that subscribe.
    pub fn question_left(&self, task_id: &str) -> Result<Option<QuestionRequest>, String> {
        let ready = self.ready_ref()?;
        if self.sessions()?.get(task_id).is_some_and(|s| !s.stopped()) {
            return Ok(None);
        }
        ready
            .harness
            .left_question(task_id)
            .map_err(|error| error.to_string())
    }

    /// Submits the answer to a pending question. With `taskId`, one a closed session left is
    /// answered too: it opens again with the answer, or drops the question passed (no answer).
    pub fn answer_question(&self, call: AnswerQuestion) -> Result<(), String> {
        let ready = self.ready_ref()?;
        let _work = ready.reset.enter()?;
        let id = call.question_id.as_str();
        let Some(task_id) = call.task_id.as_deref() else {
            return ready.approver.answer_question(id, call.answers);
        };
        let mut sessions = self.sessions()?;
        if sessions.get(task_id).is_some_and(|s| !s.stopped()) {
            drop(sessions);
            return match ready
                .approver
                .answer_question_for(Some(task_id), id, call.answers.clone())
            {
                // The first of two clicks opened the session with this answer.
                Err(error) => self.answered_already(task_id, &call, error),
                answered => answered,
            };
        }
        self.refuse_held(task_id)?;
        self.refuse_prepared(task_id)?;
        let left = || {
            ready
                .harness
                .left_question(task_id)
                .map_err(|error| error.to_string())?
                .filter(|question| question.id == id)
                .ok_or_else(|| unknown(id))
        };
        if call.answers.is_empty() {
            left()?;
            let skipped = ready.harness.skip_question(task_id, id);
            return skipped.map_err(|error| error.to_string());
        }
        self.decide_closed(
            &mut sessions,
            task_id,
            call.attended.unwrap_or_default(),
            || of_answer(&ready.harness, task_id, &call),
            || {
                let question = left()?;
                crate::approver::check_answers(&question, &call.answers)?;
                Ok(Turn {
                    consigne: left_question_prompt(&question, &call.answers),
                    attended: call.attended.unwrap_or_default(),
                    ..Turn::mail()
                })
            },
        )
    }

    fn answered_already(
        &self,
        task_id: &str,
        call: &AnswerQuestion,
        error: String,
    ) -> Result<(), String> {
        let ready = self.ready_ref()?;
        let queue = Queue {
            harness: Arc::clone(&ready.harness),
            dir: ready.data_dir.clone(),
        };
        let identity = of_answer(&ready.harness, task_id, call)?;
        match queue.lookup(task_id, &identity)? {
            Some(_) => Ok(()),
            None => Err(error),
        }
    }
}

fn of_answer(
    harness: &Harness,
    task_id: &str,
    call: &AnswerQuestion,
) -> Result<RequestIdentity, String> {
    let request = serde_json::to_vec(&call.answers).map_err(|error| error.to_string())?;
    let subject = DecisionSubject::Question(&call.question_id);
    identity(harness, task_id, subject, &request)
}
