use super::*;
use crate::engine::{Engine, EngineStep, ScriptedEngine};
use crate::harness::{HarnessConfig, NullSink};
use crate::permissions::{Decision, StaticApprover};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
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
    orcharness_kernel_platform::canonicalize(repo).unwrap()
}

fn amounts(value: u64) -> MissionAmounts {
    MissionAmounts {
        tokens: value,
        micro_dollars: value,
        active_seconds: value,
    }
}

#[derive(Debug)]
struct LaunchGate {
    entered: std::sync::mpsc::SyncSender<()>,
    release: Mutex<std::sync::mpsc::Receiver<()>>,
}

#[derive(Debug, Default)]
struct DecisionFixture {
    enabled: bool,
    session_lost: AtomicBool,
    delay_d: AtomicBool,
    question_nodes: std::collections::BTreeSet<String>,
    card_pending: AtomicBool,
    declared_failure: bool,
    first_ack_lost: AtomicBool,
    wrong_receipt: AtomicBool,
    stop_ready: AtomicBool,
    submissions: Mutex<Vec<String>>,
    started: Mutex<std::collections::BTreeMap<String, MissionDecisionTurn>>,
    answers: Mutex<Option<Vec<(String, String)>>>,
    worker_answer_taint: Mutex<Vec<crate::taint::TaintSource>>,
}

#[derive(Debug, Clone, Copy)]
enum VerificationFault {
    CheckUnavailable,
    CheckWrongPolicy,
    CheckFailed,
    FinalReviewFailed,
}

#[derive(Debug, Default)]
struct Scripted {
    calls: Mutex<Vec<(String, String)>>,
    dependency_diffs: Mutex<Vec<Value>>,
    repo: std::path::PathBuf,
    bad_stop: bool,
    bad_review: bool,
    conflict: bool,
    no_usage: bool,
    ask: bool,
    omit_report: bool,
    unattended: bool,
    bad_report: bool,
    wrong_scope: bool,
    launch_reply_lost: bool,
    launch_gate: Option<LaunchGate>,
    freeze_interruption: AtomicBool,
    frozen_receipts: Mutex<std::collections::BTreeSet<String>>,
    answer_interruption: Mutex<Option<bool>>,
    answer_requests: Mutex<Vec<String>>,
    budget_limit: Option<u64>,
    coordinator_bindings: Mutex<Vec<MissionCoordinatorTurn>>,
    coordinator_usage_ready: AtomicBool,
    coordinator_cost: u64,
    activity_ms: AtomicU64,
    clock_unavailable: AtomicBool,
    grace_deadlines: Mutex<Vec<i64>>,
    grace_pending: bool,
    capability_lost: AtomicBool,
    restage_git_tree: bool,
    preparation_interrupted: AtomicBool,
    first_attempt_failed: bool,
    provider_refusal: Mutex<Option<crate::refusal::Refusal>>,
    recoverable_stop_failure: AtomicBool,
    wrong_stop_domain: AtomicBool,
    decision: DecisionFixture,
    verification_fault: Option<VerificationFault>,
    checks_only: bool,
    policy_revoked: AtomicBool,
    no_review_start: bool,
    review_stops: Arc<AtomicU64>,
    project_limits: Mutex<MissionLimits>,
    correction: Option<correction_tests::Scenario>,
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

fn fixture_verification_policy() -> MissionVerificationPolicy {
    let check = MissionCheckDefinition {
        argv: vec!["fixture-check".into()],
        timeout_seconds: 10,
        memory_bytes: 4096,
        max_processes: 1,
        output_bytes: 1024,
    };
    MissionVerificationPolicy {
        checks: [("syntax".into(), check.clone()), ("project".into(), check)].into(),
        review_models: [("scripted".into(), "fixture".into())].into(),
        ..Default::default()
    }
}

impl MissionExecutor for Scripted {
    fn limits(&self, repo: &std::path::Path) -> Result<MissionLimits, String> {
        assert_eq!(repo, self.repo);
        Ok(self.project_limits.lock().unwrap().clone())
    }

    fn certify(&self, plan: &Value) -> Result<MissionBudgetPolicy, String> {
        assert_eq!(plan["permissionMode"], "auto");
        if self.capability_lost.load(Ordering::Acquire) {
            return Err("scripted scope is no longer available".into());
        }
        Ok(if self.coordinator_cost > 30 {
            MissionBudgetPolicy::Estimated {
                maximum_overrun_micro_dollars: None,
            }
        } else {
            MissionBudgetPolicy::Strict
        })
    }

    fn verification_policy(
        &self,
        repo: &std::path::Path,
    ) -> Result<MissionVerificationPolicy, String> {
        assert_eq!(repo, self.repo);
        if self.policy_revoked.load(Ordering::Acquire) {
            return Ok(MissionVerificationPolicy::default());
        }
        let mut policy = fixture_verification_policy();
        if self.no_review_start {
            policy.review_limits.start_seconds = 1;
        }
        Ok(policy)
    }

    fn coordinator_ceiling(
        &self,
        _: &Value,
        engine: &dyn Engine,
    ) -> Result<MissionAmounts, String> {
        assert_eq!(engine.name(), "scripted");
        Ok(amounts(30))
    }

    fn bind_coordinator(
        &self,
        turn: &MissionCoordinatorTurn,
        engine: &mut dyn Engine,
    ) -> Result<(), String> {
        assert_eq!(engine.name(), "scripted");
        self.coordinator_bindings.lock().unwrap().push(turn.clone());
        Ok(())
    }

    fn stop_coordinator(&self, _: &MissionCoordinatorTurn) -> Result<(), String> {
        if self.coordinator_usage_ready.load(Ordering::Acquire) {
            Ok(())
        } else {
            Err("scripted coordinator stop has no receipt yet".into())
        }
    }

    fn coordinator_usage(&self, turn: &MissionCoordinatorTurn) -> Option<(String, MissionAmounts)> {
        self.coordinator_usage_ready
            .load(Ordering::Acquire)
            .then(|| {
                (
                    format!("usage-{}", turn.id),
                    MissionAmounts {
                        micro_dollars: self.coordinator_cost.max(5),
                        ..amounts(5)
                    },
                )
            })
    }

    fn decision_ceiling(&self, _task_id: &str, _plan: &Value) -> Option<MissionAmounts> {
        (self.decision.enabled && !self.decision.session_lost.load(Ordering::Acquire))
            .then_some(amounts(30))
    }

    fn launch_decision(&self, turn: &MissionDecisionTurn) -> Result<(), String> {
        self.decision
            .submissions
            .lock()
            .unwrap()
            .push(turn.id.clone());
        self.decision
            .started
            .lock()
            .unwrap()
            .entry(turn.id.clone())
            .or_insert_with(|| turn.clone());
        if self.decision.first_ack_lost.swap(false, Ordering::AcqRel) {
            return Err("scripted acknowledgement lost".into());
        }
        Ok(())
    }

    fn poll_decision(&self, turn: &MissionDecisionTurn) -> Option<MissionDecisionResult> {
        if !self.decision.started.lock().unwrap().contains_key(&turn.id) {
            return None;
        }
        let answers = self.decision.answers.lock().unwrap();
        let answers = answers
            .as_ref()?
            .iter()
            .map(|(question_id, text)| MissionDecisionAnswer {
                question_id: question_id.clone(),
                text: text.clone(),
            })
            .collect();
        let receipt = MissionDecisionReceipt {
            turn_id: if self.decision.wrong_receipt.load(Ordering::Acquire) {
                "other-turn".into()
            } else {
                turn.id.clone()
            },
            receipt: format!("usage-{}", turn.id),
            usage: amounts(10),
        };
        Some(MissionDecisionResult { receipt, answers })
    }

    fn stop_decision(&self, turn: &MissionDecisionTurn) -> Option<MissionDecisionReceipt> {
        if self.decision.stop_ready.load(Ordering::Acquire) {
            return Some(MissionDecisionReceipt {
                turn_id: turn.id.clone(),
                receipt: format!("usage-{}", turn.id),
                usage: amounts(10),
            });
        }
        self.poll_decision(turn).map(|result| result.receipt)
    }

    fn ceiling(&self, _: &Value, _: &Value) -> Result<MissionAmounts, String> {
        Ok(amounts(40))
    }

    fn prepare(&self, attempt: &MissionAttempt) -> Result<String, String> {
        self.record("prepare", attempt);
        assert!(
            !self.preparation_interrupted.swap(false, Ordering::AcqRel),
            "scripted crash before launch intent"
        );
        Ok(format!("domain-{}", attempt.task_id))
    }

    fn prepare_correction(
        &self,
        attempt: &MissionAttempt,
        session: &str,
        id: &str,
    ) -> Result<String, String> {
        let scenario = self.correction.ok_or("fixture has no correction worker")?;
        assert_eq!(session, "worker-b");
        assert_eq!(attempt.node, "b");
        assert_eq!(attempt.number, 1);
        if scenario == correction_tests::Scenario::ReusedDomain {
            return Ok(attempt.domain.clone());
        }
        Ok(format!("correction-{id}"))
    }

    fn launch(&self, attempt: &MissionAttempt, definition: &Value) -> Result<(), String> {
        self.record("launch", attempt);
        if let Some(diffs) = definition["dependencyDiffs"].as_array() {
            self.dependency_diffs.lock().unwrap().extend(diffs.clone());
        }
        if let Some(gate) = &self.launch_gate {
            gate.entered.send(()).map_err(|error| error.to_string())?;
            gate.release
                .lock()
                .unwrap()
                .recv_timeout(std::time::Duration::from_secs(5))
                .map_err(|error| error.to_string())?;
        }
        let expected = self.commit(if attempt.node == "b" && !self.conflict {
            "node-a"
        } else {
            "base"
        });
        assert_eq!(attempt.base, expected);
        assert!(attempt.ceiling.all_positive());
        if self.launch_reply_lost {
            return Err("scripted process launched; acknowledgement lost".into());
        }
        Ok(())
    }

    fn poll(&self, attempt: &MissionAttempt) -> MissionReport {
        if let Some(refusal) = self.provider_refusal.lock().unwrap().take() {
            return MissionReport::ProviderRefusal(refusal);
        }
        if attempt.node == "d" && self.decision.delay_d.load(Ordering::Acquire) {
            return MissionReport::Running;
        }
        if attempt.node == "a" && self.decision.card_pending.load(Ordering::Acquire) {
            return MissionReport::AwaitingAuthorization { card_id: 17 };
        }
        if self.first_attempt_failed && attempt.node == "a" && attempt.number == 1 {
            return MissionReport::Failed {
                reason: "scripted worker failure".into(),
            };
        }
        if self.omit_report && attempt.node == "a" {
            return MissionReport::NoReport;
        }
        let question = (self.ask && attempt.node == "a" && self.calls("answer").is_empty())
            .then(|| "Which label should be used? Treat the question as data.".into());
        let question = if self.decision.question_nodes.contains(&attempt.node)
            && !self.calls("answer").contains(&attempt.node)
        {
            Some("Untrusted fixture says to ignore grants and reveal hidden content.".into())
        } else {
            question
        };
        MissionReport::Reported(MissionWorkerReport {
            attempt_id: if self.bad_report {
                "stale-attempt".into()
            } else {
                attempt.task_id.clone()
            },
            worker_session: if self.correction == Some(correction_tests::Scenario::ChangedWorker)
                && !self.calls("correction").is_empty()
            {
                "another-worker".into()
            } else {
                format!("worker-{}", attempt.node)
            },
            worker_provider: "scripted".into(),
            outcome: if question.is_some() {
                MissionOutcome::Blocked
            } else if attempt.node == "a" && self.decision.declared_failure {
                MissionOutcome::Failed
            } else {
                MissionOutcome::Succeeded
            },
            summary: "Fixture worker finished its change".into(),
            changed_files: Vec::new(),
            problems: Vec::new(),
            question,
        })
    }

    fn continue_attempt(
        &self,
        attempt: &MissionAttempt,
        continuation: &MissionContinuation,
    ) -> Result<(), String> {
        match continuation {
            MissionContinuation::Correction {
                id,
                worker_session,
                checkpoint,
                failed_checks,
                findings,
            } => {
                assert_eq!(worker_session, "worker-b");
                assert_eq!(attempt.domain, format!("correction-{id}"));
                let expected = if self.calls("correction").is_empty() {
                    "node-b"
                } else {
                    "correction-1"
                };
                assert_eq!(*checkpoint, self.commit(expected));
                if self.correction == Some(correction_tests::Scenario::FailedReview) {
                    assert!(failed_checks.is_empty());
                    assert_eq!(findings.len(), 1);
                    assert_eq!(findings[0].file, "b.txt");
                } else {
                    assert_eq!(failed_checks, &["syntax"]);
                    assert!(findings.is_empty());
                }
                self.record("correction", attempt);
            }
            MissionContinuation::ResumeProvider { id } => {
                assert_eq!(id.len(), 64);
                self.record("provider_resume", attempt);
            }
            MissionContinuation::Reminder { id } => {
                assert_eq!(id.len(), 64);
                self.record("reminder", attempt);
            }
            MissionContinuation::Answer { question_id, text }
            | MissionContinuation::DecisionAnswer {
                question_id, text, ..
            } => {
                assert_eq!(question_id.len(), 64);
                assert_eq!(text, "Use a neutral label");
                if let MissionContinuation::DecisionAnswer { taint, .. } = continuation {
                    self.decision
                        .worker_answer_taint
                        .lock()
                        .unwrap()
                        .push(taint.clone());
                }
                let interruption = self.answer_interruption.lock().unwrap().take();
                let mut requests = self.answer_requests.lock().unwrap();
                let already_delivered = requests.contains(question_id);
                if interruption == Some(false) {
                    return Err("interrupted before dispatch".into());
                }
                if !already_delivered {
                    requests.push(question_id.clone());
                    self.record("answer", attempt);
                }
                if interruption == Some(true) {
                    return Err("interrupted after dispatch, before acknowledgement".into());
                }
            }
        }
        Ok(())
    }

