use super::*;
use crate::harness::EventSink;
use std::collections::BTreeMap;
use std::panic::{catch_unwind, panic_any, AssertUnwindSafe};
use std::path::Path;
use std::sync::atomic::AtomicI64;
use std::sync::Weak;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Cut {
    Intent,
    Worktree,
    TaskCreated,
    LaunchMarker,
    LaunchAcknowledgement,
    FailedStop,
    Report,
    Checkpoint,
}

impl EventSink for Cut {
    fn publish(&self, event: &Event) {
        if event.kind != "mission.execution" || event.task_id != "mission-test" {
            return;
        }
        let phase = &event.payload["trials"][0]["phase"];
        let matched = match self {
            Cut::Intent => event.payload["trials"]
                .as_array()
                .and_then(|trials| trials.last())
                .is_some_and(|trial| trial["phase"] == "intent"),
            Cut::LaunchMarker => phase == "launched",
            Cut::Report => phase.get("reported").is_some(),
            Cut::Checkpoint => phase.get("frozen").is_some(),
            _ => false,
        };
        if matched {
            // EventSink runs after the journal append, so replay sees this transition.
            panic_any(*self);
        }
    }
}

#[derive(Debug)]
struct RecoveryExecutor {
    scripted: Scripted,
    cut: Cut,
    harness: Mutex<Weak<Harness>>,
    // This represents the executor's machine-side state, which outlives each Harness.
    started: Mutex<BTreeMap<String, String>>,
    stopped: Mutex<Vec<(String, String)>>,
    interrupt_stop_once: AtomicBool,
}

impl RecoveryExecutor {
    fn new(repo: std::path::PathBuf, cut: Cut) -> Arc<Self> {
        Arc::new(Self {
            scripted: Scripted {
                repo,
                budget_limit: Some(100),
                recoverable_stop_failure: AtomicBool::new(cut == Cut::FailedStop),
                ..Default::default()
            },
            cut,
            harness: Mutex::default(),
            started: Mutex::default(),
            stopped: Mutex::default(),
            interrupt_stop_once: AtomicBool::new(cut == Cut::FailedStop),
        })
    }

    fn open(self: &Arc<Self>, data: &Path, sink: Arc<dyn EventSink>) -> Arc<Harness> {
        let mut config = HarnessConfig::new(data);
        config.flags = crate::flags::Flags::load(data, Some("missions"), &[]).unwrap();
        config.mission_executor = Some(self.clone());
        let harness = Arc::new(
            Harness::open(config, Arc::new(StaticApprover(Decision::Allow)), sink).unwrap(),
        );
        *self.harness.lock().unwrap() = Arc::downgrade(&harness);
        harness
    }
}

impl MissionExecutor for RecoveryExecutor {
    fn certify(&self, plan: &Value) -> Result<MissionBudgetPolicy, String> {
        self.scripted.certify(plan)
    }

    fn verification_policy(&self, repo: &Path) -> Result<MissionVerificationPolicy, String> {
        self.scripted.verification_policy(repo)
    }

    fn ceiling(&self, task: &Value, plan: &Value) -> Result<MissionAmounts, String> {
        self.scripted.ceiling(task, plan)
    }

    fn prepare(&self, attempt: &MissionAttempt) -> Result<String, String> {
        self.scripted.prepare(attempt)
    }

    fn launch(&self, attempt: &MissionAttempt, definition: &Value) -> Result<(), String> {
        let first = attempt.node == "a" && attempt.number == 1;
        if attempt.node == "a" && attempt.number > 1 {
            let harness = self.harness.lock().unwrap().upgrade().unwrap();
            let state = harness.mission_state("mission-test").unwrap();
            let original = &state["execution"]["trials"][0];
            assert_eq!(original["phase"], "closed");
            if original["attempt"]["domain"] != "" {
                assert_eq!(original["proof"]["domain"], original["attempt"]["domain"]);
            }
        }
        if attempt.node == "a"
            && matches!(
                self.cut,
                Cut::Worktree | Cut::TaskCreated | Cut::LaunchAcknowledgement
            )
        {
            let harness = self.harness.lock().unwrap().upgrade().unwrap();
            if first && self.cut == Cut::Worktree {
                let (path, _) = harness
                    .worktree_slot(&self.scripted.repo, &attempt.task_id)
                    .unwrap();
                orcharness_kernel_git::Worktree::create_at(
                    &self.scripted.repo,
                    &path,
                    &attempt.task_id,
                    &attempt.base,
                    None,
                )
                .unwrap();
                panic_any(self.cut);
            }
            start_scripted_task(&harness, &self.scripted, &attempt.task_id);
            if first && self.cut == Cut::TaskCreated {
                panic_any(self.cut);
            }
        }
        self.scripted.launch(attempt, definition)?;
        assert!(
            self.started
                .lock()
                .unwrap()
                .insert(attempt.task_id.clone(), attempt.domain.clone())
                .is_none(),
            "executor was asked to start the same attempt twice"
        );
        if first && self.cut == Cut::LaunchAcknowledgement {
            panic_any(self.cut);
        }
        Ok(())
    }

