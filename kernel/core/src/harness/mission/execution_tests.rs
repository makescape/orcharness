use super::*;
use crate::harness::{HarnessConfig, NullSink};
use crate::permissions::{Decision, StaticApprover};
use std::sync::{Arc, Mutex};

fn git(repo: &std::path::Path, args: &[&str]) -> String {
    let output = std::process::Command::new("git")
        .current_dir(repo)
        .args(args)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env(
            "GIT_CONFIG_GLOBAL",
            if cfg!(windows) { "NUL" } else { "/dev/null" },
        )
        .env("GIT_AUTHOR_NAME", "fixture")
        .env("GIT_AUTHOR_EMAIL", "fixture@example.test")
        .env("GIT_COMMITTER_NAME", "fixture")
        .env("GIT_COMMITTER_EMAIL", "fixture@example.test")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "fixture git command failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap().trim().into()
}

fn repository(folder: &std::path::Path, conflict: bool) -> std::path::PathBuf {
    let repo = folder.join("project");
    std::fs::create_dir(&repo).unwrap();
    git(&repo, &["init", "-q", "-b", "base"]);
    std::fs::write(repo.join("a.txt"), "base\n").unwrap();
    git(&repo, &["add", "a.txt"]);
    git(&repo, &["commit", "-qm", "base"]);
    git(&repo, &["switch", "-qc", "node-a"]);
    std::fs::write(repo.join("a.txt"), "one\n").unwrap();
    git(&repo, &["add", "a.txt"]);
    git(&repo, &["commit", "-qm", "node a"]);
    if conflict {
        git(&repo, &["switch", "-q", "base"]);
    }
    git(&repo, &["switch", "-qc", "node-b"]);
    let path = if conflict { "a.txt" } else { "b.txt" };
    std::fs::write(repo.join(path), "two\n").unwrap();
    git(&repo, &["add", path]);
    git(&repo, &["commit", "-qm", "node b"]);
    git(&repo, &["switch", "-q", "base"]);
    repo
}

fn amounts(value: u64) -> MissionAmounts {
    MissionAmounts {
        tokens: value,
        micro_dollars: value,
        active_seconds: value,
    }
}

#[derive(Debug, Default)]
struct Scripted {
    calls: Mutex<Vec<(String, String)>>,
    repo: std::path::PathBuf,
    bad_stop: bool,
    bad_review: bool,
    conflict: bool,
    no_usage: bool,
    ask: bool,
    omit_report: bool,
    unattended: bool,
}

impl Scripted {
    fn commit(&self, branch: &str) -> String {
        git(&self.repo, &["rev-parse", "--verify", branch])
    }

    fn record(&self, action: &str, attempt: &MissionAttempt) {
        self.calls
            .lock()
            .unwrap()
            .push((action.into(), attempt.node.clone()));
    }

    fn calls(&self, action: &str) -> Vec<String> {
        self.calls
            .lock()
            .unwrap()
            .iter()
            .filter_map(|(kind, name)| (kind == action).then_some(name.clone()))
            .collect()
    }
}

fn review(attempt: &MissionAttempt, checkpoint: &str, session: &str) -> MissionReview {
    MissionReview {
        revision: attempt.revision.clone(),
        checkpoint: checkpoint.into(),
        session: session.into(),
        provider: "scripted".into(),
        model: "fixture".into(),
        passed: true,
    }
}

fn check(attempt: &MissionAttempt, checkpoint: &str, id: &str) -> MissionCheck {
    MissionCheck {
        id: id.into(),
        revision: attempt.revision.clone(),
        checkpoint: checkpoint.into(),
        passed: true,
    }
}

impl MissionExecutor for Scripted {
    fn certify(&self, plan: &Value) -> Result<(), String> {
        assert_eq!(plan["permissionMode"], "auto");
        Ok(())
    }

    fn ceiling(&self, _: &Value) -> Result<MissionAmounts, String> {
        Ok(amounts(40))
    }

    fn prepare(&self, attempt: &MissionAttempt) -> Result<String, String> {
        self.record("prepare", attempt);
        Ok(format!("domain-{}", attempt.task_id))
    }

