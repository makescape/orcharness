//! Common loop with scripted inference and the real isolated Python kernels.
use crate::support::{harness, python, repo, tempdir, Collect};
use escape_harness::engine::{Engine, EngineError, EngineStep, ScriptedEngine, ToolResult};
use escape_harness::harness::{CompletionStatus, RuntimeOptions, VerificationCheck};
use escape_harness::permissions::{Decision, StaticApprover};
use std::sync::{Arc, Mutex};
#[path = "runtime_review.rs"]
mod review_policy;

struct Runtime {
    actor: ScriptedEngine,
    review: String,
    calls: Arc<Mutex<Vec<String>>>,
    session: Option<String>,
    drop_result: bool,
    review_write: bool,
}
impl Runtime {
    fn new(review: &str, cells: &[&str]) -> Self {
        Self {
            actor: ScriptedEngine::from_cells(cells),
            review: review.into(),
            calls: Arc::default(),
            session: None,
            drop_result: false,
            review_write: false,
        }
    }
}
impl Engine for Runtime {
    fn name(&self) -> &str {
        "runtime-test"
    }
    fn supports_runtime(&self) -> bool {
        true
    }
    fn runtime_session(&self) -> Option<String> {
        self.session.clone()
    }
    fn restore_session(&mut self, id: &str) -> Result<(), EngineError> {
        self.session = Some(id.into());
        Ok(())
    }
    fn reset_context(&mut self) -> Result<(), EngineError> {
        self.session = None;
        Ok(())
    }
    fn start_turn(&mut self, prompt: &str) -> Result<(), EngineError> {
        self.calls.lock().unwrap().push(prompt.into());
        self.session = Some("session-1".into());
        self.actor.start_turn(prompt)
    }
    fn next(&mut self, last: Option<ToolResult>) -> Result<EngineStep, EngineError> {
        if self.drop_result && last.is_some() {
            return Err(EngineError("simulated lost tool acknowledgement".into()));
        }
        self.actor.next(last)
    }
    fn auxiliary(&self, instructions: &str) -> Result<Box<dyn Engine>, EngineError> {
        let report = if instructions.contains("verifier") {
            self.review.clone()
        } else {
            "historical constraint: CEDAR".into()
        };
        let mut steps = Vec::new();
        if self.review_write {
            steps.push(EngineStep::UseTool{id:"review-write".into(),name:"run_code".into(),input:serde_json::json!({"code":"from pathlib import Path\nPath('reviewer-write.txt').write_text('forbidden')"})});
        }
        steps.push(EngineStep::Say { text: report });
        Ok(Box::new(ScriptedEngine::new(steps)))
    }
}