    fn poll(&self, attempt: &MissionAttempt) -> MissionReport {
        self.scripted.record("poll", attempt);
        match self.started.lock().unwrap().get(&attempt.task_id) {
            Some(domain) => assert_eq!(*domain, attempt.domain),
            None => return MissionReport::Unknown,
        }
        self.scripted.poll(attempt)
    }

    fn active_ms(&self, attempt: &MissionAttempt) -> Option<u64> {
        self.scripted.active_ms(attempt)
    }

    fn continue_attempt(
        &self,
        attempt: &MissionAttempt,
        continuation: &MissionContinuation,
    ) -> Result<(), String> {
        self.scripted.continue_attempt(attempt, continuation)
    }

    fn stop(&self, attempt: &MissionAttempt) -> Result<MissionStopProof, String> {
        self.stopped
            .lock()
            .unwrap()
            .push((attempt.task_id.clone(), attempt.domain.clone()));
        let outcome = self.scripted.stop(attempt);
        if self.interrupt_stop_once.swap(false, Ordering::AcqRel) {
            assert_eq!(outcome.unwrap_err(), "unconfirmed stop");
            panic_any(self.cut);
        }
        outcome
    }

    fn freeze(&self, attempt: &MissionAttempt) -> Result<MissionCheckpoint, String> {
        self.scripted.freeze(attempt)
    }

    fn run_checks(
        &self,
        attempt: &MissionAttempt,
        request: &MissionCheckRequest,
    ) -> Result<Vec<MissionCheck>, String> {
        self.scripted.run_checks(attempt, request)
    }

    fn review(
        &self,
        attempt: &MissionAttempt,
        request: &MissionReviewRequest,
    ) -> Result<MissionReviewPoll, String> {
        self.scripted.review(attempt, request)
    }

    fn stop_review(&self, binding: &MissionEvidenceBinding) -> Result<String, String> {
        self.scripted.stop_review(binding)
    }

    fn stage_candidate(
        &self,
        attempt: &MissionAttempt,
        parent: &str,
        checkpoint: &MissionCheckpoint,
        tree: &str,
    ) -> Result<String, String> {
        self.scripted
            .stage_candidate(attempt, parent, checkpoint, tree)
    }

    fn usage(&self, attempt: &MissionAttempt) -> Option<(String, MissionAmounts)> {
        self.scripted.usage(attempt)
    }
}

fn interrupt(harness: &Harness, cut: Cut, sweeps: usize) -> Value {
    let interruption = catch_unwind(AssertUnwindSafe(|| {
        for _ in 0..sweeps {
            harness.sweep_missions().unwrap();
        }
    }))
    .expect_err("the specified boundary must interrupt reconciliation");
    assert_eq!(interruption.downcast_ref::<Cut>(), Some(&cut));
    harness.mission_state("mission-test").unwrap()
}

fn reconcile_to_verified(harness: &Harness, executor: &RecoveryExecutor) -> Value {
    for _ in 0..12 {
        harness.sweep_missions().unwrap();
    }
    let state = harness.mission_state("mission-test").unwrap();
    assert_eq!(state["state"], "verified");
    assert_eq!(
        state["execution"]["candidate"],
        executor.scripted.commit("node-b")
    );
    assert_eq!(executor.scripted.calls("launch"), ["a", "b"]);
    assert_eq!(executor.scripted.calls("freeze_effect"), ["a", "b"]);
    assert_eq!(executor.scripted.calls("stage"), ["a", "b"]);
    assert_eq!(state["execution"]["ledger"]["reservations"], json!({}));
    state
}

