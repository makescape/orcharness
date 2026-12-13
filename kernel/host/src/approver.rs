//! Permission cards answered in the window. The turn thread waits for the
//! answer; no answer in time, a closed task or an interrupt is a refusal.
use super::hub::{Hub, Update};
use orcharness_kernel_core::permissions::{Answer, Approver, Card, CardPayload, Decision, Scope};
use std::collections::HashMap;
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use orcharness_kernel_core::questions::{QuestionAnswers, QuestionRequest};

struct Pending {
    card: Card,
    payload: CardPayload,
    deadline: Instant,
    reply: Sender<Answer>,
}

struct PendingQuestion {
    request: QuestionRequest,
    reply: Sender<QuestionAnswers>,
    deadline: Instant,
}

/// Turns synchronous permission decisions into cards and questions for a client.
pub struct UiApprover {
    hub: Arc<Hub>,
    timeout: Duration,
    pending: Mutex<HashMap<String, Pending>>,
    questions: Mutex<HashMap<String, PendingQuestion>>,
}

impl UiApprover {
    /// Sets up an approver that publishes to the hub and bounds the wait for each answer.
    pub fn new(hub: Arc<Hub>, timeout: Duration) -> Self {
        Self {
            hub,
            timeout,
            pending: Mutex::default(),
            questions: Mutex::default(),
        }
    }

    fn pending(&self) -> MutexGuard<'_, HashMap<String, Pending>> {
        self.pending
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Cards still waiting, for a window that subscribes after they were sent.
    pub fn waiting(&self) -> Vec<Card> {
        let now = Instant::now();
        let mut cards: Vec<Card> = self
            .pending()
            .values()
            .filter(|p| p.deadline > now)
            .map(|p| p.card.clone())
            .collect();
        cards.sort_by(|a, b| a.id.cmp(&b.id));
        cards
    }

    /// Reads the full payload of a card while its decision is pending.
    pub fn card_payload(&self, card_id: &str) -> Result<CardPayload, String> {
        self.pending()
            .get(card_id)
            .filter(|pending| pending.deadline > Instant::now())
            .map(|pending| pending.payload.clone())
            .ok_or_else(|| "card already handled or unknown".into())
    }

    /// Delivers a decision to the worker waiting on this card.
    pub fn answer(&self, card_id: &str, answer: Answer) -> Result<(), String> {
        let mut pending = self.pending();
        let card = pending
            .get(card_id)
            .filter(|card| card.deadline > Instant::now())
            .ok_or("card already handled or unknown")?;
        if answer.scope == Scope::Project
            && (answer.decision != Decision::Allow || card.payload.project_rule.is_none())
        {
            return Err("no project rule can cover this decision".into());
        }
        let card = pending
            .remove(card_id)
            .expect("pending card checked under lock");
        card.reply
            .send(answer)
            .map_err(|_| "card already handled or unknown".into())
    }

    fn questions(&self) -> MutexGuard<'_, HashMap<String, PendingQuestion>> {
        self.questions
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Lists unanswered questions for a client that subscribes late.
    pub fn waiting_questions(&self) -> Vec<QuestionRequest> {
        let now = Instant::now();
        let mut questions: Vec<_> = self
            .questions()
            .values()
            .filter(|p| p.deadline > now)
            .map(|p| p.request.clone())
            .collect();
        questions.sort_by(|a, b| a.id.cmp(&b.id));
        questions
    }

    /// Sends the answers to the call waiting on this question ID.
    pub fn answer_question(&self, id: &str, answers: QuestionAnswers) -> Result<(), String> {
        let mut pending = self.questions();
        let unknown = || format!("question {id} already handled or unknown");
        let question = pending
            .get(id)
            .filter(|question| question.deadline > Instant::now())
            .ok_or_else(unknown)?;
        for (key, values) in &answers {
            let item = question
                .request
                .questions
                .iter()
                .find(|item| item.id == *key)
                .ok_or_else(|| format!("unknown question identifier: {key}"))?;
            let max = if item.multi_select { 4 } else { 1 };
            if !(1..=max).contains(&values.len()) {
                return Err(format!("invalid number of answers for question {key}"));
            }
            if values
                .iter()
                .any(|value| value.chars().take(2001).count() > 2000)
            {
                return Err(format!("answer over 2,000 characters for question {key}"));
            }
        }
        let question = pending
            .remove(id)
            .expect("pending question checked under lock");
        question.reply.send(answers).map_err(|_| unknown())
    }