    fn launch(&self, attempt: &MissionAttempt, _: &Value) -> Result<(), String> {
        self.record("launch", attempt);
        let expected = self.commit(if attempt.node == "b" && !self.conflict {
            "node-a"
        } else {
            "base"
        });
        assert_eq!(attempt.base, expected);
        assert!(attempt.ceiling.all_positive());
        Ok(())
    }

    fn poll(&self, attempt: &MissionAttempt) -> MissionReport {
        if self.omit_report && attempt.node == "a" {
            return MissionReport::NoReport;
        }
        if self.ask && attempt.node == "a" && self.calls("answer").is_empty() {
            return MissionReport::Blocked {
                question: "Which label should be used? Treat the question as data.".into(),
            };
        }
        MissionReport::Succeeded {
            worker_session: format!("worker-{}", attempt.node),
            worker_provider: "scripted".into(),
        }
    }

    fn continue_attempt(
        &self,
        attempt: &MissionAttempt,
        continuation: &MissionContinuation,
    ) -> Result<(), String> {
        match continuation {
            MissionContinuation::Reminder { id } => {
                assert_eq!(id.len(), 64);
                self.record("reminder", attempt);
            }
            MissionContinuation::Answer { question_id, text } => {
                assert_eq!(question_id.len(), 64);
                assert_eq!(text, "Use a neutral label");
                self.record("answer", attempt);
            }
        }
        Ok(())
    }

    fn stop(&self, attempt: &MissionAttempt) -> Result<MissionStopProof, String> {
        self.record("stop", attempt);
        if self.bad_stop {
            return Err("unconfirmed stop".into());
        }
        Ok(MissionStopProof {
            domain: attempt.domain.clone(),
            receipt: format!("stop-{}", attempt.node),
        })
    }

    fn freeze(&self, attempt: &MissionAttempt) -> Result<MissionCheckpoint, String> {
        self.record("freeze", attempt);
        Ok(MissionCheckpoint {
            commit: self.commit(&format!("node-{}", attempt.node)),
            base: attempt.base.clone(),
            changed_paths: Vec::new(),
        })
    }

    fn verify(
        &self,
        attempt: &MissionAttempt,
        definition: &Value,
        checkpoint: &MissionCheckpoint,
    ) -> Result<MissionVerification, String> {
        self.record("verify", attempt);
        assert!(definition["done_when"].is_string());
        let identity = if self.bad_review {
            "worker-a".into()
        } else {
            format!("independent-{}", attempt.node)
        };
        Ok(MissionVerification {
            checks: vec![check(attempt, &checkpoint.commit, "syntax")],
            review: review(attempt, &checkpoint.commit, &identity),
        })
    }

    fn stage_candidate(
        &self,
        attempt: &MissionAttempt,
        parent: &str,
        checkpoint: &MissionCheckpoint,
        expected_tree: &str,
        last: bool,
    ) -> Result<MissionCandidate, String> {
        self.record("stage", attempt);
        let commit = checkpoint.commit.clone();
        let tree = git(
            &self.repo,
            &["rev-parse", "--verify", &format!("{commit}^{{tree}}")],
        );
        assert_eq!(tree, expected_tree);
        Ok(MissionCandidate {
            parent: parent.into(),
            checks: vec![check(attempt, &commit, "project")],
            final_review: last.then(|| review(attempt, &commit, "final-independent")),
            commit,
        })
    }

    fn usage(&self, attempt: &MissionAttempt) -> Option<(String, MissionAmounts)> {
        (!self.no_usage).then(|| (format!("usage-{}", attempt.task_id), amounts(15)))
    }
}

fn open(path: &std::path::Path, executor: &Arc<Scripted>) -> Harness {
    let mut config = HarnessConfig::new(path);
    config.flags = crate::flags::Flags::load(path, Some("missions"), &[]).unwrap();
    config.mission_executor = Some(executor.clone());
    Harness::open(
        config,
        Arc::new(StaticApprover(Decision::Allow)),
        Arc::new(NullSink),
    )
    .unwrap()
}

