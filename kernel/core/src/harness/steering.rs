//! Steering: a message the user adds to the running turn (`harness_steer`). One message may
//! wait at a time; the turn's loop hands it to the engine between two steps and journals the
//! outcome.
use crate::engine::{EngineError, SteeringResult};
use serde_json::json;
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

/// Submission handle shared with the host for adding input to an active turn.
#[derive(Clone, Default)]
pub struct Steering(Arc<Mutex<Option<Active>>>);

struct Active {
    turn: u32,
    supported: bool,
    pending: Option<Request>,
}

struct Request {
    id: Arc<()>,
    text: String,
    reply: Sender<SteeringResult>,
}

pub(super) struct ActiveTurn(Steering);

impl Drop for ActiveTurn {
    fn drop(&mut self) {
        *self.0.active() = None;
    }
}

impl Steering {
    fn active(&self) -> MutexGuard<'_, Option<Active>> {
        self.0.lock().unwrap_or_else(|error| error.into_inner())
    }

    pub(super) fn open(&self, turn: u32, supported: bool) -> ActiveTurn {
        *self.active() = Some(Active {
            turn,
            supported,
            pending: None,
        });
        ActiveTurn(self.clone())
    }

    /// Offers input to the specified turn and waits briefly for the provider's decision.
    pub fn submit(&self, turn: u32, text: String) -> SteeringResult {
        self.submit_with_wait(turn, text, Duration::from_secs(2))
    }

    fn submit_with_wait(&self, turn: u32, text: String, wait: Duration) -> SteeringResult {
        let (reply, result) = mpsc::channel();
        let id = Arc::new(());
        {
            let mut active = self.active();
            let Some(active) = active.as_mut().filter(|active| active.turn == turn) else {
                return SteeringResult::Unavailable;
            };
            if !active.supported {
                return SteeringResult::Unsupported;
            }
            if active.pending.is_some() {
                return SteeringResult::Busy;
            }
            active.pending = Some(Request {
                id: id.clone(),
                text,
                reply,
            });
        }
        match result.recv_timeout(wait) {
            Ok(result) => result,
            Err(RecvTimeoutError::Disconnected) => SteeringResult::Unavailable,
            Err(RecvTimeoutError::Timeout) => {
                let mut state = self.active();
                let Some(active) = state.as_mut().filter(|active| active.turn == turn) else {
                    return result.try_recv().unwrap_or(SteeringResult::Unavailable);
                };
                // A sender has no equality operation. The pending request carries the
                // same identity token as its waiter.
                if active
                    .pending
                    .as_ref()
                    .is_some_and(|request| Arc::ptr_eq(&request.id, &id))
                {
                    active.pending = None;
                    return SteeringResult::Busy;
                }
                drop(state);
                result.recv().unwrap_or(SteeringResult::Uncertain)
            }
        }
    }

    pub(super) fn poll(
        &self,
        harness: &super::Harness,
        task_id: &str,
        turn: u32,
        send: &mut dyn FnMut(&str) -> SteeringResult,
    ) -> Result<(), EngineError> {
        let request = self
            .active()
            .as_mut()
            .and_then(|active| active.pending.take());
        let Some(Request { text, reply, .. }) = request else {
            return Ok(());
        };
        let note = harness.secret_values(task_id).map_or_else(
            || orcharness_kernel_store::redact::redact(&text),
            |values| values.sanitize(&text).text,
        );
        // The text is masked at the boundary, before either transport may keep a copy.
        if harness
            .record(
                task_id,
                Some(turn),
                "turn.steer_requested",
                json!({"text": note}),
            )
            .is_err()
        {
            let _ = reply.send(SteeringResult::Rejected);
            return Err(EngineError(
                "journal unavailable: steering message refused".into(),
            ));
        }
        let outcome = send(&note);
        let event = if outcome == SteeringResult::Steered {
            harness.record(task_id, Some(turn), "turn.steered", json!({"text": note}))
        } else {
            harness.record(
                task_id,
                Some(turn),
                "turn.steer_refused",
                json!({"status": outcome.as_str()}),
            )
        };
        let _ = reply.send(if event.is_ok() {
            outcome
        } else {
            SteeringResult::Uncertain
        });
        event
            .map(drop)
            .map_err(|error| EngineError(error.to_string()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::harness::{Harness, HarnessConfig, NullSink};
    use crate::permissions::{Decision, StaticApprover};

    #[test]
    fn steering_is_bound_to_the_active_turn_and_journals_the_masked_user_entry() {
        let data = tempfile::tempdir().unwrap();
        let harness = Harness::open(
            HarnessConfig::new(data.path()),
            Arc::new(StaticApprover(Decision::Allow)),
            Arc::new(NullSink),
        )
        .unwrap();
        let steering = Steering::default();
        let active = steering.open(9, true);
        assert_eq!(
            steering.submit(8, "old".into()),
            SteeringResult::Unavailable
        );
        assert_eq!(
            steering.submit_with_wait(9, "expired".into(), Duration::ZERO),
            SteeringResult::Busy
        );
        let text = "Use Authorization: Bearer abcdef1234567890-abcd";
        std::thread::scope(|scope| {
            let rpc = scope.spawn(|| steering.submit(9, text.into()));
            while steering
                .active()
                .as_ref()
                .is_some_and(|active| active.pending.is_none())
            {
                assert!(
                    !rpc.is_finished(),
                    "steering request expired while waiting for the engine"
                );
                std::thread::yield_now();
            }
            steering
                .poll(&harness, "task", 9, &mut |sent| {
                    assert!(!sent.contains("abcdef1234567890-abcd"));
                    SteeringResult::Steered
                })
                .unwrap();
            assert_eq!(rpc.join().unwrap(), SteeringResult::Steered);
        });
        let events = harness.journal().task_events("task").unwrap();
        assert_eq!(
            events
                .iter()
                .map(|event| event.kind.as_str())
                .collect::<Vec<_>>(),
            ["turn.steer_requested", "turn.steered"]
        );
        assert_eq!(events[1].turn, Some(9));
        drop(active);
        assert_eq!(
            steering.submit(9, "late".into()),
            SteeringResult::Unavailable
        );
    }
}