#[test]
fn a_launch_marker_without_a_process_requires_proof_before_replacement() {
    for cut in [Cut::LaunchMarker, Cut::Worktree, Cut::TaskCreated] {
        let directory = tempfile::tempdir().unwrap();
        let data = directory.path().join("harness-data");
        let executor = RecoveryExecutor::new(repository(directory.path(), false), cut);
        let harness = executor.open(&data, Arc::new(cut));
        seed(&harness, &executor.scripted);
        let interrupted = interrupt(&harness, cut, 1);
        let trial = &interrupted["execution"]["trials"][0];
        let id = trial["attempt"]["taskId"].as_str().unwrap();
        let domain = trial["attempt"]["domain"].as_str().unwrap();
        let worktree = harness.config.data_dir.join("worktrees").join(id);
        assert_eq!(trial["phase"], "launched");
        assert!(executor.started.lock().unwrap().is_empty());
        assert_eq!(worktree.exists(), cut != Cut::LaunchMarker);
        assert_eq!(
            harness
                .journal
                .task_kinds(&[id], &["task.created"])
                .unwrap()
                .len(),
            usize::from(cut == Cut::TaskCreated)
        );
        drop(harness);

        let restarted = executor.open(&data, Arc::new(NullSink));
        let state = reconcile_to_verified(&restarted, &executor);
        let trials = state["execution"]["trials"].as_array().unwrap();
        assert_eq!(trials.len(), 3);
        assert_eq!(trials[0]["attempt"], trial["attempt"]);
        assert_eq!(trials[0]["phase"], "closed");
        assert_eq!(trials[0]["reason"], "crash");
        assert_eq!(trials[0]["proof"]["domain"], domain);
        assert_eq!(trials[0]["counted"], true);
        assert_eq!(
            executor.stopped.lock().unwrap()[0],
            (id.into(), domain.into())
        );
        let replacement = trials[1]["attempt"]["taskId"].as_str().unwrap();
        assert_ne!(replacement, id);
        assert_eq!(trials[1]["attempt"]["number"], 2);
        assert_ne!(trials[1]["attempt"]["domain"], domain);
        assert!(!executor.started.lock().unwrap().contains_key(id));
        if cut != Cut::LaunchMarker {
            let replacement_tree = restarted
                .config
                .data_dir
                .join("worktrees")
                .join(replacement);
            assert_eq!(
                git(&replacement_tree, &["rev-parse", "HEAD"]),
                executor.scripted.commit("base")
            );
            assert_ne!(worktree, replacement_tree);
        }
    }
}

#[test]
fn a_process_started_before_the_acknowledgement_is_observed_by_the_same_identity() {
    let directory = tempfile::tempdir().unwrap();
    let data = directory.path().join("harness-data");
    let cut = Cut::LaunchAcknowledgement;
    let executor = RecoveryExecutor::new(repository(directory.path(), false), cut);
    let harness = executor.open(&data, Arc::new(NullSink));
    seed(&harness, &executor.scripted);
    let interrupted = interrupt(&harness, cut, 1);
    let trial = &interrupted["execution"]["trials"][0];
    let id = trial["attempt"]["taskId"].as_str().unwrap();
    let domain = trial["attempt"]["domain"].as_str().unwrap();
    assert_eq!(trial["phase"], "launched");
    assert!(trial["reason"].is_null());
    assert_eq!(executor.started.lock().unwrap().get(id).unwrap(), domain);
    assert_eq!(
        harness
            .journal
            .task_kinds(&[id], &["task.created"])
            .unwrap()
            .len(),
        1
    );
    drop(harness);

    let restarted = executor.open(&data, Arc::new(NullSink));
    let result = reconcile_to_verified(&restarted, &executor);
    let trials = result["execution"]["trials"].as_array().unwrap();
    assert_eq!(trials.len(), 2);
    assert_eq!(trials[0]["attempt"], trial["attempt"]);
    assert_eq!(trials[0]["proof"]["domain"], domain);
    assert_eq!(trials[0]["phase"], "integrated");
}