#[test]
fn independent_review_without_declared_checks_does_not_claim_verified() {
    if python().is_none() {
        return;
    }
    let dir = tempdir();
    let repo = repo(dir.path());
    let h = harness(
        dir.path(),
        Arc::new(StaticApprover(Decision::Allow)),
        Arc::new(Collect::default()),
    );
    let mut t = h.create_task(&repo, "runtime-review", "HEAD").unwrap();
    h.configure_runtime(
        &mut t,
        RuntimeOptions {
            verify: true,
            ..Default::default()
        },
    )
    .unwrap();
    let mut e = Runtime::new(r#"{"status":"ready","summary":"inspected"}"#, &[]);
    assert_eq!(
        h.run_turn(&mut t, "Review work", &mut e)
            .unwrap()
            .completion,
        Some(CompletionStatus::Unverified)
    );
    h.set_verification_checks(
        &t,
        &[VerificationCheck {
            name: "explicit assertion".into(),
            code: "1 + 1 == 2".into(),
        }],
    )
    .unwrap();
    assert_eq!(
        h.run_turn(&mut t, "Verify work", &mut e)
            .unwrap()
            .completion,
        Some(CompletionStatus::Verified)
    );
    h.close_task(t).unwrap();
    let events = h.journal().events("runtime-review", 0, u32::MAX).unwrap();
    assert!(escape_harness::analysis::analyze(&events)
        .findings
        .is_empty());
}

#[test]
fn no_progress_stops_corrections_and_preserves_the_checkpoint() {
    if python().is_none() {
        return;
    }
    let dir = tempdir();
    let repo = repo(dir.path());
    let h = harness(
        dir.path(),
        Arc::new(StaticApprover(Decision::Allow)),
        Arc::new(Collect::default()),
    );
    let mut t = h.create_task(&repo, "runtime-correction", "HEAD").unwrap();
    h.configure_runtime(
        &mut t,
        RuntimeOptions {
            verify: true,
            ..Default::default()
        },
    )
    .unwrap();
    let mut e = Runtime::new(
        r#"{"status":"needs_work","summary":"missing requirement"}"#,
        &[],
    );
    let summary = h.run_turn(&mut t, "Do work", &mut e).unwrap();
    assert_eq!(
        summary.completion,
        Some(CompletionStatus::CorrectionsExhausted)
    );
    assert_eq!(e.calls.lock().unwrap().len(), 2);
    assert!(!summary.checkpoint.commit.is_empty());
    h.close_task(t).unwrap();
}

#[test]
fn context_resumes_only_after_a_complete_turn_and_reset_retains_history() {
    if python().is_none() {
        return;
    }
    let dir = tempdir();
    let repo = repo(dir.path());
    let h = harness(
        dir.path(),
        Arc::new(StaticApprover(Decision::Allow)),
        Arc::new(Collect::default()),
    );
    let mut t = h.create_task(&repo, "runtime-context", "HEAD").unwrap();
    h.configure_runtime(
        &mut t,
        RuntimeOptions {
            context: true,
            ..Default::default()
        },
    )
    .unwrap();
    let mut first = Runtime::new("", &[]);
    h.run_turn(&mut t, "Remember CEDAR", &mut first).unwrap();
    let mut second = Runtime::new("", &[]);
    h.run_turn(&mut t, "Continue", &mut second).unwrap();
    assert_eq!(second.session.as_deref(), Some("session-1"));
    let events = h.journal().events(&t.id, 0, u32::MAX).unwrap();
    assert!(events.iter().any(|e| e.kind == "runtime.resumed"));
    h.close_task(t).unwrap();
}

#[test]
fn a_changing_candidate_still_stops_after_two_corrections() {
    if python().is_none() {
        return;
    }
    let dir = tempdir();
    let repo = repo(dir.path());
    let h = harness(
        dir.path(),
        Arc::new(StaticApprover(Decision::Allow)),
        Arc::new(Collect::default()),
    );
    let mut t = h.create_task(&repo, "runtime-limit", "HEAD").unwrap();
    h.configure_runtime(
        &mut t,
        RuntimeOptions {
            verify: true,
            ..Default::default()
        },
    )
    .unwrap();
    let mut e=Runtime::new(r#"{"status":"needs_work","summary":"requirement still missing"}"#,&["from pathlib import Path\np=Path('progress.txt')\np.write_text(str(int(p.read_text()) + 1) if p.exists() else '1')"]);
    let summary = h
        .run_turn(&mut t, "Complete the requirement", &mut e)
        .unwrap();
    assert_eq!(
        summary.completion,
        Some(CompletionStatus::CorrectionsExhausted)
    );
    assert_eq!(e.calls.lock().unwrap().len(), 3);
    assert_eq!(
        std::fs::read_to_string(t.worktree.path.join("progress.txt")).unwrap(),
        "3"
    );
    h.close_task(t).unwrap();
}

#[test]
fn a_lost_tool_acknowledgement_reconstructs_without_replaying_the_write() {
    if python().is_none() {
        return;
    }
    let dir = tempdir();
    let repo = repo(dir.path());
    let h = harness(
        dir.path(),
        Arc::new(StaticApprover(Decision::Allow)),
        Arc::new(Collect::default()),
    );
    let mut t = h.create_task(&repo, "runtime-ack", "HEAD").unwrap();
    h.configure_runtime(
        &mut t,
        RuntimeOptions {
            context: true,
            ..Default::default()
        },
    )
    .unwrap();
    let mut first = Runtime::new(
        "",
        &["with open('receipt.txt','a') as f:\n    f.write('INIT\\n')"],
    );
    first.drop_result = true;
    assert!(h.run_turn(&mut t, "Append INIT once", &mut first).is_err());
    let mut second = Runtime::new("", &[]);
    h.run_turn(&mut t, "Inspect the interrupted work", &mut second)
        .unwrap();
    assert!(second.calls.lock().unwrap()[0].contains("Do not replay"));
    assert_eq!(
        std::fs::read_to_string(t.worktree.path.join("receipt.txt")).unwrap(),
        "INIT\n"
    );
    let events = h.journal().events(&t.id, 0, u32::MAX).unwrap();
    assert_eq!(events.iter().filter(|e| e.kind == "kernel.exec").count(), 1);
    assert!(events.iter().any(|e| e.kind == "runtime.reconstructed"));
    h.close_task(t).unwrap();
}

#[test]
fn the_reviewer_cannot_write_even_when_the_task_approver_allows_tools() {
    if python().is_none() {
        return;
    }
    let dir = tempdir();
    let repo = repo(dir.path());
    let h = harness(
        dir.path(),
        Arc::new(StaticApprover(Decision::Allow)),
        Arc::new(Collect::default()),
    );
    let mut t = h.create_task(&repo, "runtime-readonly", "HEAD").unwrap();
    h.configure_runtime(
        &mut t,
        RuntimeOptions {
            verify: true,
            ..Default::default()
        },
    )
    .unwrap();
    let mut engine = Runtime::new(r#"{"status":"ready","summary":"no change"}"#, &[]);
    engine.review_write = true;
    h.run_turn(&mut t, "Review only", &mut engine).unwrap();
    assert!(!t.worktree.path.join("reviewer-write.txt").exists());
    let events = h.journal().events(&t.id, 0, u32::MAX).unwrap();
    assert!(events
        .iter()
        .any(|e| e.kind == "runtime.auxiliary_result" && e.payload["output"]["status"] != "ok"));
    h.close_task(t).unwrap();
}
