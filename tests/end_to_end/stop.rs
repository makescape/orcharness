//! A stop of the turn (`TurnControl::stop`: close, delete, a revoked system) is seen within
//! `STOP_POLL` wherever the turn waits: on a silent engine, on a silent sub-agent, in line
//! for a place. The task reopened takes the next message. An interruption of the cell is
//! said to the model in words.
use crate::support::{repo, tempdir, Collect};
use codeharness::engine::{Engine, EngineError, EngineStep, ScriptedEngine, ToolResult};
use codeharness::permissions::{Decision, PermissionMode, StaticApprover};
use codeharness::{Harness, HarnessConfig, HarnessError};
use serde_json::json;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// How long a silent fake lives, whatever production clock the harness keeps: past it the
/// fake ends its turn by itself, so a stop that is not seen fails the test instead of hanging it.
const LIFETIME: Duration = Duration::from_secs(20);
/// What "at once" means here, counted from the stop itself: the fakes look at their guard
/// every 50 ms and have nothing to clean up, so what is left is `STOP_POLL` at most and the
/// turn's checkpoint, with room for a loaded machine. A regression past `STOP_POLL` fails.
const PROMPTLY: Duration = Duration::from_millis(1000 + 700);

fn open(dir: &Path, adjust: impl FnOnce(&mut HarnessConfig)) -> Harness {
    let mut config = HarnessConfig::new(dir.join("data"));
    adjust(&mut config);
    Harness::open(
        config,
        Arc::new(StaticApprover(Decision::Allow)),
        Arc::new(Collect::default()),
    )
    .unwrap()
}

/// Says what it was given, then goes silent like a driver waiting on a process that sends
/// nothing; as the real engines do, it watches the turn's stop (`watch_stop`) while it
/// waits, once its prompt was taken (at once here), and returns the stop's reason.
struct Silent {
    said: Vec<String>,
    until: Option<Instant>,
    stop: codeharness::engine::StopProbe,
    /// Two stops raised from inside this engine's wait, so the harness cannot see the first
    /// between two steps: the first, then, right after the probe saw it and before this
    /// engine returns, a second of another reason (a close overwriting the stop of a
    /// worker's coordinator).
    restop: Option<Restop>,
}

const FIRST_STOP: &str = "la session qui a lancé ce travailleur a été arrêtée";

struct Restop {
    control: codeharness::harness::TurnControl,
    /// Set once the second stop was raised.
    second: Arc<std::sync::atomic::AtomicBool>,
}

impl Silent {
    fn saying(said: &[&str]) -> Self {
        Self {
            said: said.iter().map(|s| (*s).to_owned()).collect(),
            until: None,
            stop: Default::default(),
            restop: None,
        }
    }

    fn stopped_twice(
        mut self,
        control: codeharness::harness::TurnControl,
        second: Arc<std::sync::atomic::AtomicBool>,
    ) -> Self {
        self.restop = Some(Restop { control, second });
        self
    }
}

impl Engine for Silent {
    fn name(&self) -> &str {
        "silent"
    }

    fn start_turn(&mut self, _consigne: &str) -> Result<(), EngineError> {
        self.until = Some(Instant::now() + LIFETIME);
        Ok(())
    }

    fn watch_stop(&mut self, stop: codeharness::engine::StopProbe) {
        self.stop = stop;
    }