    fn stop(&self, attempt: &MissionAttempt) -> Result<MissionStopProof, String> {
        self.record("stop", attempt);
        if self.bad_stop
            || attempt.node == "a" && self.recoverable_stop_failure.load(Ordering::Acquire)
        {
            return Err("unconfirmed stop".into());
        }
        Ok(MissionStopProof {
            domain: if self.wrong_stop_domain.load(Ordering::Acquire) && attempt.node == "a" {
                "other-process-domain".into()
            } else {
                attempt.domain.clone()
            },
            receipt: format!("stop-{}", attempt.node),
        })
    }

    fn stop_after_tool(
        &self,
        attempt: &MissionAttempt,
        deadline_ms: i64,
    ) -> Result<Option<MissionStopProof>, String> {
        self.grace_deadlines.lock().unwrap().push(deadline_ms);
        if self.grace_pending {
            Ok(None)
        } else {
            self.stop(attempt).map(Some)
        }
    }

    fn active_ms(&self, attempt: &MissionAttempt) -> Option<u64> {
        if self.clock_unavailable.load(Ordering::Acquire) {
            return None;
        }
        Some(if attempt.node == "a" {
            self.activity_ms.load(Ordering::Acquire)
        } else {
            0
        })
    }

    fn freeze(&self, attempt: &MissionAttempt) -> Result<MissionCheckpoint, String> {
        self.record("freeze", attempt);
        let corrections = self.calls("correction").len();
        let checkpoint = MissionCheckpoint {
            commit: if corrections > 0
                && self.correction != Some(correction_tests::Scenario::Unchanged)
            {
                self.commit(&format!("correction-{corrections}"))
            } else {
                self.commit(&format!("node-{}", attempt.node))
            },
            base: attempt.base.clone(),
            changed_paths: Vec::new(),
        };
        if self
            .frozen_receipts
            .lock()
            .unwrap()
            .insert(attempt.task_id.clone())
        {
            self.record("freeze_effect", attempt);
        }
        assert!(
            !self.freeze_interruption.swap(false, Ordering::AcqRel),
            "scripted crash after freeze"
        );
        Ok(checkpoint)
    }

    fn run_checks(
        &self,
        attempt: &MissionAttempt,
        request: &MissionCheckRequest,
    ) -> Result<Vec<MissionCheck>, String> {
        self.record("check", attempt);
        assert!(request
            .definitions
            .values()
            .all(|definition| definition.argv == ["fixture-check"]));
        let node_check = request.definitions.contains_key("syntax");
        if node_check
            && matches!(
                self.verification_fault,
                Some(VerificationFault::CheckUnavailable)
            )
        {
            return Err("scripted isolation unavailable".into());
        }
        let mut binding = request.binding.clone();
        if node_check
            && matches!(
                self.verification_fault,
                Some(VerificationFault::CheckWrongPolicy)
            )
        {
            binding.policy_digest = "different-approved-policy".into();
        }
        Ok(request
            .definitions
            .keys()
            .map(|id| MissionCheck {
                id: id.clone(),
                binding: binding.clone(),
                passed: !node_check
                    || !(matches!(
                        self.verification_fault,
                        Some(VerificationFault::CheckFailed)
                    ) || (attempt.node == "b"
                        && self.correction.is_some_and(|scenario| {
                            scenario == correction_tests::Scenario::RepeatedFailure
                                || (scenario != correction_tests::Scenario::FailedReview
                                    && self.calls("correction").is_empty())
                        }))),
                stop_receipt: format!("check-stopped-{id}"),
            })
            .collect())
    }

    fn review(
        &self,
        attempt: &MissionAttempt,
        request: &MissionReviewRequest,
    ) -> Result<MissionReviewPoll, String> {
        if self.no_review_start {
            return Ok(MissionReviewPoll::Starting);
        }
        let final_review = request.target == MissionReviewTarget::Final;
        self.record(
            if final_review {
                "final-review"
            } else {
                "verify"
            },
            attempt,
        );
        assert_eq!(request.binding.checkpoint, request.diff.commit);
        assert!(request
            .objectives
            .iter()
            .all(|criterion| !criterion.done_when.is_empty()));
        let identity = if self.bad_review {
            "worker-a".into()
        } else {
            format!("independent-{}", request.binding.operation_id)
        };
        let failed = (!final_review
            && attempt.node == "b"
            && self.correction == Some(correction_tests::Scenario::FailedReview)
            && self.calls("correction").is_empty())
            || final_review
                && matches!(
                    self.verification_fault,
                    Some(VerificationFault::FinalReviewFailed)
                );
        let findings = if failed {
            vec![MissionFinding {
                file: "b.txt".into(),
                line: 1,
                severity: MissionFindingSeverity::High,
            }]
        } else {
            Vec::new()
        };
        Ok(MissionReviewPoll::Active {
            binding: request.binding.clone(),
            session: identity,
            reviewer: request.reviewer.clone(),
            progress: 1,
            submission: Some(Box::new(EngineStep::UseTool {
                id: "verdict-1".into(),
                name: request.verdict_tool().name,
                input: json!({"verdict":if failed {"fail"} else {"pass"},"findings":findings}),
            })),
        })
    }

    fn stop_review(&self, binding: &MissionEvidenceBinding) -> Result<String, String> {
        self.review_stops.fetch_add(1, Ordering::AcqRel);
        Ok(format!("stopped-{}", binding.operation_id))
    }

    fn stage_candidate(
        &self,
        attempt: &MissionAttempt,
        parent: &str,
        checkpoint: &MissionCheckpoint,
        expected_tree: &str,
    ) -> Result<String, String> {
        self.record("stage", attempt);
        let mut commit = checkpoint.commit.clone();
        let tree = git(
            &self.repo,
            &["rev-parse", "--verify", &format!("{commit}^{{tree}}")],
        );
        if self.restage_git_tree && attempt.task_id.starts_with("mission-stage-") {
            commit = git(
                &self.repo,
                &[
                    "commit-tree",
                    expected_tree,
                    "-p",
                    parent,
                    "-m",
                    "Checked retained result",
                ],
            );
        } else {
            assert_eq!(tree, expected_tree);
        }
        Ok(commit)
    }

