//! A provider's refusal decides what the loop does: a temporary limit or an overloaded server
//! is waited out and the same session goes on, a bounded number of times; a used-up quota or
//! a spending limit ends the turn at once, journaled with its kind for the host to relay or
//! wait.
use crate::support::{harness, repo, tempdir, Collect};
use orcharness_kernel::engine::{Engine, EngineError, EngineStep, ToolResult};
use orcharness_kernel::permissions::{Decision, StaticApprover};
use orcharness_kernel::refusal::Refusal;
use std::collections::VecDeque;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Refuses its first `refusals.len()` requests with each refusal in turn, then answers.
struct Refusing {
    refusals: VecDeque<Refusal>,
    current: Option<Refusal>,
    prompts: Vec<String>,
    /// Also flags each refused request as continuable, as Claude Code's overload is.
    continuable: bool,
    progress_after_refusal: bool,
    progress_due: bool,
    first_refusal: Option<std::sync::mpsc::Sender<()>>,
}

impl Refusing {
    fn new(refusals: Vec<Refusal>) -> Self {
        Self {
            refusals: refusals.into(),
            current: None,
            prompts: Vec::new(),
            continuable: false,
            progress_after_refusal: false,
            progress_due: false,
            first_refusal: None,
        }
    }
}

impl Engine for Refusing {
    fn name(&self) -> &str {
        "refusing"
    }
    fn start_turn(&mut self, prompt: &str) -> Result<(), EngineError> {
        self.prompts.push(prompt.into());
        self.progress_due = self.current.take().is_some() && self.progress_after_refusal;
        Ok(())
    }
    fn next(&mut self, _: Option<ToolResult>) -> Result<EngineStep, EngineError> {
        if std::mem::take(&mut self.progress_due) {
            return Ok(EngineStep::Say {
                text: "Recovered".into(),
            });
        }
        if self.current.is_none() {
            if let Some(refusal) = self.refusals.pop_front() {
                let text = format!("refusé : {}", refusal.kind());
                self.current = Some(refusal);
                if let Some(sent) = self.first_refusal.take() {
                    sent.send(()).unwrap();
                }
                return Err(EngineError(text));
            }
        }
        // The continuation of a refused request answers.
        self.current = None;
        Ok(EngineStep::Done)
    }
    fn refusal(&self) -> Option<Refusal> {
        self.current.clone()
    }
    fn continuable_failure(&self) -> bool {
        self.continuable && self.current.is_some()
    }
}

fn events(h: &orcharness_kernel::Harness, task: &str) -> Vec<orcharness_kernel::journal::Event> {
    h.journal().events(task, 0, 1000).unwrap()
}

#[test]
fn a_temporary_limit_is_waited_out_then_the_same_session_goes_on() {
    let dir = tempdir();
    let h = harness(
        dir.path(),
        Arc::new(StaticApprover(Decision::Allow)),
        Arc::new(Collect::default()),
    );
    let mut task = h.create_task(&repo(dir.path()), "rate-1", "HEAD").unwrap();
    let mut engine = Refusing::new(vec![Refusal::RateLimited {
        retry_after_ms: Some(300),
    }]);
    let started = Instant::now();
    h.run_turn(&mut task, "Travaille", &mut engine).unwrap();
    assert!(
        started.elapsed() >= Duration::from_millis(300),
        "the provider's delay is waited out"
    );
    assert_eq!(
        engine.prompts.len(),
        2,
        "one continuation of the same session"
    );
    let all = events(&h, "rate-1");
    let continued = all
        .iter()
        .find(|e| e.kind == "runtime.turn_continued")
        .expect("continued");
    assert_eq!(continued.payload["cause"], "rate_limited");
    assert_eq!(continued.payload["waitedMs"], 300);
    assert!(all.iter().any(|e| e.kind == "turn.finished"));
    assert!(!all.iter().any(|e| e.kind == "turn.failed"));
}

