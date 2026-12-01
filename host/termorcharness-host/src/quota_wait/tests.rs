//! The wait decision on the journal alone: the reset time's range, what counts as an
//! action, and each reason a refused turn is not parked.
use super::*;
use termorcharness_core::permissions::{Decision, StaticApprover};

const NOW_MS: i64 = 1_800_000_000_000;

fn harness(dir: &std::path::Path) -> Arc<Harness> {
    Arc::new(
        Harness::open(
            termorcharness_core::HarnessConfig::new(dir.join("data")),
            Arc::new(StaticApprover(Decision::Allow)),
            Arc::new(termorcharness_core::NullSink),
        )
        .unwrap(),
    )
}

fn quota(resets_at_ms: Option<i64>) -> Value {
    Refusal::Quota {
        limit: Some("five_hour".into()),
        resets_at_ms,
    }
    .payload()
}

/// Turn 2 of `task`, refused with `refusal`, `between` journaled during it.
fn refused_turn(harness: &Harness, task: &str, between: &[&str], refusal: Value) {
    let journal = harness.journal();
    journal
        .append(
            task,
            Some(2),
            "turn.started",
            json!({ "consigne": "Fais-le" }),
        )
        .unwrap();
    for kind in between {
        journal.append(task, Some(2), kind, json!({})).unwrap();
    }
    journal
        .append(
            task,
            Some(2),
            "turn.failed",
            json!({ "error": "refusé", "refusal": refusal }),
        )
        .unwrap();
}

fn ended<'a>(harness: &'a Arc<Harness>, task: &'a str) -> Ended<'a> {
    Ended {
        harness,
        task_id: task,
        turn: 2,
        consigne: Some("Fais-le".into()),
        woken: None,
        interrupted: false,
        queued: false,
        now: Instant::now(),
        now_ms: NOW_MS,
    }
}

fn said(outcome: Outcome) -> (&'static str, String) {
    match outcome {
        Outcome::Said(decision, reason) => (decision, reason),
        Outcome::Park(_) => panic!("parked"),
        Outcome::Nothing => panic!("nothing"),
    }
}

#[test]
fn the_reset_time_is_checked_for_its_range() {
    assert_eq!(delay(NOW_MS - 1, NOW_MS), None, "past");
    assert_eq!(delay(NOW_MS, NOW_MS), None, "now");
    assert_eq!(
        delay(NOW_MS + 60_000, NOW_MS),
        Some(Duration::from_secs(60) + RESET_GRACE)
    );
    let max = i64::try_from(MAX_WAIT.as_millis()).unwrap();
    let grace = i64::try_from(RESET_GRACE.as_millis()).unwrap();
    assert_eq!(
        delay(NOW_MS + max - grace, NOW_MS),
        Some(MAX_WAIT),
        "grace included"
    );
    assert_eq!(
        delay(NOW_MS + max - grace + 1, NOW_MS),
        None,
        "no hidden margin"
    );
    assert_eq!(delay(i64::MAX, i64::MIN), None, "overflow");
    assert_eq!(delay(i64::MIN, i64::MAX), None, "overflow");
}

#[test]
fn only_bookkeeping_is_no_action_and_an_unknown_kind_is_one() {
    let dir = tempfile::tempdir().unwrap();
    let harness = harness(dir.path());
    let events = |task: &str| harness.journal().task_events(task).unwrap();
    refused_turn(
        &harness,
        "t-1",
        &[
            "engine.codex.init",
            "turn.prompt_accepted",
            "engine.message",
            "budget.inference_settled",
        ],
        quota(Some(NOW_MS + 60_000)),
    );
    assert!(!acted(&events("t-1"), 2));
    for kind in [
        "tool.requested",
        "kernel.exec",
        "engine.claude.tool",
        "something.new",
    ] {
        let task = format!("t-{kind}");
        refused_turn(&harness, &task, &[kind], quota(Some(NOW_MS + 60_000)));
        assert!(acted(&events(&task), 2), "{kind}");
    }
}

#[test]
fn a_refusal_with_a_structured_reset_time_ahead_parks_its_request() {
    let dir = tempfile::tempdir().unwrap();
    let harness = harness(dir.path());
    refused_turn(
        &harness,
        "t-2",
        &["engine.codex.init"],
        quota(Some(NOW_MS + 60_000)),
    );
    let Outcome::Park(parked) = decide(ended(&harness, "t-2")) else {
        panic!("not parked");
    };
    assert_eq!(parked.consigne, "Fais-le");
    assert_eq!(parked.wakes, 0);
    assert_eq!(parked.origin_seq, parked.failed_seq);
    assert!(parked.due <= parked.deadline);
}

/// A turn ended by a stop (the user's Stop, an interruption in line) is never parked, even
/// with a refusal in its `turn.failed` and the interruption flag not seen.
#[test]
fn a_stopped_turn_is_never_parked() {
    let dir = tempfile::tempdir().unwrap();
    let harness = harness(dir.path());
    let journal = harness.journal();
    journal
        .append(
            "t-stop",
            Some(2),
            "turn.started",
            json!({ "consigne": "Fais-le" }),
        )
        .unwrap();
    journal
        .append(
            "t-stop",
            Some(2),
            "turn.failed",
            json!({
                "error": "tour arrêté avant sa fin : arrêté par l’utilisateur",
                "reason": "interrupted",
                "refusal": quota(Some(NOW_MS + 60_000)),
            }),
        )
        .unwrap();
    assert!(matches!(
        decide(ended(&harness, "t-stop")),
        Outcome::Nothing
    ));
}