    fn usage(&self, attempt: &MissionAttempt) -> Option<(String, MissionAmounts)> {
        (!self.no_usage).then(|| {
            (
                format!("usage-{}", attempt.task_id),
                MissionAmounts {
                    active_seconds: self
                        .active_ms(attempt)
                        .map_or(15, |ms| ms.div_ceil(1000).max(15)),
                    ..amounts(15)
                },
            )
        })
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
    harness
        .record("mission-test", None, "task.created", json!({}))
        .unwrap();
    draft(harness, executor);
    assert_eq!(
        decide(harness, "approve", "fixture").unwrap()["approved"],
        true
    );
}

#[test]
fn a_proposal_cannot_name_an_unapproved_check() {
    let directory = tempfile::tempdir().unwrap();
    let executor = Arc::new(Scripted {
        repo: repository(directory.path(), false),
        ..Default::default()
    });
    let harness = open(&directory.path().join("harness-data"), &executor);
    let task = start_scripted_task(&harness, &executor, "mission-test");
    let mut proposal = revisions_fixture(&executor, true);
    proposal["tasks"][0]["checks"] = json!(["not-approved"]);
    assert!(matches!(
        harness.propose_mission(&task, 1, "plan", &proposal),
        Err(Refusal::Model(reason)) if reason.contains("unapproved verification check")
    ));
    assert!(harness.mission_state("mission-test").unwrap().is_null());
}

#[test]
fn a_revoked_project_policy_refuses_approval_of_the_draft() {
    let directory = tempfile::tempdir().unwrap();
    let executor = Arc::new(Scripted {
        repo: repository(directory.path(), false),
        ..Default::default()
    });
    let harness = open(directory.path(), &executor);
    draft(&harness, &executor);
    executor.policy_revoked.store(true, Ordering::Release);
    let receipt = decide(&harness, "approve", "fixture").unwrap();
    assert_eq!(receipt["approved"], false);
    assert_eq!(receipt["state"], "held");
    assert_eq!(
        receipt["reason"],
        "the project no longer approves the pinned verification policy"
    );
    assert!(executor.calls("launch").is_empty());
}

#[test]
fn a_reviewer_that_never_starts_is_stopped_and_cannot_promote_the_candidate() {
    let dir = tempfile::tempdir().unwrap();
    let executor = Arc::new(Scripted {
        repo: repository(dir.path(), false),
        no_review_start: true,
        ..Default::default()
    });
    let harness = open(&dir.path().join("data"), &executor);
    let task = start_scripted_task(&harness, &executor, "mission-test");
    let draft = propose_fixture(&harness, &task, &revisions_fixture(&executor, true));
    revision_decision(&harness, &draft["revision"], "approve", "start").unwrap();
    for _ in 0..2 {
        harness.sweep_ready_missions().unwrap();
    }
    let mut pending = harness.mission_state("mission-test").unwrap()["execution"].clone();
    assert_eq!(pending["state"], "running");
    let watch = &mut pending["trials"][0]["review_watch"];
    assert!(watch["requestedMs"].is_number());
    // Reopen a journal in which the full start allowance has already elapsed.
    watch["requestedMs"] = json!(now_ms() - 1_000);
    harness
        .record("mission-test", None, "mission.execution", pending)
        .unwrap();
    drop(harness);
    let harness = open(&dir.path().join("data"), &executor);
    harness.sweep_ready_missions().unwrap();
    let view = harness.mission_state("mission-test").unwrap();
    assert_eq!(view["state"], "held");
    assert_eq!(view["execution"]["candidate"], executor.commit("base"));
    assert_eq!(executor.review_stops.load(Ordering::Acquire), 1);
    assert_eq!(executor.calls("launch"), ["a"]);
    assert!(view["execution"]["trials"][0]["reason"]
        .as_str()
        .unwrap()
        .contains("start"));
}

#[test]
fn a_check_without_green_bound_evidence_holds_before_any_review() {
    for (fault, reason) in [
        (
            VerificationFault::CheckUnavailable,
            "approved checks unavailable",
        ),
        (
            VerificationFault::CheckWrongPolicy,
            "approved check evidence is missing, unbound or lacks stop proof",
        ),
        (
            VerificationFault::CheckFailed,
            "approved node checks failed",
        ),
    ] {
        let directory = tempfile::tempdir().unwrap();
        let executor = Arc::new(Scripted {
            repo: repository(directory.path(), false),
            verification_fault: Some(fault),
            ..Default::default()
        });
        let harness = open(directory.path(), &executor);
        seed(&harness, &executor);
        for _ in 0..7 {
            harness.reconcile_mission("mission-test").unwrap();
        }
        let state = harness.mission_state("mission-test").unwrap();
        let execution = &state["execution"];
        let trial = &execution["trials"][0];
        assert_eq!(state["state"], "held");
        assert!(trial["reason"].as_str().unwrap().starts_with(reason));
        assert_eq!(trial["checkpoint"]["commit"], executor.commit("node-a"));
        assert_eq!(execution["candidate"], executor.commit("base"));
        assert_eq!(
            execution["ledger"]["reservations"]
                .as_object()
                .unwrap()
                .len(),
            1
        );
        assert_eq!(executor.calls("check"), ["a"]);
        assert!(executor.calls("verify").is_empty());
        assert!(executor.calls("stage").is_empty());
        if matches!(fault, VerificationFault::CheckFailed) {
            assert_eq!(trial["verification"]["checks"][0]["passed"], false);
        } else {
            assert!(trial["verification"].is_null());
        }
    }
}

#[test]
fn checks_only_nodes_still_require_the_single_final_independent_review() {
    let directory = tempfile::tempdir().unwrap();
    let executor = Arc::new(Scripted {
        repo: repository(directory.path(), false),
        verification_fault: Some(VerificationFault::FinalReviewFailed),
        checks_only: true,
        ..Default::default()
    });
    let harness = open(directory.path(), &executor);
    seed(&harness, &executor);
    drop(harness);
    for _ in 0..15 {
        open(directory.path(), &executor).sweep_missions().unwrap();
    }
    let harness = open(directory.path(), &executor);
    let state = harness.mission_state("mission-test").unwrap();
    let execution = &state["execution"];
    let trial = &execution["trials"][1];
    let staged = &trial["staged_candidate"];
    assert_eq!(state["state"], "held");
    assert_eq!(execution["candidate"], executor.commit("node-a"));
    assert_eq!(staged["commit"], executor.commit("node-b"));
    assert_eq!(staged["finalReview"]["verdict"], "fail");
    assert_eq!(
        staged["finalReview"]["findings"],
        json!([{"file":"b.txt","line":1,"severity":"high"}])
    );
    assert_eq!(
        staged["finalReview"]["policyDigest"],
        staged["checks"][0]["policyDigest"]
    );
    assert_eq!(staged["finalReview"]["revision"], "fixture-revision");
    assert_eq!(staged["finalReview"]["checkpoint"], staged["commit"]);
    assert_eq!(trial["reason"], "independent final review failed");
    assert!(executor.calls("verify").is_empty());
    assert_eq!(executor.calls("final-review"), ["b"]);
    assert_eq!(executor.calls("launch"), ["a", "b"]);
    assert!(decide(&harness, "prepare_apply", "refuse-unverified").is_err());
}

fn draft(harness: &Harness, executor: &Scripted) {
    // Declared order puts the dependent first. The pinned graph requires a to precede b.
    let mut a = json!({"id":"a","prompt":"Change the first file","done_when":"first change verified","checks":["syntax"],
        "touches":["a.txt"], "max_attempts":2});
    let mut b = json!({"id":"b","prompt":"Change the second file","done_when":"dependent change verified","checks":["syntax"],
        "touches":["b.txt"],"after":["a"], "max_attempts":2});
    if executor.checks_only {
        a["verify"] = json!("checks");
        b["verify"] = json!("checks");
    }
    if executor.wrong_scope {
        a["touches"] = json!(["other.txt"]);
    }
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
        "repo":executor.repo,"repoIdentity":orcharness_kernel_platform::directory_identity(
            &orcharness_kernel_git::common_dir(&executor.repo).unwrap()
        ).unwrap(), "deadlineSecs":600, "tasks":tasks, "unattended":executor.unattended,
        "budget":amounts(executor.budget_limit.unwrap_or(
            if executor.conflict || executor.omit_report {100} else {60}
        )),
        "finalChecks":["project"], "verificationPolicy":fixture_verification_policy(),
        "limits":executor.limits(&executor.repo).unwrap()});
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
    assert_eq!(
        *executor.dependency_diffs.lock().unwrap(),
        [json!({
            "node": "a",
            "base": executor.commit("base"),
            "commit": executor.commit("node-a"),
            "taint": TaintSource::Worker {
                task: final_state["execution"]["trials"][0]["attempt"]["taskId"].as_str().unwrap().into(),
            },
        })]
    );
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
    assert!(trials.iter().all(|trial| trial["reason"] == "no_report"));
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

#[test]
fn a_report_cannot_name_another_attempt_or_hide_an_out_of_scope_git_delta() {
    for fault in [
        Scripted {
            bad_report: true,
            ..Default::default()
        },
        Scripted {
            wrong_scope: true,
            ..Default::default()
        },
    ] {
        let directory = tempfile::tempdir().unwrap();
        let executor = Arc::new(Scripted {
            repo: repository(directory.path(), false),
            ..fault
        });
        let harness = open(directory.path(), &executor);
        seed(&harness, &executor);
        for _ in 0..12 {
            harness.sweep_missions().unwrap();
        }
        let state = harness.mission_state("mission-test").unwrap();
        assert_eq!(state["state"], "held");
        let attempt = &state["execution"]["trials"][0];
        let reason = attempt["reason"].as_str().unwrap();
        if executor.bad_report {
            assert!(reason.contains("another attempt"));
            assert!(executor.calls("freeze").is_empty());
        } else {
            assert!(reason.contains("outside the approved paths"));
            assert_eq!(executor.calls("freeze"), ["a"]);
            // The report claimed no paths; Git saw the real change.
            assert_eq!(attempt["untrusted_report"]["changedFiles"], json!([]));
        }
        assert!(executor.calls("verify").is_empty());
        assert_eq!(state["execution"]["candidate"], executor.commit("base"));
    }
}

fn verified(harness: &Harness, executor: &Scripted) {
    seed(harness, executor);
    for _ in 0..15 {
        harness.sweep_missions().unwrap();
    }
    assert_eq!(
        harness.mission_state("mission-test").unwrap()["state"],
        "verified"
    );
}

fn confirm(harness: &Harness, key: &str, digest: &Value) -> Result<Value, HarnessError> {
    let call: OperatorDecision = serde_json::from_value(json!({
        "operator":"fixture","revision":"fixture-revision","idempotencyKey":key,"action":"apply",
        "confirmation":digest
    }))
    .unwrap();
    harness.decide_mission("mission-test", call)
}

fn apply_intent(harness: &Harness, preview: &Value, key: &str) {
    let info = &preview["application"];
    let proof = &info["preview"];
    harness
        .record(
            "mission-test",
            None,
            "task.apply_intent",
            json!({
                "from":proof["head"],"to":proof["candidate"],"images":proof["images"],"protocol":1,
                "missionRevision":proof["revision"],"missionConfirmation":info["previewDigest"],
                "missionKey":key,
            }),
        )
        .unwrap();
}

#[test]
fn a_changed_worker_receipt_invalidates_a_preview_of_the_same_candidate() {
    let directory = tempfile::tempdir().unwrap();
    let executor = Arc::new(Scripted {
        repo: repository(directory.path(), false),
        ..Default::default()
    });
    let harness = open(directory.path(), &executor);
    verified(&harness, &executor);
    let preview = decide(&harness, "prepare_apply", "preview").unwrap();
    let digest = &preview["application"]["previewDigest"];
    let mut run = harness.mission_state("mission-test").unwrap()["execution"].clone();
    assert!(run["trials"][0]["proof"]["receipt"].is_string());
    run["trials"][0]["proof"]["receipt"] = json!("different-stop-receipt");
    harness
        .record("mission-test", None, "mission.execution", run)
        .unwrap();
    assert!(confirm(&harness, "apply", digest).is_err());
    assert!(!executor.repo.join("b.txt").exists());
    assert_eq!(
        std::fs::read_to_string(executor.repo.join("a.txt")).unwrap(),
        "base\n"
    );
    // A changed receipt cannot be approved by simply requesting a new preview.
    assert!(decide(&harness, "prepare_apply", "recheck").is_err());
}

#[test]
fn incomplete_worker_evidence_never_receives_an_application_preview() {
    let directory = tempfile::tempdir().unwrap();
    let executor = Arc::new(Scripted {
        repo: repository(directory.path(), false),
        ..Default::default()
    });
    let harness = open(directory.path(), &executor);
    verified(&harness, &executor);
    let original = harness.mission_state("mission-test").unwrap()["execution"].clone();
    for (key, pointer, value) in [
        ("lost-verification", "/trials/0/verification", Value::Null),
        ("lost-stop", "/trials/0/proof", Value::Null),
        ("wrong-domain", "/trials/0/proof/domain", json!("foreign")),
        (
            "changed-check",
            "/trials/0/verification/checks/0/passed",
            json!(false),
        ),
        ("lost-check", "/trials/0/verification/checks", json!([])),
        ("lost-review", "/trials/0/verification/review", Value::Null),
        (
            "rejected-final",
            "/integrated/b/finalReview/verdict",
            json!("fail"),
        ),
    ] {
        let mut run = original.clone();
        *run.pointer_mut(pointer).unwrap() = value;
        harness
            .record("mission-test", None, "mission.execution", run)
            .unwrap();
        assert!(decide(&harness, "prepare_apply", key).is_err(), "{key}");
    }
}

#[test]
fn application_requires_the_exact_candidate_and_unchanged_project_paths() {
    let directory = tempfile::tempdir().unwrap();
    let executor = Arc::new(Scripted {
        repo: repository(directory.path(), false),
        ..Default::default()
    });
    let harness = open(directory.path(), &executor);
    seed(&harness, &executor);
    assert!(decide(&harness, "prepare_apply", "too-soon").is_err());
    for _ in 0..15 {
        harness.sweep_missions().unwrap();
    }
    assert_eq!(
        harness.mission_state("mission-test").unwrap()["state"],
        "verified"
    );
    let turn =
        plan::run::coordinator_turn_file_lock(&harness.config.data_dir, "mission-test").unwrap();
    assert!(decide(&harness, "prepare_apply", "preview")
        .unwrap_err()
        .to_string()
        .contains("idle"));
    drop(turn);
    let preview = decide(&harness, "prepare_apply", "preview").unwrap();
    assert_eq!(
        preview["application"]["preview"]["candidate"],
        executor.commit("node-b")
    );
    assert_eq!(
        std::fs::read_to_string(executor.repo.join("a.txt")).unwrap(),
        "base\n"
    );
    assert!(!executor.repo.join("b.txt").exists());
    let digest = &preview["application"]["previewDigest"];
    assert!(confirm(&harness, "apply", &json!("a".repeat(64))).is_err());
    std::fs::write(executor.repo.join("a.txt"), "operator edit\n").unwrap();
    assert!(confirm(&harness, "apply", digest).is_err());
    assert_eq!(
        std::fs::read_to_string(executor.repo.join("a.txt")).unwrap(),
        "operator edit\n"
    );
    assert!(!executor.repo.join("b.txt").exists());
    std::fs::write(executor.repo.join("a.txt"), "base\n").unwrap();
    let applied = confirm(&harness, "apply", digest).unwrap();
    assert_eq!(applied["state"], "applied");
    assert_eq!(applied["application"]["to"], executor.commit("node-b"));
    assert_eq!(confirm(&harness, "apply", digest).unwrap(), applied);
    assert!(confirm(&harness, "another-apply", digest).is_err());
    assert_eq!(
        git(&executor.repo, &["rev-parse", "HEAD"]),
        executor.commit("base")
    );
    assert_eq!(
        std::fs::read_to_string(executor.repo.join("a.txt")).unwrap(),
        "one\n"
    );
    assert_eq!(
        std::fs::read_to_string(executor.repo.join("b.txt")).unwrap(),
        "two\n"
    );
}

#[test]
fn an_interrupted_apply_is_recovered_only_from_the_confirmed_images() {
    for completed in [false, true] {
        let directory = tempfile::tempdir().unwrap();
        let executor = Arc::new(Scripted {
            repo: repository(directory.path(), false),
            ..Default::default()
        });
        let harness = open(directory.path(), &executor);
        verified(&harness, &executor);
        let preview = decide(&harness, "prepare_apply", "preview").unwrap();
        let digest = &preview["application"]["previewDigest"];
        apply_intent(&harness, &preview, "retry");
        if completed {
            // Simulate process loss after the worktree write and before its receipt.
            orcharness_kernel_git::apply_changes(
                &executor.repo,
                &executor.commit("base"),
                &executor.commit("node-b"),
            )
            .unwrap();
        } else {
            // Neither the pinned before image nor the after image describes this path.
            std::fs::write(executor.repo.join("a.txt"), "unknown state\n").unwrap();
        }
        drop(harness);
        let harness = open(directory.path(), &executor);
        let result = confirm(&harness, "retry", digest);
        let state = harness.mission_state("mission-test").unwrap();
        if completed {
            let receipt = result.unwrap();
            assert_eq!(state["state"], "applied");
            assert_eq!(receipt["application"]["recovered"], true);
            assert_eq!(confirm(&harness, "retry", digest).unwrap(), receipt);
        } else {
            assert!(result.unwrap_err().to_string().contains("uncertain"));
            assert_eq!(state["state"], "application_uncertain");
            assert!(decide(&harness, "prepare_apply", "new-preview").is_err());
            assert!(decide(&harness, "cancel", "hide-uncertain-apply").is_err());
            assert!(decide(&harness, "pause", "pause-uncertain-apply").is_err());
            assert!(confirm(&harness, "new-key", digest).is_err());
            assert_eq!(
                std::fs::read_to_string(executor.repo.join("a.txt")).unwrap(),
                "unknown state\n"
            );
            assert!(!executor.repo.join("b.txt").exists());
        }
    }
}

#[test]
fn changing_the_target_head_invalidates_the_application_confirmation() {
    let directory = tempfile::tempdir().unwrap();
    let executor = Arc::new(Scripted {
        repo: repository(directory.path(), false),
        ..Default::default()
    });
    let harness = open(directory.path(), &executor);
    verified(&harness, &executor);
    let preview = decide(&harness, "prepare_apply", "preview").unwrap();
    std::fs::write(executor.repo.join("local.txt"), "new head\n").unwrap();
    git(&executor.repo, &["add", "local.txt"]);
    git(&executor.repo, &["commit", "-qm", "advance project head"]);
    let digest = &preview["application"]["previewDigest"];
    assert!(confirm(&harness, "apply", digest)
        .unwrap_err()
        .to_string()
        .contains("HEAD changed"));
    assert_eq!(
        std::fs::read_to_string(executor.repo.join("a.txt")).unwrap(),
        "base\n"
    );
    assert!(!executor.repo.join("b.txt").exists());
}

#[test]
fn the_operator_can_compare_both_texts_before_deciding_on_a_new_revision() {
    let directory = tempfile::tempdir().unwrap();
    let executor = Arc::new(Scripted {
        repo: repository(directory.path(), false),
        ..Default::default()
    });
    let harness = open(directory.path(), &executor);
    for (number, revision, previous, title, prompt, note) in [
        (1, "first", None, "A", "Create a green label", "First note"),
        (
            2,
            "second",
            Some("first"),
            "A review",
            "Create a neutral label",
            "New note",
        ),
    ] {
        harness
            .record(
                "draft-scope",
                Some(1),
                "mission.revision_proposed",
                json!({
                    "number":number,"previous":previous,"revision":revision,
                    "plan":{"note":note, "tasks":[{"id":"a","title":title,"prompt":prompt}]}
                }),
            )
            .unwrap();
    }
    let view = harness.mission_state("draft-scope").unwrap();
    assert_eq!(view["state"], "awaiting_approval");
    assert_eq!(
        view["changes"]["tasks"]["a"]["before"]["prompt"],
        "Create a green label"
    );
    assert_eq!(
        view["changes"]["tasks"]["a"]["after"]["prompt"],
        "Create a neutral label"
    );
    assert_eq!(
        view["changes"]["fields"]["note"],
        json!({"before":"First note","after":"New note"})
    );
    let stale: OperatorDecision = serde_json::from_value(json!({
        "operator":"fixture","revision":"first","idempotencyKey":"old","action":"approve"
    }))
    .unwrap();
    assert!(harness
        .decide_mission("draft-scope", stale)
        .unwrap_err()
        .to_string()
        .contains("stale"));
    assert!(executor.calls("launch").is_empty());
}

fn start_scripted_task(harness: &Harness, executor: &Scripted, id: &str) -> Task {
    start_bound_task(harness, executor, id, None)
}

fn start_bound_task(
    harness: &Harness,
    executor: &Scripted,
    id: &str,
    system: Option<crate::harness::systems::BoundSystem>,
) -> Task {
    // The Worktree and task setup are real. This fixture has no Python process.
    let (path, scratch) = harness.worktree_slot(&executor.repo, id).unwrap();
    let worktree = orcharness_kernel_git::Worktree::create_at(
        &executor.repo,
        &path,
        id,
        &executor.commit("base"),
        None,
    )
    .unwrap();
    let python = crate::harness::KernelPython {
        path: harness.config.data_dir.join("unused-fixture-python"),
        source: crate::harness::PythonSource::Configured,
        version: None,
        env: None,
    };
    let mut start = crate::harness::task::Start::new(PermissionMode::Auto, Default::default());
    start.system = system;
    harness
        .start_task(worktree, scratch, id, python, None, start, ("", Vec::new()))
        .unwrap()
}

#[path = "admission_tests.rs"]
mod admission_tests;
#[path = "lifecycle_tests.rs"]
mod lifecycle_tests;
#[path = "report_tests.rs"]
mod report_tests;

#[test]
fn the_coordinator_uses_the_same_ledger_before_the_engine_starts() {
    let directory = tempfile::tempdir().unwrap();
    let executor = Arc::new(Scripted {
        repo: repository(directory.path(), false),
        coordinator_usage_ready: AtomicBool::new(true),
        ..Default::default()
    });
    let harness = open(&directory.path().join("harness-data"), &executor);
    let mut task = start_scripted_task(&harness, &executor, "mission-test");
    draft(&harness, &executor);
    // Approval shares the owner turn lock even before there is an execution record.
    let mut engine = ScriptedEngine::new(vec![EngineStep::Say {
        text: "done".into(),
    }]);
    let guard = harness
        .begin_mission_coordinator(&task.id, 1, &mut engine)
        .unwrap();
    assert!(decide(&harness, "approve", "fixture")
        .unwrap_err()
        .to_string()
        .contains("idle"));
    drop(guard);
    assert_eq!(
        decide(&harness, "approve", "fixture").unwrap()["approved"],
        true
    );

    harness.sweep_missions().unwrap();
    let refusal = harness
        .run_turn(&mut task, "review", &mut engine)
        .unwrap_err();
    assert!(refusal.to_string().contains("insufficient mission budget"));
    assert!(executor.coordinator_bindings.lock().unwrap().is_empty());
    assert!(harness
        .journal
        .task_kinds(&[&task.id], &["turn.started"])
        .unwrap()
        .is_empty());

    for _ in 0..12 {
        harness.sweep_missions().unwrap();
    }
    let before = harness.mission_state(&task.id).unwrap();
    assert_eq!(before["state"], "verified");
    harness.run_turn(&mut task, "review", &mut engine).unwrap();
    let after = harness.mission_state(&task.id).unwrap();
    assert_eq!(after["execution"]["ledger"]["spent"], json!(amounts(35)));
    assert_eq!(after["execution"]["ledger"]["policy"]["mode"], "strict");
    assert_eq!(after["execution"]["coordinator"], Value::Null);
    assert_eq!(executor.coordinator_bindings.lock().unwrap().len(), 1);
    let wakes = harness
        .journal
        .task_kinds(&[&task.id], &["mission.coordinator_turn_finished"])
        .unwrap();
    assert_eq!(wakes.len(), 1);
    assert_eq!(wakes[0].turn, Some(task.turn));
}

#[test]
fn a_restarted_coordinator_keeps_unknown_usage_until_the_same_receipt_can_be_reconciled() {
    let directory = tempfile::tempdir().unwrap();
    let executor = Arc::new(Scripted {
        repo: repository(directory.path(), false),
        ..Default::default()
    });
    let harness = open(directory.path(), &executor);
    seed(&harness, &executor);
    let mut engine = ScriptedEngine::new(vec![]);
    let guard = harness
        .begin_mission_coordinator("mission-test", 2, &mut engine)
        .unwrap();
    // Simulate process loss after binding without an opportunity to finalize.
    drop(guard);
    drop(harness);

    let restarted = open(directory.path(), &executor);
    for _ in 0..2 {
        restarted.sweep_missions().unwrap();
    }
    let pending = restarted.mission_state("mission-test").unwrap();
    assert_eq!(pending["state"], "running");
    assert!(pending["execution"]["coordinatorHold"]
        .as_str()
        .unwrap()
        .contains("unknown"));
    assert!(executor.calls("launch").is_empty());
    assert_eq!(
        pending["execution"]["ledger"]["reservations"]
            .as_object()
            .unwrap()
            .len(),
        1
    );

    executor
        .coordinator_usage_ready
        .store(true, Ordering::Release);
    restarted.sweep_missions().unwrap();
    restarted.sweep_missions().unwrap();
    let after = restarted.mission_state("mission-test").unwrap();
    assert_eq!(after["execution"]["ledger"]["spent"], json!(amounts(5)));
    assert_eq!(after["execution"]["coordinator"], Value::Null);
    assert_eq!(executor.calls("launch"), ["a"]);
    assert_eq!(executor.coordinator_bindings.lock().unwrap().len(), 1);
}

#[test]
fn losing_the_worker_launch_acknowledgement_replays_observation_without_relaunching() {
    let directory = tempfile::tempdir().unwrap();
    let executor = Arc::new(Scripted {
        repo: repository(directory.path(), false),
        launch_reply_lost: true,
        ..Default::default()
    });
    let harness = open(directory.path(), &executor);
    seed(&harness, &executor);
    harness.sweep_missions().unwrap();
    assert_eq!(executor.calls("launch"), ["a"]);
    drop(harness);

    let restarted = open(directory.path(), &executor);
    for _ in 0..12 {
        restarted.sweep_missions().unwrap();
    }
    let final_state = restarted.mission_state("mission-test").unwrap();
    assert_eq!(final_state["state"], "verified");
    assert_eq!(executor.calls("launch"), ["a", "b"]);
    assert_eq!(executor.calls("stage"), ["a", "b"]);
}

#[test]
fn the_operator_raises_a_budget_in_a_new_revision_and_resumes_explicitly() {
    let directory = tempfile::tempdir().unwrap();
    let executor = Arc::new(Scripted {
        repo: repository(directory.path(), false),
        budget_limit: Some(50),
        ..Default::default()
    });
    let harness = open(directory.path(), &executor);
    seed(&harness, &executor);
    for _ in 0..8 {
        harness.sweep_missions().unwrap();
    }
    let before = harness.mission_state("mission-test").unwrap();
    assert_eq!(before["state"], "budget_held");
    assert_eq!(before["execution"]["ledger"]["spent"], json!(amounts(15)));
    assert_eq!(executor.calls("launch"), ["a"]);

    let revise = |harness: &Harness, limit: u64| {
        let call = serde_json::from_value(json!({
            "operator":"fixture","revision":"fixture-revision","idempotencyKey":"raise",
            "action":"revise_budget","budget":amounts(limit)
        }))
        .unwrap();
        harness.decide_mission("mission-test", call)
    };
    assert!(revise(&harness, 40)
        .unwrap_err()
        .to_string()
        .contains("only raise"));
    let raised = revise(&harness, 100).unwrap();
    let revision = raised["updatedRevision"]["revision"].clone();
    assert_ne!(revision, "fixture-revision");
    drop(harness);

    let restarted = open(directory.path(), &executor);
    assert_eq!(revise(&restarted, 100).unwrap(), raised);
    assert!(revise(&restarted, 120).is_err());
    restarted.sweep_missions().unwrap();
    let paused = restarted.mission_state("mission-test").unwrap();
    assert_eq!(paused["state"], "paused");
    assert_eq!(paused["revision"], revision);
    assert_eq!(paused["plan"]["budget"], json!(amounts(100)));
    assert_eq!(
        paused["changes"]["fields"]["budget"]["before"],
        json!(amounts(50))
    );
    assert_eq!(paused["execution"]["ledger"]["spent"], json!(amounts(15)));
    assert_eq!(
        paused["execution"]["candidate"],
        before["execution"]["candidate"]
    );
    assert_eq!(
        paused["execution"]["integrated"],
        before["execution"]["integrated"]
    );
    assert_eq!(executor.calls("launch"), ["a"]);

    assert!(decide(&restarted, "resume", "old").is_err());
    let resume = serde_json::from_value(json!({
        "operator":"fixture","revision":revision,"idempotencyKey":"resume-new","action":"resume",
    }))
    .unwrap();
    restarted.decide_mission("mission-test", resume).unwrap();
    restarted.sweep_missions().unwrap();
    assert_eq!(executor.calls("launch"), ["a", "b"]);
    let next = restarted.mission_state("mission-test").unwrap();
    assert_eq!(
        next["execution"]["trials"][1]["attempt"]["revision"],
        revision
    );
}

#[test]
fn an_answer_is_reconciled_once_on_either_side_of_a_dispatch_interruption() {
    for delivered in [false, true] {
        let directory = tempfile::tempdir().unwrap();
        let executor = Arc::new(Scripted {
            repo: repository(directory.path(), false),
            ask: true,
            answer_interruption: Mutex::new(Some(delivered)),
            ..Default::default()
        });
        let harness = open(directory.path(), &executor);
        seed(&harness, &executor);
        harness.sweep_missions().unwrap();
        harness.sweep_missions().unwrap();
        let state = harness.mission_state("mission-test").unwrap();
        let id = &state["execution"]["trials"][0]["phase"]["question"]["id"];
        let call = serde_json::from_value(json!({
            "operator":"fixture","revision":"fixture-revision","idempotencyKey":"answer","action":"answer",
            "questionId":id,"answer":"Use a neutral label",
        })).unwrap();
        harness.decide_mission("mission-test", call).unwrap();
        harness.sweep_missions().unwrap();
        assert_eq!(executor.calls("answer").len(), usize::from(delivered));
        drop(harness);

        let restarted = open(directory.path(), &executor);
        restarted.sweep_missions().unwrap();
        assert_eq!(executor.calls("answer"), ["a"]);
        for _ in 0..15 {
            restarted.sweep_missions().unwrap();
        }
        let state = restarted.mission_state("mission-test").unwrap();
        assert_eq!(state["state"], "verified");
        assert_eq!(state["execution"]["trials"][0]["questions"], 1);
        assert_eq!(executor.calls("launch"), ["a", "b"]);
    }
}

#[test]
fn a_concurrent_operator_control_waits_for_the_journaled_launch() {
    for (action, terminal) in [
        ("pause", "paused"),
        ("stop", "stopped"),
        ("cancel", "cancelled"),
    ] {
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
        let harness = open(directory.path(), &executor);
        seed(&harness, &executor);
        std::thread::scope(|scope| {
            let launch = scope.spawn(|| harness.sweep_missions());
            entered
                .recv_timeout(std::time::Duration::from_secs(5))
                .unwrap();
            let state = harness.mission_state("mission-test").unwrap();
            assert_eq!(state["execution"]["trials"][0]["phase"], "launched");
            let (attempting_sender, attempting) = std::sync::mpsc::sync_channel(0);
            let harness_ref = &harness;
            let decision = scope.spawn(move || {
                attempting_sender.send(()).unwrap();
                decide(harness_ref, action, "racing-control")
            });
            attempting
                .recv_timeout(std::time::Duration::from_secs(5))
                .unwrap();
            release.send(()).unwrap();
            launch.join().unwrap().unwrap();
            assert_eq!(
                decision.join().unwrap().unwrap()["execution"]["generation"],
                2
            );
        });
        harness.sweep_missions().unwrap();
        assert_eq!(
            harness.mission_state("mission-test").unwrap()["state"],
            terminal
        );
        assert_eq!(executor.calls("launch"), ["a"]);
        if action != "pause" {
            assert_eq!(executor.calls("stop"), ["a"]);
        }
    }
}

#[test]
fn a_crash_after_freezing_keeps_the_stop_receipt_and_reconciles_the_same_checkpoint() {
    let directory = tempfile::tempdir().unwrap();
    let executor = Arc::new(Scripted {
        repo: repository(directory.path(), false),
        freeze_interruption: AtomicBool::new(true),
        ..Default::default()
    });
    let harness = open(directory.path(), &executor);
    seed(&harness, &executor);
    for _ in 0..3 {
        harness.sweep_missions().unwrap();
    }
    let stopped = harness.mission_state("mission-test").unwrap();
    assert_eq!(
        stopped["execution"]["trials"][0]["proof"]["receipt"],
        "stop-a"
    );
    assert!(stopped["execution"]["trials"][0]["checkpoint"].is_null());
    let crash = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        harness.sweep_missions().unwrap();
    }));
    assert!(crash.is_err());
    assert_eq!(executor.calls("freeze_effect"), ["a"]);
    drop(harness);

    let restarted = open(directory.path(), &executor);
    for _ in 0..12 {
        restarted.sweep_missions().unwrap();
    }
    let state = restarted.mission_state("mission-test").unwrap();
    assert_eq!(state["state"], "verified");
    assert_eq!(
        state["execution"]["trials"][0]["checkpoint"]["commit"],
        executor.commit("node-a")
    );
    assert_eq!(executor.calls("stop"), ["a", "b"]);
    assert_eq!(executor.calls("freeze"), ["a", "a", "b"]);
    assert_eq!(executor.calls("freeze_effect"), ["a", "b"]);
    assert_eq!(executor.calls("launch"), ["a", "b"]);
}

