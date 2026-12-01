use super::status::worker_status;
use super::*;
use termorcharness_store::journal::Event;

fn event(seq: i64, turn: Option<u32>, kind: &str, payload: Value) -> Event {
    Event {
        seq,
        ts_ms: seq,
        task_id: "desk-a-w1".into(),
        turn,
        kind: kind.into(),
        payload,
    }
}

fn record() -> WorkerRecord {
    WorkerRecord {
        task: "desk-a-w1".into(),
        title: "Tests".into(),
        engine: "codex".into(),
    }
}

#[test]
fn a_worker_waiting_for_a_card_is_not_working_any_more() {
    let started = event(2, Some(1), "turn.started", json!({ "consigne": "c" }));
    let card = event(
        3,
        Some(1),
        "permission.card",
        json!({ "id": "card-7", "name": "run_code", "summary": "pip install" }),
    );
    let status = |events: &[Event], state| worker_status(&record(), events, &state).step;
    let events = [started.clone(), card.clone()];
    assert_eq!(
        status(&events, WorkerState::Working),
        WorkerStep::WaitingForUser {
            request: "pip install".into()
        }
    );
    // Answered: it works again.
    let decided = event(
        4,
        Some(1),
        "permission.decided",
        json!({ "cardId": "card-7", "by": "human" }),
    );
    let events = [started.clone(), card, decided];
    assert_eq!(status(&events, WorkerState::Working), WorkerStep::Working);
    // The question of trust counts too, before any turn.
    let trust = event(
        1,
        None,
        "project.trust_asked",
        json!({ "id": "card-2", "summary": "" , "name": "trust" }),
    );
    assert_eq!(
        status(&[trust], WorkerState::Working),
        WorkerStep::WaitingForUser {
            request: "trust".into()
        }
    );
}

#[test]
fn a_worker_says_how_its_last_turn_ended() {
    let started = event(2, Some(1), "turn.started", json!({}));
    let finished = event(5, Some(1), "turn.finished", json!({}));
    let failed = event(
        5,
        Some(1),
        "turn.failed",
        json!({ "error": "moteur : quota" }),
    );
    let status = |events: &[Event], state| worker_status(&record(), events, &state);
    let done = status(&[started.clone(), finished.clone()], WorkerState::Idle);
    assert_eq!((done.turn, done.step), (1, WorkerStep::Done));
    assert_eq!(
        status(&[started.clone(), failed], WorkerState::Idle).step,
        WorkerStep::Failed {
            error: "moteur : quota".into()
        }
    );
    // Closed: after its turn, or in the middle of it (stopped).
    assert_eq!(
        status(&[started.clone(), finished], WorkerState::Closed).step,
        WorkerStep::Closed { finished: true }
    );
    assert_eq!(
        status(&[started], WorkerState::Closed).step,
        WorkerStep::Closed { finished: false }
    );
    assert_eq!(
        status(&[], WorkerState::Failed("pas de moteur".into())).step,
        WorkerStep::Failed {
            error: "pas de moteur".into()
        }
    );
    assert!(status(&[], WorkerState::Working).working());
}

#[test]
fn a_worker_knows_its_coordinator_from_its_creation() {
    let created = json!({ "worker": { "coordinator": "desk-a", "title": "T" } });
    assert_eq!(journaled_coordinator(&created).as_deref(), Some("desk-a"));
    assert_eq!(journaled_coordinator(&json!({ "worker": null })), None);
    assert_eq!(journaled_coordinator(&json!({})), None);
}

#[test]
fn a_worker_in_line_for_a_place_is_still_to_wait_for() {
    let started = event(1, Some(1), "turn.started", json!({ "consigne": "c" }));
    let queued = event(
        2,
        Some(1),
        "turn.queued",
        json!({ "engine": "codex", "limit": 2 }),
    );
    let status = |events: &[Event]| worker_status(&record(), events, &WorkerState::Working);
    let waiting = status(&[started.clone(), queued.clone()]);
    assert_eq!(
        waiting.step,
        WorkerStep::Queued {
            engine: "codex".into()
        }
    );
    assert!(waiting.working(), "wait goes on for it");
    let placed = event(3, Some(1), "turn.placed", json!({ "engine": "codex" }));
    assert_eq!(status(&[started, queued, placed]).step, WorkerStep::Working);
}

#[test]
fn a_worker_refused_for_its_quota_awaits_its_relay_unless_blocked_or_off() {
    use super::status::awaiting_relay;
    let started = event(2, Some(1), "turn.started", json!({ "consigne": "c" }));
    let refused = event(
        3,
        Some(1),
        "turn.failed",
        json!({ "error": "quota", "refusal": { "kind": "quota", "limit": "seven_day" } }),
    );
    let events = [started.clone(), refused.clone()];
    assert!(awaiting_relay(&events, true));
    assert!(!awaiting_relay(&events, false), "the relay off: failed");
    // Stopped or interrupted while it carried an earlier quota refusal: the relay skips
    // it, so it is failed, not working for ever.
    let stopped = event(
        3,
        Some(1),
        "turn.failed",
        json!({ "error": "stop", "reason": "interrupted",
            "refusal": { "kind": "quota", "limit": "seven_day" } }),
    );
    assert!(!awaiting_relay(&[started.clone(), stopped], true));
    // Another failure is a failure.
    let other = event(3, Some(1), "turn.failed", json!({ "error": "boom" }));
    assert!(!awaiting_relay(&[started.clone(), other], true));
    let spend = event(
        3,
        Some(1),
        "turn.failed",
        json!({ "error": "spend", "refusal": { "kind": "spend_cap" } }),
    );
    assert!(!awaiting_relay(&[started.clone(), spend], true));
    // Blocked for the user: failed, its reason the relay's.
    let blocked = event(
        4,
        None,
        "engine.claude.quota_fallback",
        json!({ "decision": "blocked", "cause": { "failedSeq": 3 } }),
    );
    assert!(!awaiting_relay(
        &[started.clone(), refused.clone(), blocked],
        true
    ));
    // A late second end of the refused turn (the old attempt's) changes nothing.
    let late = event(6, Some(1), "turn.finished", json!({ "checkpoint": "abc" }));
    assert!(awaiting_relay(
        &[started.clone(), refused.clone(), late],
        true
    ));
    // A turn started since, on the relay: that turn's end decides.
    let again = event(5, Some(2), "turn.started", json!({ "consigne": "c" }));
    assert!(!awaiting_relay(&[started, refused, again], true));
}