    /// Refuses the cards and dismisses the questions of the task (interrupt, closing).
    pub fn deny_task(&self, task_id: &str, reason: &str) {
        let ids: Vec<String> = self
            .pending()
            .values()
            .filter(|p| p.card.task_id == task_id)
            .map(|p| p.card.id.clone())
            .collect();
        for id in ids {
            let _ = self.answer(&id, deny(reason));
        }
        self.questions().retain(|_, pending| {
            if pending.request.task_id != task_id {
                return true;
            }
            let _ = pending.reply.send(QuestionAnswers::new());
            false
        });
    }
}

fn deny(reason: &str) -> Answer {
    Answer {
        decision: Decision::Deny {
            reason: reason.into(),
        },
        scope: Scope::Once,
    }
}

impl Approver for UiApprover {
    fn interactive_commands(&self) -> bool {
        true
    }

    fn decide(&self, card: &Card) -> Answer {
        self.decide_with_payload(card, CardPayload::from_redacted(&card.input))
    }

    fn decide_with_payload(&self, card: &Card, payload: CardPayload) -> Answer {
        let deadline = Instant::now() + self.timeout;
        let (reply, answer) = mpsc::channel();
        self.pending().insert(
            card.id.clone(),
            Pending {
                card: card.clone(),
                payload,
                deadline,
                reply,
            },
        );
        self.hub.send(Update::Card { card: card.clone() });
        // The reason goes back to the model: it stays in English.
        let answer = answer
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
            .unwrap_or_else(|_| {
                deny(&format!(
                    "the user did not answer within {} minutes",
                    self.timeout.as_secs() / 60
                ))
            });
        self.pending().remove(&card.id);
        self.hub.send(Update::CardClosed {
            task_id: card.task_id.clone(),
            card_id: card.id.clone(),
        });
        answer
    }