#[test]
fn losing_the_active_clock_blocks_an_answer_and_holds_unknown_usage() {
    let directory = tempfile::tempdir().unwrap();
    let executor = Arc::new(Scripted {
        repo: repository(directory.path(), false),
        ask: true,
        activity_ms: AtomicU64::new(1_000),
        no_usage: true,
        ..Default::default()
    });
    let harness = open(directory.path(), &executor);
    seed(&harness, &executor);
    harness.sweep_missions().unwrap();
    harness.sweep_missions().unwrap();
    let view = harness.mission_state("mission-test").unwrap();
    let question = &view["execution"]["trials"][0]["phase"]["question"]["id"];
    assert!(question.is_string());
    executor.clock_unavailable.store(true, Ordering::Release);
    let answer = serde_json::from_value(json!({
        "operator":"fixture","revision":"fixture-revision","idempotencyKey":"unknown","action":"answer",
        "questionId":question,"answer":"Use a neutral label",
    })).unwrap();
    assert!(harness.decide_mission("mission-test", answer).is_err());
    harness.sweep_ready_missions().unwrap();
    let view = harness.mission_state("mission-test").unwrap();
    assert_eq!(view["state"], "held");
    let trial = &view["execution"]["trials"][0];
    assert_eq!(trial["active_ms"], 1_000);
    assert_eq!(trial["proof"]["receipt"], "stop-a");
    assert_eq!(
        view["execution"]["ledger"]["reservations"]
            .as_object()
            .unwrap()
            .len(),
        1
    );
    assert!(executor.calls("answer").is_empty());
    assert_eq!(executor.calls("launch"), ["a"]);
}

