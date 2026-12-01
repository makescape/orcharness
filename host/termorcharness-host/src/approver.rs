//! Permission cards answered in the window. The turn thread waits for the
//! answer; no answer in time, a closed task or an interrupt is a refusal.
use super::hub::{Hub, Update};
use std::collections::HashMap;
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;
use termorcharness_core::permissions::{Answer, Approver, Card, Decision, Scope};

struct Pending {
    card: Card,
    reply: Sender<Answer>,
}

pub struct UiApprover {
    hub: Arc<Hub>,
    timeout: Duration,
    pending: Mutex<HashMap<String, Pending>>,
}

impl UiApprover {
    pub fn new(hub: Arc<Hub>, timeout: Duration) -> Self {
        Self {
            hub,
            timeout,
            pending: Mutex::default(),
        }
    }

    fn pending(&self) -> MutexGuard<'_, HashMap<String, Pending>> {
        self.pending
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Cards still waiting, for a window that subscribes after they were sent.
    pub fn waiting(&self) -> Vec<Card> {
        let mut cards: Vec<Card> = self.pending().values().map(|p| p.card.clone()).collect();
        cards.sort_by(|a, b| a.id.cmp(&b.id));
        cards
    }

    pub fn answer(&self, card_id: &str, answer: Answer) -> Result<(), String> {
        let pending = self
            .pending()
            .remove(card_id)
            .ok_or_else(|| format!("carte {card_id} déjà traitée ou inconnue"))?;
        // The turn thread may have stopped waiting (timeout) in the meantime.
        let _ = pending.reply.send(answer);
        Ok(())
    }

    /// Refuses every card of the task (interrupt, closing).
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
    fn supports_durable_revision_cards(&self) -> bool {
        true
    }

    fn decide(&self, card: &Card) -> Answer {
        let (reply, answer) = mpsc::channel();
        self.pending().insert(
            card.id.clone(),
            Pending {
                card: card.clone(),
                reply,
            },
        );
        self.hub.send(Update::Card { card: card.clone() });
        // The reason goes back to the model: it stays in English.
        let answer = answer.recv_timeout(self.timeout).unwrap_or_else(|_| {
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
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::thread;
    use termorcharness_core::permissions::RequestKind;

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
}