    fn ask(&self, request: &QuestionRequest, cancelled: &dyn Fn() -> bool) -> QuestionAnswers {
        if !self.hub.has_subscribers() {
            return QuestionAnswers::new();
        }
        let (reply, answers) = mpsc::channel();
        let deadline = Instant::now() + self.timeout;
        {
            let mut pending = self.questions();
            if cancelled() {
                return QuestionAnswers::new();
            }
            pending.insert(
                request.id.clone(),
                PendingQuestion {
                    request: request.clone(),
                    reply,
                    deadline,
                },
            );
        }
        self.hub.send(Update::Question {
            question: request.clone(),
        });
        let answers = loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if cancelled() || remaining.is_zero() || !self.hub.has_subscribers() {
                break QuestionAnswers::new();
            }
            match answers.recv_timeout(remaining.min(Duration::from_millis(100))) {
                Ok(answers) => break answers,
                Err(mpsc::RecvTimeoutError::Disconnected) => break QuestionAnswers::new(),
                Err(mpsc::RecvTimeoutError::Timeout) => {}
            }
        };
        self.questions().remove(&request.id);
        self.hub.send(Update::QuestionClosed {
            task_id: request.task_id.clone(),
            question_id: request.id.clone(),
        });
        if cancelled() {
            QuestionAnswers::new()
        } else {
            answers
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use orcharness_kernel_core::permissions::RequestKind;
    use serde_json::json;
    use std::thread;

    fn card(id: &str, task: &str) -> Card {
        Card {
            secret_request: None,
            id: id.into(),
            task_id: task.into(),
            turn: 1,
            kind: RequestKind::Tool,
            name: "run_code".into(),
            summary: "print(1)".into(),
            input: json!({ "code": "print(1)" }),
            groupable: true,
            taint: None,
        }
    }

    fn wait_for_card(approver: &UiApprover) {
        for _ in 0..200 {
            if !approver.waiting().is_empty() {
                return;
            }
            thread::sleep(Duration::from_millis(5));
        }
        panic!("the card never became pending");
    }

    #[test]
    fn the_answer_from_the_window_reaches_the_turn() {
        let approver = Arc::new(UiApprover::new(Arc::default(), Duration::from_secs(5)));
        let turn = {
            let approver = Arc::clone(&approver);
            thread::spawn(move || approver.decide(&card("c1", "t1")))
        };
        wait_for_card(&approver);
        approver
            .answer(
                "c1",
                Answer {
                    decision: Decision::Allow,
                    scope: Scope::Turn,
                },
            )
            .unwrap();
        let answer = turn.join().unwrap();
        assert_eq!(answer.decision, Decision::Allow);
        assert_eq!(answer.scope, Scope::Turn);
        assert!(approver.waiting().is_empty());
        assert!(approver.answer("c1", Decision::Allow.into()).is_err());
    }

    #[test]
    fn the_full_payload_is_available_only_while_the_card_is_pending() {
        let approver = Arc::new(UiApprover::new(Arc::default(), Duration::from_secs(5)));
        let input = json!({"code": "é".repeat(3000)});
        let turn = {
            let approver = Arc::clone(&approver);
            let input = input.clone();
            thread::spawn(move || {
                approver.decide_with_payload(&card("c1", "t1"), CardPayload::from_redacted(&input))
            })
        };
        wait_for_card(&approver);
        let full = approver.card_payload("c1").unwrap();
        assert_eq!(full.payload, input.to_string());
        assert!(!full.truncated);
        assert_ne!(approver.waiting()[0].input, input);
        approver.answer("c1", Decision::Allow.into()).unwrap();
        assert!(approver.card_payload("c1").is_err());
        turn.join().unwrap();
        let capped = CardPayload::from_redacted(&json!({"code": "é".repeat(40_000)}));
        assert!(capped.truncated);
        assert!(capped.payload.len() <= 65536);
    }

    #[test]
    fn no_answer_in_time_is_a_refusal() {
        let approver = UiApprover::new(Arc::default(), Duration::from_millis(20));
        let answer = approver.decide(&card("c1", "t1"));
        assert!(matches!(answer.decision, Decision::Deny { .. }));
        assert!(approver.waiting().is_empty());
    }

    #[test]
    fn closing_a_task_refuses_only_its_cards() {
        let approver = Arc::new(UiApprover::new(Arc::default(), Duration::from_secs(5)));
        let turn = {
            let approver = Arc::clone(&approver);
            thread::spawn(move || approver.decide(&card("c1", "t1")))
        };
        wait_for_card(&approver);
        approver.deny_task("t2", "other task");
        assert_eq!(approver.waiting().len(), 1);
        approver.deny_task("t1", "task closed");
        assert!(matches!(
            turn.join().unwrap().decision,
            Decision::Deny { reason } if reason == "task closed"
        ));
    }

    fn question() -> QuestionRequest {
        serde_json::from_value(json!({
            "id": "q1", "taskId": "t1", "turn": 1,
            "questions": [{"id": "0", "header": "Place", "question": "Where?", "multiSelect": false,
                "options": [{"label": "Here", "description": "Stay"}, {"label": "There", "description": "Go"}]}]
        })).unwrap()
    }

    #[test]
    fn a_question_is_pending_until_the_answer_and_emits_both_updates() {
        let hub = Arc::new(Hub::default());
        let (send, receive) = mpsc::channel();
        hub.subscribe(move |update| send.send(serde_json::to_value(update).unwrap()).is_ok());
        let approver = Arc::new(UiApprover::new(hub, Duration::from_secs(5)));
        let request = question();
        let turn = {
            let approver = Arc::clone(&approver);
            let request = request.clone();
            thread::spawn(move || approver.ask(&request, &|| false))
        };
        assert_eq!(
            receive.recv_timeout(Duration::from_secs(1)).unwrap(),
            json!({"type": "question", "question": request})
        );
        assert_eq!(approver.waiting_questions(), [request]);
        assert!(approver.waiting().is_empty());
        let answer = [("0".into(), vec!["Somewhere else".into()])].into();
        approver.answer_question("q1", answer).unwrap();
        assert_eq!(turn.join().unwrap()["0"], ["Somewhere else"]);
        assert_eq!(
            receive.recv_timeout(Duration::from_secs(1)).unwrap(),
            json!({"type": "questionClosed", "taskId": "t1", "questionId": "q1"})
        );
        assert!(approver.waiting_questions().is_empty());
        assert!(approver
            .answer_question("q1", QuestionAnswers::new())
            .is_err());
    }

    #[test]
    fn an_unanswered_question_times_out_and_closes() {
        let hub = Arc::new(Hub::default());
        let (send, receive) = mpsc::channel();
        hub.subscribe(move |update| send.send(update).is_ok());
        let approver = UiApprover::new(hub, Duration::from_millis(20));
        assert!(approver.ask(&question(), &|| false).is_empty());
        assert!(approver.waiting_questions().is_empty());
        assert!(matches!(
            receive.try_recv().unwrap(),
            Update::Question { .. }
        ));
        assert!(
            matches!(receive.try_recv().unwrap(), Update::QuestionClosed { question_id, .. } if question_id == "q1")
        );
    }

    #[test]
    fn closing_a_task_dismisses_its_waiting_question() {
        let hub = Arc::new(Hub::default());
        let (send, receive) = mpsc::channel();
        hub.subscribe(move |update| send.send(update).is_ok());
        let approver = Arc::new(UiApprover::new(hub, Duration::from_secs(5)));
        let turn = {
            let approver = Arc::clone(&approver);
            thread::spawn(move || approver.ask(&question(), &|| false))
        };
        assert!(matches!(
            receive.recv_timeout(Duration::from_secs(1)).unwrap(),
            Update::Question { .. }
        ));
        approver.deny_task("t2", "other task");
        assert_eq!(approver.waiting_questions().len(), 1);
        approver.deny_task("t1", "task closed");
        assert!(matches!(
            receive.recv_timeout(Duration::from_secs(1)).unwrap(),
            Update::QuestionClosed { .. }
        ));
        assert!(turn.join().unwrap().is_empty());
    }

    #[test]
    fn a_question_without_a_subscribed_client_does_not_wait_for_a_timeout() {
        let hub = Arc::new(Hub::default());
        let approver = Arc::new(UiApprover::new(hub, Duration::from_secs(2)));
        let (send, receive) = mpsc::channel();
        let turn = thread::spawn(move || {
            send.send(approver.ask(&question(), &|| false)).unwrap();
        });
        assert!(receive
            .recv_timeout(Duration::from_millis(500))
            .unwrap()
            .is_empty());
        turn.join().unwrap();
    }

    #[test]
    fn the_last_client_disconnect_dismisses_its_waiting_question() {
        let hub = Arc::new(Hub::default());
        let (send, receive) = mpsc::channel();
        hub.subscribe_as(1, move |update| send.send(update).is_ok());
        let approver = Arc::new(UiApprover::new(Arc::clone(&hub), Duration::from_secs(2)));
        let (answer, done) = mpsc::channel();
        let turn = thread::spawn(move || {
            answer.send(approver.ask(&question(), &|| false)).unwrap();
        });
        assert!(matches!(
            receive.recv_timeout(Duration::from_secs(1)).unwrap(),
            Update::Question { .. }
        ));
        hub.unsubscribe(1);
        assert!(done
            .recv_timeout(Duration::from_millis(500))
            .unwrap()
            .is_empty());
        turn.join().unwrap();
    }
}