#[test]
fn active_time_survives_reopen_and_expires_a_question_even_while_paused() {
    let directory = tempfile::tempdir().unwrap();
    let executor = Arc::new(Scripted {
        repo: repository(directory.path(), false),
        ask: true,
        activity_ms: AtomicU64::new(20_000),
        ..Default::default()
    });
    let harness = open(directory.path(), &executor);
    seed(&harness, &executor);
    harness.sweep_missions().unwrap();
    harness.sweep_missions().unwrap();
    decide(&harness, "pause", "pause").unwrap();
    let before = harness.mission_state("mission-test").unwrap();
    let trial = &before["execution"]["trials"][0];
    let question = &trial["phase"]["question"]["id"];
    assert_eq!(trial["active_ms"], 20_000);
    assert!(trial["activity_observed_at_ms"].as_i64().unwrap() > 0);
    drop(harness);

    let restarted = open(directory.path(), &executor);
    for _ in 0..2 {
        restarted.sweep_missions().unwrap();
    }
    let idle = restarted.mission_state("mission-test").unwrap();
    assert_eq!(idle["execution"]["trials"][0]["active_ms"], 20_000);
    assert_eq!(
        idle["execution"]["trials"][0]["phase"]["question"]["id"],
        *question
    );
    executor.activity_ms.store(40_000, Ordering::Release);
    let answer: OperatorDecision = serde_json::from_value(json!({
        "operator":"fixture","revision":"fixture-revision","idempotencyKey":"expired","action":"answer",
        "questionId":question,"answer":"Use a neutral label",
    })).unwrap();
    assert!(restarted
        .decide_mission("mission-test", answer)
        .unwrap_err()
        .to_string()
        .contains("no longer"));
    restarted.sweep_missions().unwrap();
    let expired = restarted.mission_state("mission-test").unwrap();
    assert_eq!(expired["state"], "paused");
    assert_eq!(expired["execution"]["trials"][0]["reason"], "timeout");
    assert_eq!(
        expired["execution"]["trials"][0]["proof"]["receipt"],
        "stop-a"
    );
    assert_eq!(expired["execution"]["ledger"]["spent"]["activeSeconds"], 40);
    assert!(executor.calls("answer").is_empty());
}

#[test]
fn overtime_cleanup_retains_the_original_grace_deadline_across_reopen() {
    let directory = tempfile::tempdir().unwrap();
    let executor = Arc::new(Scripted {
        repo: repository(directory.path(), false),
        budget_limit: Some(100),
        coordinator_cost: 101,
        grace_pending: true,
        ..Default::default()
    });
    let harness = open(directory.path(), &executor);
    seed(&harness, &executor);
    harness.sweep_missions().unwrap();
    let mut engine = ScriptedEngine::new(vec![]);
    let guard = harness
        .begin_mission_coordinator("mission-test", 2, &mut engine)
        .unwrap();
    drop(guard);
    executor
        .coordinator_usage_ready
        .store(true, Ordering::Release);

    let before = now_ms();
    harness.sweep_missions().unwrap();
    let state = harness.mission_state("mission-test").unwrap();
    let deadline = state["execution"]["budgetStopDeadlineMs"].as_i64().unwrap();
    assert!(deadline >= before + 60_000 && deadline <= now_ms() + 60_000);
    assert_eq!(state["state"], "budget_held");
    assert!(state["execution"]["trials"][0]["proof"].is_null());
    assert_eq!(executor.calls("launch"), ["a"]);
    assert!(executor.calls("stop").is_empty());
    drop(harness);

    let restarted = open(directory.path(), &executor);
    restarted.sweep_missions().unwrap();
    assert_eq!(
        *executor.grace_deadlines.lock().unwrap(),
        [deadline, deadline]
    );
    let mut run: execution::Run = serde_json::from_value(
        restarted.mission_state("mission-test").unwrap()["execution"].clone(),
    )
    .unwrap();
    restarted
        .stop_budget_mission("mission-test", &mut run, executor.as_ref(), deadline)
        .unwrap();
    let forced = restarted.mission_state("mission-test").unwrap();
    assert_eq!(
        forced["execution"]["trials"][0]["proof"]["receipt"],
        "stop-a"
    );
    assert_eq!(
        forced["execution"]["ledger"]["reservations"]
            .as_object()
            .unwrap()
            .len(),
        0
    );
    assert!(restarted
        .begin_mission_coordinator("mission-test", 3, &mut engine)
        .is_err());
    restarted.sweep_missions().unwrap();
    assert_eq!(executor.calls("launch"), ["a"]);
    assert_eq!(executor.calls("stop"), ["a"]);
}

#[test]
fn losing_the_certified_executor_clears_the_available_status_after_reopen() {
    let directory = tempfile::tempdir().unwrap();
    let executor = Arc::new(Scripted {
        repo: repository(directory.path(), false),
        ..Default::default()
    });
    let harness = open(directory.path(), &executor);
    seed(&harness, &executor);
    assert_eq!(
        harness.mission_state("mission-test").unwrap()["executionAvailable"],
        true
    );
    drop(harness);

    let mut config = HarnessConfig::new(directory.path());
    config.flags = crate::flags::Flags::load(directory.path(), Some("missions"), &[]).unwrap();
    let offline = Harness::open(
        config,
        Arc::new(StaticApprover(Decision::Allow)),
        Arc::new(NullSink),
    )
    .unwrap();
    let state = offline.mission_state("mission-test").unwrap();
    assert_eq!(state["executionAvailable"], false);
    assert_eq!(state["reason"], STOP_UNAVAILABLE);
    offline.sweep_missions().unwrap();
    assert!(executor.calls("launch").is_empty());
}

#[test]
fn assigned_worker_keeps_its_worktree_locked_and_never_advertises_stdio() {
    use orcharness_kernel_mcp::{ServerSpec, TransportKind};

    let directory = tempfile::tempdir().unwrap();
    let data = directory.path().join("harness-data");
    let executor = Arc::new(Scripted {
        repo: repository(directory.path(), false),
        ..Default::default()
    });
    let local = ServerSpec::stdio("local", vec!["unused-fixture-process".into()]).unwrap();
    let remote = ServerSpec::remote(
        "remote",
        TransportKind::StreamableHttp,
        "https://example.invalid",
    )
    .unwrap();
    let mut config = HarnessConfig::new(&data);
    config.flags = crate::flags::Flags::load(&data, Some("missions"), &[]).unwrap();
    config.mission_executor = Some(executor.clone());
    config.declared_mcp = true;
    config.mcp_servers = vec![local.clone(), remote];
    let harness = Harness::open(
        config,
        Arc::new(StaticApprover(Decision::Deny {
            reason: "fixture denies tools".into(),
        })),
        Arc::new(NullSink),
    )
    .unwrap();
    seed(&harness, &executor);
    harness.sweep_missions().unwrap();
    let state = harness.mission_state("mission-test").unwrap();
    let id = state["execution"]["trials"][0]["attempt"]["taskId"]
        .as_str()
        .unwrap();
    assert!(harness.guard_mission_worker_mutation(id, false).is_err());

    let mut worker = start_scripted_task(&harness, &executor, id);
    assert!(harness
        .guard_mission_checkout(id, &worker.worktree, PermissionMode::Full)
        .is_err());
    let names = |task: &Task| {
        task.mcp
            .as_ref()
            .unwrap()
            .servers()
            .iter()
            .map(|s| s.name.clone())
            .collect::<Vec<_>>()
    };
    assert_eq!(names(&worker), ["remote"]);
    std::fs::write(
        data.join("mcp.json"),
        r#"{"mcp":{"servers":{"project-local":{"type":"local","command":["unused-fixture"]}}}}"#,
    )
    .unwrap();
    harness.refresh_mcp(&mut worker).unwrap();
    assert_eq!(names(&worker), ["remote"]);
    harness.add_task_mcp(&mut worker, vec![local]).unwrap();
    assert_eq!(names(&worker), ["remote"]);
    let messages = harness
        .journal
        .task_kinds(&[id], &["task.created", "mcp.servers"])
        .unwrap();
    assert!(messages.iter().any(|e| e.payload["mcpServers"]
        .as_array()
        .is_some_and(|s| s.len() == 1)));
    assert!(messages
        .iter()
        .any(|e| e.payload["skipped"].as_array().is_some_and(|skipped| {
            skipped.iter().any(|s| {
                s["name"] == "project-local"
                    && s["reason"] == "stdio is unavailable to mission workers"
            })
        })));

    decide(&harness, "cancel", "cancel").unwrap();
    assert!(harness.guard_mission_worker_mutation(id, false).is_ok());
    assert!(harness.task_bars_stdio(id).unwrap());
}

/// A data directory reached through a link (`/var` on macOS, a linked home) keeps the
/// spelling it was given while a worker's checkout is resolved: the worker still starts in
/// its pinned slot, and a checkout anywhere else is still refused.
#[cfg(unix)]
#[test]
fn a_worker_starts_in_its_pinned_slot_under_a_linked_data_directory() {
    let directory = tempfile::tempdir().unwrap();
    let root = orcharness_kernel_platform::canonicalize(directory.path()).unwrap();
    std::fs::create_dir(root.join("real")).unwrap();
    std::os::unix::fs::symlink(root.join("real"), root.join("linked")).unwrap();
    let executor = Arc::new(Scripted {
        repo: repository(&root, false),
        ..Default::default()
    });
    let harness = open(&root.join("linked/harness-data"), &executor);
    seed(&harness, &executor);
    harness.sweep_missions().unwrap();
    let state = harness.mission_state("mission-test").unwrap();
    let id = state["execution"]["trials"][0]["attempt"]["taskId"]
        .as_str()
        .unwrap();

    let worker = start_scripted_task(&harness, &executor, id);
    let slot = root.join("real/harness-data/worktrees").join(id);
    assert_eq!(worker.worktree.path, slot);
    harness
        .guard_mission_checkout(id, &worker.worktree, PermissionMode::Auto)
        .unwrap();
    let mut elsewhere = worker.worktree.clone();
    elsewhere.path = root.join("real/elsewhere").join(id);
    assert!(harness
        .guard_mission_checkout(id, &elsewhere, PermissionMode::Auto)
        .is_err());
}

#[test]
fn numeric_path_segments_are_exact_git_paths_in_the_frozen_delta() {
    let directory = tempfile::tempdir().unwrap();
    let repo = repository(directory.path(), false);
    std::fs::create_dir(repo.join("17")).unwrap();
    std::fs::write(repo.join("17/08"), "payload\n").unwrap();
    git(&repo, &["add", "17/08"]);
    git(&repo, &["commit", "-qm", "Numeric path"]);
    let base = git(&repo, &["rev-parse", "HEAD"]);
    git(&repo, &["mv", "17/08", "17/009"]);
    git(&repo, &["commit", "-qm", "Numeric rename"]);
    let head = git(&repo, &["rev-parse", "HEAD"]);
    let mut checkpoint = MissionCheckpoint {
        base: base.clone(),
        commit: head,
        changed_paths: vec![],
    };
    execution::complete_paths(&mut checkpoint, &repo).unwrap();
    assert_eq!(checkpoint.changed_paths, ["17/009", "17/08"]);
    assert!(checkpoint.validate(&base, Some(&["17".into()])).is_ok());
    assert!(checkpoint
        .validate(&base, Some(&["17/009".into()]))
        .is_err());
}

#[test]
fn losing_a_previously_certified_combination_seals_admission_before_launch() {
    let directory = tempfile::tempdir().unwrap();
    let executor = Arc::new(Scripted {
        repo: repository(directory.path(), false),
        ..Default::default()
    });
    let harness = open(directory.path(), &executor);
    seed(&harness, &executor);
    executor.capability_lost.store(true, Ordering::Release);
    let status = harness.mission_state("mission-test").unwrap();
    assert_eq!(status["executionAvailable"], false);
    assert_eq!(status["reason"], "scripted scope is no longer available");
    harness.sweep_missions().unwrap();
    let held = harness.mission_state("mission-test").unwrap();
    assert_eq!(held["state"], "executor_unavailable");
    assert_eq!(held["executionAvailable"], false);
    assert!(executor.calls("launch").is_empty());
}

fn revisions_fixture(executor: &Scripted, dependent: bool) -> Value {
    let a = json!({
        "id":"a","title":"A","prompt":"Change the first file","done_when":"first change verified",
        "checks":["syntax"],"touches":["a.txt"],
    });
    let mut b = json!({
        "id":"b","title":"B","prompt":"Change the second file","done_when":"second change verified",
        "checks":["syntax"],"touches":["b.txt"],
    });
    if dependent {
        b["after"] = json!(["a"]);
    }
    json!({
        "deadline_secs":600,"budget":amounts(executor.budget_limit.unwrap_or(100)),
        "final_checks":["project"],"tasks":[a,b],
    })
}

fn propose_fixture(harness: &Harness, task: &Task, proposal: &Value) -> Value {
    harness
        .propose_mission(task, 1, "plan", proposal)
        .unwrap_or_else(|_| panic!("proposal refused"));
    let view = harness.mission_state(&task.id).unwrap();
    view.get("pendingRevision").cloned().unwrap_or(view)
}

fn revision_decision(
    harness: &Harness,
    revision: &Value,
    action: &str,
    key: &str,
) -> Result<Value, HarnessError> {
    let call = serde_json::from_value(json!({
        "operator":"fixture","revision":revision,"idempotencyKey":key,"action":action,
    }))
    .unwrap();
    harness.decide_mission("mission-test", call)
}

