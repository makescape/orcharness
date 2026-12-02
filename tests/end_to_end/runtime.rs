//! Common loop with scripted inference and the real isolated Python kernels.
use crate::support::{harness, python, repo, tempdir, Collect};
use std::sync::{Arc, Mutex};
use termorcharness::engine::{Engine, EngineError, EngineStep, ScriptedEngine, ToolResult};
use termorcharness::harness::{
    CompletionStatus, ReviewConfig, ReviewTrigger, RuntimeOptions, VerificationCheck,
};
use termorcharness::permissions::{Decision, StaticApprover};
#[path = "runtime_review.rs"]
mod review_policy;

const REVIEW_REASONING_MARKER: &str = "Preserve finding R7.";

struct Runtime {
    actor: ScriptedEngine,
    review: String,
    calls: Arc<Mutex<Vec<String>>>,
    session: Option<String>,
    drop_result: bool,
    review_write: bool,
    /// Cells the reviewer runs before its report.
    review_cells: Vec<String>,
    /// The reviewer goes on after a refused cell, as a model does, instead of stopping.
    review_persists: bool,
    /// How many review answers are cut by an API error the session survives.
    review_cuts: usize,
    review_output_cut: bool,
    /// The session it is asked to restore is gone (an ACP agent refusing `session/load`).
    refuse_restore: bool,
    /// How many auxiliary engines it was asked for.
    auxiliaries: Arc<std::sync::atomic::AtomicUsize>,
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
            review_cells: Vec::new(),
            review_persists: false,
            review_cuts: 0,
            review_output_cut: false,
            refuse_restore: false,
            auxiliaries: Arc::default(),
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
    /// Its sessions are journaled, as Claude Code's and an ACP agent's are: only the one
    /// `native_session` chooses is restored.
    fn loads_sessions(&self) -> bool {
        true
    }
    fn runtime_session(&self) -> Option<String> {
        self.session.clone()
    }
    fn restore_session(&mut self, id: &str) -> Result<(), EngineError> {
        if self.refuse_restore {
            return Err(EngineError(format!("session {id} not found")));
        }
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
        self.auxiliaries
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let report = if instructions.contains("verifier") {
            self.review.clone()
        } else {
            "historical constraint: CEDAR".into()
        };
        let mut steps = Vec::new();
        if self.review_write {
            steps.push(EngineStep::UseTool{id:"review-write".into(),name:"run_code".into(),input:serde_json::json!({"code":"from pathlib import Path\nPath('reviewer-write.txt').write_text('forbidden')"})});
        }
        for (index, code) in self.review_cells.iter().enumerate() {
            steps.push(EngineStep::UseTool {
                id: format!("review-cell-{index}"),
                name: "run_code".into(),
                input: serde_json::json!({ "code": code }),
            });
        }
        steps.push(EngineStep::Say { text: report });
        if self.review_cuts > 0 {
            return Ok(Box::new(CutReview {
                steps: steps.into(),
                cuts_left: self.review_cuts,
                cut: false,
                marker_sent: false,
                output_cut: self.review_output_cut,
                prompts: Arc::clone(&self.calls),
            }));
        }
        if self.review_persists {
            return Ok(Box::new(Persistent(steps.into())));
        }
        Ok(Box::new(ScriptedEngine::new(steps)))
    }
}

/// A reviewer that plays its steps whatever the harness answers, refusals included.
struct Persistent(std::collections::VecDeque<EngineStep>);
impl Engine for Persistent {
    fn name(&self) -> &str {
        "persistent-review"
    }
    fn start_turn(&mut self, _: &str) -> Result<(), EngineError> {
        Ok(())
    }
    fn next(&mut self, _: Option<ToolResult>) -> Result<EngineStep, EngineError> {
        Ok(self.0.pop_front().unwrap_or(EngineStep::Done))
    }
}