#[test]
fn losing_the_stop_failure_acknowledgement_keeps_the_attempt_held_on_reopen() {
    let directory = tempfile::tempdir().unwrap();
    let cut = Cut::FailedStop;
    let executor = RecoveryExecutor::new(repository(directory.path(), false), cut);
    let harness = executor.open(directory.path(), Arc::new(NullSink));
    seed(&harness, &executor.scripted);
    let interrupted = interrupt(&harness, cut, 3);
    let trial = &interrupted["execution"]["trials"][0];
    assert!(trial["phase"]["reported"].is_object());
    assert!(trial["proof"].is_null());
    drop(harness);

    let restarted = executor.open(directory.path(), Arc::new(NullSink));
    for _ in 0..3 {
        restarted.sweep_missions().unwrap();
    }
    let state = restarted.mission_state("mission-test").unwrap();
    let trials = state["execution"]["trials"].as_array().unwrap();
    assert_eq!(state["state"], "held");
    assert_eq!(trials.len(), 1);
    assert_eq!(trials[0]["attempt"], trial["attempt"]);
    assert_eq!(trials[0]["phase"], "held");
    assert_eq!(trials[0]["reason"], "unconfirmed stop");
    assert!(trials[0]["proof"].is_null());
    assert!(trials[0]["checkpoint"].is_null());
    assert_eq!(executor.scripted.calls("launch"), ["a"]);
    assert_eq!(executor.scripted.calls("stop"), ["a", "a"]);
    assert!(executor.scripted.calls("freeze").is_empty());
    assert_eq!(
        state["execution"]["ledger"]["reservations"],
        interrupted["execution"]["ledger"]["reservations"]
    );
}

#[test]
fn a_committed_report_or_checkpoint_is_replayed_without_refreezing_or_duplicate_render() {
    for cut in [Cut::Report, Cut::Checkpoint] {
        let directory = tempfile::tempdir().unwrap();
        let executor = RecoveryExecutor::new(repository(directory.path(), false), cut);
        let harness = executor.open(directory.path(), Arc::new(cut));
        seed(&harness, &executor.scripted);
        let interrupted = interrupt(&harness, cut, 4);
        let trial = &interrupted["execution"]["trials"][0];
        assert_eq!(trial["untrusted_report"]["outcome"], "succeeded");
        assert_eq!(trial["checkpoint"].is_object(), cut == Cut::Checkpoint);
        assert_eq!(
            executor.scripted.calls("freeze").len(),
            usize::from(cut == Cut::Checkpoint)
        );
        assert!(executor.scripted.calls("stage").is_empty());
        drop(harness);

        let restarted = executor.open(directory.path(), Arc::new(NullSink));
        let state = reconcile_to_verified(&restarted, &executor);
        let first = &state["execution"]["trials"][0];
        assert_eq!(first["attempt"], trial["attempt"]);
        assert_eq!(first["untrusted_report"], trial["untrusted_report"]);
        assert_eq!(
            first["checkpoint"]["commit"],
            executor.scripted.commit("node-a")
        );
        if cut == Cut::Checkpoint {
            assert_eq!(first["checkpoint"], trial["checkpoint"]);
        }
        assert_eq!(first["phase"], "integrated");
        assert_eq!(executor.scripted.calls("poll"), ["a", "b"]);
        assert_eq!(executor.scripted.calls("stop"), ["a", "b"]);
        assert_eq!(executor.scripted.calls("freeze"), ["a", "b"]);
        assert_eq!(
            state["execution"]["integrated"].as_object().unwrap().len(),
            2
        );
    }
}

#[derive(Default)]
struct DropWorkerReport {
    missing: AtomicI64,
    published: Mutex<Vec<i64>>,
}

impl EventSink for DropWorkerReport {
    fn publish(&self, event: &Event) {
        if event.kind == "mission.execution"
            && event.task_id == "mission-test"
            && event.payload["trials"][0]["phase"]
                .get("reported")
                .is_some()
        {
            self.missing.store(event.seq, Ordering::Release);
            return;
        }
        self.published.lock().unwrap().push(event.seq);
    }
}

#[test]
fn a_host_wake_finishes_local_transitions_and_waits_at_the_next_launch() {
    let directory = tempfile::tempdir().unwrap();
    let executor = RecoveryExecutor::new(repository(directory.path(), false), Cut::Report);
    let harness = executor.open(directory.path(), Arc::new(NullSink));
    seed(&harness, &executor.scripted);
    harness.sweep_ready_missions().unwrap();
    assert_eq!(executor.scripted.calls("launch"), ["a"]);
    assert!(executor.scripted.calls("poll").is_empty());

    harness.sweep_ready_missions().unwrap();
    assert_eq!(executor.scripted.calls("poll"), ["a"]);
    assert_eq!(executor.scripted.calls("stage"), ["a"]);
    assert_eq!(executor.scripted.calls("launch"), ["a", "b"]);
    harness.sweep_ready_missions().unwrap();
    let state = harness.mission_state("mission-test").unwrap();
    assert_eq!(state["state"], "verified");
    assert_eq!(executor.scripted.calls("poll"), ["a", "b"]);
}