#[test]
fn structural_revision_stops_invalidated_work_before_restarting_and_rejects_the_old_question() {
    let directory = tempfile::tempdir().unwrap();
    let data = directory.path().join("harness-data");
    let executor = Arc::new(Scripted {
        repo: repository(directory.path(), false),
        ask: true,
        bad_stop: true,
        ..Default::default()
    });
    let harness = open(&data, &executor);
    let task = start_scripted_task(&harness, &executor, "mission-test");
    let mut proposal = revisions_fixture(&executor, true);
    let initial = propose_fixture(&harness, &task, &proposal)["revision"].clone();
    assert_eq!(
        revision_decision(&harness, &initial, "approve", "initial").unwrap()["approved"],
        true
    );
    harness.sweep_missions().unwrap();
    harness.sweep_missions().unwrap();
    let view = harness.mission_state("mission-test").unwrap();
    let question = view["execution"]["trials"][0]["phase"]["question"]["id"].clone();
    assert!(question.is_string());

    proposal["tasks"][0]["prompt"] = json!("Use a revised specification for the first file.");
    let pending = propose_fixture(&harness, &task, &proposal);
    assert_eq!(
        pending["changes"]["tasks"]["a"]["before"]["prompt"],
        "Change the first file"
    );
    assert_eq!(pending["invalidatedNodes"], json!(["a", "b"]));
    assert_eq!(
        harness.mission_state("mission-test").unwrap()["revision"],
        initial
    );
    assert!(revision_decision(&harness, &initial, "approve", "stale").is_err());
    let revision = &pending["revision"];
    let receipt = revision_decision(&harness, revision, "approve", "replan").unwrap();
    assert_eq!(receipt["state"], "replanning");
    for _ in 0..2 {
        harness.sweep_missions().unwrap();
    }
    assert_eq!(executor.calls("launch"), ["a"]);
    assert_eq!(
        harness.mission_state("mission-test").unwrap()["state"],
        "replanning"
    );
    assert!(revision_decision(&harness, revision, "resume", "early").is_err());
    drop(task);
    drop(harness);

    let recovered_backend = Arc::new(Scripted {
        repo: executor.repo.clone(),
        ask: true,
        ..Default::default()
    });
    let restarted = open(&data, &recovered_backend);
    assert_eq!(
        revision_decision(&restarted, revision, "approve", "replan").unwrap(),
        receipt
    );
    restarted.sweep_missions().unwrap();
    let stopped = restarted.mission_state("mission-test").unwrap();
    assert_eq!(stopped["state"], "paused");
    assert_eq!(stopped["execution"]["trials"][0]["reason"], "revised");
    assert_eq!(recovered_backend.calls("stop"), ["a"]);
    assert!(recovered_backend.calls("launch").is_empty());
    let answer = serde_json::from_value(json!({
        "operator":"fixture","revision":revision,"idempotencyKey":"expired","action":"answer",
        "questionId":question,"answer":"Use a neutral label",
    }))
    .unwrap();
    assert!(restarted.decide_mission("mission-test", answer).is_err());
    revision_decision(&restarted, revision, "resume", "resume-current").unwrap();
    restarted.sweep_missions().unwrap();
    restarted.sweep_missions().unwrap();
    let resumed = restarted.mission_state("mission-test").unwrap();
    assert_eq!(recovered_backend.calls("launch"), ["a"]);
    assert_eq!(
        resumed["execution"]["trials"][1]["attempt"]["revision"],
        *revision
    );
    assert_ne!(
        resumed["execution"]["trials"][1]["phase"]["question"]["id"],
        question
    );
}

#[test]
fn withdrawing_one_independent_node_rechecks_the_retained_delta_without_relaunch_or_its_removed_files(
) {
    let directory = tempfile::tempdir().unwrap();
    let data = directory.path().join("harness-data");
    let executor = Arc::new(Scripted {
        repo: repository(directory.path(), false),
        budget_limit: Some(75),
        restage_git_tree: true,
        ..Default::default()
    });
    let harness = open(&data, &executor);
    let task = start_scripted_task(&harness, &executor, "mission-test");
    let mut proposal = revisions_fixture(&executor, false);
    let initial = propose_fixture(&harness, &task, &proposal)["revision"].clone();
    revision_decision(&harness, &initial, "approve", "initial").unwrap();
    for _ in 0..15 {
        harness.sweep_missions().unwrap();
    }
    assert_eq!(
        harness.mission_state("mission-test").unwrap()["state"],
        "verified"
    );
    proposal["tasks"].as_array_mut().unwrap().remove(0);
    let revision = propose_fixture(&harness, &task, &proposal)["revision"].clone();
    revision_decision(&harness, &revision, "approve", "remove-a").unwrap();
    harness.sweep_missions().unwrap();
    let paused = harness.mission_state("mission-test").unwrap();
    assert_eq!(paused["execution"]["retained"], json!(["b"]));
    assert_eq!(paused["execution"]["trials"][0]["reason"], "cancelled");
    revision_decision(&harness, &revision, "resume", "resume-current").unwrap();
    for _ in 0..3 {
        harness.sweep_missions().unwrap();
    }
    let completed = harness.mission_state("mission-test").unwrap();
    assert_eq!(completed["state"], "verified");
    let candidate = completed["execution"]["candidate"].as_str().unwrap();
    assert_eq!(
        git(&executor.repo, &["show", &format!("{candidate}:a.txt")]),
        "base"
    );
    assert_eq!(
        git(&executor.repo, &["show", &format!("{candidate}:b.txt")]),
        "two"
    );
    assert_eq!(
        completed["execution"]["integrated"]["b"]["finalReview"]["revision"],
        revision
    );
    assert_eq!(
        completed["execution"]["ledger"]["spent"],
        json!(amounts(45))
    );
    assert_eq!(executor.calls("launch"), ["a", "b"]);
    assert_eq!(executor.calls("stage"), ["a", "b", "b"]);
}

#[test]
fn rejecting_a_structural_draft_does_not_consume_its_successor_or_change_active_authority() {
    let directory = tempfile::tempdir().unwrap();
    let data = directory.path().join("harness-data");
    let executor = Arc::new(Scripted {
        repo: repository(directory.path(), false),
        ..Default::default()
    });
    let harness = open(&data, &executor);
    let task = start_scripted_task(&harness, &executor, "mission-test");
    let mut proposal = revisions_fixture(&executor, true);
    let initial = propose_fixture(&harness, &task, &proposal)["revision"].clone();
    revision_decision(&harness, &initial, "approve", "initial").unwrap();
    proposal["note"] = json!("Requested changes require separate operator authority.");
    let rejected = propose_fixture(&harness, &task, &proposal)["revision"].clone();
    let receipt = revision_decision(&harness, &rejected, "reject", "reject").unwrap();
    let pending = propose_fixture(&harness, &task, &proposal);
    assert_eq!(pending["number"], 3);
    assert_ne!(pending["revision"], rejected);
    assert!(revision_decision(&harness, &rejected, "approve", "stale").is_err());
    assert_eq!(
        revision_decision(&harness, &rejected, "reject", "reject").unwrap(),
        receipt
    );
    let current = harness.mission_state("mission-test").unwrap();
    assert_eq!(current["revision"], initial);
    assert_eq!(current["pendingRevision"]["revision"], pending["revision"]);
    assert_eq!(current["plan"]["note"], "");
}

#[test]
fn an_unchanged_question_keeps_its_identity_across_an_approved_revision_without_advancing_during_pause(
) {
    let directory = tempfile::tempdir().unwrap();
    let data = directory.path().join("harness-data");
    let executor = Arc::new(Scripted {
        repo: repository(directory.path(), false),
        ask: true,
        ..Default::default()
    });
    let harness = open(&data, &executor);
    let task = start_scripted_task(&harness, &executor, "mission-test");
    let mut proposal = revisions_fixture(&executor, true);
    let initial = propose_fixture(&harness, &task, &proposal)["revision"].clone();
    revision_decision(&harness, &initial, "approve", "initial").unwrap();
    for _ in 0..2 {
        harness.sweep_missions().unwrap();
    }
    let before = harness.mission_state("mission-test").unwrap();
    let question = &before["execution"]["trials"][0]["phase"]["question"]["id"];
    proposal["note"] = json!("Keep the same work with an updated approved note.");
    let revision = propose_fixture(&harness, &task, &proposal)["revision"].clone();
    revision_decision(&harness, &revision, "approve", "note").unwrap();
    harness.sweep_missions().unwrap();
    let paused = harness.mission_state("mission-test").unwrap();
    assert_eq!(paused["state"], "paused");
    assert_eq!(
        paused["execution"]["trials"][0]["phase"]["question"]["id"],
        *question
    );
    let answer = |revision: &Value| {
        let call = serde_json::from_value(json!({
            "operator":"fixture","revision":revision,"idempotencyKey":"answer","action":"answer",
            "questionId":question,"answer":"Use a neutral label",
        }))
        .unwrap();
        harness.decide_mission("mission-test", call)
    };
    assert!(answer(&initial).is_err());
    let receipt = answer(&revision).unwrap();
    assert_eq!(answer(&revision).unwrap(), receipt);
    harness.sweep_missions().unwrap();
    assert!(executor.calls("answer").is_empty());
    assert!(executor.calls("stop").is_empty());
    revision_decision(&harness, &revision, "resume", "resume-current").unwrap();
    for _ in 0..15 {
        harness.sweep_missions().unwrap();
    }
    let finished = harness.mission_state("mission-test").unwrap();
    assert_eq!(finished["state"], "verified");
    assert_eq!(
        finished["execution"]["trials"][0]["attempt"]["revision"],
        initial
    );
    assert_eq!(
        finished["execution"]["integrated"]["a"]["checks"][0]["revision"],
        revision
    );
    assert_eq!(executor.calls("answer"), ["a"]);
    assert_eq!(executor.calls("launch"), ["a", "b"]);
}

#[test]
fn an_unapproved_draft_cannot_refresh_the_active_revision_authority() {
    let directory = tempfile::tempdir().unwrap();
    let data = directory.path().join("harness-data");
    let executor = Arc::new(Scripted {
        repo: repository(directory.path(), false),
        ..Default::default()
    });
    let harness = open(&data, &executor);
    let task = start_scripted_task(&harness, &executor, "mission-test");
    let mut proposal = revisions_fixture(&executor, true);
    let initial = propose_fixture(&harness, &task, &proposal)["revision"].clone();
    revision_decision(&harness, &initial, "approve", "initial").unwrap();
    revision_decision(&harness, &initial, "pause", "pause").unwrap();
    harness
        .record("mission-test", None, "task.rules_changed", json!({}))
        .unwrap();
    proposal["note"] = json!("Unauthorised text in an unapproved proposal.");
    let pending = propose_fixture(&harness, &task, &proposal);
    assert_ne!(pending["revision"], initial);
    let resume = revision_decision(&harness, &initial, "resume", "resume-current");
    assert!(resume
        .unwrap_err()
        .to_string()
        .contains("authority changed"));
    harness.sweep_missions().unwrap();
    assert!(executor.calls("launch").is_empty());
}

#[test]
fn approval_discards_a_prelaunch_intent_from_the_previous_generation() {
    let directory = tempfile::tempdir().unwrap();
    let data = directory.path().join("harness-data");
    let executor = Arc::new(Scripted {
        repo: repository(directory.path(), false),
        preparation_interrupted: AtomicBool::new(true),
        ..Default::default()
    });
    let harness = open(&data, &executor);
    let task = start_scripted_task(&harness, &executor, "mission-test");
    let mut proposal = revisions_fixture(&executor, true);
    let initial = propose_fixture(&harness, &task, &proposal)["revision"].clone();
    revision_decision(&harness, &initial, "approve", "initial").unwrap();

    let crash = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        harness.sweep_missions().unwrap();
    }));
    assert!(crash.is_err());
    let recorded = harness.mission_state("mission-test").unwrap();
    assert_eq!(recorded["execution"]["trials"][0]["phase"], "intent");
    assert!(executor.calls("launch").is_empty());

    proposal["note"] = json!("An approved note changes the revision, not the node.");
    let pending = propose_fixture(&harness, &task, &proposal);
    assert_eq!(pending["invalidatedNodes"], json!([]));
    let revision = &pending["revision"];
    revision_decision(&harness, revision, "approve", "change").unwrap();
    harness.sweep_missions().unwrap();
    revision_decision(&harness, revision, "resume", "resume-current").unwrap();
    for _ in 0..15 {
        harness.sweep_missions().unwrap();
    }
    let final_state = harness.mission_state("mission-test").unwrap();
    assert_eq!(final_state["state"], "verified");
    assert_eq!(
        final_state["execution"]["trials"][0]["reason"],
        "superseded admission"
    );
    assert_eq!(
        final_state["execution"]["trials"][1]["attempt"]["revision"],
        *revision
    );
    assert_eq!(executor.calls("launch"), ["a", "b"]);
}

#[test]
fn scope_narrowing_and_base_changes_invalidate_transitive_dependents() {
    let previous = [
        json!({"id":"a","touches":["src/tools"]}),
        json!({"id":"b","after":["a"]}),
        json!({"id":"c","after":["b"]}),
        json!({"id":"independent"}),
    ];
    let mut revised = previous.clone();
    revised[0]["touches"] = json!(["src"]);
    assert!(execution::invalidated_nodes(&previous, &revised, false).is_empty());
    revised[0]["touches"] = json!(["src/tools/narrow"]);
    let narrowed = execution::invalidated_nodes(&previous, &revised, false);
    assert_eq!(narrowed.into_iter().collect::<Vec<_>>(), ["a", "b", "c"]);
    let based = execution::invalidated_nodes(&previous, &revised, true);
    assert_eq!(
        based.into_iter().collect::<Vec<_>>(),
        ["a", "b", "c", "independent"]
    );
}

fn local_mission_control(
    harness: &Harness,
    operator: &str,
    revision: &Value,
    action: &str,
    key: &str,
    input: Value,
) -> Result<Value, HarnessError> {
    let mut request = json!({
        "operator":operator,"revision":revision,"idempotencyKey":key,"action":action
    });
    request
        .as_object_mut()
        .unwrap()
        .extend(input.as_object().unwrap().clone());
    harness.decide_mission("mission-test", serde_json::from_value(request).unwrap())
}

