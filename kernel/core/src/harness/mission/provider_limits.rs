use super::*;
use crate::refusal::Refusal::{Overloaded, Quota, SpendCap};

#[test]
fn a_provider_limit_waits_for_explicit_resume_on_the_same_attempt() {
    for refusal in [
        Quota {
            limit: None,
            resets_at_ms: None,
        },
        SpendCap,
    ] {
        let directory = tempfile::tempdir().unwrap();
        let executor = Arc::new(Scripted {
            repo: repository(directory.path(), false),
            provider_refusal: Mutex::new(Some(refusal.clone())),
            ..Default::default()
        });
        let harness = open(directory.path(), &executor);
        seed(&harness, &executor);
        harness.sweep_ready_missions().unwrap();
        let started = harness.mission_state("mission-test").unwrap();
        let first = &started["execution"]["trials"][0]["attempt"];
        harness.sweep_ready_missions().unwrap();
        drop(harness);
        let restarted = open(directory.path(), &executor);
        restarted.sweep_ready_missions().unwrap();
        let paused = restarted.mission_state("mission-test").unwrap();
        assert_eq!(paused["state"], "paused");
        let trial = &paused["execution"]["trials"][0];
        assert_eq!(trial["attempt"], *first);
        assert_eq!(trial["reason"], refusal.kind());
        assert_eq!(trial["counted"], false);
        assert_eq!(
            paused["execution"]["ledger"]["reservations"],
            started["execution"]["ledger"]["reservations"]
        );
        assert!(executor.calls("stop").is_empty());
        assert!(executor.calls("provider_resume").is_empty());

        decide(&restarted, "resume", "operator-resume").unwrap();
        for _ in 0..5 {
            restarted.sweep_ready_missions().unwrap();
        }
        let result = restarted.mission_state("mission-test").unwrap();
        assert_eq!(result["state"], "verified");
        assert_eq!(result["execution"]["trials"][0]["attempt"], *first);
        assert_eq!(executor.calls("provider_resume"), ["a"]);
        assert_eq!(executor.calls("launch"), ["a", "b"]);
    }
}

#[test]
fn an_unattended_provider_limit_stops_work_instead_of_waiting_for_a_resume() {
    let directory = tempfile::tempdir().unwrap();
    let executor = Arc::new(Scripted {
        repo: repository(directory.path(), false),
        provider_refusal: Mutex::new(Some(SpendCap)),
        unattended: true,
        ..Default::default()
    });
    let harness = open(directory.path(), &executor);
    seed(&harness, &executor);
    for _ in 0..3 {
        harness.sweep_ready_missions().unwrap();
    }
    let result = harness.mission_state("mission-test").unwrap();
    assert_eq!(result["state"], "unattended_failed");
    assert_eq!(executor.calls("stop"), ["a"]);
    assert_eq!(executor.calls("launch"), ["a"]);
    assert!(executor.calls("provider_resume").is_empty());
    assert!(decide(&harness, "resume", "no-resume").is_err());
}

#[test]
fn exhausted_transient_retries_close_as_provider_and_require_a_fresh_attempt() {
    let directory = tempfile::tempdir().unwrap();
    let executor = Arc::new(Scripted {
        repo: repository(directory.path(), false),
        provider_refusal: Mutex::new(Some(Overloaded)),
        budget_limit: Some(100),
        ..Default::default()
    });
    let harness = open(directory.path(), &executor);
    seed(&harness, &executor);
    harness.sweep_ready_missions().unwrap();
    harness.sweep_ready_missions().unwrap();
    let state = harness.mission_state("mission-test").unwrap();
    let trials = &state["execution"]["trials"];
    assert_eq!(trials[0]["reason"], "provider");
    assert_eq!(trials[0]["counted"], true);
    assert_eq!(trials[0]["proof"]["domain"], trials[0]["attempt"]["domain"]);
    assert_eq!(trials[1]["attempt"]["number"], 2);
    assert_ne!(
        trials[0]["attempt"]["taskId"],
        trials[1]["attempt"]["taskId"]
    );
}
