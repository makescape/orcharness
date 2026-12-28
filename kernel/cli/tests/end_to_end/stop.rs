//! A stop of the turn (`TurnControl::stop`: close, delete, a revoked system) is seen within
//! `STOP_POLL` wherever the turn waits: on a silent engine, on a silent sub-agent, in line
//! for a place. The task reopened takes the next message. An interruption of the cell is
//! said to the model in words.
use crate::support::{repo, tempdir, Collect};
use orcharness_kernel::engine::{Engine, EngineError, EngineStep, ScriptedEngine, ToolResult};
use orcharness_kernel::permissions::{Decision, PermissionMode, StaticApprover};
use orcharness_kernel::{Harness, HarnessConfig, HarnessError};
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
    stop: orcharness_kernel::engine::StopProbe,
    waiting: Option<std::sync::mpsc::Sender<()>>,
    /// Two stops raised from inside this engine's wait, so the harness cannot see the first
    /// between two steps: the first, then, right after the probe saw it and before this
    /// engine returns, a second of another reason (a close overwriting the stop of a
    /// worker's coordinator).
    restop: Option<Restop>,
}

const FIRST_STOP: &str = "the session that started this worker was stopped";

struct Restop {
    control: orcharness_kernel::harness::TurnControl,
    /// Set once the second stop was raised.
    second: Arc<std::sync::atomic::AtomicBool>,
}

impl Silent {
    fn saying(said: &[&str]) -> Self {
        Self {
            said: said.iter().map(|s| (*s).to_owned()).collect(),
            until: None,
            stop: Default::default(),
            waiting: None,
            restop: None,
        }
    }