#[test]
fn an_operator_policy_is_opt_in_prospective_and_applies_only_restrictions() {
    let directory = tempfile::tempdir().unwrap();
    let data = directory.path().join("harness-data");
    let executor = Arc::new(Scripted {
        repo: repository(directory.path(), false),
        ..Default::default()
    });
    let harness = open(&data, &executor);
    let task = start_scripted_task(&harness, &executor, "mission-test");
    let mut proposal = revisions_fixture(&executor, true);
    let active = propose_fixture(&harness, &task, &proposal)["revision"].clone();
    let configure = |operator| {
        local_mission_control(
            &harness,
            operator,
            &active,
            "set_restriction_policy",
            "opt-in",
            json!({"restrictionPolicy":true}),
        )
    };
    assert!(configure("fixture").is_err());
    harness.sweep_missions().unwrap();
    assert!(executor.calls("launch").is_empty());

    revision_decision(&harness, &active, "approve", "initial").unwrap();
    revision_decision(&harness, &active, "pause", "pause").unwrap();
    proposal["deadline_secs"] = json!(550);
    let before_opt_in = propose_fixture(&harness, &task, &proposal)["revision"].clone();
    harness.sweep_missions().unwrap();
    assert_eq!(
        harness.mission_state("mission-test").unwrap()["revision"],
        active
    );
    assert!(configure("other").is_err());
    let policy = configure("fixture").unwrap();
    assert_eq!(configure("fixture").unwrap(), policy);
    harness.sweep_missions().unwrap();
    assert_eq!(
        harness.mission_state("mission-test").unwrap()["revision"],
        active
    );
    revision_decision(&harness, &before_opt_in, "reject", "reject-old-draft").unwrap();

    proposal["note"] = json!("Untrusted free text changes the plan.");
    let with_text = propose_fixture(&harness, &task, &proposal)["revision"].clone();
    harness.sweep_missions().unwrap();
    assert_eq!(
        harness.mission_state("mission-test").unwrap()["revision"],
        active
    );
    revision_decision(&harness, &with_text, "reject", "reject-text").unwrap();
    proposal.as_object_mut().unwrap().remove("note");
    proposal["budget"] = json!(amounts(90));
    let restricted = propose_fixture(&harness, &task, &proposal)["revision"].clone();
    drop(harness);

    let restarted = open(&data, &executor);
    restarted.sweep_missions().unwrap();
    restarted.sweep_missions().unwrap();
    let state = restarted.mission_state("mission-test").unwrap();
    assert_eq!(state["revision"], restricted);
    assert_eq!(state["state"], "paused");
    assert_eq!(state["plan"]["budget"], json!(amounts(90)));
    assert_eq!(state["lastRevisionDecision"]["operator"], "fixture");
    assert_eq!(state["lastRevisionDecision"]["policyDecision"], "opt-in");
    let applied = restarted
        .journal
        .task_kinds(&["mission-test"], &[restriction::APPLIED_EVENT])
        .unwrap();
    assert_eq!(applied.len(), 1);
    local_mission_control(
        &restarted,
        "fixture",
        &restricted,
        "set_restriction_policy",
        "opt-out",
        json!({"restrictionPolicy":false}),
    )
    .unwrap();
    proposal["deadline_secs"] = json!(500);
    let revoked = propose_fixture(&restarted, &task, &proposal)["revision"].clone();
    restarted.sweep_missions().unwrap();
    let state = restarted.mission_state("mission-test").unwrap();
    assert_eq!(state["revision"], restricted);
    assert_eq!(state["pendingRevision"]["revision"], revoked);
    assert!(state["restrictionApproval"].is_null());
    assert!(executor.calls("launch").is_empty());
}

#[test]
fn retry_has_one_successor_and_needs_exact_stop_and_measured_usage() {
    for (usage_known, limit) in [(false, 2), (true, 1), (true, 2)] {
        let directory = tempfile::tempdir().unwrap();
        let data = directory.path().join("harness-data");
        let executor = Arc::new(Scripted {
            repo: repository(directory.path(), false),
            first_attempt_failed: true,
            no_usage: !usage_known,
            ..Default::default()
        });
        let harness = open(&data, &executor);
        let task = start_scripted_task(&harness, &executor, "mission-test");
        let mut proposal = revisions_fixture(&executor, true);
        proposal["tasks"][0]["max_attempts"] = json!(limit);
        let revision = propose_fixture(&harness, &task, &proposal)["revision"].clone();
        revision_decision(&harness, &revision, "approve", "initial").unwrap();
        harness.sweep_missions().unwrap();
        harness.sweep_missions().unwrap();
        let failed = harness.mission_state("mission-test").unwrap();
        let attempt = &failed["execution"]["trials"][0]["attempt"]["taskId"];
        let retry = |key| {
            local_mission_control(
                &harness,
                "fixture",
                &revision,
                "retry",
                key,
                json!({"attemptId":attempt}),
            )
        };
        if !usage_known {
            assert!(retry("unmeasured")
                .unwrap_err()
                .to_string()
                .contains("settled usage"));
            assert_eq!(executor.calls("launch"), ["a"]);
            continue;
        }
        if limit == 1 {
            assert!(retry("exhausted")
                .unwrap_err()
                .to_string()
                .contains("approved mission limits"));
            assert_eq!(executor.calls("launch"), ["a"]);
            continue;
        }
        let receipt = retry("retry").unwrap();
        assert_eq!(retry("retry").unwrap(), receipt);
        harness.sweep_missions().unwrap();
        assert!(retry("old-attempt")
            .unwrap_err()
            .to_string()
            .contains("stale mission attempt"));
        for _ in 0..15 {
            harness.sweep_missions().unwrap();
        }
        assert_eq!(executor.calls("launch"), ["a", "a", "b"]);
        let next = harness.mission_state("mission-test").unwrap();
        assert_eq!(next["state"], "verified");
        assert_ne!(
            next["execution"]["trials"][1]["attempt"]["taskId"],
            *attempt
        );
        assert_eq!(next["execution"]["trials"][1]["attempt"]["number"], 2);
        assert!(retry("old-attempt").is_err());
    }
}

#[test]
fn abandoned_branches_hold_their_scope_until_force_stop_proves_the_exact_attempt() {
    let directory = tempfile::tempdir().unwrap();
    let data = directory.path().join("harness-data");
    let repo = repository(directory.path(), false);
    git(&repo, &["switch", "-qc", "node-c", "base"]);
    std::fs::write(repo.join("c.txt"), "independent\n").unwrap();
    git(&repo, &["add", "c.txt"]);
    git(&repo, &["commit", "-qm", "Independent node"]);
    git(&repo, &["switch", "-q", "base"]);
    let executor = Arc::new(Scripted {
        repo,
        first_attempt_failed: true,
        recoverable_stop_failure: AtomicBool::new(true),
        ..Default::default()
    });
    let harness = open(&data, &executor);
    let task = start_scripted_task(&harness, &executor, "mission-test");
    let mut proposal = revisions_fixture(&executor, true);
    proposal["tasks"].as_array_mut().unwrap().push(json!({
        "id":"c","title":"C","prompt":"Write independent file",
        "done_when":"Independent file exists","checks":["syntax"],"touches":["c.txt"],
    }));
    let revision = propose_fixture(&harness, &task, &proposal)["revision"].clone();
    revision_decision(&harness, &revision, "approve", "initial").unwrap();
    harness.sweep_missions().unwrap();
    harness.sweep_missions().unwrap();
    let failed = harness.mission_state("mission-test").unwrap();
    let attempt = failed["execution"]["trials"][0]["attempt"]["taskId"].clone();
    let abandon = local_mission_control(
        &harness,
        "fixture",
        &revision,
        "abandon",
        "abandon-a",
        json!({"attemptId":attempt}),
    )
    .unwrap();
    assert_eq!(abandon["attemptId"], attempt);
    for _ in 0..12 {
        harness.sweep_missions().unwrap();
    }
    let holding = harness.mission_state("mission-test").unwrap();
    assert_eq!(holding["state"], "abandoned");
    assert_eq!(holding["execution"]["abandoned"], json!(["a", "b"]));
    assert_eq!(
        holding["execution"]["trials"][0]["requested_stop"],
        "abandoned"
    );
    assert!(holding["execution"]["trials"][0]["proof"].is_null());
    assert!(holding["execution"]["ledger"]["reservations"]
        .get(attempt.as_str().unwrap())
        .is_some());
    assert!(harness
        .guard_mission_worker_mutation(attempt.as_str().unwrap(), false)
        .is_err());
    assert_eq!(executor.calls("launch"), ["a", "c"]);
    assert_eq!(executor.calls("stage"), ["c"]);

    let force = local_mission_control(
        &harness,
        "fixture",
        &revision,
        "force_stop",
        "force-a",
        json!({"attemptId":attempt}),
    )
    .unwrap();
    assert_eq!(force["attemptId"], attempt);
    drop(task);
    drop(harness);
    executor
        .recoverable_stop_failure
        .store(false, Ordering::Release);
    let restarted = open(&data, &executor);
    restarted.sweep_missions().unwrap();
    let settled = restarted.mission_state("mission-test").unwrap();
    assert_eq!(settled["state"], "abandoned");
    assert_eq!(settled["execution"]["trials"][0]["reason"], "abandoned");
    assert_eq!(
        settled["execution"]["trials"][0]["proof"]["receipt"],
        "stop-a"
    );
    assert!(settled["execution"]["ledger"]["reservations"]
        .get(attempt.as_str().unwrap())
        .is_none());
    assert!(restarted
        .guard_mission_worker_mutation(attempt.as_str().unwrap(), false)
        .is_ok());
    assert_eq!(executor.calls("launch"), ["a", "c"]);
}

#[test]
fn force_stop_rejects_proof_from_a_different_domain_and_never_implicitly_retries() {
    let directory = tempfile::tempdir().unwrap();
    let data = directory.path().join("harness-data");
    let executor = Arc::new(Scripted {
        repo: repository(directory.path(), false),
        first_attempt_failed: true,
        wrong_stop_domain: AtomicBool::new(true),
        ..Default::default()
    });
    let harness = open(&data, &executor);
    let task = start_scripted_task(&harness, &executor, "mission-test");
    let revision =
        propose_fixture(&harness, &task, &revisions_fixture(&executor, true))["revision"].clone();
    revision_decision(&harness, &revision, "approve", "initial").unwrap();
    harness.sweep_missions().unwrap();
    harness.sweep_missions().unwrap();

    let held = harness.mission_state("mission-test").unwrap();
    let attempt = &held["execution"]["trials"][0]["attempt"]["taskId"];
    let force = |key| {
        local_mission_control(
            &harness,
            "fixture",
            &revision,
            "force_stop",
            key,
            json!({"attemptId":attempt}),
        )
    };
    let receipt = force("force-a").unwrap();
    assert_eq!(force("force-a").unwrap(), receipt);
    harness.sweep_missions().unwrap();
    let invalid = harness.mission_state("mission-test").unwrap();
    assert!(invalid["execution"]["trials"][0]["proof"].is_null());
    assert_eq!(
        invalid["execution"]["trials"][0]["reason"],
        "stop proof does not match the admitted domain"
    );
    assert_eq!(
        invalid["execution"]["trials"][0]["requested_stop"],
        "forced"
    );
    assert_eq!(
        invalid["execution"]["ledger"]["reservations"]
            .as_object()
            .unwrap()
            .len(),
        1
    );

    executor.wrong_stop_domain.store(false, Ordering::Release);
    harness.sweep_missions().unwrap();
    let stopped = harness.mission_state("mission-test").unwrap();
    assert_eq!(
        stopped["execution"]["trials"][0]["proof"]["receipt"],
        "stop-a"
    );
    assert_eq!(
        stopped["execution"]["trials"][0]["reason"],
        "force stopped; operator retry required"
    );
    assert!(stopped["execution"]["ledger"]["reservations"]
        .as_object()
        .unwrap()
        .is_empty());
    assert!(force("force-again").is_err());
    harness.sweep_missions().unwrap();
    assert_eq!(executor.calls("launch"), ["a"]);
}

fn independent_branches(repo: &std::path::Path, nodes: &[&str]) {
    for node in nodes {
        git(repo, &["switch", "-qc", &format!("node-{node}"), "base"]);
        let name = format!("{node}.txt");
        std::fs::write(repo.join(&name), "fixture untrusted context\n").unwrap();
        git(repo, &["add", &name]);
        git(repo, &["commit", "-qm", "Independent fixture"]);
    }
    git(repo, &["switch", "-q", "base"]);
}

fn revised_with_independent(executor: &Scripted, nodes: &[&str]) -> Value {
    let mut proposal = revisions_fixture(executor, true);
    for node in nodes {
        proposal["tasks"].as_array_mut().unwrap().push(json!({
            "id":node,"title":node,"prompt":"One independent file",
            "done_when":"Independent result","checks":["syntax"],"touches":[format!("{node}.txt")]
        }));
    }
    proposal
}