/// An overloaded or failing server (Codex's `serverOverloaded`, a 5xx, Claude Code's 529),
/// also when the engine flags it as continuable as Claude Code does: waited out with the
/// doubling wait, never continued at once, then the same session goes on.
fn an_overload_is_waited_out(id: &str, continuable: bool) {
    let dir = tempdir();
    let h = harness(
        dir.path(),
        Arc::new(StaticApprover(Decision::Allow)),
        Arc::new(Collect::default()),
    );
    let mut task = h.create_task(&repo(dir.path()), id, "HEAD").unwrap();
    let mut engine = Refusing::new(vec![Refusal::Overloaded]);
    engine.continuable = continuable;
    let started = Instant::now();
    h.run_turn(&mut task, "Travaille", &mut engine).unwrap();
    assert!(started.elapsed() >= Duration::from_secs(15), "{id}: waited");
    assert_eq!(engine.prompts.len(), 2, "{id}: the same session goes on");
    let all = events(&h, id);
    let continued = all
        .iter()
        .find(|e| e.kind == "runtime.turn_continued")
        .expect("continued");
    assert_eq!(continued.payload["cause"], "overloaded", "{id}");
    assert_eq!(continued.payload["waitedMs"], 15_000, "{id}");
    assert!(all.iter().any(|e| e.kind == "turn.finished"), "{id}");
    assert!(!all.iter().any(|e| e.kind == "turn.failed"), "{id}");
}

#[test]
fn an_overload_or_server_error_is_waited_out_then_the_same_session_goes_on() {
    an_overload_is_waited_out("overload-1", false);
}

#[test]
fn a_continuable_overload_is_waited_out_too() {
    an_overload_is_waited_out("overload-2", true);
}

#[test]
fn temporary_limits_are_retried_a_bounded_number_of_times() {
    let dir = tempdir();
    let h = harness(
        dir.path(),
        Arc::new(StaticApprover(Decision::Allow)),
        Arc::new(Collect::default()),
    );
    let mut task = h.create_task(&repo(dir.path()), "rate-2", "HEAD").unwrap();
    let limited = Refusal::RateLimited {
        retry_after_ms: Some(1),
    };
    let mut engine = Refusing::new(vec![limited; 10]);
    h.run_turn(&mut task, "Travaille", &mut engine).unwrap_err();
    let all = events(&h, "rate-2");
    let continued = all
        .iter()
        .filter(|e| e.kind == "runtime.turn_continued")
        .count();
    assert_eq!(continued, 4, "MAX_CONTINUED, then the turn fails");
    let failed = all.iter().find(|e| e.kind == "turn.failed").unwrap();
    assert_eq!(failed.payload["refusal"]["kind"], "rate_limited");
}

#[test]
fn temporary_limits_after_progress_get_a_fresh_continuation_budget() {
    let dir = tempdir();
    let h = harness(
        dir.path(),
        Arc::new(StaticApprover(Decision::Allow)),
        Arc::default(),
    );
    let mut task = h
        .create_task(&repo(dir.path()), "rate-separated", "HEAD")
        .unwrap();
    let limited = Refusal::RateLimited {
        retry_after_ms: Some(1),
    };
    let mut engine = Refusing::new(vec![limited; 5]);
    engine.progress_after_refusal = true;
    h.run_turn(&mut task, "Proceed", &mut engine).unwrap();
    let all = events(&h, "rate-separated");
    let tries: Vec<_> = all
        .iter()
        .filter(|e| e.kind == "runtime.turn_continued")
        .map(|e| e.payload["attempt"].clone())
        .collect();
    assert_eq!(tries, vec![serde_json::json!(1); 5]);
    assert!(all.iter().any(|e| e.kind == "turn.finished"));
}
#[test]
fn a_used_up_quota_or_a_spending_limit_ends_the_turn_at_once_with_its_kind() {
    for (id, refusal) in [
        (
            "quota-1",
            Refusal::Quota {
                limit: Some("seven_day".into()),
                resets_at_ms: Some(1_800_000_000_000),
            },
        ),
        ("spend-1", Refusal::SpendCap),
    ] {
        let dir = tempdir();
        let h = harness(
            dir.path(),
            Arc::new(StaticApprover(Decision::Allow)),
            Arc::new(Collect::default()),
        );
        let mut task = h.create_task(&repo(dir.path()), id, "HEAD").unwrap();
        let mut engine = Refusing::new(vec![refusal.clone()]);
        h.run_turn(&mut task, "Travaille", &mut engine).unwrap_err();
        assert_eq!(
            engine.prompts.len(),
            1,
            "{id}: never retried on the same account"
        );
        let all = events(&h, id);
        assert!(!all.iter().any(|e| e.kind == "runtime.turn_continued"));
        let failed = all.iter().find(|e| e.kind == "turn.failed").unwrap();
        assert_eq!(
            Refusal::from_payload(&failed.payload["refusal"]),
            Some(refusal),
            "{id}"
        );
    }
}

