//! What the window receives from the harness, over one `ipc::Channel`:
//! transcript entries projected from committed journal events, task states
//! and permission cards. Nothing reaches the window before the journal has it,
//! except `Delta`: text as the model writes it, which the committed entry replaces.
use codeharness_core::engine::DeltaKind;
use codeharness_core::permissions::Card;
use codeharness_core::EventSink;
use codeharness_store::journal::Event;
use codeharness_store::transcript::{Entry, Projector};
use serde::Serialize;
use std::collections::HashMap;
use std::sync::{Mutex, MutexGuard};

pub use codeharness_rpc::session::TaskState;

/// Versioned wire contract, mirrored by `src/platform/harness.ts`.
#[derive(Debug, Clone, Serialize)]
#[serde(
    tag = "type",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum Update {
    /// Entries of one journal event; `seq` lets the window skip what a
    /// transcript it loaded already holds.
    Entries {
        task_id: String,
        seq: i64,
        entries: Vec<Entry>,
    },
    /// A preview, not journaled: lost with the window, and the entry follows.
    Delta {
        task_id: String,
        kind: DeltaKind,
        text: String,
    },
    Status {
        task_id: String,
        state: TaskState,
        error: Option<String>,
    },
    Card {
        card: Card,
    },
    PoolChanged {
        task_id: String,
        seq: i64,
    },
    CardClosed {
        task_id: String,
        card_id: String,
    },
}

/// Where updates go: the window's channel, or the socket of `codeharness-server`. False once it is gone.
pub type Sink = Box<dyn Fn(Update) -> bool + Send>;

/// Holds the window's channel and the per-task projection of the journal.
#[derive(Default)]
pub struct Hub {
    channel: Mutex<Option<Sink>>,
    projectors: Mutex<HashMap<String, Projector>>,
}

/// A panic elsewhere must not stop publication: the data under the lock stays usable.
fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

impl Hub {
    /// A reloaded window brings a new channel; the old one is dropped.
    pub fn subscribe(&self, channel: impl Fn(Update) -> bool + Send + 'static) {
        *lock(&self.channel) = Some(Box::new(channel));
    }

    /// Best effort: without a window, the journal still holds everything and
    /// the next subscription reloads the transcript from it.
    pub fn send(&self, update: Update) {
        let mut channel = lock(&self.channel);
        if let Some(open) = channel.as_ref() {
            if !open(update) {
                *channel = None;
            }
        }
    }
}

impl EventSink for Hub {
    fn delta(&self, task_id: &str, kind: DeltaKind, text: &str) {
        self.send(Update::Delta {
            task_id: task_id.to_owned(),
            kind,
            text: text.to_owned(),
        });
    }

    fn publish(&self, event: &Event) {
        if matches!(
            event.kind.as_str(),
            "plan.revision_proposed" | "plan.revision_card"
        ) {
            if let Ok(card) = serde_json::from_value::<Card>(event.payload["card"].clone()) {
                self.send(Update::Card { card });
            }
        }
        if event.kind == "permission.decided" && event.payload.get("proposalId").is_some() {
            if let Some(card_id) = event.payload["cardId"].as_str() {
                self.send(Update::CardClosed {
                    task_id: event.task_id.clone(),
                    card_id: card_id.into(),
                });
            }
        }
        if matches!(
            event.kind.as_str(),
            "budget.pool_set" | "budget.pool_usage" | "budget.pool_unmeasured"
        ) {
            self.send(Update::PoolChanged {
                task_id: event.task_id.clone(),
                seq: event.seq,
            });
        }

        let entries = {
            let mut projectors = lock(&self.projectors);
            let entries = projectors
                .entry(event.task_id.clone())
                .or_default()
                .project(event);
            if event.kind == "task.closed" {
                projectors.remove(&event.task_id);
            }
            entries
        };
        if !entries.is_empty() {
            self.send(Update::Entries {
                task_id: event.task_id.clone(),
                seq: event.seq,
                entries,
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn updates_match_the_frontend_wire_contract() {
        let status = serde_json::to_value(Update::Status {
            task_id: "desk-1".into(),
            state: TaskState::Idle,
            error: None,
        })
        .unwrap();
        assert_eq!(
            status,
            json!({ "type": "status", "taskId": "desk-1", "state": "idle", "error": null })
        );
        let delta = serde_json::to_value(Update::Delta {
            task_id: "desk-1".into(),
            kind: DeltaKind::Reasoning,
            text: "Je ".into(),
        })
        .unwrap();
        assert_eq!(
            delta,
            json!({ "type": "delta", "taskId": "desk-1", "kind": "reasoning", "text": "Je " })
        );
        let closed = serde_json::to_value(Update::CardClosed {
            task_id: "desk-1".into(),
            card_id: "card-3".into(),
        })
        .unwrap();
        assert_eq!(
            closed,
            json!({ "type": "cardClosed", "taskId": "desk-1", "cardId": "card-3" })
        );
    }

    #[test]
    fn pool_usage_invalidates_the_coordinator_without_a_transcript_entry() {
        let hub = Hub::default();
        let (sender, receiver) = std::sync::mpsc::channel();
        hub.subscribe(move |update| sender.send(update).is_ok());
        hub.publish(&Event {
            seq: 7,
            ts_ms: 0,
            task_id: "desk-coordinator".into(),
            turn: None,
            kind: "budget.pool_usage".into(),
            payload: json!({ "from": "desk-worker" }),
        });
        assert_eq!(
            serde_json::to_value(receiver.try_recv().unwrap()).unwrap(),
            json!({"type": "poolChanged", "taskId": "desk-coordinator", "seq": 7})
        );
        assert!(receiver.try_recv().is_err());
    }

    #[test]
    fn a_published_event_without_a_window_is_dropped_quietly() {
        let hub = Hub::default();
        hub.publish(&Event {
            seq: 1,
            ts_ms: 0,
            task_id: "desk-1".into(),
            turn: Some(1),
            kind: "turn.started".into(),
            payload: json!({ "consigne": "Bonjour", "engine": "codeharness" }),
        });
        hub.publish(&Event {
            seq: 2,
            ts_ms: 0,
            task_id: "desk-1".into(),
            turn: None,
            kind: "task.closed".into(),
            payload: json!({}),
        });
        assert!(lock(&hub.projectors).is_empty());
    }
}