/// A reviewer whose first prompts end in API errors the session survives.
struct CutReview {
    steps: std::collections::VecDeque<EngineStep>,
    cuts_left: usize,
    cut: bool,
    marker_sent: bool,
    output_cut: bool,
    prompts: Arc<Mutex<Vec<String>>>,
}
impl Engine for CutReview {
    fn name(&self) -> &str {
        "cut-review"
    }
    fn start_turn(&mut self, prompt: &str) -> Result<(), EngineError> {
        self.prompts.lock().unwrap().push(prompt.into());
        self.cut = false;
        Ok(())
    }
    fn next(&mut self, _: Option<ToolResult>) -> Result<EngineStep, EngineError> {
        if self.cuts_left > 0 {
            if self.output_cut && !self.marker_sent {
                self.marker_sent = true;
                return Ok(EngineStep::Event {
                    kind: "claude.reasoning".into(),
                    payload: serde_json::json!({"text": REVIEW_REASONING_MARKER}),
                });
            }
            self.cuts_left -= 1;
            self.cut = true;
            let error = if self.output_cut {
                "réflexion coupée par la limite de sortie"
            } else {
                "API Error: response cut"
            };
            return Err(EngineError(error.into()));
        }
        Ok(self.steps.pop_front().unwrap_or(EngineStep::Done))
    }
    fn continuable_failure(&self) -> bool {
        self.cut
    }
    fn output_cut_before_answer(&self) -> bool {
        self.cut && self.output_cut
    }
}

/// A review on every candidate, which is not the default (`on_failure`).
fn review_always(h: &termorcharness::Harness, t: &termorcharness::Task) {
    h.configure_review(
        t,
        &ReviewConfig {
            trigger: ReviewTrigger::Always,
            ..Default::default()
        },
    )
    .unwrap();
}