#[test]
fn a_refusal_without_a_reset_time_or_past_it_is_left_as_it_was() {
    let dir = tempfile::tempdir().unwrap();
    let harness = harness(dir.path());
    // The words of an error never give a time: the refusal has none, nothing waits.
    let text = termorcharness_core::refusal::classify_text(
        "You've hit your usage limit · resets at 14:05 (1800000060)",
    )
    .unwrap();
    refused_turn(&harness, "t-3", &[], text.payload());
    assert!(matches!(decide(ended(&harness, "t-3")), Outcome::Nothing));
    refused_turn(&harness, "t-4", &[], quota(Some(NOW_MS - 1)));
    assert!(matches!(decide(ended(&harness, "t-4")), Outcome::Nothing));
    refused_turn(&harness, "t-5", &[], Refusal::SpendCap.payload());
    assert!(matches!(decide(ended(&harness, "t-5")), Outcome::Nothing));
    // Another turn's refusal is not this one's.
    refused_turn(&harness, "t-6", &[], quota(Some(NOW_MS + 60_000)));
    assert!(matches!(
        decide(Ended {
            turn: 3,
            ..ended(&harness, "t-6")
        }),
        Outcome::Nothing
    ));
}

#[test]
fn each_reason_not_to_park_is_said() {
    let dir = tempfile::tempdir().unwrap();
    let harness = harness(dir.path());
    let soon = quota(Some(NOW_MS + 60_000));
    refused_turn(&harness, "t-7", &[], soon.clone());
    assert_eq!(
        said(decide(Ended {
            interrupted: true,
            ..ended(&harness, "t-7")
        }))
        .0,
        "cancelled"
    );
    assert_eq!(
        said(decide(Ended {
            queued: true,
            ..ended(&harness, "t-7")
        }))
        .0,
        "replaced"
    );
    let (decision, reason) = said(decide(Ended {
        consigne: None,
        ..ended(&harness, "t-7")
    }));
    assert_eq!(decision, "no_wake");
    assert!(reason.contains("relance-le à la main"), "{reason}");

    refused_turn(&harness, "t-8", &["tool.requested"], soon.clone());
    let (decision, reason) = said(decide(ended(&harness, "t-8")));
    assert_eq!(decision, "no_wake");
    assert!(reason.contains("avait déjà agi"), "{reason}");

    let now = Instant::now();
    let woken = |wakes, deadline| Woken {
        origin_seq: 1,
        wakes,
        deadline,
    };
    let far = now + MAX_WAIT;
    let (decision, reason) = said(decide(Ended {
        woken: Some(woken(MAX_WAKES, far)),
        now,
        ..ended(&harness, "t-7")
    }));
    assert_eq!(decision, "gave_up");
    assert!(reason.contains("plafond de 3"), "{reason}");
    // The request's deadline comes before this reset time.
    let (decision, _) = said(decide(Ended {
        woken: Some(woken(1, now + Duration::from_secs(30))),
        now,
        ..ended(&harness, "t-7")
    }));
    assert_eq!(decision, "gave_up");
    // A woken request parks again with its origin and its count.
    let Outcome::Park(parked) = decide(Ended {
        woken: Some(woken(2, far)),
        now,
        ..ended(&harness, "t-7")
    }) else {
        panic!("not parked");
    };
    assert_eq!(
        (parked.origin_seq, parked.wakes, parked.deadline),
        (1, 2, far)
    );

    let beyond = NOW_MS + i64::try_from(MAX_WAIT.as_millis()).unwrap();
    refused_turn(&harness, "t-9", &[], quota(Some(beyond)));
    let (decision, reason) = said(decide(ended(&harness, "t-9")));
    assert_eq!(decision, "gave_up");
    assert!(reason.contains("7 jours"), "{reason}");
}

#[test]
fn a_wait_left_by_a_stopped_process_is_abandoned_once_at_start() {
    let dir = tempfile::tempdir().unwrap();
    termorcharness_core::flags::write_file(
        dir.path(),
        termorcharness_core::flags::Flag::QuotaWait,
        Some(true),
    )
    .unwrap();
    let host = crate::HarnessHost::open(dir.path().to_path_buf());
    let harness = Arc::clone(&host.ready_ref().unwrap().harness);
    record(
        &harness,
        "t-10",
        json!({ "decision": "wait", "failedSeq": 4, "reason": "r" }),
    );
    record(
        &harness,
        "t-11",
        json!({ "decision": "wait", "failedSeq": 5, "reason": "r" }),
    );
    record(
        &harness,
        "t-11",
        json!({ "decision": "resume", "failedSeq": 5, "reason": "r" }),
    );
    host.abandon_stale_quota_waits();
    host.abandon_stale_quota_waits();
    let decisions = |task: &str| -> Vec<Value> {
        harness
            .journal()
            .task_events(task)
            .unwrap()
            .into_iter()
            .filter(|e| e.kind == KIND)
            .map(|e| e.payload)
            .collect()
    };
    let t10 = decisions("t-10");
    assert_eq!(t10.len(), 2, "{t10:?}");
    assert_eq!(t10[1]["decision"], "abandoned");
    assert_eq!(t10[1]["failedSeq"], 4);
    assert!(t10[1]["reason"]
        .as_str()
        .unwrap()
        .contains("démon s'est arrêté"));
    assert_eq!(
        decisions("t-11").len(),
        2,
        "a wait that ended is left alone"
    );
}
