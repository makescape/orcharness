use super::*;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Scenario {
    FailedCheck,
    FailedReview,
    RepeatedFailure,
    Unchanged,
    ChangedWorker,
    ReusedDomain,
}

fn run(scenario: Scenario) -> (Arc<Scripted>, Value) {
    let directory = tempfile::tempdir().unwrap();
    let repo = repository(directory.path(), false);
    for step in 1..=2 {
        // Every frozen delta starts from the same last green candidate.
        git(
            &repo,
            &["switch", "-qc", &format!("correction-{step}"), "node-a"],
        );
        std::fs::write(repo.join("b.txt"), format!("revision {step}\n")).unwrap();
        git(&repo, &["add", "b.txt"]);
        git(&repo, &["commit", "-qam", "correction"]);
    }
    git(&repo, &["switch", "-q", "base"]);
    let executor = Arc::new(Scripted {
        repo,
        correction: Some(scenario),
        ..Default::default()
    });
    let data = directory.path().join("data");
    seed(&open(&data, &executor), &executor);
    // Reconstruct from the journal before every transition, including dispatch.
    for _ in 0..22 {
        open(&data, &executor).sweep_missions().unwrap();
    }
    let state = open(&data, &executor)
        .mission_state("mission-test")
        .unwrap();
    let trials = state["execution"]["trials"].as_array().unwrap();
    assert_eq!(trials.len(), 2);
    assert_eq!(executor.calls("launch"), ["a", "b"]);
    assert_eq!(trials[1]["attempt"]["number"], 1);
    (executor, state)
}

#[test]
fn a_red_check_or_node_verdict_returns_to_the_same_worker_before_final_review() {
    for scenario in [Scenario::FailedCheck, Scenario::FailedReview] {
        let (executor, state) = run(scenario);
        let trial = &state["execution"]["trials"][1];
        assert_eq!(
            state["state"], "verified",
            "{scenario:?} {}",
            trial["reason"]
        );
        let previous = &trial["corrections"][0];
        assert_eq!(trial["worker_session"], "worker-b");
        assert_ne!(previous["proof"]["domain"], trial["proof"]["domain"]);
        assert_ne!(
            previous["checkpoint"]["commit"],
            trial["checkpoint"]["commit"]
        );
        assert_eq!(
            state["execution"]["candidate"],
            trial["checkpoint"]["commit"]
        );
        assert_eq!(state["execution"]["ledger"]["spent"], json!(amounts(30)));
        assert_eq!(executor.calls("correction"), ["b"]);
        assert_eq!(executor.calls("stop"), ["a", "b", "b"]);
        assert_eq!(executor.calls("final-review"), ["b"]);
        if scenario == Scenario::FailedReview {
            assert_eq!(previous["verification"]["review"]["verdict"], "fail");
        } else {
            assert_eq!(previous["verification"]["checks"][0]["passed"], false);
        }
    }
}

#[test]
fn correction_stops_at_two_rounds_or_on_an_unchanged_tree_or_identity_mismatch() {
    for (scenario, reason, corrections) in [
        (Scenario::RepeatedFailure, "correction limit", 2),
        (Scenario::Unchanged, "did not change", 1),
        (Scenario::ChangedWorker, "worker identity", 1),
        (Scenario::ReusedDomain, "reused process domain", 0),
    ] {
        let (executor, state) = run(scenario);
        let trial = &state["execution"]["trials"][1];
        assert_eq!(state["state"], "held");
        assert!(
            trial["reason"].as_str().unwrap().contains(reason),
            "{scenario:?} {}",
            trial["reason"]
        );
        assert_eq!(executor.calls("correction").len(), corrections);
        assert!(executor.calls("final-review").is_empty());
        assert_eq!(
            state["execution"]["candidate"],
            state["execution"]["trials"][0]["checkpoint"]["commit"]
        );
    }
}