#[test]
fn a_sweep_recovers_the_lost_report_notification_without_reopening() {
    let directory = tempfile::tempdir().unwrap();
    let executor = RecoveryExecutor::new(repository(directory.path(), false), Cut::Report);
    let sink = Arc::new(DropWorkerReport::default());
    let harness = executor.open(directory.path(), sink.clone());
    seed(&harness, &executor.scripted);
    harness.sweep_missions().unwrap();
    harness.sweep_missions().unwrap();

    let missing = sink.missing.load(Ordering::Acquire);
    assert!(missing > 0);
    let events = harness.journal.task_events("mission-test").unwrap();
    let report = events.iter().find(|event| event.seq == missing).unwrap();
    assert_eq!(
        report.payload["trials"][0]["untrusted_report"]["outcome"],
        "succeeded"
    );
    assert!(executor.scripted.calls("freeze").is_empty());

    reconcile_to_verified(&harness, &executor);
    let delivered = sink.published.lock().unwrap();
    assert!(!delivered.contains(&missing));
    assert!(delivered.iter().any(|seq| *seq > missing));
    assert_eq!(executor.scripted.calls("poll"), ["a", "b"]);
}

#[test]
fn operator_controls_invalidate_a_durable_intent_before_it_starts() {
    for (action, terminal) in [
        ("pause", "paused"),
        ("stop", "stopped"),
        ("cancel", "cancelled"),
    ] {
        let directory = tempfile::tempdir().unwrap();
        let cut = Cut::Intent;
        let executor = RecoveryExecutor::new(repository(directory.path(), false), cut);
        let harness = executor.open(directory.path(), Arc::new(cut));
        seed(&harness, &executor.scripted);
        let interrupted = interrupt(&harness, cut, 1);
        let intent = &interrupted["execution"]["trials"][0];
        assert_eq!(intent["phase"], "intent");
        assert!(executor.scripted.calls("prepare").is_empty());
        drop(harness);

        let restarted = executor.open(directory.path(), Arc::new(NullSink));
        decide(&restarted, action, "control-before-launch").unwrap();
        restarted.sweep_missions().unwrap();
        let state = restarted.mission_state("mission-test").unwrap();
        assert_eq!(state["state"], terminal);
        assert_eq!(state["execution"]["generation"], 2);
        assert!(executor.scripted.calls("prepare").is_empty());
        assert!(executor.started.lock().unwrap().is_empty());
        assert!(executor.stopped.lock().unwrap().is_empty());

        if action == "pause" {
            decide(&restarted, "resume", "resume-new-generation").unwrap();
            restarted.sweep_missions().unwrap();
            let state = restarted.mission_state("mission-test").unwrap();
            let trials = state["execution"]["trials"].as_array().unwrap();
            assert_eq!(trials.len(), 2);
            assert_eq!(trials[1]["attempt"]["generation"], 3);
            assert_eq!(trials[1]["phase"], "launched");
        }
        let state = restarted.mission_state("mission-test").unwrap();
        let original = &state["execution"]["trials"][0];
        assert_eq!(original["attempt"], intent["attempt"]);
        assert_eq!(original["phase"], "closed");
        assert_eq!(original["counted"], false);
        assert!(original["proof"].is_null());
        let id = original["attempt"]["taskId"].as_str().unwrap();
        assert!(!executor.started.lock().unwrap().contains_key(id));
        assert!(state["execution"]["ledger"]["reservations"][id].is_null());
    }
}