#[test]
fn a_stop_during_the_wait_ends_it_without_another_request() {
    let dir = tempdir();
    let h = harness(
        dir.path(),
        Arc::new(StaticApprover(Decision::Allow)),
        Arc::new(Collect::default()),
    );
    let mut task = h.create_task(&repo(dir.path()), "rate-3", "HEAD").unwrap();
    let control = task.turn_control();
    let mut engine = Refusing::new(vec![Refusal::RateLimited {
        retry_after_ms: Some(60_000),
    }]);
    // Under load, preparing the first checkpoint can take longer than a fixed delay.
    let (sent, refused) = std::sync::mpsc::channel();
    engine.first_refusal = Some(sent);
    let stopper = std::thread::spawn(move || {
        refused
            .recv()
            .expect("the engine refused the first request");
        let started = Instant::now();
        control.stop("stopped by the user");
        started
    });
    let ran = h.run_turn(&mut task, "Travaille", &mut engine);
    drop(engine.first_refusal.take());
    let started = stopper.join().unwrap();
    assert!(
        matches!(&ran, Err(orcharness_kernel::HarnessError::Stopped(reason)) if reason == "stopped by the user"),
        "{ran:?}"
    );
    assert!(
        started.elapsed() < Duration::from_secs(10),
        "the wait ended at the stop"
    );
    assert_eq!(engine.prompts.len(), 1, "no request after the stop");
    assert!(!events(&h, "rate-3")
        .iter()
        .any(|event| event.kind == "runtime.turn_continued"));
}

/// Refused by the model and then by its fallback, `refusals` times in a row: such a refusal
/// follows what the session read (harness-v2, 04/12/2026), so each one asks for a new session.
struct RefusedEverywhere {
    refusals: u32,
    refused: bool,
    prompts: Vec<String>,
    resets: u32,
}

impl Engine for RefusedEverywhere {
    fn name(&self) -> &str {
        "refused-everywhere"
    }
    fn start_turn(&mut self, prompt: &str) -> Result<(), EngineError> {
        self.prompts.push(prompt.into());
        self.refused = false;
        Ok(())
    }
    fn reset_context(&mut self) -> Result<(), EngineError> {
        self.resets += 1;
        Ok(())
    }
    fn next(&mut self, _: Option<ToolResult>) -> Result<EngineStep, EngineError> {
        if !self.refused && self.refusals > 0 {
            self.refusals -= 1;
            self.refused = true;
            return Err(EngineError(
                "tour Claude en échec : safeguards flagged".into(),
            ));
        }
        Ok(EngineStep::Done)
    }
    fn refused_by_every_model(&self) -> bool {
        self.refused
    }
}

#[test]
fn a_turn_every_model_refused_goes_on_in_a_new_session_twice_at_most() {
    for (id, refusals, finished) in [("refused-1", 1, true), ("refused-3", 3, false)] {
        let dir = tempdir();
        let h = harness(
            dir.path(),
            Arc::new(StaticApprover(Decision::Allow)),
            Arc::new(Collect::default()),
        );
        let mut task = h.create_task(&repo(dir.path()), id, "HEAD").unwrap();
        let mut engine = RefusedEverywhere {
            refusals,
            refused: false,
            prompts: Vec::new(),
            resets: 0,
        };
        let result = h.run_turn(&mut task, "Travaille", &mut engine);
        assert_eq!(result.is_ok(), finished, "{id}: {result:?}");
        let restarts = refusals.min(2);
        assert_eq!(engine.resets, restarts, "{id}: one new session per refusal");
        let restart = &engine.prompts[1];
        assert!(
            restart.contains("ended on a model refusal"),
            "{id}: {restart}"
        );
        assert!(
            restart.contains("do everything that remains"),
            "{id}: {restart}"
        );
        assert!(restart.ends_with("Travaille"), "{id}: the request again");
        let all = events(&h, id);
        let continued: Vec<_> = all
            .iter()
            .filter(|e| e.kind == "runtime.turn_continued")
            .collect();
        assert_eq!(continued.len(), restarts as usize, "{id}");
        assert_eq!(continued[0].payload["cause"], "model_refusal", "{id}");
        assert_eq!(continued[0].payload["newSession"], true, "{id}");
        let ended = if finished {
            "turn.finished"
        } else {
            "turn.failed"
        };
        assert!(all.iter().any(|e| e.kind == ended), "{id}");
    }
}
