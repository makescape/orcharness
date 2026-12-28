//! Steering: messages the user adds to the running turn (`harness_steer`). They reach the
//! engine in their order and their outcome is journaled, by whichever thread is free:
//! - the turn's own, from the engine's receive loop ([`ActiveTurn::poll`]);
//! - while that one works for the turn (a cell, a card, sub-agents), another, by the
//!   engine's own line ([`ActiveTurn::during`]). A cell can run for hours: a message that
//!   waited for its end would come too late.
use crate::engine::{EngineError, SteeringLine, SteeringResult};
use orcharness_kernel_store::journal::Event;
use serde_json::{json, Value};
use std::collections::{BTreeSet, VecDeque};
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::Duration;

/// Submission handle shared with the host for adding input to an active turn.
#[derive(Clone, Default)]
pub struct Steering(Arc<Shared>);

#[derive(Default)]
struct Shared {
    active: Mutex<Option<Active>>,
    /// A message waits, or the host's work ended.
    changed: Condvar,
}

struct Active {
    turn: u32,
    supported: bool,
    waiting: VecDeque<Request>,
    /// The turn's thread works, and another hands over what waits ([`ActiveTurn::during`]).
    works: bool,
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

/// The host's work is over, a panic included: the thread that hands over messages ends.
struct Work<'a>(&'a Steering);