fn seed(harness: &Harness, executor: &Scripted) {
    // Declared order puts the dependent first. The pinned graph requires a to precede b.
    let mut a = json!({"id":"a","done_when":"first change verified","checks":["syntax"],
        "touches":["a.txt"], "max_attempts":2});
    let mut b = json!({"id":"b","done_when":"dependent change verified","checks":["syntax"],
        "touches":["b.txt"],"after":["a"], "max_attempts":2});
    if executor.conflict {
        a.as_object_mut().unwrap().remove("touches");
        b.as_object_mut().unwrap().remove("touches");
        b.as_object_mut().unwrap().remove("after");
    }
    let tasks = if executor.conflict {
        vec![a, b]
    } else {
        vec![b, a]
    };
    let plan = json!({"permissionMode":"auto","base":executor.commit("base"),
        "repo":executor.repo,"deadlineSecs":600, "tasks":tasks, "unattended":executor.unattended,
        "budget":amounts(if executor.conflict || executor.omit_report {100} else {60}),
        "finalChecks":["project"]});
    harness
        .record("mission-test", None, "task.created", json!({}))
        .unwrap();
    harness
        .record(
            "mission-test",
            Some(1),
            "mission.revision_proposed",
            json!({
                "number":1,"revision":"fixture-revision","plan":plan,"planDigest":sha(&plan),
            }),
        )
        .unwrap();
    let approval: OperatorDecision = serde_json::from_value(json!({
        "operator":"fixture","revision":"fixture-revision","idempotencyKey":"fixture","action":"approve"
    })).unwrap();
    assert_eq!(
        harness.decide_mission("mission-test", approval).unwrap()["approved"],
        true
    );
}

#[test]
fn the_durable_mission_plans_verifies_and_reconciles_without_launching_twice() {
    let directory = tempfile::tempdir().unwrap();
    let executor = Arc::new(Scripted {
        repo: repository(directory.path(), false),
        ..Default::default()
    });
    let harness = open(directory.path(), &executor);
    seed(&harness, &executor);
    harness.reconcile_mission("mission-test").unwrap();
    assert_eq!(executor.calls("launch"), ["a"]);
    drop(harness);
    // Cold replay each stage, including stop, freeze, verification and integration.
    for _ in 0..12 {
        let restarted = open(directory.path(), &executor);
        restarted.sweep_missions().unwrap();
    }
    let final_state = open(directory.path(), &executor)
        .mission_state("mission-test")
        .unwrap();
    assert_eq!(executor.calls("launch"), ["a", "b"]);
    assert_eq!(executor.calls("stop"), ["a", "b"]);
    assert_eq!(executor.calls("freeze"), ["a", "b"]);
    assert_eq!(executor.calls("verify"), ["a", "b"]);
    assert_eq!(executor.calls("stage"), ["a", "b"]);
    assert_eq!(final_state["state"], "verified");
    assert_eq!(
        final_state["execution"]["candidate"],
        executor.commit("node-b")
    );
    assert_eq!(
        final_state["execution"]["ledger"]["spent"],
        json!(amounts(30))
    );
    assert_eq!(
        final_state["execution"]["ledger"]["reservations"],
        json!({})
    );
    assert_eq!(
        final_state["execution"]["integrated"]["b"]["parent"],
        executor.commit("node-a")
    );
}