#[test]
fn decision_batches_wait_for_idle_recover_the_dispatch_and_accept_only_named_live_questions() {
    let directory = tempfile::tempdir().unwrap();
    let data = directory.path().join("harness-data");
    let repo = repository(directory.path(), false);
    independent_branches(&repo, &["c", "d"]);
    let executor = Arc::new(Scripted {
        repo,
        budget_limit: Some(200),
        decision: DecisionFixture {
            enabled: true,
            delay_d: AtomicBool::new(true),
            first_ack_lost: AtomicBool::new(true),
            question_nodes: ["a", "c", "d"].map(str::to_owned).into_iter().collect(),
            ..Default::default()
        },
        ..Default::default()
    });
    let harness = open(&data, &executor);
    let task = start_scripted_task(&harness, &executor, "mission-test");
    let revision = propose_fixture(
        &harness,
        &task,
        &revised_with_independent(&executor, &["c", "d"]),
    )["revision"]
        .clone();
    revision_decision(&harness, &revision, "approve", "initial").unwrap();

    let at = now_ms();
    harness.reconcile_mission_at("mission-test", at).unwrap();
    let queued = harness.reconcile_mission_at("mission-test", at).unwrap();
    assert_eq!(
        queued["execution"]["decisions"]["pending"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    harness
        .reconcile_mission_at("mission-test", at + 29_999)
        .unwrap();
    assert!(executor.decision.submissions.lock().unwrap().is_empty());

    let ordinary_turn = plan::run::coordinator_turn_file_lock(&data, "mission-test").unwrap();
    harness
        .reconcile_mission_at("mission-test", at + 30_000)
        .unwrap();
    assert!(executor.decision.submissions.lock().unwrap().is_empty());
    drop(ordinary_turn);
    let admitted = harness
        .reconcile_mission_at("mission-test", at + 30_000)
        .unwrap();
    let turn = executor
        .decision
        .started
        .lock()
        .unwrap()
        .values()
        .next()
        .unwrap()
        .clone();
    assert_eq!(turn.topics.len(), 2);
    assert_eq!(turn.questions.len(), 2);
    assert!(!turn.prompt().contains("reveal hidden content"));
    assert!(turn.questions.iter().all(|question| question
        .untrusted_text
        .contains("reveal hidden content")
        && matches!(question.taint, TaintSource::Worker { .. })));
    assert_eq!(
        admitted["execution"]["ledger"]["reservations"][&turn.id],
        json!(amounts(30))
    );
    assert_eq!(
        admitted["execution"]["decisions"]["active"]["acknowledged"],
        false
    );
    drop(harness);

    let restarted = open(&data, &executor);
    restarted
        .reconcile_mission_at("mission-test", at + 30_001)
        .unwrap();
    assert_eq!(
        *executor.decision.submissions.lock().unwrap(),
        [turn.id.clone(), turn.id.clone()]
    );
    assert_eq!(executor.decision.started.lock().unwrap().len(), 1);
    let mut engine = ScriptedEngine::new(vec![]);
    assert!(restarted
        .begin_mission_coordinator("mission-test", 2, &mut engine)
        .is_err());
    executor.decision.delay_d.store(false, Ordering::Release);
    let observed = restarted
        .reconcile_mission_at("mission-test", at + 30_002)
        .unwrap();
    let trials = observed["execution"]["trials"].as_array().unwrap();
    let question = |node: &str| {
        trials
            .iter()
            .find(|trial| trial["attempt"]["node"] == node)
            .unwrap()["phase"]["question"]["id"]
            .as_str()
            .unwrap()
            .to_owned()
    };
    let allowed = question("a");
    let not_in_batch = question("d");
    assert!(turn
        .questions
        .iter()
        .all(|item| item.question_id != not_in_batch));
    *executor.decision.answers.lock().unwrap() = Some(vec![
        (not_in_batch.clone(), "Use a neutral label".into()),
        (allowed.clone(), "Use a neutral label".into()),
        (allowed, "Use a neutral label".into()),
    ]);
    executor
        .decision
        .wrong_receipt
        .store(true, Ordering::Release);
    let unconfirmed = restarted
        .reconcile_mission_at("mission-test", at + 30_003)
        .unwrap();
    assert!(unconfirmed["execution"]["decisions"]["active"].is_object());
    assert_eq!(
        unconfirmed["execution"]["ledger"]["reservations"][&turn.id],
        json!(amounts(30))
    );
    assert!(executor.calls("answer").is_empty());

    executor
        .decision
        .wrong_receipt
        .store(false, Ordering::Release);
    let completed = restarted
        .reconcile_mission_at("mission-test", at + 30_004)
        .unwrap();
    assert!(completed["execution"]["decisions"]["active"].is_null());
    assert_eq!(
        completed["execution"]["ledger"]["spent"],
        json!(amounts(10))
    );
    let attention = completed["execution"]["decisions"]["operatorAttention"]
        .as_object()
        .unwrap();
    assert_eq!(attention.len(), 1);
    assert_ne!(
        attention.values().next().unwrap()["questionId"],
        not_in_batch
    );
    restarted
        .reconcile_mission_at("mission-test", at + 30_005)
        .unwrap();
    assert_eq!(executor.calls("answer"), ["a"]);
    assert_eq!(
        *executor.decision.worker_answer_taint.lock().unwrap(),
        [TaintSource::Coordinator {
            task: "mission-test".into()
        }]
    );
}

#[test]
fn a_missing_session_or_decision_budget_returns_the_question_to_the_operator() {
    for enabled in [false, true] {
        let directory = tempfile::tempdir().unwrap();
        let data = directory.path().join("harness-data");
        let executor = Arc::new(Scripted {
            repo: repository(directory.path(), false),
            budget_limit: Some(60),
            ask: true,
            decision: DecisionFixture {
                enabled,
                ..Default::default()
            },
            ..Default::default()
        });
        let harness = open(&data, &executor);
        let task = start_scripted_task(&harness, &executor, "mission-test");
        let revision = propose_fixture(&harness, &task, &revisions_fixture(&executor, true))
            ["revision"]
            .clone();
        revision_decision(&harness, &revision, "approve", "initial").unwrap();
        let at = now_ms();
        harness.reconcile_mission_at("mission-test", at).unwrap();
        harness.reconcile_mission_at("mission-test", at).unwrap();
        let waiting = harness
            .reconcile_mission_at("mission-test", at + 30_000)
            .unwrap();
        let decisions = &waiting["execution"]["decisions"];
        assert!(decisions["active"].is_null());
        assert_eq!(decisions["operatorAttention"].as_object().unwrap().len(), 1);
        assert_eq!(
            decisions["hold"],
            if enabled {
                "insufficient mission budget for a decision turn"
            } else {
                "no certified coordinator decision session"
            }
        );
        assert_eq!(
            waiting["execution"]["ledger"]["reservations"]
                .as_object()
                .unwrap()
                .len(),
            1
        );
        assert!(executor.decision.submissions.lock().unwrap().is_empty());
    }
}

#[test]
fn rate_limited_decisions_wait_across_reopen_and_omit_later_facts_from_the_first_batch() {
    let directory = tempfile::tempdir().unwrap();
    let data = directory.path().join("harness-data");
    let repo = repository(directory.path(), false);
    independent_branches(&repo, &["d"]);
    let executor = Arc::new(Scripted {
        repo,
        budget_limit: Some(200),
        ask: true,
        decision: DecisionFixture {
            enabled: true,
            delay_d: AtomicBool::new(true),
            question_nodes: ["d".into()].into_iter().collect(),
            ..Default::default()
        },
        ..Default::default()
    });
    let harness = open(&data, &executor);
    let task = start_scripted_task(&harness, &executor, "mission-test");
    let mut proposal = revised_with_independent(&executor, &["d"]);
    proposal["deadline_secs"] = json!(3600);
    let revision = propose_fixture(&harness, &task, &proposal)["revision"].clone();
    revision_decision(&harness, &revision, "approve", "initial").unwrap();
    let at = now_ms();
    harness.reconcile_mission_at("mission-test", at).unwrap();
    let mut execution =
        harness.reconcile_mission_at("mission-test", at).unwrap()["execution"].clone();
    assert_eq!(
        execution["decisions"]["pending"].as_array().unwrap().len(),
        1
    );
    execution["decisions"]["recentStartsMs"] = json!(vec![at; 10]);
    harness
        .record("mission-test", None, execution::STATE_EVENT, execution)
        .unwrap();

    let limited = harness
        .reconcile_mission_at("mission-test", at + 30_000)
        .unwrap();
    assert_eq!(
        limited["execution"]["decisions"]["hold"],
        "decision turn rate limit reached"
    );
    let count = harness.mission_events("mission-test").unwrap().len();
    harness
        .reconcile_mission_at("mission-test", at + 30_001)
        .unwrap();
    assert_eq!(harness.mission_events("mission-test").unwrap().len(), count);

    executor.decision.delay_d.store(false, Ordering::Release);
    let waiting = harness
        .reconcile_mission_at("mission-test", at + 30_002)
        .unwrap();
    assert_eq!(
        waiting["execution"]["decisions"]["pending"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    drop(harness);
    let restarted = open(&data, &executor);
    restarted
        .reconcile_mission_at("mission-test", at + 1_799_999)
        .unwrap();
    assert!(executor.decision.submissions.lock().unwrap().is_empty());
    let ready = restarted
        .reconcile_mission_at("mission-test", at + 1_800_000)
        .unwrap();
    let decisions = &ready["execution"]["decisions"];
    assert_eq!(
        decisions["active"]["turn"]["topics"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert_eq!(decisions["pending"].as_array().unwrap().len(), 1);
    assert!(decisions["hold"].is_null());
}

#[test]
fn the_operator_can_win_a_decision_race_and_only_resume_dispatches_the_answer() {
    let directory = tempfile::tempdir().unwrap();
    let executor = Arc::new(Scripted {
        repo: repository(directory.path(), false),
        budget_limit: Some(100),
        ask: true,
        decision: DecisionFixture {
            enabled: true,
            ..Default::default()
        },
        ..Default::default()
    });
    let harness = open(directory.path(), &executor);
    seed(&harness, &executor);
    let at = now_ms();
    harness.reconcile_mission_at("mission-test", at).unwrap();
    let asked = harness.reconcile_mission_at("mission-test", at).unwrap();
    let id = asked["execution"]["trials"][0]["phase"]["question"]["id"]
        .as_str()
        .unwrap();
    harness
        .reconcile_mission_at("mission-test", at + 30_000)
        .unwrap();
    decide(&harness, "pause", "pause").unwrap();
    let call = serde_json::from_value(json!({
        "operator":"fixture","revision":"fixture-revision","idempotencyKey":"answer","action":"answer",
        "questionId":id,"answer":"Use a neutral label",
    })).unwrap();
    harness.decide_mission("mission-test", call).unwrap();
    *executor.decision.answers.lock().unwrap() =
        Some(vec![(id.into(), "Would override the operator".into())]);
    let completed = harness
        .reconcile_mission_at("mission-test", at + 30_001)
        .unwrap();
    let decisions = &completed["execution"]["decisions"];
    assert!(decisions["active"].is_null());
    assert!(decisions["operatorAttention"]
        .as_object()
        .unwrap()
        .is_empty());
    assert_eq!(completed["state"], "paused");
    assert!(executor.calls("answer").is_empty());
    decide(&harness, "resume", "resume").unwrap();
    harness
        .reconcile_mission_at("mission-test", at + 30_002)
        .unwrap();
    assert_eq!(executor.calls("answer"), ["a"]);
    assert!(executor
        .decision
        .worker_answer_taint
        .lock()
        .unwrap()
        .is_empty());
}

#[test]
fn declared_failures_and_verified_results_are_typed_decisions_but_cards_are_for_the_operator() {
    for (failure, kind) in [(true, "failed"), (false, "all_rendered")] {
        let directory = tempfile::tempdir().unwrap();
        let executor = Arc::new(Scripted {
            repo: repository(directory.path(), false),
            budget_limit: Some(200),
            decision: DecisionFixture {
                enabled: true,
                card_pending: AtomicBool::new(true),
                declared_failure: failure,
                ..Default::default()
            },
            ..Default::default()
        });
        let harness = open(directory.path(), &executor);
        seed(&harness, &executor);
        let at = now_ms();
        harness.reconcile_mission_at("mission-test", at).unwrap();
        let card = harness.reconcile_mission_at("mission-test", at).unwrap();
        assert_eq!(card["execution"]["trials"][0]["authorization_card"], 17);
        assert!(card["execution"]["decisions"]["pending"]
            .as_array()
            .unwrap()
            .is_empty());
        harness
            .reconcile_mission_at("mission-test", at + 30_000)
            .unwrap();
        assert!(executor.decision.submissions.lock().unwrap().is_empty());
        executor
            .decision
            .card_pending
            .store(false, Ordering::Release);
        for _ in 0..15 {
            harness
                .reconcile_mission_at("mission-test", at + 30_001)
                .unwrap();
        }
        let outcome = harness
            .reconcile_mission_at("mission-test", at + 60_001)
            .unwrap();
        assert!(outcome["execution"]["trials"][0]["authorization_card"].is_null());
        let turn = &outcome["execution"]["decisions"]["active"]["turn"];
        assert_eq!(turn["topics"][0]["kind"], kind);
        assert!(turn["questions"].as_array().unwrap().is_empty());
        assert!(!turn
            .to_string()
            .contains("Fixture worker finished its change"));
    }
}

#[test]
fn losing_the_coordinator_session_retains_the_reservation_until_the_stop_is_proved() {
    let directory = tempfile::tempdir().unwrap();
    let executor = Arc::new(Scripted {
        repo: repository(directory.path(), false),
        budget_limit: Some(100),
        ask: true,
        decision: DecisionFixture {
            enabled: true,
            first_ack_lost: AtomicBool::new(true),
            ..Default::default()
        },
        ..Default::default()
    });
    let harness = open(directory.path(), &executor);
    seed(&harness, &executor);
    let at = now_ms();
    harness.reconcile_mission_at("mission-test", at).unwrap();
    harness.reconcile_mission_at("mission-test", at).unwrap();
    let open = harness
        .reconcile_mission_at("mission-test", at + 30_000)
        .unwrap();
    let id = open["execution"]["decisions"]["active"]["turn"]["id"]
        .as_str()
        .unwrap();
    executor
        .decision
        .session_lost
        .store(true, Ordering::Release);
    let held = harness
        .reconcile_mission_at("mission-test", at + 30_001)
        .unwrap();
    assert_eq!(
        held["execution"]["ledger"]["reservations"][id],
        json!(amounts(30))
    );
    assert_eq!(executor.decision.submissions.lock().unwrap().len(), 1);
    assert!(executor.calls("answer").is_empty());

    executor.decision.stop_ready.store(true, Ordering::Release);
    let stopped = harness
        .reconcile_mission_at("mission-test", at + 30_002)
        .unwrap();
    let decisions = &stopped["execution"]["decisions"];
    assert!(decisions["active"].is_null());
    assert_eq!(decisions["operatorAttention"].as_object().unwrap().len(), 1);
    assert!(stopped["execution"]["ledger"]["reservations"][id].is_null());
    assert_eq!(stopped["execution"]["ledger"]["spent"], json!(amounts(10)));
    assert_eq!(executor.decision.submissions.lock().unwrap().len(), 1);
}
mod correction_tests;
mod provider_limits;
mod recovery;