    fn stopped_twice(
        mut self,
        control: orcharness_kernel::harness::TurnControl,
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

    fn watch_stop(&mut self, stop: orcharness_kernel::engine::StopProbe) {
        self.stop = stop;
    }

    fn next(&mut self, _last: Option<ToolResult>) -> Result<EngineStep, EngineError> {
        if !self.said.is_empty() {
            return Ok(EngineStep::Say {
                text: self.said.remove(0),
            });
        }
        if let Some(waiting) = self.waiting.take() {
            waiting.send(()).unwrap();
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
    control: orcharness_kernel::harness::TurnControl,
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
    let (waiting, ready) = std::sync::mpsc::channel();
    let mut engine = Silent {
        waiting: Some(waiting),
        ..Silent::saying(&[])
    };
    let control = task.turn_control();
    let stop = std::thread::spawn(move || {
        ready.recv_timeout(LIFETIME).expect("engine did not start");
        control.stop("la session a été fermée");
        Instant::now()
    });
    let ran = harness.run_turn(&mut task, "Réfléchis longtemps", &mut engine);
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
enum SilentAgents {
    Waiting(std::sync::mpsc::Sender<()>),
    Restop(
        orcharness_kernel::harness::TurnControl,
        Arc<std::sync::atomic::AtomicBool>,
    ),
}

impl orcharness_kernel::harness::AgentSource for SilentAgents {
    fn connect(
        &self,
        _engine: &str,
        _worktree: &Path,
        _notes: &str,
        _rules: Option<&str>,
    ) -> Result<Box<dyn Engine>, String> {
        let silent = Silent::saying(&["Half of the audit is done."]);
        Ok(Box::new(match self {
            Self::Restop(control, second) => {
                silent.stopped_twice(control.clone(), Arc::clone(second))
            }
            Self::Waiting(ready) => Silent {
                waiting: Some(ready.clone()),
                ..silent
            },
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
    let (ready, waiting) = std::sync::mpsc::channel();
    task.set_agents(Arc::new(SilentAgents::Waiting(ready)));
    let mut engine = ScriptedEngine::new(vec![EngineStep::UseTool {
        id: "d1".into(),
        name: "delegate".into(),
        input: json!({ "agents": [
            { "engine": "silent", "title": "Audit", "prompt": "Audite" },
            { "engine": "silent", "title": "Revue", "prompt": "Relis" },
        ] }),
    }]);
    let control = task.turn_control();
    let stop = std::thread::spawn(move || {
        // Both engines must be waiting in next() after the harness recorded their words.
        for _ in 0..2 {
            waiting
                .recv_timeout(LIFETIME)
                .expect("a sub-agent never went silent");
        }
        control.stop("la session a été fermée");
        Instant::now()
    });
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

    fn watch_stop(&mut self, stop: orcharness_kernel::engine::StopProbe) {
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

impl orcharness_kernel::harness::AgentSource for SlowAgents {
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
    task.set_agents(Arc::new(SilentAgents::Restop(
        task.turn_control(),
        Arc::clone(&second),
    )));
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

/// The user's Stop as the host raises it (`harness_stop`): a stop of the admitted turn alone.
const USER_STOP: &str = "stopped by the user";

#[cfg(any(target_os = "macos", target_os = "linux"))]
fn stop_admitted_after(
    control: orcharness_kernel::harness::TurnControl,
    after: Duration,
) -> std::thread::JoinHandle<Instant> {
    std::thread::spawn(move || {
        std::thread::sleep(after);
        assert!(control.stop_admitted(USER_STOP), "no turn admitted");
        Instant::now()
    })
}

fn ends(harness: &Harness, task: &str) -> Vec<orcharness_kernel::journal::Event> {
    harness
        .journal()
        .task_events(task)
        .unwrap()
        .into_iter()
        .filter(|e| matches!(e.kind.as_str(), "turn.finished" | "turn.failed"))
        .collect()
}

/// The first reason of an admitted turn's stop holds, whatever comes after: read through
/// the probe an engine watches, with nothing running, so no timing decides it.
#[test]
fn the_first_reason_of_a_user_stop_holds() {
    let control = orcharness_kernel::harness::TurnControl::default();
    let admitted = control.admit();
    assert!(control.stop_admitted(USER_STOP));
    assert!(control.stop_admitted("un second arrêt"));
    let seen = control.stop_probe().check().unwrap_err();
    assert!(seen.0.contains(USER_STOP), "{}", seen.0);
    assert!(!seen.0.contains("second"), "{}", seen.0);
    drop(admitted);
    assert!(
        control.stop_probe().check().is_ok(),
        "gone with its admission"
    );
}

/// The user's Stop during a silent inference: seen within `STOP_POLL`, the turn ends by the
/// stopped path (checkpoint, `turn.failed` as `interrupted`, the reason in its error), and
/// the same task, never closed, runs its next turn to its end. A second Stop of the same
/// turn changes nothing.
#[test]
fn a_user_stop_ends_the_turn_and_the_same_task_runs_the_next_one() {
    let dir = tempdir();
    let repo = repo(dir.path());
    let harness = open(dir.path(), |_| {});
    let mut task = harness
        .create_task_with(&repo, "user-stop", "HEAD", PermissionMode::Full, None)
        .unwrap();
    let control = task.turn_control();
    let admitted = control.admit();
    // Both stops are raised back to back, before the engine can look at the first: the
    // reason the turn ends with is then the first one kept, not the first one seen.
    let (waiting, ready) = std::sync::mpsc::channel();
    let mut engine = Silent {
        waiting: Some(waiting),
        ..Silent::saying(&[])
    };
    let (second, stop) = {
        let control = control.clone();
        let (said, second) = std::sync::mpsc::channel();
        let stop = std::thread::spawn(move || {
            ready.recv_timeout(LIFETIME).expect("engine did not start");
            assert!(control.stop_admitted(USER_STOP), "no turn admitted");
            said.send(control.stop_admitted("un second arrêt")).unwrap();
            Instant::now()
        });
        (second, stop)
    };
    let ran = harness.run_turn(&mut task, "Réfléchis", &mut engine);
    let after = since_stop(stop);
    assert!(after < PROMPTLY, "ended {after:?} after the stop");
    assert!(
        matches!(&ran, Err(HarnessError::Stopped(reason)) if reason == USER_STOP),
        "{ran:?}"
    );
    assert!(second.recv().unwrap(), "the turn was still admitted");
    drop(admitted);
    let kinds = kinds(&harness, "user-stop");
    assert!(
        kinds.contains(&"checkpoint.created".to_owned()),
        "{kinds:?}"
    );
    let failed = ends(&harness, "user-stop");
    assert_eq!(failed.len(), 1);
    assert_eq!(failed[0].kind, "turn.failed");
    assert_eq!(failed[0].payload["reason"], "interrupted");
    assert_eq!(
        failed[0].payload["error"],
        format!("turn stopped before its end: {USER_STOP}")
    );

    let _admitted = control.admit();
    let mut engine = ScriptedEngine::new(vec![EngineStep::Say {
        text: "Reprise.".into(),
    }]);
    let summary = harness
        .run_turn(&mut task, "Continue", &mut engine)
        .unwrap();
    assert_eq!(summary.messages, ["Reprise."]);
    assert_eq!(ends(&harness, "user-stop")[1].kind, "turn.finished");
    harness.close_task(task).unwrap();
}

/// A Stop with no turn admitted, or once the admitted turn ended, is not kept: the next turn
/// runs to its end.
#[test]
fn a_user_stop_between_two_turns_does_not_reach_the_next_one() {
    let dir = tempdir();
    let repo = repo(dir.path());
    let harness = open(dir.path(), |_| {});
    let mut task = harness
        .create_task_with(&repo, "user-stop-idle", "HEAD", PermissionMode::Full, None)
        .unwrap();
    let control = task.turn_control();
    assert!(!control.stop_admitted(USER_STOP));
    let say = |text: &str| {
        ScriptedEngine::new(vec![EngineStep::Say {
            text: text.to_owned(),
        }])
    };
    {
        let _admitted = control.admit();
        harness.run_turn(&mut task, "Un", &mut say("Un.")).unwrap();
        // The turn ended, the host has not let it go yet: the Stop lands on that turn.
        assert!(control.stop_admitted(USER_STOP));
    }
    assert!(!control.stop_admitted(USER_STOP));
    let _admitted = control.admit();
    let summary = harness
        .run_turn(&mut task, "Deux", &mut say("Deux."))
        .unwrap();
    assert_eq!(summary.messages, ["Deux."]);
    let ends = ends(&harness, "user-stop-idle");
    assert_eq!(ends.len(), 2);
    assert!(ends.iter().all(|e| e.kind == "turn.finished"), "{ends:?}");
    harness.close_task(task).unwrap();
}

/// The stop for good its present callers raise (a revoked system, a stopped plan, a worker,
/// a reset) is not lifted by a new admission: the next turn still fails before it begins.
/// That is the documented « Plan Stop » defect, unchanged.
#[test]
fn a_stop_for_good_outlives_the_admitted_turn() {
    let dir = tempdir();
    let repo = repo(dir.path());
    let harness = open(dir.path(), |_| {});
    let mut task = harness
        .create_task_with(&repo, "stop-for-good", "HEAD", PermissionMode::Full, None)
        .unwrap();
    let control = task.turn_control();
    {
        let _admitted = control.admit();
        control.stop("le plan a été arrêté");
    }
    let _admitted = control.admit();
    let ran = harness.run_turn(&mut task, "Continue", &mut ScriptedEngine::new(vec![]));
    assert!(
        matches!(&ran, Err(HarnessError::Stopped(reason)) if reason == "le plan a été arrêté"),
        "{ran:?}"
    );
    harness.close_task(task).unwrap();
}

/// Runs one long cell, then keeps what it is given back, if anything.
struct LongCell {
    asked: bool,
    given: Arc<std::sync::Mutex<Vec<String>>>,
    code: &'static str,
}

impl Engine for LongCell {
    fn name(&self) -> &str {
        "long-cell"
    }

    fn start_turn(&mut self, _consigne: &str) -> Result<(), EngineError> {
        self.asked = false;
        Ok(())
    }

    fn next(&mut self, last: Option<ToolResult>) -> Result<EngineStep, EngineError> {
        if let Some(result) = last {
            self.given.lock().unwrap().push(format!("{result:?}"));
            return Ok(EngineStep::Say { text: "Vu.".into() });
        }
        if self.asked {
            return Ok(EngineStep::Done);
        }
        self.asked = true;
        Ok(EngineStep::UseTool {
            id: "c1".into(),
            name: "run_code".into(),
            input: json!({ "code": self.code }),
        })
    }
}

/// The user's Stop during a cell, in the host's order (`Host::stop`): the turn's stop, then
/// the interruption that ends the cell. The cell ends at once and its interrupted result never
/// reaches the engine; an interruption alone gives it.
#[test]
fn a_user_stop_during_a_cell_ends_the_turn_without_its_result() {
    let Some(python) = crate::support::python() else {
        return;
    };
    let dir = tempdir();
    let repo = repo(dir.path());
    let harness = open(dir.path(), |config| config.python = Some(python));
    let mut task = harness
        .create_task_with(&repo, "user-stop-cell", "HEAD", PermissionMode::Full, None)
        .unwrap();
    let control = task.turn_control();
    let interrupter = task.interrupter();
    let given = Arc::new(std::sync::Mutex::new(Vec::new()));
    let mut engine = LongCell {
        asked: false,
        given: Arc::clone(&given),
        code: "import time\ntime.sleep(20)",
    };
    for stop in [true, false] {
        let _admitted = control.admit();
        let (control, interrupter) = (control.clone(), interrupter.clone());
        let raised = std::thread::spawn(move || {
            // The kernel starts with the first cell: wait until the cell itself runs, which
            // a loaded machine (the whole suite, a slow sandbox start) can delay well past
            // the kernel's start.
            let deadline = Instant::now() + Duration::from_secs(15);
            while !interrupter.cell_running() {
                assert!(Instant::now() < deadline, "the cell never ran");
                std::thread::sleep(Duration::from_millis(50));
            }
            std::thread::sleep(Duration::from_millis(500));
            if stop {
                assert!(control.stop_admitted(USER_STOP));
            } else {
                control.interrupt();
            }
            assert!(interrupter.interrupt());
            Instant::now()
        });
        let ran = harness.run_turn(&mut task, "Calcule", &mut engine);
        let after = since_stop(raised);
        assert!(after < Duration::from_secs(5), "ended {after:?} after");
        if stop {
            assert!(
                matches!(&ran, Err(HarnessError::Stopped(reason)) if reason == USER_STOP),
                "{ran:?}"
            );
            assert!(given.lock().unwrap().is_empty(), "{given:?}");
        } else {
            // As before `harness_stop`: the turn goes on with the interrupted result.
            assert!(ran.is_ok(), "{ran:?}");
            assert_eq!(given.lock().unwrap().len(), 1, "{given:?}");
        }
    }
    let ends = ends(&harness, "user-stop-cell");
    assert_eq!(ends[0].payload["reason"], "interrupted");
    assert_eq!(ends[1].kind, "turn.finished");
    harness.close_task(task).unwrap();
}

/// A background command started in an earlier turn is not the stopped turn's: the user's Stop
/// of a later turn leaves it running to its end. Where background commands exist, as the
/// tests of `jobs.rs` are gated.
#[cfg(any(target_os = "macos", target_os = "linux"))]
#[test]
fn a_user_stop_leaves_a_background_command_of_an_earlier_turn_running() {
    let Some(python) = crate::support::python() else {
        return;
    };
    let dir = tempdir();
    let repo = repo(dir.path());
    let harness = open(dir.path(), |config| config.python = Some(python));
    let mut task = harness
        .create_task_with(&repo, "user-stop-job", "HEAD", PermissionMode::Full, None)
        .unwrap();
    let control = task.turn_control();
    {
        let _admitted = control.admit();
        let mut engine = ScriptedEngine::new(vec![
            EngineStep::UseTool {
                id: "c1".into(),
                name: "run_code".into(),
                input: json!({ "code": "job = orcharness.start_job(['/bin/sh', '-c', 'sleep 2; echo done > late.txt'])" }),
            },
            EngineStep::Say {
                text: "Lancé.".into(),
            },
        ]);
        harness
            .run_turn(&mut task, "Lance la construction", &mut engine)
            .unwrap();
    }
    let late = task.worktree.path.join("late.txt");
    assert!(!late.exists(), "the command ended before the stop");
    {
        let _admitted = control.admit();
        let stop = stop_admitted_after(control.clone(), Duration::from_millis(300));
        let ran = harness.run_turn(&mut task, "Réfléchis", &mut Silent::saying(&[]));
        stop.join().unwrap();
        assert!(matches!(ran, Err(HarnessError::Stopped(_))), "{ran:?}");
    }
    let deadline = Instant::now() + Duration::from_secs(10);
    while !late.exists() {
        assert!(
            Instant::now() < deadline,
            "the background command was killed by the stop"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
    harness.close_task(task).unwrap();
}

/// DEV-INS-327: the commands the stopped turn started end with it, waited for or not, and
/// none starts the agent again. The next message tells the model how they ended.
#[cfg(any(target_os = "macos", target_os = "linux"))]
#[test]
fn a_user_stop_ends_the_background_commands_of_its_turn_and_none_wakes_the_task() {
    let Some(python) = crate::support::python() else {
        return;
    };
    let dir = tempdir();
    let repo = repo(dir.path());
    let harness = open(dir.path(), |config| config.python = Some(python));
    let mut task = harness
        .create_task_with(&repo, "stop-jobs", "HEAD", PermissionMode::Full, None)
        .unwrap();
    let control = task.turn_control();
    let interrupter = task.interrupter();
    let folder = task.worktree.path.clone();
    let beat = |name: &str| format!("while :; do echo x >> {name}; sleep 0.05; done");
    {
        let _admitted = control.admit();
        let code = format!(
            "over = orcharness.run('echo ok')\nover.wait()\norcharness.run({:?})\norcharness.run({:?}).wait()",
            beat("aside"),
            beat("waited")
        );
        let ready = folder.clone();
        let stopping = control.clone();
        let stop = std::thread::spawn(move || {
            let deadline = Instant::now() + LIFETIME;
            while !(ready.join("aside").exists() && ready.join("waited").exists()) {
                assert!(Instant::now() < deadline, "the commands did not start");
                std::thread::sleep(Duration::from_millis(20));
            }
            // As the host does: the stop first, then the cell.
            assert!(stopping.stop_admitted(USER_STOP));
            interrupter.interrupt();
        });
        let mut engine = ScriptedEngine::from_cells(&[&code]);
        let ran = harness.run_turn(&mut task, "Lance les tests", &mut engine);
        stop.join().unwrap();
        assert!(matches!(ran, Err(HarnessError::Stopped(_))), "{ran:?}");
    }
    let size = |name: &str| std::fs::metadata(folder.join(name)).unwrap().len();
    let before = (size("aside"), size("waited"));
    std::thread::sleep(Duration::from_millis(400));
    assert_eq!((size("aside"), size("waited")), before, "still running");

    let events = harness.journal().task_events("stop-jobs").unwrap();
    let ended: Vec<_> = events
        .iter()
        .filter(|event| event.kind == "kernel.job_finished")
        .map(|event| event.payload["status"].as_str().unwrap())
        .collect();
    assert_eq!(ended, ["succeeded", "interrupted", "interrupted"]);
    // Their end is in the journal before the turn's checkpoint and its end.
    let at = |kind: &str| events.iter().rposition(|event| event.kind == kind).unwrap();
    assert!(at("kernel.job_finished") < at("checkpoint.created"));
    assert!(at("checkpoint.created") < at("turn.failed"));
    assert!(!harness.rlm_wake_pending("stop-jobs").unwrap());
    assert!(!harness.admit_mail_turn("stop-jobs").unwrap());

    let _admitted = control.admit();
    let mut engine = ScriptedEngine::new(vec![EngineStep::Say { text: "Vu.".into() }]);
    harness
        .run_turn(&mut task, "Continue", &mut engine)
        .unwrap();
    let events = harness.journal().task_events("stop-jobs").unwrap();
    let told = events
        .iter()
        .rfind(|event| event.kind == "turn.started")
        .unwrap();
    assert_eq!(told.payload["rlmJobs"], json!(["1-2", "1-3"]));
    harness.close_task(task).unwrap();
}

/// The user's Stop during a cell ends the cell by its SIGINT and keeps the kernel: the next
/// turn's cell is in the same process and still sees a variable of an earlier turn, no kernel
/// was started again, and the stopped cell's result never reached the model.
#[test]
fn a_user_stop_during_a_cell_keeps_the_kernel_and_its_state() {
    let Some(python) = crate::support::python() else {
        return;
    };
    let dir = tempdir();
    let repo = repo(dir.path());
    let harness = open(dir.path(), |config| config.python = Some(python));
    let mut task = harness
        .create_task_with(
            &repo,
            "user-stop-kernel",
            "HEAD",
            PermissionMode::Full,
            None,
        )
        .unwrap();
    let control = task.turn_control();
    let interrupter = task.interrupter();
    let given = Arc::new(std::sync::Mutex::new(Vec::new()));
    let cell = |code: &'static str| LongCell {
        asked: false,
        given: Arc::clone(&given),
        code,
    };
    {
        let _admitted = control.admit();
        harness
            .run_turn(
                &mut task,
                "Un",
                &mut cell("import os\nkept = 41\npid = os.getpid()"),
            )
            .unwrap();
    }
    {
        let _admitted = control.admit();
        let (control, interrupter) = (control.clone(), interrupter.clone());
        let raised = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(800));
            // As `Host::stop`: the turn's stop, then `harness_interrupt`'s SIGINT.
            assert!(control.stop_admitted(USER_STOP));
            control.interrupt();
            assert!(interrupter.interrupt());
        });
        // A cell that takes a while to unwind after its SIGINT, writing as it goes.
        let ran = harness.run_turn(
            &mut task,
            "Deux",
            &mut cell(
                "import time\ntry:\n    time.sleep(20)\nexcept KeyboardInterrupt:\n    print('unwinding', flush=True)\n    time.sleep(1)\n    print('unwound', flush=True)\n    raise",
            ),
        );
        raised.join().unwrap();
        assert!(
            matches!(&ran, Err(HarnessError::Stopped(reason)) if reason == USER_STOP),
            "{ran:?}"
        );
    }
    assert_eq!(given.lock().unwrap().len(), 1, "{given:?}");
    {
        let _admitted = control.admit();
        harness
            .run_turn(
                &mut task,
                "Trois",
                &mut cell("import os\nprint(kept + 1, pid == os.getpid())"),
            )
            .unwrap();
    }
    let given = given.lock().unwrap();
    assert_eq!(given.len(), 2, "{given:?}");
    assert!(given[1].contains("42 True"), "{given:?}");
    let started = kinds(&harness, "user-stop-kernel")
        .into_iter()
        .filter(|k| k == "kernel.started")
        .count();
    assert_eq!(started, 1, "the kernel was started again");
    harness.close_task(task).unwrap();
}