#[test]
fn failed_proofs_or_integration_leave_the_approved_work_and_budget_protected() {
    for fault in [
        Scripted {
            bad_stop: true,
            ..Default::default()
        },
        Scripted {
            bad_review: true,
            ..Default::default()
        },
        Scripted {
            conflict: true,
            ..Default::default()
        },
        Scripted {
            no_usage: true,
            ..Default::default()
        },
    ] {
        let directory = tempfile::tempdir().unwrap();
        let executor = Arc::new(Scripted {
            repo: repository(directory.path(), fault.conflict),
            ..fault
        });
        let harness = open(directory.path(), &executor);
        seed(&harness, &executor);
        for _ in 0..12 {
            harness.reconcile_mission("mission-test").unwrap();
        }
        let held = harness.mission_state("mission-test").unwrap();
        assert_eq!(held["state"], "held");
        let run = &held["execution"];
        if executor.conflict {
            assert_eq!(executor.calls("launch"), ["a", "b"]);
            assert_eq!(run["candidate"], executor.commit("node-a"));
            assert_eq!(run["integrated"]["a"]["commit"], executor.commit("node-a"));
            assert_eq!(run["integrated"].as_object().unwrap().len(), 1);
            assert_eq!(executor.calls("stage"), ["a"]);
            assert!(run["trials"][1]["reason"]
                .as_str()
                .unwrap()
                .contains("candidate conflict: a.txt"));
            assert_eq!(git(&executor.repo, &["status", "--porcelain"]), "");
            assert_eq!(
                git(&executor.repo, &["rev-parse", "HEAD"]),
                executor.commit("base")
            );
        } else {
            assert_eq!(executor.calls("launch"), ["a"]);
            assert_eq!(run["candidate"], executor.commit("base"));
        }
        if executor.bad_stop {
            assert!(executor.calls("freeze").is_empty());
        }
        if executor.bad_review {
            assert!(executor.calls("stage").is_empty());
        }
        assert_eq!(run["ledger"]["reservations"].as_object().unwrap().len(), 1);
    }
}

fn decide(harness: &Harness, action: &str, key: &str) -> Result<Value, HarnessError> {
    let call: OperatorDecision = serde_json::from_value(json!({
        "operator":"fixture","revision":"fixture-revision","idempotencyKey":key,"action":action
    }))
    .unwrap();
    harness.decide_mission("mission-test", call)
}

#[test]
fn operator_controls_commit_the_generation_before_a_launch_or_stop() {
    let directory = tempfile::tempdir().unwrap();
    let executor = Arc::new(Scripted {
        repo: repository(directory.path(), false),
        ..Default::default()
    });
    let harness = open(directory.path(), &executor);
    seed(&harness, &executor);
    let paused = decide(&harness, "pause", "pause").unwrap();
    assert_eq!(paused["execution"]["generation"], 2);
    assert_eq!(decide(&harness, "pause", "pause").unwrap(), paused);
    harness.sweep_missions().unwrap();
    assert!(executor.calls("launch").is_empty());
    assert_eq!(
        decide(&harness, "resume", "resume").unwrap()["execution"]["generation"],
        3
    );
    harness.sweep_missions().unwrap();
    assert_eq!(executor.calls("launch"), ["a"]);
    let stopped = decide(&harness, "stop", "stop").unwrap();
    assert_eq!(stopped["execution"]["generation"], 4);
    assert_eq!(executor.calls("stop"), ["a"]);
    assert_eq!(
        harness.mission_state("mission-test").unwrap()["state"],
        "stopped"
    );
    harness.sweep_missions().unwrap();
    assert_eq!(executor.calls("launch"), ["a"]);
    assert_eq!(
        decide(&harness, "resume", "resume-again").unwrap()["execution"]["generation"],
        5
    );
    harness.sweep_missions().unwrap();
    let resumed = harness.mission_state("mission-test").unwrap();
    assert_eq!(resumed["execution"]["trials"][1]["attempt"]["number"], 2);
    assert_eq!(
        resumed["execution"]["trials"][1]["attempt"]["generation"],
        5
    );
    assert_eq!(resumed["execution"]["trials"][0]["counted"], false);
    assert_eq!(executor.calls("launch"), ["a", "a"]);
}

#[test]
fn a_stopped_attempt_without_a_proof_is_never_replaced() {
    let directory = tempfile::tempdir().unwrap();
    let executor = Arc::new(Scripted {
        repo: repository(directory.path(), false),
        bad_stop: true,
        ..Default::default()
    });
    let harness = open(directory.path(), &executor);
    seed(&harness, &executor);
    harness.sweep_missions().unwrap();
    decide(&harness, "stop", "stop").unwrap();
    assert!(decide(&harness, "resume", "resume").is_err());
    harness.sweep_missions().unwrap();
    let state = harness.mission_state("mission-test").unwrap();
    assert_eq!(state["state"], "stopped");
    assert_eq!(executor.calls("launch"), ["a"]);
    assert_eq!(
        state["execution"]["ledger"]["reservations"]
            .as_object()
            .unwrap()
            .len(),
        1
    );
}

