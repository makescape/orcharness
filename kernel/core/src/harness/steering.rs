//! Steering: a message the user adds to the running turn (`harness_steer`). One message may
//! wait at a time; the turn's loop hands it to the engine between two steps and journals the
//! outcome.
use crate::engine::{EngineError, SteeringResult};
use orcharness_kernel_store::journal::Event;
use serde_json::json;
use std::collections::BTreeSet;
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

pub(super) struct ActiveTurn<'a> {
    steering: Steering,
    harness: &'a super::Harness,
    task: String,
    turn: u32,
    offered: Vec<(i64, String)>,
}

impl Drop for ActiveTurn<'_> {
    fn drop(&mut self) {
        *self.steering.active() = None;
        // Early exits include a user Stop and a lost connection. No successful
        // receipt means no replay even when the journal itself is unavailable.
        let _ = self.settle(false);
    }
}

/// Only settled inputs enter a rebuilt conversation. A disconnect can leave
/// an offer without either receipt. Older journals have no provisional flag.
pub(super) fn replayable(events: &[Event]) -> impl Fn(&Event) -> bool {
    let confirmed: BTreeSet<_> = events
        .iter()
        .filter(|e| e.kind == "turn.steer_confirmed")
        .filter_map(|e| Some((e.turn, e.payload["messageSeq"].as_i64()?)))
        .collect();
    move |event| {
        event.payload["pendingConfirmation"] != true || confirmed.contains(&(event.turn, event.seq))
    }
}

impl Steering {
    fn active(&self) -> MutexGuard<'_, Option<Active>> {
        self.0.lock().unwrap_or_else(|error| error.into_inner())
    }

    pub(super) fn open<'a>(
        &self,
        harness: &'a super::Harness,
        task: &str,
        turn: u32,
        supported: bool,
    ) -> ActiveTurn<'a> {
        *self.active() = Some(Active {
            turn,
            supported,
            pending: None,
        });
        ActiveTurn {
            steering: self.clone(),
            harness,
            task: task.to_owned(),
            turn,
            offered: Vec::new(),
        }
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
}

impl ActiveTurn<'_> {
    /// A transport acknowledgement alone does not establish that the model
    /// consumed the input. Claude can explicitly cancel it at interrupt time.
    pub(super) fn settle(&mut self, completed: bool) -> Result<(), super::HarnessError> {
        for (seq, preview) in self.offered.drain(..) {
            let (kind, payload) = if completed {
                ("turn.steer_confirmed", json!({"messageSeq":seq}))
            } else {
                (
                    "turn.steer_unconfirmed",
                    json!({"messageSeq":seq, "preview":preview}),
                )
            };
            self.harness
                .record(&self.task, Some(self.turn), kind, payload)?;
        }
        Ok(())
    }

    pub(super) fn poll(
        &mut self,
        send: &mut dyn FnMut(&str) -> SteeringResult,
    ) -> Result<(), EngineError> {
        let (harness, task_id, turn) = (self.harness, self.task.as_str(), self.turn);
        let request = self
            .steering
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
        let preview = || {
            super::shown::text(&note)
                .chars()
                .take(100)
                .collect::<String>()
        };
        let event = if outcome == SteeringResult::Steered {
            harness
                .record(
                    task_id,
                    Some(turn),
                    "turn.steered",
                    json!({"text": note, "pendingConfirmation":true}),
                )
                .inspect(|event| self.offered.push((event.seq, preview())))
        } else {
            let mut payload = json!({"status": outcome.as_str()});
            if outcome == SteeringResult::Uncertain {
                payload["preview"] = json!(preview());
            }
            harness.record(task_id, Some(turn), "turn.steer_refused", payload)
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
    fn steering_confirms_only_the_successful_request_and_marks_uncertain_delivery() {
        let data = tempfile::tempdir().unwrap();
        let harness = Harness::open(
            HarnessConfig::new(data.path()),
            Arc::new(StaticApprover(Decision::Allow)),
            Arc::new(NullSink),
        )
        .unwrap();
        let steering = Steering::default();
        let mut active = steering.open(&harness, "task", 1, true);
        for (text, outcome) in [
            ("first", SteeringResult::Steered),
            ("second\nline", SteeringResult::Uncertain),
            ("third", SteeringResult::Steered),
        ] {
            std::thread::scope(|scope| {
                let rpc = scope.spawn(|| steering.submit(1, text.into()));
                while steering
                    .active()
                    .as_ref()
                    .is_some_and(|s| s.pending.is_none())
                {
                    assert!(!rpc.is_finished());
                    std::thread::yield_now();
                }
                active.poll(&mut |_| outcome).unwrap();
                assert_eq!(rpc.join().unwrap(), outcome);
            });
            if text == "first" {
                active.settle(true).unwrap();
            }
        }
        drop(active);
        let events = harness.journal().task_events("task").unwrap();
        let replayable = replayable(&events);
        let shown: Vec<_> = events
            .iter()
            .filter(|e| e.kind == "turn.steered" && replayable(e))
            .map(|e| e.payload["text"].as_str().unwrap())
            .collect();
        assert_eq!(shown, ["first"]);
        let refused = events
            .iter()
            .find(|e| e.kind == "turn.steer_refused")
            .unwrap();
        let line = refused.payload["preview"].as_str().unwrap();
        assert!(line.starts_with("second") && line.ends_with("line") && !line.contains('\n'));
        let lost: Vec<_> = events
            .iter()
            .filter(|e| e.kind == "turn.steer_unconfirmed")
            .collect();
        assert_eq!(lost.len(), 1);
        assert_eq!(lost[0].payload["preview"], "third");
    }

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
        let mut active = steering.open(&harness, "task", 9, true);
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
            active
                .poll(&mut |sent| {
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
        let settled = harness.journal().task_events("task").unwrap();
        let notice = settled.last().unwrap();
        assert_eq!(notice.kind, "turn.steer_unconfirmed");
        assert_eq!(notice.payload["messageSeq"], events[1].seq);
        assert!(notice.payload["preview"]
            .as_str()
            .unwrap()
            .starts_with("Use Authorization"));
        assert!(!notice.payload.to_string().contains("abcdef1234567890-abcd"));
        assert_eq!(
            steering.submit(9, "late".into()),
            SteeringResult::Unavailable
        );
    }
}