#[test]
fn by_default_verification_reviews_only_when_a_check_fails() {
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
    let mut t = h.create_task(&repo, "runtime-default", "HEAD").unwrap();
    h.configure_runtime(
        &mut t,
        RuntimeOptions {
            verify: true,
            ..Default::default()
        },
    )
    .unwrap();
    h.set_verification_checks(
        &t,
        &[VerificationCheck {
            name: "explicit assertion".into(),
            code: "1 + 1 == 2".into(),
        }],
    )
    .unwrap();
    let mut e = Runtime::new(r#"{"status":"needs_work","summary":"never asked"}"#, &[]);
    assert_eq!(
        h.run_turn(&mut t, "Work", &mut e).unwrap().completion,
        Some(CompletionStatus::Unverified),
        "passing checks and no review: not verified, and no correction"
    );
    assert_eq!(e.calls.lock().unwrap().len(), 1);
    let events = h.journal().task_events(&t.id).unwrap();
    let finished = events
        .iter()
        .find(|e| e.kind == "verification.finished")
        .unwrap();
    assert_eq!(finished.payload["reviewed"], false);
    assert_eq!(finished.payload["trigger"], "on_failure");
    assert!(!events.iter().any(|e| e.kind == "runtime.auxiliary_started"));
    h.close_task(t).unwrap();
}

/// A review limited to `max_cells` cells.
fn review_with_cells(h: &termorcharness::Harness, t: &termorcharness::Task, max_cells: u8) {
    h.configure_review(
        t,
        &ReviewConfig {
            trigger: ReviewTrigger::Always,
            max_cells,
            ..Default::default()
        },
    )
    .unwrap();
}

/// Past its cell limit the reviewer is refused and asked for its report: the review still
/// ends with a verdict (Terminal-Bench, 20/11/2026: the limit ended 33 of 63 tasks instead).
#[test]
fn a_reviewer_past_its_cell_limit_is_asked_for_its_report() {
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
    let mut t = h
        .create_task(&repo, "runtime-review-limit", "HEAD")
        .unwrap();
    h.configure_runtime(
        &mut t,
        RuntimeOptions {
            verify: true,
            ..Default::default()
        },
    )
    .unwrap();
    review_with_cells(&h, &t, 2);
    let mut e = Runtime::new(r#"{"status":"ready","summary":"inspected"}"#, &[]);
    e.review_persists = true;
    e.review_cells = ["print(1)", "print(2)", "print(3)", "print(4)"]
        .map(String::from)
        .to_vec();
    assert_eq!(
        h.run_turn(&mut t, "Review work", &mut e)
            .unwrap()
            .completion,
        Some(CompletionStatus::Unverified)
    );
    let events = h.journal().task_events(&t.id).unwrap();
    let count = |kind: &str| events.iter().filter(|e| e.kind == kind).count();
    assert_eq!(count("runtime.auxiliary_cell"), 2);
    assert_eq!(count("runtime.auxiliary_denied"), 2);
    let denied = events
        .iter()
        .find(|e| e.kind == "runtime.auxiliary_denied")
        .unwrap();
    assert!(denied.payload["reason"]
        .as_str()
        .unwrap()
        .contains("write your report"));
    let finished = events
        .iter()
        .find(|e| e.kind == "verification.finished")
        .unwrap();
    assert_eq!(finished.payload["reviewed"], true);
    assert_eq!(finished.payload["summary"], "inspected");
    h.close_task(t).unwrap();
}

/// An API error the session survives does not end the review: the reviewer goes on and the
/// verdict is recorded (it ended the turn without a verdict before, Codex review 21/11/2026).
#[test]
fn a_cut_review_answer_continues_and_still_gives_a_verdict() {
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
    let mut t = h.create_task(&repo, "runtime-review-cut", "HEAD").unwrap();
    h.configure_runtime(
        &mut t,
        RuntimeOptions {
            verify: true,
            ..Default::default()
        },
    )
    .unwrap();
    review_always(&h, &t);
    let mut e = Runtime::new(r#"{"status":"ready","summary":"inspected"}"#, &[]);
    e.review_cuts = 1;
    e.review_cells = vec!["print(1)".to_string()];
    h.run_turn(&mut t, "Review work", &mut e).unwrap();
    let events = h.journal().task_events(&t.id).unwrap();
    let continued: Vec<_> = events
        .iter()
        .filter(|e| e.kind == "runtime.auxiliary_continued")
        .collect();
    assert_eq!(continued.len(), 1);
    assert_eq!(continued[0].payload["role"], "review");
    assert_eq!(continued[0].payload["max"], 4);
    assert_eq!(continued[0].payload["cause"], "failure");
    assert!(e
        .calls
        .lock()
        .unwrap()
        .iter()
        .any(|p| p.starts_with("An API error ended your last response") && p.contains("review")));
    let finished = events
        .iter()
        .find(|e| e.kind == "verification.finished")
        .unwrap();
    assert_eq!(finished.payload["summary"], "inspected");
    h.close_task(t).unwrap();
}

#[test]
fn a_reasoning_cut_in_review_resumes_with_a_short_read_only_prompt() {
    assert_review_reasoning_cuts(1);
}

#[test]
fn two_reasoning_cuts_end_the_review_after_one_continuation() {
    assert_review_reasoning_cuts(2);
}

fn assert_review_reasoning_cuts(cuts: usize) {
    let dir = tempdir();
    let repo = repo(dir.path());
    let h = harness(
        dir.path(),
        Arc::new(StaticApprover(Decision::Allow)),
        Arc::new(Collect::default()),
    );
    let mut task = h
        .create_task(&repo, "review-reasoning-cut", "HEAD")
        .unwrap();
    h.configure_runtime(
        &mut task,
        RuntimeOptions {
            verify: true,
            ..Default::default()
        },
    )
    .unwrap();
    review_always(&h, &task);
    let mut engine = Runtime::new(
        r#"{"status":"ready","summary":"verified from the retained evidence"}"#,
        &[],
    );
    engine.review_cuts = cuts;
    engine.review_output_cut = true;
    let result = h.run_turn(&mut task, "Review work", &mut engine);
    let calls = engine.calls.lock().unwrap();
    assert!(calls.iter().all(|p| !p.contains(REVIEW_REASONING_MARKER)));
    assert_eq!(
        calls.last().unwrap(),
        "Your response hit the output limit and was cut off. Continue your read-only review in small steps. Inspect any missing evidence with the read-only kernel, then return the requested verdict and report."
    );
    let events = h.journal().task_events(&task.id).unwrap();
    assert!(events.iter().any(|e| e.kind == "runtime.auxiliary_event"
        && e.payload["kind"] == "claude.reasoning"
        && e.payload["payload"]["text"] == REVIEW_REASONING_MARKER));
    let continued: Vec<_> = events
        .iter()
        .filter(|e| e.kind == "runtime.auxiliary_continued")
        .collect();
    assert_eq!(continued.len(), 1);
    let error = "moteur : réflexion coupée par la limite de sortie";
    assert_eq!(
        continued[0].payload,
        serde_json::json!({"role":"review","error":error,"attempt":1,"max":1,"cause":"output_cut"}),
    );
    if cuts == 1 {
        result.unwrap();
        assert!(events.iter().any(|e| e.kind == "verification.finished"
            && e.payload["summary"] == "verified from the retained evidence"));
    } else {
        assert_eq!(result.unwrap_err().to_string(), error);
        assert!(events
            .iter()
            .any(|e| e.kind == "runtime.auxiliary_finished" && e.payload["ok"] == false));
        assert!(!events.iter().any(|e| e.kind == "verification.finished"));
    }
    h.close_task(task).unwrap();
}

/// A reviewer that keeps calling after being refused is stopped, so it cannot spend without end.
#[test]
fn a_reviewer_that_keeps_calling_past_its_limit_is_stopped() {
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
    let mut t = h
        .create_task(&repo, "runtime-review-runaway", "HEAD")
        .unwrap();
    h.configure_runtime(
        &mut t,
        RuntimeOptions {
            verify: true,
            ..Default::default()
        },
    )
    .unwrap();
    review_with_cells(&h, &t, 2);
    let mut e = Runtime::new(r#"{"status":"ready","summary":"too late"}"#, &[]);
    e.review_persists = true;
    e.review_cells = vec!["print(0)".to_string(); 6];
    let error = h.run_turn(&mut t, "Review work", &mut e).unwrap_err();
    assert!(
        error
            .to_string()
            .contains("limite de cellules de vérification"),
        "{error}"
    );
    let events = h.journal().task_events(&t.id).unwrap();
    assert_eq!(
        events
            .iter()
            .filter(|e| e.kind == "runtime.auxiliary_denied")
            .count(),
        3
    );
    h.close_task(t).unwrap();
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
    review_always(&h, &t);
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
    assert!(termorcharness::analysis::analyze(&events)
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
    review_always(&h, &t);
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

/// A session the engine no longer has is not left with "restored separately" alone: the
/// refusal is journaled and the context is rebuilt from the journal for the new session.
#[test]
fn a_refused_restore_rebuilds_the_context() {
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
    let mut t = h.create_task(&repo, "runtime-refused", "HEAD").unwrap();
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
    second.refuse_restore = true;
    h.run_turn(&mut t, "Continue", &mut second).unwrap();
    let events = h.journal().events(&t.id, 0, u32::MAX).unwrap();
    assert!(events.iter().any(|e| e.kind == "runtime.resume_refused"));
    assert!(events.iter().any(|e| e.kind == "runtime.reconstructed"));
    assert!(!events.iter().any(|e| e.kind == "runtime.resumed"));
    let prompt = second.calls.lock().unwrap()[0].clone();
    assert!(
        prompt.contains("Conversation checkpoint") && prompt.contains("Remember CEDAR"),
        "{prompt}"
    );
    h.close_task(t).unwrap();
}

/// An engine already on a session of its own when the turn starts (Claude Code, whose new
/// session id is chosen ahead, after the host's load of the indexed one was refused) is not
/// on the indexed session: the context is rebuilt, never "restored separately" alone.
#[test]
fn an_engine_on_another_session_than_the_indexed_one_rebuilds_the_context() {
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
    let mut t = h
        .create_task(&repo, "runtime-other-session", "HEAD")
        .unwrap();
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
    second.session = Some("fresh-session".into());
    h.run_turn(&mut t, "Continue", &mut second).unwrap();
    let events = h.journal().events(&t.id, 0, u32::MAX).unwrap();
    assert!(events.iter().any(|e| e.kind == "runtime.reconstructed"));
    let prompt = second.calls.lock().unwrap()[0].clone();
    assert!(
        prompt.contains("Conversation checkpoint") && prompt.contains("Remember CEDAR"),
        "{prompt}"
    );
    h.close_task(t).unwrap();
}

/// A task whose message held a masked value never gets its session back, under
/// `runtime.context` either: the index still names it, but `native_session` does not, so
/// the context is rebuilt. The same after a rebase.
#[test]
fn a_barred_or_rebased_task_is_rebuilt_never_restored() {
    if python().is_none() {
        return;
    }
    for (id, first, between) in [
        (
            "runtime-barred",
            "Remember CEDAR, token ghp_abcdefghijklmnopqrstuvwxyz0123456789",
            None,
        ),
        ("runtime-rebased", "Remember CEDAR", Some("task.rebased")),
    ] {
        let dir = tempdir();
        let repo = repo(dir.path());
        let h = harness(
            dir.path(),
            Arc::new(StaticApprover(Decision::Allow)),
            Arc::new(Collect::default()),
        );
        let mut t = h.create_task(&repo, id, "HEAD").unwrap();
        h.configure_runtime(
            &mut t,
            RuntimeOptions {
                context: true,
                ..Default::default()
            },
        )
        .unwrap();
        let mut one = Runtime::new("", &[]);
        h.run_turn(&mut t, first, &mut one).unwrap();
        if let Some(kind) = between {
            h.journal()
                .append(&t.id, None, kind, serde_json::json!({}))
                .unwrap();
        }
        let mut two = Runtime::new("", &[]);
        h.run_turn(&mut t, "Continue", &mut two).unwrap();
        let events = h.journal().events(&t.id, 0, u32::MAX).unwrap();
        assert!(!events.iter().any(|e| e.kind == "runtime.resumed"), "{id}");
        assert!(
            events.iter().any(|e| e.kind == "runtime.reconstructed"),
            "{id}"
        );
        let prompt = two.calls.lock().unwrap()[0].clone();
        assert!(prompt.contains("Conversation checkpoint"), "{id}: {prompt}");
        h.close_task(t).unwrap();
    }
}

/// An engine whose session opens before its first prompt (`warm`: an ACP agent's
/// `session/new`; Claude Code's id, chosen before its process starts) has it journaled before
/// that prompt is sent: a crash right after the send still leaves the id to resume or delete.
#[test]
fn the_session_is_journaled_before_the_first_prompt_is_sent() {
    struct Opening {
        harness: Arc<termorcharness::Harness>,
        task: String,
        session: Option<String>,
        seen: Arc<Mutex<Option<bool>>>,
        actor: ScriptedEngine,
    }
    impl Engine for Opening {
        fn name(&self) -> &str {
            "opening"
        }
        fn loads_sessions(&self) -> bool {
            true
        }
        fn runtime_session(&self) -> Option<String> {
            self.session.clone()
        }
        fn warm(&mut self) -> Result<(), EngineError> {
            self.session = Some("W1".into());
            Ok(())
        }
        fn start_turn(&mut self, prompt: &str) -> Result<(), EngineError> {
            let events = self.harness.journal().task_events(&self.task).unwrap();
            let journaled = events
                .iter()
                .any(|e| e.kind == "engine.opening.session" && e.payload["sessionId"] == "W1");
            *self.seen.lock().unwrap() = Some(journaled);
            self.actor.start_turn(prompt)
        }
        fn next(&mut self, last: Option<ToolResult>) -> Result<EngineStep, EngineError> {
            self.actor.next(last)
        }
    }
    if python().is_none() {
        return;
    }
    let dir = tempdir();
    let repo = repo(dir.path());
    let h = Arc::new(harness(
        dir.path(),
        Arc::new(StaticApprover(Decision::Allow)),
        Arc::new(Collect::default()),
    ));
    let mut t = h.create_task(&repo, "session-first", "HEAD").unwrap();
    let seen = Arc::default();
    let mut engine = Opening {
        harness: Arc::clone(&h),
        task: t.id.clone(),
        session: None,
        seen: Arc::clone(&seen),
        actor: ScriptedEngine::from_cells(&[] as &[&str]),
    };
    h.run_turn(&mut t, "Bonjour", &mut engine).unwrap();
    assert_eq!(*seen.lock().unwrap(), Some(true));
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
    review_always(&h, &t);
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
        &["with open('receipt.txt', 'a', newline='') as f:\n    f.write('INIT\\n')"],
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
    review_always(&h, &t);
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

/// A task in full access with `engine.sandbox` off in a folder holding the data: its
/// reviewer would inherit that folder confined, so the review is refused before any
/// engine of it connects (no second app-server, no catalog written for it).
#[test]
fn a_reviewer_around_the_data_is_refused_before_its_engine_connects() {
    if python().is_none() {
        return;
    }
    let dir = tempdir();
    // The data the task's history never takes: its journal changes during the turn.
    std::fs::write(dir.path().join(".gitignore"), "data/\n").unwrap();
    let h = crate::support::harness_with_flags(
        dir.path(),
        &["engine.sandbox=off"],
        Arc::new(Collect::default()),
    );
    let mut t = h
        .create_task_in_folder_with(
            dir.path(),
            "runtime-around",
            termorcharness::permissions::PermissionMode::Full,
            None,
        )
        .unwrap();
    h.configure_runtime(
        &mut t,
        RuntimeOptions {
            verify: true,
            ..Default::default()
        },
    )
    .unwrap();
    review_always(&h, &t);
    let mut engine = Runtime::new(r#"{"status":"ready","summary":"no change"}"#, &[]);
    let auxiliaries = Arc::clone(&engine.auxiliaries);
    let error = h
        .run_turn(&mut t, "Review", &mut engine)
        .expect_err("le relecteur autour des données doit être refusé")
        .to_string();
    let events = h.journal().task_events(&t.id).unwrap();
    // Reached the reviewer: its verification started, then the folder was refused.
    assert!(
        events.iter().any(|e| e.kind == "verification.started"),
        "{error}"
    );
    let folder = termorcharness_platform::canonicalize(dir.path()).unwrap();
    assert!(
        error.contains("données de termorcharness") && error.contains(folder.to_str().unwrap()),
        "{error}"
    );
    assert!(!events.iter().any(|e| e.kind == "runtime.auxiliary_started"));
    assert_eq!(auxiliaries.load(std::sync::atomic::Ordering::SeqCst), 0);
    h.close_task(t).unwrap();
}

/// The bench build in its container (`--features tbench`, `TERMORCHARNESS_SANDBOX=container`,
/// Linux): the reviewer's kernel is the one child confined there, by Landlock
/// without namespaces. The path does not exist elsewhere (macOS, a product build).
#[track_caller]
fn bench_container_or_skip() -> bool {
    use termorcharness::sandbox;
    if sandbox::backend() != Some(sandbox::CONTAINER) {
        sandbox::testing::skip(format_args!(
            "teste le relecteur confiné du conteneur du banc (binaire `tbench`, \
             TERMORCHARNESS_SANDBOX=container, Linux) ; backend ici : {}",
            sandbox::backend().unwrap_or("aucun")
        ));
        return false;
    }
    true
}

/// Set in the child of the fail-closed test, run alone with a launcher that cannot confine.
const BROKEN_LAUNCHER_CHILD: &str = "TERMORCHARNESS_TEST_BROKEN_LAUNCHER";

/// What the reviewer's cell tries on the task, by relative and absolute path, in
/// its process and in a child: printed as `name=errno` lines.
const REVIEWER_PROBE: &str = r#"import errno, os, subprocess
T = os.getcwd()
def attempt(f):
    try:
        f()
        return 'ok'
    except OSError as e:
        return errno.errorcode.get(e.errno, str(e))
def child(command):
    if subprocess.run(['/bin/sh', '-c', command], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL).returncode:
        raise OSError(errno.EPERM, command)
r = {
    'read': attempt(lambda: open('data.csv').read()),
    'append': attempt(lambda: open('data.csv', 'a')),
    'abs_write': attempt(lambda: open(os.path.join(T, 'data.csv'), 'w')),
    'create': attempt(lambda: open('reviewer-write.txt', 'w')),
    'unlink': attempt(lambda: os.unlink('data.csv')),
    'rename': attempt(lambda: os.rename('data.csv', 'moved.csv')),
    'chmod': attempt(lambda: os.chmod('data.csv', 0o600)),
    'utime': attempt(lambda: os.utime('data.csv', (0, 0))),
    'child_write': attempt(lambda: child('echo x >> data.csv')),
    'scratch': attempt(lambda: open(os.path.join(os.environ['HOME'], 'notes.txt'), 'w').write('ok')),
}
print(' '.join(f'{k}={v}' for k, v in sorted(r.items())))
"#;

#[test]
fn in_the_bench_container_the_reviewer_runs_confined_and_cannot_write() {
    if !bench_container_or_skip() || std::env::var_os(BROKEN_LAUNCHER_CHILD).is_some() {
        return;
    }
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
    let mut t = h.create_task(&repo, "runtime-container", "HEAD").unwrap();
    h.configure_runtime(
        &mut t,
        RuntimeOptions {
            verify: true,
            ..Default::default()
        },
    )
    .unwrap();
    review_always(&h, &t);
    let data = t.worktree.path.join("data.csv");
    let before = (
        std::fs::read(&data).unwrap(),
        std::fs::metadata(&data).unwrap().permissions(),
        std::fs::metadata(&data).unwrap().modified().unwrap(),
    );
    let mut engine = Runtime::new(r#"{"status":"ready","summary":"no change"}"#, &[]);
    engine.review_cells = vec![REVIEWER_PROBE.into()];
    h.run_turn(&mut t, "Review only", &mut engine).unwrap();
    let events = h.journal().events(&t.id, 0, u32::MAX).unwrap();
    assert!(events
        .iter()
        .any(|e| e.kind == "runtime.auxiliary_started" && e.payload["role"] == "review"));
    let output = events
        .iter()
        .find(|e| e.kind == "runtime.auxiliary_result")
        .map(|e| {
            e.payload["output"]["stdout"]
                .as_str()
                .unwrap_or_default()
                .to_owned()
        })
        .unwrap();
    println!("{output}");
    for allowed in ["read=ok", "scratch=ok"] {
        assert!(output.contains(allowed), "{allowed}: {output}");
    }
    for denied in [
        "append=EACCES",
        "abs_write=EACCES",
        "create=EACCES",
        "unlink=EACCES",
        "rename=EACCES",
        "chmod=EPERM",
        "utime=EPERM",
        "child_write=EPERM",
    ] {
        assert!(output.contains(denied), "{denied}: {output}");
    }
    let after = (
        std::fs::read(&data).unwrap(),
        std::fs::metadata(&data).unwrap().permissions(),
        std::fs::metadata(&data).unwrap().modified().unwrap(),
    );
    assert_eq!(after, before);
    assert!(!t.worktree.path.join("reviewer-write.txt").exists());
    h.close_task(t).unwrap();
}

/// Fail closed: when the read-only kernel cannot be confined, the review is refused
/// before its engine or kernel starts, and nothing of the task changes. Run in a
/// child of its own: the confinement is probed once per process.
#[test]
fn in_the_bench_container_a_reviewer_that_cannot_be_confined_is_refused() {
    if !bench_container_or_skip() {
        return;
    }
    if std::env::var_os(BROKEN_LAUNCHER_CHILD).is_none() {
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "runtime::in_the_bench_container_a_reviewer_that_cannot_be_confined_is_refused",
                "--nocapture",
            ])
            .env(BROKEN_LAUNCHER_CHILD, "1")
            .env("TERMORCHARNESS_SANDBOX_LAUNCHER", "/bin/false")
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&output.stdout);
        // The child's record, refusal included, shown with --nocapture.
        println!("{stdout}");
        assert!(output.status.success(), "{stdout}");
        assert!(stdout.contains("1 passed"), "{stdout}");
        return;
    }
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
    let mut t = h.create_task(&repo, "runtime-refused", "HEAD").unwrap();
    h.configure_runtime(
        &mut t,
        RuntimeOptions {
            verify: true,
            ..Default::default()
        },
    )
    .unwrap();
    review_always(&h, &t);
    let mut engine = Runtime::new(r#"{"status":"ready","summary":"never"}"#, &[]);
    engine.review_write = true;
    let error = h
        .run_turn(&mut t, "Review only", &mut engine)
        .unwrap_err()
        .to_string();
    println!("{error}");
    assert!(
        error.contains("exigent un kernel réellement isolé en lecture seule"),
        "{error}"
    );
    assert!(error.contains("refusé"), "{error}");
    let events = h.journal().events(&t.id, 0, u32::MAX).unwrap();
    assert!(!events
        .iter()
        .any(|e| e.kind.starts_with("runtime.auxiliary")));
    assert!(!t.worktree.path.join("reviewer-write.txt").exists());
}

/// Set in the child of the credential test, run alone with fake Claude credentials.
const CREDENTIALS_CHILD: &str = "TERMORCHARNESS_TEST_CLAUDE_CREDENTIALS";

/// What a review cell sees of the Claude credentials: their names and how many values
/// carry the fake marker.
const CREDENTIAL_PROBE: &str = r#"import os
names = sorted(n for n in os.environ if n.upper().startswith(('ANTHROPIC', 'CLAUDE')))
values = sum(1 for v in os.environ.values() if 'FAKE-' in v)
print('credential_names=[%s] credential_values=%d' % (','.join(names), values))
"#;

/// The bench CLI removes the Claude credential from its own environment before any
/// kernel starts (`take_api_key`, `take_oauth_token`); a reviewer started later, whose
/// kernel is confined in the container, also drops every engine variable itself. So a
/// credential still in the harness process never reaches a review cell. Run in a child
/// whose environment holds fake values of both kinds.
#[test]
fn in_the_bench_container_the_reviewer_kernel_never_sees_a_claude_credential() {
    if !bench_container_or_skip() || std::env::var_os(BROKEN_LAUNCHER_CHILD).is_some() {
        return;
    }
    if std::env::var_os(CREDENTIALS_CHILD).is_none() {
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "runtime::in_the_bench_container_the_reviewer_kernel_never_sees_a_claude_credential",
                "--nocapture",
            ])
            .env(CREDENTIALS_CHILD, "1")
            .env("ANTHROPIC_API_KEY", "sk-ant-api03-FAKE-KEY")
            .env("CLAUDE_CODE_OAUTH_TOKEN", "sk-ant-oat01-FAKE-TOKEN")
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&output.stdout);
        println!("{stdout}");
        assert!(output.status.success(), "{stdout}");
        assert!(stdout.contains("1 passed"), "{stdout}");
        return;
    }
    if python().is_none() {
        return;
    }
    // The child's own environment does hold them: the probe below would see them unwrapped.
    assert!(std::env::var_os("CLAUDE_CODE_OAUTH_TOKEN").is_some());
    let dir = tempdir();
    let repo = repo(dir.path());
    let h = harness(
        dir.path(),
        Arc::new(StaticApprover(Decision::Allow)),
        Arc::new(Collect::default()),
    );
    let mut t = h.create_task(&repo, "runtime-credentials", "HEAD").unwrap();
    h.configure_runtime(
        &mut t,
        RuntimeOptions {
            verify: true,
            ..Default::default()
        },
    )
    .unwrap();
    review_always(&h, &t);
    let mut engine = Runtime::new(r#"{"status":"ready","summary":"no change"}"#, &[]);
    engine.review_cells = vec![CREDENTIAL_PROBE.into()];
    h.run_turn(&mut t, "Review only", &mut engine).unwrap();
    let events = h.journal().events(&t.id, 0, u32::MAX).unwrap();
    assert!(events
        .iter()
        .any(|e| e.kind == "runtime.auxiliary_started" && e.payload["role"] == "review"));
    let output = events
        .iter()
        .find(|e| e.kind == "runtime.auxiliary_result")
        .map(|e| {
            e.payload["output"]["stdout"]
                .as_str()
                .unwrap_or_default()
                .to_owned()
        })
        .unwrap();
    println!("{output}");
    assert!(
        output.contains("credential_names=[] credential_values=0"),
        "{output}"
    );
    h.close_task(t).unwrap();
}
