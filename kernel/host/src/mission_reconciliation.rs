//! Background reconciliation of approved missions.
use crate::hub::Hub;
use crate::reset::gate::Machine;
use orcharness_kernel_core::Harness;
use orcharness_kernel_store::journal::Event;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, SyncSender};
use std::sync::{Arc, Weak};
use std::thread::JoinHandle;
use std::time::Duration;

const SWEEP_INTERVAL: Duration = Duration::from_secs(30);

/// A publish callback can run under the coordinator lock. Queue at most one
/// follow-up pass and let the worker acquire admission and read the journal.
pub(crate) fn start(
    harness: &Arc<Harness>,
    reset: &Arc<Machine>,
    hub: &Hub,
) -> std::io::Result<Arc<SyncSender<()>>> {
    let (wake, _) = spawn(harness, reset, hub, SWEEP_INTERVAL, |harness| {
        if let Err(error) = harness.sweep_ready_missions() {
            eprintln!("[orcharness] mission reconciliation could not finish: {error}");
        }
    })?;
    Ok(wake)
}

fn spawn(
    harness: &Arc<Harness>,
    reset: &Arc<Machine>,
    hub: &Hub,
    interval: Duration,
    sweep: impl FnMut(&Harness) + Send + 'static,
) -> std::io::Result<(Arc<SyncSender<()>>, JoinHandle<()>)> {
    let (wake, wakes) = mpsc::sync_channel(1);
    let wake = Arc::new(wake);
    hub.set_mission_wake(&wake);
    let harness = Arc::downgrade(harness);
    let reset = Arc::downgrade(reset);
    let thread = std::thread::Builder::new()
        .name("mission-reconciliation".into())
        .spawn(move || run(harness, reset, wakes, interval, sweep))?;
    Ok((wake, thread))
}

/// Select durable lifecycle events. In particular, recording a mission.execution
/// projection while reconciling must never queue another sweep by itself.
pub(crate) fn is_trigger(event: &Event) -> bool {
    match event.kind.as_str() {
        "turn.finished"
        | "turn.failed"
        | "turn.interrupted"
        | "worker.stopped"
        | "task.closed"
        | "mission.revision_proposed"
        | "mission.worker_report"
        | "mission.operator_decided"
        | "mission.restriction_applied"
        | "mission.coordinator_turn_finished"
        | "question.asked"
        | "question.answered"
        | "question.unanswered"
        | "permission.card"
        | "project.trust_asked" => true,
        "permission.decided" | "project.trusted" | "project.trust_declined" => {
            event.payload["cardId"].is_string()
        }
        _ => false,
    }
}