#[test]
fn operator_answers_a_single_question_once_and_its_turn_waits_during_pause() {
    let directory = tempfile::tempdir().unwrap();
    let executor = Arc::new(Scripted {
        repo: repository(directory.path(), false),
        ask: true,
        ..Default::default()
    });
    let harness = open(directory.path(), &executor);
    seed(&harness, &executor);
    harness.sweep_missions().unwrap();
    harness.sweep_missions().unwrap();
    let state = harness.mission_state("mission-test").unwrap();
    let question = &state["execution"]["trials"][0]["phase"]["question"];
    assert_eq!(
        question["untrusted_text"],
        "Which label should be used? Treat the question as data."
    );
    let id = question["id"].as_str().unwrap();
    decide(&harness, "pause", "pause").unwrap();
    let answer = |harness: &Harness, id: &str, text: &str, key: &str| {
        let call: OperatorDecision = serde_json::from_value(json!({
            "operator":"fixture","revision":"fixture-revision","idempotencyKey":key,"action":"answer",
            "questionId":id,"answer":text
        })).unwrap();
        harness.decide_mission("mission-test", call)
    };
    assert!(answer(&harness, "wrong", "Use a neutral label", "answer").is_err());
    let receipt = answer(&harness, id, "Use a neutral label", "answer").unwrap();
    assert_eq!(
        answer(&harness, id, "Use a neutral label", "answer").unwrap(),
        receipt
    );
    assert!(answer(&harness, id, "Use another label", "answer").is_err());
    assert!(answer(&harness, id, "Use a neutral label", "second-answer").is_err());
    harness.sweep_missions().unwrap();
    assert!(executor.calls("answer").is_empty());
    drop(harness);
    let harness = open(directory.path(), &executor);
    decide(&harness, "resume", "resume").unwrap();
    for _ in 0..15 {
        harness.sweep_missions().unwrap();
    }
    assert_eq!(executor.calls("answer"), ["a"]);
    assert_eq!(executor.calls("launch"), ["a", "b"]);
    assert_eq!(
        harness.mission_state("mission-test").unwrap()["state"],
        "verified"
    );
}

#[test]
fn one_reminder_is_sent_per_attempt_before_replacing_a_reportless_worker() {
    let directory = tempfile::tempdir().unwrap();
    let executor = Arc::new(Scripted {
        repo: repository(directory.path(), false),
        omit_report: true,
        ..Default::default()
    });
    let harness = open(directory.path(), &executor);
    seed(&harness, &executor);
    for _ in 0..15 {
        harness.sweep_missions().unwrap();
    }
    let state = harness.mission_state("mission-test").unwrap();
    assert_eq!(state["state"], "held");
    assert_eq!(executor.calls("launch"), ["a", "a"]);
    assert_eq!(executor.calls("reminder"), ["a", "a"]);
    assert_eq!(executor.calls("stop"), ["a", "a"]);
    assert!(executor.calls("freeze").is_empty());
    let trials = state["execution"]["trials"].as_array().unwrap();
    assert!(trials.iter().all(|trial| trial["counted"] == true));
    assert_ne!(
        trials[0]["attempt"]["taskId"],
        trials[1]["attempt"]["taskId"]
    );
}

#[test]
fn an_unattended_mission_pauses_for_no_human_input_and_records_its_failure() {
    let directory = tempfile::tempdir().unwrap();
    let executor = Arc::new(Scripted {
        repo: repository(directory.path(), false),
        unattended: true,
        ask: true,
        ..Default::default()
    });
    let harness = open(directory.path(), &executor);
    seed(&harness, &executor);
    harness.sweep_missions().unwrap();
    harness.sweep_missions().unwrap();
    let state = harness.mission_state("mission-test").unwrap();
    assert_eq!(state["state"], "unattended_failed");
    assert!(executor.calls("answer").is_empty());
    assert_eq!(executor.calls("stop"), ["a"]);
    assert_eq!(executor.calls("launch"), ["a"]);
}
