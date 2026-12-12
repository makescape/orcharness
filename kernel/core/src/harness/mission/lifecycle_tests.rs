use super::*;
use crate::harness::{WorkerSource, WorkerStart};

#[test]
fn closing_the_coordinator_pauses_admission_but_preserves_the_active_report() {
    let directory = tempfile::tempdir().unwrap();
    let executor = Arc::new(Scripted {
        repo: repository(directory.path(), false),
        ..Default::default()
    });
    let data = directory.path().join("harness-data");
    let harness = open(&data, &executor);
    let task = start_scripted_task(&harness, &executor, "mission-test");
    let draft = propose_fixture(&harness, &task, &revisions_fixture(&executor, true));
    revision_decision(&harness, &draft["revision"], "approve", "initial").unwrap();
    harness.sweep_missions().unwrap();
    harness.close_task(task).unwrap();
    drop(harness);
    let harness = open(&data, &executor);
    let view = harness.mission_state("mission-test").unwrap();
    assert_eq!(view["state"], "paused");
    assert_eq!(view["execution"]["generation"], 2);
    for _ in 0..5 {
        harness.sweep_ready_missions().unwrap();
    }
    let view = harness.mission_state("mission-test").unwrap();
    assert_eq!(executor.calls("launch"), ["a"]);
    assert_eq!(executor.calls("stop"), ["a"]);
    assert_eq!(executor.calls("freeze_effect"), ["a"]);
    assert!(executor.calls("verify").is_empty());
    assert!(view["execution"]["trials"][0]["checkpoint"].is_object());
    revision_decision(&harness, &draft["revision"], "resume", "continue").unwrap();
    for _ in 0..5 {
        harness.sweep_ready_missions().unwrap();
    }
    assert_eq!(executor.calls("launch"), ["a", "b"]);
    assert_eq!(
        harness.mission_state("mission-test").unwrap()["state"],
        "verified"
    );
}

#[test]
fn a_question_finishing_after_close_goes_to_the_operator_without_a_decision_turn() {
    let directory = tempfile::tempdir().unwrap();
    let executor = Arc::new(Scripted {
        repo: repository(directory.path(), false),
        ask: true,
        ..Default::default()
    });
    let data = directory.path().join("harness-data");
    let harness = open(&data, &executor);
    let task = start_scripted_task(&harness, &executor, "mission-test");
    let draft = propose_fixture(&harness, &task, &revisions_fixture(&executor, true));
    revision_decision(&harness, &draft["revision"], "approve", "initial").unwrap();
    harness.sweep_missions().unwrap();
    harness.pause_mission_on_close(&task.id).unwrap();
    harness.close_task(task).unwrap();
    harness.sweep_ready_missions().unwrap();
    let view = harness.mission_state("mission-test").unwrap();
    assert_eq!(view["execution"]["generation"], 2);
    let decisions = &view["execution"]["decisions"];
    assert!(decisions["active"].is_null());
    assert_eq!(decisions["pending"], json!([]));
    assert_eq!(decisions["operatorAttention"].as_object().unwrap().len(), 1);
}

#[test]
fn deleting_an_open_coordinator_must_not_erase_the_worker_stop_obligation() {
    let directory = tempfile::tempdir().unwrap();
    let executor = Arc::new(Scripted {
        repo: repository(directory.path(), false),
        bad_stop: true,
        ..Default::default()
    });
    let harness = open(&directory.path().join("data"), &executor);
    seed(&harness, &executor);
    harness.sweep_missions().unwrap();
    assert!(harness.delete_task("mission-test").is_err());
    decide(&harness, "cancel", "cancel").unwrap();
    assert!(harness.delete_task("mission-test").is_err());
    assert_eq!(
        harness.mission_state("mission-test").unwrap()["execution"]["ledger"]["reservations"]
            .as_object()
            .unwrap()
            .len(),
        1
    );
}

#[derive(Default)]
struct Source(Mutex<Vec<String>>);

impl WorkerSource for Source {
    fn home_engine(&self) -> String {
        "scripted".into()
    }
    fn account(&self, _: &str) -> Result<Option<String>, String> {
        Ok(None)
    }
    fn start(&self, _: Task, _: WorkerStart) -> Result<(), String> {
        unreachable!()
    }
    fn state(&self, _: &str) -> WorkerState {
        WorkerState::Working
    }
    fn stop(&self, task: &str) {
        self.0.lock().unwrap().push(task.into());
    }
}

#[test]
fn coordinator_interruption_stops_manual_workers_but_not_mission_attempts() {
    let directory = tempfile::tempdir().unwrap();
    let executor = Arc::new(Scripted {
        repo: repository(directory.path(), false),
        ..Default::default()
    });
    let harness = open(directory.path(), &executor);
    seed(&harness, &executor);
    harness.sweep_missions().unwrap();
    let view = harness.mission_state("mission-test").unwrap();
    let worker = view["execution"]["trials"][0]["attempt"]["taskId"]
        .as_str()
        .unwrap();
    for task in [worker, "manual"] {
        harness
            .record("mission-test", None, "worker.spawned", json!({"task":task}))
            .unwrap();
    }
    let source = Source::default();
    let stopped = harness
        .stop_workers("mission-test", &source, "interrupted")
        .unwrap();
    assert_eq!(stopped, ["manual"]);
    assert_eq!(*source.0.lock().unwrap(), ["manual"]);
    assert_eq!(
        harness.mission_state("mission-test").unwrap()["state"],
        "running"
    );
}

#[test]
fn unattended_failure_keeps_retrying_a_missing_stop_proof_before_releasing_usage() {
    let directory = tempfile::tempdir().unwrap();
    let executor = Arc::new(Scripted {
        repo: repository(directory.path(), false),
        ask: true,
        unattended: true,
        recoverable_stop_failure: AtomicBool::new(true),
        ..Default::default()
    });
    let harness = open(directory.path(), &executor);
    seed(&harness, &executor);
    harness.sweep_missions().unwrap();
    harness.sweep_missions().unwrap();
    let view = harness.mission_state("mission-test").unwrap();
    assert_eq!(view["state"], "unattended_failed");
    assert!(view["execution"]["trials"][0]["proof"].is_null());
    executor
        .recoverable_stop_failure
        .store(false, Ordering::Release);
    harness.sweep_missions().unwrap();
    let view = harness.mission_state("mission-test").unwrap();
    assert_eq!(view["state"], "unattended_failed");
    assert!(view["execution"]["trials"][0]["proof"].is_object());
    assert_eq!(view["execution"]["ledger"]["reservations"], json!({}));
    assert_eq!(executor.calls("launch"), ["a"]);
}