fn run(
    harness: Weak<Harness>,
    reset: Weak<Machine>,
    wakes: Receiver<()>,
    interval: Duration,
    mut sweep: impl FnMut(&Harness),
) {
    loop {
        {
            let Some(reset) = reset.upgrade() else {
                return;
            };
            if let Ok(_active) = reset.enter() {
                let Some(harness) = harness.upgrade() else {
                    return;
                };
                sweep(&harness);
            }
        }
        // A timeout still sweeps, including after a dropped notification or a
        // wake refused by update/reset admission. No host is held while idle.
        if wakes.recv_timeout(interval) == Err(RecvTimeoutError::Disconnected) {
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use orcharness_kernel_core::permissions::{Decision, StaticApprover};
    use orcharness_kernel_core::{EventSink, HarnessConfig};
    use serde_json::json;
    use std::time::Instant;

    const DEADLINE: Duration = Duration::from_secs(2);

    fn open(data: &std::path::Path, hub: Arc<Hub>) -> Arc<Harness> {
        Arc::new(
            Harness::open(
                HarnessConfig::new(data),
                Arc::new(StaticApprover(Decision::Allow)),
                hub,
            )
            .unwrap(),
        )
    }

    #[test]
    fn a_committed_turn_end_wakes_the_sweep_before_the_periodic_fallback() {
        let data = tempfile::tempdir().unwrap();
        let hub = Arc::new(Hub::default());
        let harness = open(data.path(), hub.clone());
        let reset = Arc::new(Machine::default());
        let (swept, observed) = mpsc::channel();
        let (wake, runner) = spawn(&harness, &reset, &hub, SWEEP_INTERVAL, move |harness| {
            swept.send(harness.journal().last_seq().unwrap()).unwrap();
        })
        .unwrap();
        assert_eq!(observed.recv_timeout(DEADLINE).unwrap(), None);
        let event = harness
            .journal()
            .append("mission-worker", Some(1), "turn.finished", json!({}))
            .unwrap();
        hub.publish(&event);
        assert_eq!(
            observed
                .recv_timeout(DEADLINE)
                .expect("committed turn must wake mission reconciliation"),
            Some(event.seq)
        );
        // The hub may outlive a host with a subscriber still attached.
        drop(wake);
        assert_eq!(
            observed.recv_timeout(DEADLINE),
            Err(RecvTimeoutError::Disconnected)
        );
        runner.join().unwrap();
    }

    #[test]
    fn a_periodic_sweep_recovers_unpublished_facts_after_admission_reopens() {
        let data = tempfile::tempdir().unwrap();
        let hub = Arc::new(Hub::default());
        let harness = open(data.path(), hub.clone());
        let reset = Arc::new(Machine::default());
        let (swept, observed) = mpsc::channel();
        let interval = Duration::from_millis(25);
        let (wake, runner) = spawn(&harness, &reset, &hub, interval, move |harness| {
            swept.send(harness.journal().last_seq().unwrap()).unwrap();
        })
        .unwrap();
        assert_eq!(observed.recv_timeout(DEADLINE).unwrap(), None);

        let reservation = reset.reserve().unwrap();
        reset.drain(Instant::now() + DEADLINE).unwrap();
        while observed.try_recv().is_ok() {}
        let event = harness
            .journal()
            .append("mission-worker", Some(1), "turn.failed", json!({}))
            .unwrap();
        assert_eq!(
            observed.recv_timeout(2 * interval),
            Err(RecvTimeoutError::Timeout)
        );
        drop(reservation);
        assert_eq!(observed.recv_timeout(DEADLINE).unwrap(), Some(event.seq));
        drop(wake);
        runner.join().unwrap();
    }

    #[test]
    fn lifecycle_wakes_coalesce_and_projection_writes_do_not_wake() {
        let hub = Hub::default();
        let (wake, wakes) = mpsc::sync_channel(1);
        let wake = Arc::new(wake);
        hub.set_mission_wake(&wake);
        let mut event = Event {
            kind: String::new(),
            seq: 1,
            ts_ms: 0,
            task_id: "mission-worker".into(),
            turn: Some(1),
            payload: json!({}),
        };
        for kind in [
            "mission.execution",
            "mission.worker_assigned",
            "turn.started",
            "engine.codex.usage",
            "permission.decided",
        ] {
            event.kind = kind.into();
            hub.publish(&event);
            assert_eq!(wakes.try_recv(), Err(mpsc::TryRecvError::Empty), "{kind}");
        }
        event.payload = json!({"cardId":"card-1"});
        for kind in [
            "turn.finished",
            "turn.failed",
            "turn.interrupted",
            "worker.stopped",
            "task.closed",
            "mission.revision_proposed",
            "mission.worker_report",
            "mission.operator_decided",
            "mission.restriction_applied",
            "mission.coordinator_turn_finished",
            "question.answered",
            "permission.decided",
        ] {
            event.kind = kind.into();
            for _ in 0..10 {
                hub.publish(&event);
            }
            assert_eq!(wakes.try_recv(), Ok(()), "{kind}");
            assert_eq!(wakes.try_recv(), Err(mpsc::TryRecvError::Empty), "{kind}");
        }
    }

    #[test]
    fn an_embedder_wake_is_coalesced_and_inactive_without_an_executor() {
        use crate::HarnessHost;
        use orcharness_kernel_core::flags::Flags;

        let data = tempfile::tempdir().unwrap();
        let mut host = HarnessHost(HarnessHost::ready(data.path().into(), |config| {
            config.flags = Flags::load(data.path(), None, &["missions=on".into()]).unwrap();
        }));
        let ready = host.ready_ref().unwrap();
        assert!(ready.harness.missions_enabled());
        assert!(ready.mission_wake.is_none());
        host.notify_mission_reconciliation();

        let (wake, wakes) = mpsc::sync_channel(1);
        host.0.as_mut().unwrap().mission_wake = Some(Arc::new(wake));
        for _ in 0..10 {
            host.notify_mission_reconciliation();
        }
        assert_eq!(wakes.try_recv(), Ok(()));
        assert_eq!(wakes.try_recv(), Err(mpsc::TryRecvError::Empty));
        drop(host);
        assert_eq!(wakes.try_recv(), Err(mpsc::TryRecvError::Disconnected));
    }
}