impl Drop for Work<'_> {
    fn drop(&mut self) {
        if let Some(active) = self.0.active().as_mut() {
            active.works = false;
        }
        self.0 .0.changed.notify_all();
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

/// The events that close the messages of `turn`, which the host's own end cut: one the engine
/// got and nothing settled, one that was leaving. Neither is sent again, and the user is told.
pub(super) fn cut(events: &[Event], turn: u32) -> Vec<(&'static str, Value)> {
    let mut offered = Vec::new();
    let mut leaving = None;
    for event in events.iter().filter(|event| event.turn == Some(turn)) {
        let text = || preview(event.payload["text"].as_str().unwrap_or_default());
        match event.kind.as_str() {
            "turn.steer_requested" => leaving = Some(text()),
            "turn.steer_refused" => leaving = None,
            "turn.steered" => {
                leaving = None;
                if event.payload["pendingConfirmation"] == true {
                    offered.push((event.seq, text()));
                }
            }
            "turn.steer_confirmed" | "turn.steer_unconfirmed" => {
                offered.retain(|(seq, _)| event.payload["messageSeq"] != *seq);
            }
            _ => {}
        }
    }
    let unsettled = offered.into_iter().map(|(seq, preview)| {
        (
            "turn.steer_unconfirmed",
            json!({"messageSeq": seq, "preview": preview}),
        )
    });
    let left = leaving.map(|preview| {
        (
            "turn.steer_refused",
            json!({"status": SteeringResult::Uncertain.as_str(), "preview": preview}),
        )
    });
    unsettled.chain(left).collect()
}

/// The line that names a message whose delivery is unknown.
fn preview(text: &str) -> String {
    super::shown::text(text).chars().take(100).collect()
}

impl Steering {
    fn active(&self) -> MutexGuard<'_, Option<Active>> {
        self.0
            .active
            .lock()
            .unwrap_or_else(|error| error.into_inner())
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
            waiting: VecDeque::new(),
            works: false,
        });
        ActiveTurn {
            steering: self.clone(),
            harness,
            task: task.to_owned(),
            turn,
            offered: Vec::new(),
        }
    }

    /// Offers input to the specified turn and waits for the provider's decision. Nobody takes
    /// it within two seconds only when no provider turn runs (a request that failed and is
    /// waited out, a review): `Busy`, and nothing was sent.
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
            active.waiting.push_back(Request {
                id: id.clone(),
                text,
                reply,
            });
            self.0.changed.notify_all();
        }
        match result.recv_timeout(wait) {
            Ok(result) => result,
            Err(RecvTimeoutError::Disconnected) => SteeringResult::Unavailable,
            Err(RecvTimeoutError::Timeout) => {
                let mut state = self.active();
                let Some(active) = state.as_mut().filter(|active| active.turn == turn) else {
                    return result.try_recv().unwrap_or(SteeringResult::Unavailable);
                };
                // A sender has no equality operation. The waiting request carries the
                // same identity token as its waiter.
                let left = active.waiting.len();
                active
                    .waiting
                    .retain(|request| !Arc::ptr_eq(&request.id, &id));
                if active.waiting.len() != left {
                    return SteeringResult::Busy;
                }
                drop(state);
                result.recv().unwrap_or(SteeringResult::Uncertain)
            }
        }
    }

    /// The next message, once there is one; `None` when the host's work ends first.
    fn next_during(&self) -> Option<Request> {
        let mut active = self
            .0
            .changed
            .wait_while(self.active(), |active| {
                active
                    .as_ref()
                    .is_some_and(|active| active.works && active.waiting.is_empty())
            })
            .unwrap_or_else(|error| error.into_inner());
        active
            .as_mut()
            .filter(|active| active.works)
            .and_then(|active| active.waiting.pop_front())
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

    /// Hands the engine what waits, from its receive loop.
    pub(super) fn poll(
        &mut self,
        send: &mut dyn FnMut(&str) -> SteeringResult,
    ) -> Result<(), EngineError> {
        loop {
            let request = self
                .steering
                .active()
                .as_mut()
                .and_then(|active| active.waiting.pop_front());
            let Some(request) = request else {
                return Ok(());
            };
            self.deliver(request, send)?;
        }
    }

    /// Runs `work`, what the host does for the turn, on this thread. Meanwhile another hands
    /// each message to the engine by `line`; `over` says that the turn ends with this work (a
    /// stop, a revoked system), and a message is then refused as after its end. Both are done
    /// when this returns, so nothing reaches the engine beside its next call. `Err`: the
    /// journal did not take a message.
    pub(super) fn during<T>(
        &mut self,
        line: Option<SteeringLine>,
        over: &(dyn Fn() -> bool + Sync),
        work: impl FnOnce() -> T,
    ) -> Result<T, EngineError> {
        let Some(line) = line else {
            return Ok(work());
        };
        let steering = self.steering.clone();
        if let Some(active) = steering.active().as_mut() {
            active.works = true;
        }
        let messages = &mut *self;
        std::thread::scope(|scope| {
            let working = Work(&steering);
            let helper = std::thread::Builder::new()
                .name("orcharness-steering".into())
                .spawn_scoped(scope, move || {
                    while let Some(request) = messages.steering.next_during() {
                        if over() {
                            let _ = request.reply.send(SteeringResult::Unavailable);
                        } else {
                            messages.deliver(request, &mut |text| line(text))?;
                        }
                    }
                    Ok(())
                });
            let done = work();
            drop(working);
            match helper {
                Ok(helper) => helper
                    .join()
                    .unwrap_or_else(|panic| std::panic::resume_unwind(panic))?,
                // No thread left on this machine: what waits goes with the next poll.
                Err(error) => eprintln!("orcharness: steering during a tool: {error}"),
            }
            Ok(done)
        })
    }

    fn deliver(
        &mut self,
        Request { text, reply, .. }: Request,
        send: &mut dyn FnMut(&str) -> SteeringResult,
    ) -> Result<(), EngineError> {
        let (harness, task_id, turn) = (self.harness, self.task.as_str(), self.turn);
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
            harness
                .record(
                    task_id,
                    Some(turn),
                    "turn.steered",
                    json!({"text": note, "pendingConfirmation":true}),
                )
                .inspect(|event| self.offered.push((event.seq, preview(&note))))
        } else {
            let mut payload = json!({"status": outcome.as_str()});
            if outcome == SteeringResult::Uncertain {
                payload["preview"] = json!(preview(&note));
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
mod work_tests;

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
                    .is_some_and(|s| s.waiting.is_empty())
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
                .is_some_and(|active| active.waiting.is_empty())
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