    fn next(&mut self, _last: Option<ToolResult>) -> Result<EngineStep, EngineError> {
        if !self.said.is_empty() {
            return Ok(EngineStep::Say {
                text: self.said.remove(0),
            });
        }
        if let Some(restop) = &self.restop {
            std::thread::sleep(Duration::from_millis(100));
            restop.control.stop(FIRST_STOP);
        }
        while self.until.is_some_and(|until| Instant::now() < until) {
            if let Err(error) = self.stop.check() {
                if let Some(restop) = self.restop.take() {
                    restop.control.stop("la session a été fermée");
                    restop
                        .second
                        .store(true, std::sync::atomic::Ordering::SeqCst);
                }
                return Err(error);
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        self.until = None;
        Ok(EngineStep::Done)
    }
}

fn stop_after(
    control: codeharness::harness::TurnControl,
    after: Duration,
) -> std::thread::JoinHandle<Instant> {
    std::thread::spawn(move || {
        std::thread::sleep(after);
        control.stop("la session a été fermée");
        Instant::now()
    })
}

/// How long the turn took to end after the stop.
fn since_stop(stop: std::thread::JoinHandle<Instant>) -> Duration {
    let ended = Instant::now();
    ended.saturating_duration_since(stop.join().unwrap())
}

fn kinds(harness: &Harness, task: &str) -> Vec<String> {
    harness
        .journal()
        .task_events(task)
        .unwrap()
        .into_iter()
        .map(|e| e.kind)
        .collect()
}

#[test]
fn a_stop_ends_a_turn_whose_engine_is_silent_and_the_reopened_task_takes_the_next_message() {
    let dir = tempdir();
    let repo = repo(dir.path());
    let harness = open(dir.path(), |_| {});
    let mut task = harness
        .create_task_with(&repo, "stop-silent", "HEAD", PermissionMode::Full, None)
        .unwrap();
    let stop = stop_after(task.turn_control(), Duration::from_millis(300));
    let ran = harness.run_turn(&mut task, "Réfléchis longtemps", &mut Silent::saying(&[]));
    let after = since_stop(stop);
    assert!(after < PROMPTLY, "ended {after:?} after the stop");
    assert!(matches!(ran, Err(HarnessError::Stopped(_))), "{ran:?}");
    // The same end as a stop seen between two steps: checkpointed, failed as interrupted.
    let kinds = kinds(&harness, "stop-silent");
    assert!(
        kinds.contains(&"checkpoint.created".to_owned()),
        "{kinds:?}"
    );
    let failed = harness
        .journal()
        .task_events("stop-silent")
        .unwrap()
        .into_iter()
        .rfind(|e| e.kind == "turn.failed")
        .unwrap();
    assert_eq!(failed.payload["reason"], "interrupted");
    harness.close_task(task).unwrap();

    // As the host does after a close: the task reopened has a new control, and runs.
    let mut task = harness.reopen_task("stop-silent").unwrap().task;
    let mut engine = ScriptedEngine::new(vec![EngineStep::Say {
        text: "Reprise.".into(),
    }]);
    let summary = harness
        .run_turn(&mut task, "Continue", &mut engine)
        .unwrap();
    assert_eq!(summary.messages, ["Reprise."]);
    harness.close_task(task).unwrap();
}

/// Sub-agents whose engines say a word, then fall silent; with a control, each stops it
/// again under another reason once it saw the first stop.
struct SilentAgents(
    Option<(
        codeharness::harness::TurnControl,
        Arc<std::sync::atomic::AtomicBool>,
    )>,
);

impl codeharness::harness::AgentSource for SilentAgents {
    fn connect(
        &self,
        _engine: &str,
        _worktree: &Path,
        _notes: &str,
        _rules: Option<&str>,
    ) -> Result<Box<dyn Engine>, String> {
        let silent = Silent::saying(&["Half of the audit is done."]);
        Ok(Box::new(match &self.0 {
            Some((control, second)) => silent.stopped_twice(control.clone(), Arc::clone(second)),
            None => silent,
        }))
    }

    fn home_engine(&self) -> &str {
        "silent"
    }
}

#[test]
fn a_stop_reaches_a_silent_sub_agent_and_what_it_said_comes_back() {
    let dir = tempdir();
    let repo = repo(dir.path());
    let harness = open(dir.path(), |_| {});
    let mut task = harness
        .create_task_with(&repo, "stop-agents", "HEAD", PermissionMode::Full, None)
        .unwrap();
    task.set_agents(Arc::new(SilentAgents(None)));
    let mut engine = ScriptedEngine::new(vec![EngineStep::UseTool {
        id: "d1".into(),
        name: "delegate".into(),
        input: json!({ "agents": [
            { "engine": "silent", "title": "Audit", "prompt": "Audite" },
            { "engine": "silent", "title": "Revue", "prompt": "Relis" },
        ] }),
    }]);
    let stop = stop_after(task.turn_control(), Duration::from_millis(300));
    let ran = harness.run_turn(&mut task, "Délègue", &mut engine);
    let after = since_stop(stop);
    assert!(after < PROMPTLY, "ended {after:?} after the stop");
    assert!(matches!(ran, Err(HarnessError::Stopped(_))), "{ran:?}");
    let events = harness.journal().task_events("stop-agents").unwrap();
    let result = events.iter().find(|e| e.kind == "tool.result").unwrap();
    let output = result.payload["output"].as_str().unwrap();
    for title in ["Audit", "Revue"] {
        assert!(
            output.contains(&format!(
                "=== silent · {title} (FAILED) ===\nHalf of the audit is done.\n\n[Stopped before its report (la session a été fermée)"
            )),
            "{output}"
        );
    }
    assert_eq!(
        events.iter().filter(|e| e.kind == "agent.finished").count(),
        2
    );
    harness.close_task(task).unwrap();
}

#[test]
fn a_stop_takes_a_turn_out_of_the_line_for_its_engine() {
    let dir = tempdir();
    let repo = repo(dir.path());
    let harness = Arc::new(open(dir.path(), |config| {
        config.max_agents.insert("silent".into(), 1);
    }));
    let mut holder = harness
        .create_task_with(&repo, "stop-holder", "HEAD", PermissionMode::Full, None)
        .unwrap();
    let mut waiting = harness
        .create_task_with(&repo, "stop-waiting", "HEAD", PermissionMode::Full, None)
        .unwrap();
    // The holder keeps the only place until it is stopped, at the end.
    let holder_control = holder.turn_control();
    let held = {
        let harness = Arc::clone(&harness);
        std::thread::spawn(move || {
            let _ = harness.run_turn(&mut holder, "Garde la place", &mut Silent::saying(&[]));
            harness.close_task(holder).unwrap();
        })
    };
    let deadline = Instant::now() + LIFETIME;
    while !kinds(&harness, "stop-holder").contains(&"turn.started".to_owned()) {
        assert!(Instant::now() < deadline, "the holder never started");
        std::thread::sleep(Duration::from_millis(20));
    }
    std::thread::sleep(Duration::from_millis(100));
    let stop = stop_after(waiting.turn_control(), Duration::from_millis(300));
    let ran = harness.run_turn(&mut waiting, "Attends ta place", &mut Silent::saying(&[]));
    let elapsed = since_stop(stop);
    holder_control.stop("fin du test");
    held.join().unwrap();
    assert!(elapsed < PROMPTLY, "ended {elapsed:?} after the stop");
    assert!(matches!(ran, Err(HarnessError::Stopped(_))), "{ran:?}");
    let kinds = kinds(&harness, "stop-waiting");
    assert!(kinds.contains(&"turn.queued".to_owned()), "{kinds:?}");
    assert!(!kinds.contains(&"turn.placed".to_owned()), "{kinds:?}");
    harness.close_task(waiting).unwrap();
}

/// A native engine whose own tools may still run, and that never confirms they stopped.
struct NativeSilent(Silent);

impl Engine for NativeSilent {
    fn name(&self) -> &str {
        "native-silent"
    }

    fn uses_native_tools(&self) -> bool {
        true
    }

    fn execution_confirmed_stopped(&self) -> bool {
        false
    }

    fn start_turn(&mut self, consigne: &str) -> Result<(), EngineError> {
        self.0.start_turn(consigne)
    }

    fn watch_stop(&mut self, stop: codeharness::engine::StopProbe) {
        self.0.watch_stop(stop);
    }

    fn next(&mut self, last: Option<ToolResult>) -> Result<EngineStep, EngineError> {
        self.0.next(last)
    }
}

/// Finding 2 of the second review: a stopped native turn is finalized once, and its
/// worktree is checkpointed only if the engine confirms its own tools stopped.
#[test]
fn a_stopped_native_turn_is_not_checkpointed_while_its_tools_may_run() {
    let dir = tempdir();
    let repo = repo(dir.path());
    let harness = open(dir.path(), |_| {});
    let mut task = harness
        .create_task_with(&repo, "stop-native", "HEAD", PermissionMode::Full, None)
        .unwrap();
    stop_after(task.turn_control(), Duration::from_millis(300));
    let ran = harness.run_turn(
        &mut task,
        "Travaille",
        &mut NativeSilent(Silent::saying(&[])),
    );
    assert!(matches!(ran, Err(HarnessError::Stopped(_))), "{ran:?}");
    let kinds = kinds(&harness, "stop-native");
    assert!(
        !kinds.contains(&"checkpoint.created".to_owned()),
        "{kinds:?}"
    );
    assert!(
        kinds.contains(&"engine.execution_unconfirmed".to_owned()),
        "{kinds:?}"
    );
    assert_eq!(
        kinds.iter().filter(|k| *k == "turn.failed").count(),
        1,
        "{kinds:?}"
    );
    harness.close_task(task).unwrap();
}

/// Says whether a prompt was ever sent to it.
struct Records(Arc<std::sync::atomic::AtomicBool>);

impl Engine for Records {
    fn name(&self) -> &str {
        "silent"
    }
    fn start_turn(&mut self, _consigne: &str) -> Result<(), EngineError> {
        self.0.store(true, std::sync::atomic::Ordering::SeqCst);
        Ok(())
    }
    fn next(&mut self, _last: Option<ToolResult>) -> Result<EngineStep, EngineError> {
        Ok(EngineStep::Say {
            text: "Rapport.".into(),
        })
    }
}

/// Sub-agents whose engine takes 600 ms to connect.
struct SlowAgents(Arc<std::sync::atomic::AtomicBool>);

impl codeharness::harness::AgentSource for SlowAgents {
    fn connect(
        &self,
        _engine: &str,
        _worktree: &Path,
        _notes: &str,
        _rules: Option<&str>,
    ) -> Result<Box<dyn Engine>, String> {
        std::thread::sleep(Duration::from_millis(600));
        Ok(Box::new(Records(Arc::clone(&self.0))))
    }

    fn home_engine(&self) -> &str {
        "silent"
    }
}

/// A parent stopped while its sub-agent's engine connects: the sub-agent's prompt is
/// never sent.
#[test]
fn a_sub_agent_whose_parent_stopped_while_it_connected_sends_no_prompt() {
    let dir = tempdir();
    let repo = repo(dir.path());
    let harness = open(dir.path(), |_| {});
    let mut task = harness
        .create_task_with(&repo, "stop-connect", "HEAD", PermissionMode::Full, None)
        .unwrap();
    let sent = Arc::new(std::sync::atomic::AtomicBool::new(false));
    task.set_agents(Arc::new(SlowAgents(Arc::clone(&sent))));
    let mut engine = ScriptedEngine::new(vec![EngineStep::UseTool {
        id: "d1".into(),
        name: "delegate".into(),
        input: json!({ "agents": [{ "engine": "silent", "title": "Audit", "prompt": "Audite" }] }),
    }]);
    let stop = stop_after(task.turn_control(), Duration::from_millis(200));
    let ran = harness.run_turn(&mut task, "Délègue", &mut engine);
    stop.join().unwrap();
    assert!(matches!(ran, Err(HarnessError::Stopped(_))), "{ran:?}");
    assert!(!sent.load(std::sync::atomic::Ordering::SeqCst));
    harness.close_task(task).unwrap();
}

/// Fourth review, blocking finding: a worker's engine returns on its coordinator's stop,
/// then the session's close replaces that stop with its own reason before the turn looks.
/// The turn still ends as stopped: checkpointed, failed as `interrupted` (which is what
/// `worker_status` reads to not call a closed worker finished).
#[test]
fn a_second_stop_of_another_reason_still_ends_the_turn_as_stopped() {
    let dir = tempdir();
    let repo = repo(dir.path());
    let harness = open(dir.path(), |_| {});
    let mut task = harness
        .create_task_with(&repo, "stop-twice", "HEAD", PermissionMode::Full, None)
        .unwrap();
    let second = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let mut engine = Silent::saying(&[]).stopped_twice(task.turn_control(), Arc::clone(&second));
    let ran = harness.run_turn(&mut task, "Travaille", &mut engine);
    assert!(
        second.load(std::sync::atomic::Ordering::SeqCst),
        "no second stop"
    );
    // The reason the engine saw, not the one that replaced it.
    assert!(
        matches!(&ran, Err(HarnessError::Stopped(reason)) if reason == FIRST_STOP),
        "{ran:?}"
    );
    let events = harness.journal().task_events("stop-twice").unwrap();
    assert!(
        events.iter().any(|e| e.kind == "checkpoint.created"),
        "{:?}",
        events.iter().map(|e| &e.kind).collect::<Vec<_>>()
    );
    let ends: Vec<_> = events
        .iter()
        .filter(|e| matches!(e.kind.as_str(), "turn.finished" | "turn.failed"))
        .collect();
    assert_eq!(ends.len(), 1, "{ends:?}");
    assert_eq!(ends[0].kind, "turn.failed");
    assert_eq!(ends[0].payload["reason"], "interrupted");
    harness.close_task(task).unwrap();
}

/// The same race for a sub-agent of `delegate`: its report still says it was stopped.
#[test]
fn a_second_stop_of_another_reason_still_reports_a_sub_agent_stopped() {
    let dir = tempdir();
    let repo = repo(dir.path());
    let harness = open(dir.path(), |_| {});
    let mut task = harness
        .create_task_with(
            &repo,
            "stop-twice-agents",
            "HEAD",
            PermissionMode::Full,
            None,
        )
        .unwrap();
    let second = Arc::new(std::sync::atomic::AtomicBool::new(false));
    task.set_agents(Arc::new(SilentAgents(Some((
        task.turn_control(),
        Arc::clone(&second),
    )))));
    let mut engine = ScriptedEngine::new(vec![EngineStep::UseTool {
        id: "d1".into(),
        name: "delegate".into(),
        input: json!({ "agents": [{ "engine": "silent", "title": "Audit", "prompt": "Audite" }] }),
    }]);
    let ran = harness.run_turn(&mut task, "Délègue", &mut engine);
    assert!(
        second.load(std::sync::atomic::Ordering::SeqCst),
        "no second stop"
    );
    assert!(matches!(ran, Err(HarnessError::Stopped(_))), "{ran:?}");
    let events = harness.journal().task_events("stop-twice-agents").unwrap();
    let result = events.iter().find(|e| e.kind == "tool.result").unwrap();
    let output = result.payload["output"].as_str().unwrap();
    assert!(
        output.contains(&format!(
            "=== silent · Audit (FAILED) ===\nHalf of the audit is done.\n\n[Stopped before its report ({FIRST_STOP})"
        )),
        "{output}"
    );
    harness.close_task(task).unwrap();
}