#[test]
fn an_approved_revision_can_only_retire_a_launch_already_journaled() {
    let directory = tempfile::tempdir().unwrap();
    let (entered_sender, entered) = std::sync::mpsc::sync_channel(0);
    let (release, release_receiver) = std::sync::mpsc::sync_channel(0);
    let executor = Arc::new(Scripted {
        repo: repository(directory.path(), false),
        launch_gate: Some(LaunchGate {
            entered: entered_sender,
            release: Mutex::new(release_receiver),
        }),
        ..Default::default()
    });
    let harness = open(&directory.path().join("harness-data"), &executor);
    let task = start_scripted_task(&harness, &executor, "mission-test");
    let mut proposal = revisions_fixture(&executor, true);
    let initial = propose_fixture(&harness, &task, &proposal)["revision"].clone();
    revision_decision(&harness, &initial, "approve", "initial").unwrap();
    proposal["tasks"][0]["prompt"] = json!("An edited first-node instruction.");
    let pending = propose_fixture(&harness, &task, &proposal);
    assert_eq!(pending["invalidatedNodes"], json!(["a", "b"]));

    std::thread::scope(|scope| {
        let launch = scope.spawn(|| harness.sweep_missions());
        entered
            .recv_timeout(std::time::Duration::from_secs(5))
            .unwrap();
        let launched = harness.mission_state("mission-test").unwrap();
        assert_eq!(launched["execution"]["trials"][0]["phase"], "launched");
        assert_eq!(launched["revision"], initial);
        let (attempting_sender, attempting) = std::sync::mpsc::sync_channel(0);
        let harness_ref = &harness;
        let revision = &pending["revision"];
        let revise = scope.spawn(move || {
            attempting_sender.send(()).unwrap();
            revision_decision(harness_ref, revision, "approve", "racing-revision")
        });
        attempting
            .recv_timeout(std::time::Duration::from_secs(5))
            .unwrap();
        release.send(()).unwrap();
        launch.join().unwrap().unwrap();
        assert_eq!(revise.join().unwrap().unwrap()["state"], "replanning");
    });
    harness.sweep_missions().unwrap();
    let state = harness.mission_state("mission-test").unwrap();
    let trial = &state["execution"]["trials"][0];
    assert_eq!(state["revision"], pending["revision"]);
    assert_eq!(state["state"], "paused");
    assert_eq!(trial["attempt"]["revision"], initial);
    assert_eq!(trial["phase"], "closed");
    assert_eq!(trial["reason"], "revised");
    assert_eq!(trial["proof"]["domain"], trial["attempt"]["domain"]);
    assert_eq!(executor.calls("launch"), ["a"]);
    assert_eq!(executor.calls("stop"), ["a"]);
}

#[test]
fn a_cold_replay_closes_an_unlaunched_intent_before_readmission() {
    let directory = tempfile::tempdir().unwrap();
    let cut = Cut::Intent;
    let executor = RecoveryExecutor::new(repository(directory.path(), false), cut);
    let harness = executor.open(directory.path(), Arc::new(cut));
    seed(&harness, &executor.scripted);
    let interrupted = interrupt(&harness, cut, 1);
    let abandoned_intent = &interrupted["execution"]["trials"][0];
    assert_eq!(abandoned_intent["phase"], "intent");
    assert!(executor.scripted.calls("prepare").is_empty());
    assert!(executor.started.lock().unwrap().is_empty());
    drop(harness);

    let restarted = executor.open(directory.path(), Arc::new(NullSink));
    let state = reconcile_to_verified(&restarted, &executor);
    let trials = state["execution"]["trials"].as_array().unwrap();
    assert_eq!(trials[0]["attempt"], abandoned_intent["attempt"]);
    assert_eq!(
        trials[0]["phase"], "closed",
        "the durable intent predates the restart and has no launch marker"
    );
    assert_eq!(trials[0]["counted"], false);
    assert!(trials[0]["proof"].is_null());
    let id = abandoned_intent["attempt"]["taskId"].as_str().unwrap();
    assert!(!executor.started.lock().unwrap().contains_key(id));
    assert!(!executor
        .stopped
        .lock()
        .unwrap()
        .iter()
        .any(|(task, _)| task == id));
    assert_eq!(trials.len(), 3);
    assert_eq!(trials[1]["attempt"]["number"], 2);
    assert_ne!(trials[1]["attempt"]["taskId"], id);
    assert_eq!(
        trials[1]["attempt"]["generation"],
        abandoned_intent["attempt"]["generation"]
    );
    assert_eq!(trials[1]["phase"], "integrated");
    assert_eq!(state["execution"]["ledger"]["spent"], json!(amounts(30)));
}

#[test]
fn interrupted_intents_never_consume_the_sixteen_worker_sessions() {
    let directory = tempfile::tempdir().unwrap();
    let executor = RecoveryExecutor::new(repository(directory.path(), false), Cut::Intent);
    for number in 1..=16 {
        let harness = executor.open(directory.path(), Arc::new(Cut::Intent));
        if number == 1 {
            seed(&harness, &executor.scripted);
        }
        let state = interrupt(&harness, Cut::Intent, 1);
        let trials = state["execution"]["trials"].as_array().unwrap();
        assert_eq!(trials.len(), number);
        assert_eq!(trials.last().unwrap()["attempt"]["number"], number);
        assert!(executor.scripted.calls("launch").is_empty());
    }
    let restarted = executor.open(directory.path(), Arc::new(NullSink));
    let state = reconcile_to_verified(&restarted, &executor);
    assert_eq!(state["execution"]["trials"][16]["attempt"]["number"], 17);
    assert_eq!(state["execution"]["ledger"]["spent"], json!(amounts(30)));
}
