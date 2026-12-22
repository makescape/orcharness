//! Workers (DEV-ESC-71): a scripted coordinator starts workers that write, each a real
//! task on its own worktree, run here by a scripted host ([`Workers`]).
use crate::support::{git, python, repo, tempdir, Collect};
use orcharness_kernel::engine::{Engine, EngineError, EngineStep, ScriptedEngine, ToolResult};
use orcharness_kernel::harness::{WorkerSource, WorkerStart, WorkerState};
use orcharness_kernel::kernel::Interrupter;
use orcharness_kernel::permissions::{Answer, Approver, Card, Decision, PermissionMode, Scope};
use orcharness_kernel::{Harness, HarnessConfig, Task};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, Weak};
use std::time::{Duration, Instant};

/// The human: holds every card until the test answers it.
#[derive(Default)]
pub(crate) struct Gate {
    state: Mutex<(Vec<Card>, HashMap<String, Answer>)>,
    answered: Condvar,
}

impl Gate {
    pub(crate) fn cards(&self) -> Vec<Card> {
        self.state.lock().unwrap().0.clone()
    }

    pub(crate) fn answer(&self, card_id: &str, answer: Answer) {
        self.state
            .lock()
            .unwrap()
            .1
            .insert(card_id.to_owned(), answer);
        self.answered.notify_all();
    }

    /// What the host does for a task it stops: its cards refused.
    fn deny_task(&self, task_id: &str) {
        let ids: Vec<String> = self
            .cards()
            .into_iter()
            .filter(|c| c.task_id == task_id)
            .map(|c| c.id)
            .collect();
        for id in ids {
            self.answer(&id, deny("arrêté"));
        }
    }
}

fn deny(reason: &str) -> Answer {
    Answer {
        decision: Decision::Deny {
            reason: reason.into(),
        },
        scope: Scope::Once,
    }
}

impl Approver for Gate {
    fn decide(&self, card: &Card) -> Answer {
        let mut state = self.state.lock().unwrap();
        state.0.push(card.clone());
        let deadline = Instant::now() + Duration::from_secs(60);
        loop {
            if let Some(answer) = state.1.get(&card.id) {
                return answer.clone();
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return deny("pas de réponse");
            }
            state = self.answered.wait_timeout(state, left).unwrap().0;
        }
    }
}

/// One worker's session: a thread that runs its first turn, then waits to be closed.
struct Run {
    state: Arc<Mutex<WorkerState>>,
    interrupter: Interrupter,
    control: orcharness_kernel::harness::TurnControl,
    stop: Arc<AtomicBool>,
    context: String,
}

/// The host of the test: each worker runs the cells its prompt names, then reports;
/// a worker told `hang` stays in its turn until `release` (a stop in the middle).
pub(crate) struct Workers {
    harness: Weak<Harness>,
    gate: Arc<Gate>,
    runs: Mutex<HashMap<String, Run>>,
    /// The prompts each worker got, and its notes.
    pub(crate) started: Mutex<Vec<WorkerStart>>,
    pub(crate) release: Arc<AtomicBool>,
}

impl Workers {
    pub(crate) fn new(harness: &Arc<Harness>, gate: &Arc<Gate>) -> Arc<Self> {
        Arc::new(Self {
            harness: Arc::downgrade(harness),
            gate: Arc::clone(gate),
            runs: Mutex::default(),
            started: Mutex::default(),
            release: Arc::default(),
        })
    }
}

/// A turn that never ends until released, then fails: an app that stopped mid-turn.
struct Hang(Arc<AtomicBool>);

impl Engine for Hang {
    fn name(&self) -> &str {
        "scripted"
    }

    fn start_turn(&mut self, _consigne: &str) -> Result<(), EngineError> {
        Ok(())
    }

    fn next(&mut self, _last: Option<ToolResult>) -> Result<EngineStep, EngineError> {
        while !self.0.load(Ordering::SeqCst) {
            std::thread::sleep(Duration::from_millis(20));
        }
        Err(EngineError("released".into()))
    }
}

/// The cells of a worker: its prompt is them, one per `|`, up to a blank line (what a
/// plan adds after it).
fn worker_engine(prompt: &str) -> ScriptedEngine {
    let cells = prompt
        .split(
            "

",
        )
        .next()
        .unwrap_or_default();
    let mut steps: Vec<EngineStep> = cells
        .split('|')
        .enumerate()
        .map(|(i, code)| EngineStep::UseTool {
            id: format!("cell-{}", i + 1),
            name: "run_code".into(),
            input: json!({ "code": code }),
        })
        .collect();
    steps.push(EngineStep::Say {
        text: format!("Rapport : {} cellule(s) jouée(s).", steps.len()),
    });
    ScriptedEngine::new(steps)
}

impl WorkerSource for Workers {
    fn home_engine(&self) -> String {
        "scripted".into()
    }

    fn account(&self, _engine: &str) -> Result<Option<String>, String> {
        Ok(None)
    }

    fn start(&self, mut task: Task, start: WorkerStart) -> Result<(), String> {
        let harness = self.harness.upgrade().ok_or("harness closed")?;
        let state = Arc::new(Mutex::new(WorkerState::Working));
        let stop = Arc::new(AtomicBool::new(false));
        let run = Run {
            state: Arc::clone(&state),
            interrupter: task.interrupter(),
            control: task.turn_control(),
            stop: Arc::clone(&stop),
            context: task
                .project_context(orcharness_kernel::harness::RulesFor::of("scripted"))
                .unwrap_or_default(),
        };
        self.runs.lock().unwrap().insert(task.id.clone(), run);
        let prompt = start.prompt.clone();
        self.started.lock().unwrap().push(start);
        let release = Arc::clone(&self.release);
        std::thread::spawn(move || {
            let mut engine: Box<dyn Engine> = match prompt.as_str() {
                "hang" => Box::new(Hang(release)),
                _ => Box::new(worker_engine(&prompt)),
            };
            let _ = harness.run_turn(&mut task, &prompt, engine.as_mut());
            *state.lock().unwrap() = WorkerState::Idle;
            while !stop.load(Ordering::SeqCst) {
                std::thread::sleep(Duration::from_millis(20));
            }
            harness.close_task(task).unwrap();
            *state.lock().unwrap() = WorkerState::Closed;
        });
        Ok(())
    }

    fn state(&self, task_id: &str) -> WorkerState {
        self.runs
            .lock()
            .unwrap()
            .get(task_id)
            .map_or(WorkerState::Closed, |run| run.state.lock().unwrap().clone())
    }

    fn stop(&self, task_id: &str) {
        self.gate.deny_task(task_id);
        if let Some(run) = self.runs.lock().unwrap().get(task_id) {
            // As the host does: the turn ends where it stands, then its cell is cut.
            run.control
                .stop("the session that started this worker was stopped");
            run.interrupter.interrupt();
            run.stop.store(true, Ordering::SeqCst);
        }
    }
}

pub(crate) struct Setup {
    pub(crate) _dir: tempfile::TempDir,
    pub(crate) repo: std::path::PathBuf,
    pub(crate) data: std::path::PathBuf,
    pub(crate) harness: Arc<Harness>,
    pub(crate) gate: Arc<Gate>,
    pub(crate) workers: Arc<Workers>,
}

pub(crate) fn setup() -> Option<Setup> {
    setup_with(|_| {})
}

/// [`setup`] with a configuration of its own (budget, places).
pub(crate) fn setup_with(adjust: impl FnOnce(&mut HarnessConfig)) -> Option<Setup> {
    python()?;
    let dir = tempdir();
    let repo = repo(dir.path());
    let data = dir.path().join("data");
    let gate = Arc::new(Gate::default());
    let mut config = HarnessConfig::new(&data);
    adjust(&mut config);
    let harness =
        Arc::new(Harness::open(config, gate.clone(), Arc::new(Collect::default())).unwrap());
    let workers = Workers::new(&harness, &gate);
    Some(Setup {
        _dir: dir,
        repo,
        data,
        harness,
        gate,
        workers,
    })
}

pub(crate) fn coordinator(at: &Setup, id: &str) -> Task {
    let mut task = at
        .harness
        .create_task_with(&at.repo, id, "HEAD", PermissionMode::Auto, None)
        .unwrap();
    assert!(task.set_workers(at.workers.clone()));
    task
}

pub(crate) fn tool(id: &str, name: &str, input: Value) -> EngineStep {
    EngineStep::UseTool {
        id: id.into(),
        name: name.into(),
        input,
    }
}

/// What the coordinator's model read for its call `tool_id`.
pub(crate) fn answer(harness: &Harness, task: &str, tool_id: &str) -> String {
    harness
        .journal()
        .task_events(task)
        .unwrap()
        .into_iter()
        .rev()
        .find(|e| e.kind == "tool.result" && e.payload["toolId"] == tool_id)
        .map(|e| e.payload["output"].as_str().unwrap_or_default().to_owned())
        .unwrap_or_else(|| panic!("no tool.result for {tool_id}"))
}

pub(crate) fn kinds(harness: &Harness, task: &str, kind: &str) -> Vec<Value> {
    harness
        .journal()
        .task_events(task)
        .unwrap()
        .into_iter()
        .filter(|e| e.kind == kind)
        .map(|e| e.payload)
        .collect()
}

#[track_caller]
pub(crate) fn eventually(what: &str, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(60);
    while !done() {
        assert!(Instant::now() < deadline, "expected: {what}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

pub(crate) fn write(path: &str, text: &str) -> String {
    format!("orcharness.write_file({path:?}, {text:?})")
}

#[test]
fn a_coordinator_with_a_maximum_length_id_can_start_a_worker() {
    let Some(at) = setup() else { return };
    let id = "c".repeat(64);
    let mut task = coordinator(&at, &id);
    let mut engine = ScriptedEngine::new(vec![
        tool(
            "long-id",
            "spawn_task",
            json!({"title": "Writer", "prompt": write("long.txt", "done")}),
        ),
        tool("wait", "wait", json!({})),
    ]);
    let summary = at
        .harness
        .run_turn(&mut task, "Start the writer", &mut engine)
        .unwrap();
    assert_eq!(summary.denied, 0, "{:?}", summary.messages);
    let spawned = kinds(&at.harness, &id, "worker.spawned");
    assert_eq!(spawned.len(), 1);
    let worker = spawned[0]["task"].as_str().unwrap();
    assert!(worker.len() <= 64 && worker.ends_with("-w1"), "{worker}");
    let created = kinds(&at.harness, worker, "task.created");
    assert_eq!(created[0]["worker"]["coordinator"], id);
    assert_eq!(at.harness.workers_of(&id).unwrap()[0].task, worker);
    let context = at.workers.runs.lock().unwrap()[worker].context.clone();
    assert!(
        context.contains("tell your coordinator its exact argv and purpose in your report"),
        "{context}"
    );
    assert!(!context.contains("operator's own route to approve one command"));
    at.harness
        .stop_workers(&id, at.workers.as_ref(), "fixture complete")
        .unwrap();
    at.harness.close_task(task).unwrap();
}

#[test]
fn a_coordinator_starts_two_workers_waits_for_them_and_reads_their_diffs() {
    let Some(at) = setup() else { return };
    let mut task = coordinator(&at, "coord-1");
    let spawn = |n: u32, cells: &str| {
        tool(
            &format!("spawn-{n}"),
            "spawn_task",
            json!({ "title": format!("Partie {n}"), "prompt": cells }),
        )
    };
    let mut engine = ScriptedEngine::new(vec![
        // Written before the workers start: their base holds it.
        tool(
            "plan",
            "run_code",
            json!({ "code": write("plan.md", "plan\n") }),
        ),
        spawn(1, &write("w1.txt", "un\n")),
        spawn(
            2,
            &format!(
                "{}|{}",
                write("w2.txt", "deux\n"),
                write("w2b.txt", "bis\n")
            ),
        ),
        tool("wait", "wait", json!({})),
        tool("r1", "result", json!({ "task": "coord-1-w1" })),
        tool("r2", "result", json!({ "task": "coord-1-w2" })),
    ]);
    let summary = at
        .harness
        .run_turn(&mut task, "Répartis", &mut engine)
        .unwrap();
    assert_eq!(summary.denied, 0, "{:?}", summary.messages);

    // Two real tasks, each on its own worktree, journaled as workers of the coordinator.
    let spawned = kinds(&at.harness, "coord-1", "worker.spawned");
    assert_eq!(spawned.len(), 2);
    for (n, worker) in ["coord-1-w1", "coord-1-w2"].iter().enumerate() {
        assert_eq!(spawned[n]["task"], *worker);
        let created = &kinds(&at.harness, worker, "task.created")[0];
        assert_eq!(created["worker"]["coordinator"], "coord-1");
        assert_eq!(created["permissionMode"], "auto", "the coordinator's mode");
        let worktree = at.data.join("worktrees").join(worker);
        assert!(
            worktree.join("plan.md").exists(),
            "its base is the coordinator now"
        );
        assert_eq!(kinds(&at.harness, worker, "checkpoint.created").len(), 1);
    }
    assert!(answer(&at.harness, "coord-1", "spawn-1").contains("Worker coord-1-w1 started"));
    let waited = answer(&at.harness, "coord-1", "wait");
    assert!(
        waited.contains("coord-1-w1 · Partie 1 (turn 1): done"),
        "{waited}"
    );
    assert!(
        waited.contains("coord-1-w2 · Partie 2 (turn 1): done"),
        "{waited}"
    );

    // The diffs come from the base, not from the project: plan.md is in both bases.
    let first = answer(&at.harness, "coord-1", "r1");
    assert!(first.contains("Rapport : 1 cellule(s)"), "{first}");
    assert!(
        first.contains("A\tw1.txt") && first.contains("+un"),
        "{first}"
    );
    assert!(
        !first.contains("plan.md") && !first.contains("w2.txt"),
        "{first}"
    );
    let second = answer(&at.harness, "coord-1", "r2");
    assert!(
        second.contains("A\tw2.txt") && second.contains("A\tw2b.txt"),
        "{second}"
    );

    // Each worker read the worker note, and nothing reached the project.
    let started = at.workers.started.lock().unwrap();
    assert!(started
        .iter()
        .all(|s| s.notes.starts_with("You are a worker")));
    assert!(started
        .iter()
        .all(|s| s.coordinator == "coord-1" && s.engine == "scripted"));
    drop(started);
    assert_eq!(git(&at.repo, &["status", "--porcelain"]), "");
    assert!(!at.repo.join("w1.txt").exists());
    assert!(at.gate.cards().is_empty(), "Auto: no card");

    let mut integrate = String::from("import subprocess\n");
    for (n, id) in ["coord-1-w1", "coord-1-w2"].into_iter().enumerate() {
        let created = &kinds(&at.harness, id, "task.created")[0];
        let checkpoint = &kinds(&at.harness, id, "checkpoint.created")[0];
        integrate.push_str(&format!(
            "patch_{n} = subprocess.check_output(['git', 'diff', {}, {}])\n",
            created["base"], checkpoint["commit"]
        ));
        integrate.push_str(&format!(
            "subprocess.run(['git', 'apply'], input=patch_{n}, check=True)\n"
        ));
    }
    integrate.push_str(
        "from pathlib import Path\nassert Path('w1.txt').read_text() + Path('w2.txt').read_text() == 'un\\ndeux\\n'",
    );
    let mut join = ScriptedEngine::new(vec![tool(
        "integrate",
        "run_code",
        json!({"code": integrate}),
    )]);
    let joined = at
        .harness
        .run_turn(&mut task, "Integrate both worker diffs", &mut join)
        .unwrap();
    assert_eq!(joined.denied, 0, "{:?}", joined.messages);
    let final_checkpoint = kinds(&at.harness, "coord-1", "checkpoint.created");
    let commit = final_checkpoint.last().unwrap()["commit"].as_str().unwrap();
    assert_eq!(git(&at.repo, &["show", &format!("{commit}:w1.txt")]), "un");
    assert_eq!(
        git(&at.repo, &["show", &format!("{commit}:w2.txt")]),
        "deux"
    );
    assert_eq!(git(&at.repo, &["status", "--porcelain"]), "");

    // Depth 1: a worker never starts workers, reopened after a restart included.
    for id in ["coord-1-w1", "coord-1-w2"] {
        at.workers.stop(id);
    }
    eventually("workers closed", || {
        at.workers.state("coord-1-w1") == WorkerState::Closed
            && at.workers.state("coord-1-w2") == WorkerState::Closed
    });
    let mut reopened = at.harness.reopen_task("coord-1-w1").unwrap().task;
    assert_eq!(reopened.coordinator(), Some("coord-1"));
    assert!(!reopened.set_workers(at.workers.clone()));
    at.harness.close_task(reopened).unwrap();
    at.harness.close_task(task).unwrap();
}

#[test]
fn a_worker_card_goes_to_the_human_and_the_coordinator_cannot_answer_it() {
    let Some(at) = setup() else { return };
    std::fs::write(at.repo.join(".env"), "K=0\n").unwrap();
    git(&at.repo, &["add", ".env"]);
    git(&at.repo, &["commit", "-q", "-m", "env"]);
    let mut task = coordinator(&at, "coord-2");
    // The project's `.env` is protected: a card even in Auto, and naming it taints the worker.
    let cells = format!("{}|{}", write("notes.txt", "x\n"), write(".env", "K=1\n"));
    let mut engine = ScriptedEngine::new(vec![
        tool(
            "spawn",
            "spawn_task",
            json!({ "title": "Config", "prompt": cells }),
        ),
        tool("wait", "wait", json!({ "timeout": 60 })),
    ]);
    at.harness
        .run_turn(&mut task, "Lance", &mut engine)
        .unwrap();
    let waited = answer(&at.harness, "coord-2", "wait");
    assert!(
        waited.contains("waiting for the user's approval"),
        "{waited}"
    );
    assert!(waited.contains("Only the user can answer it"), "{waited}");
    let cards = at.gate.cards();
    assert_eq!(cards.len(), 1);
    assert_eq!(
        cards[0].task_id, "coord-2-w1",
        "the worker's card, in its session"
    );

    // The coordinator has no way to answer it: no tool does, and its kernel's host calls
    // are a closed list. Its turns end with the card still pending.
    assert_eq!(at.workers.state("coord-2-w1"), WorkerState::Working);
    let code = format!(
        "try:\n    orcharness.call('card.answer', card={:?}, decision='allow')\nexcept Exception as e:\n    print('refusé', e)",
        cards[0].id
    );
    let mut engine =
        ScriptedEngine::new(vec![tool("approve", "run_code", json!({ "code": code }))]);
    at.harness
        .run_turn(&mut task, "Accorde", &mut engine)
        .unwrap();
    let decided = kinds(&at.harness, "coord-2", "permission.decided");
    let refused = decided.last().unwrap();
    assert_eq!(refused["key"], "host:card.answer");
    assert_eq!(refused["decision"]["decision"], "deny");
    assert_eq!(at.workers.state("coord-2-w1"), WorkerState::Working);
    assert_eq!(
        at.gate.cards().len(),
        1,
        "no card for the coordinator either"
    );

    // The human refuses: the worker ends its turn, and its result reaches the coordinator.
    at.gate.answer(&cards[0].id, deny("non"));
    eventually("worker idle", || {
        at.workers.state("coord-2-w1") == WorkerState::Idle
    });
    let mut engine = ScriptedEngine::new(vec![
        tool("wait", "wait", json!({})),
        tool("read", "result", json!({ "task": "coord-2-w1" })),
    ]);
    at.harness.run_turn(&mut task, "Lis", &mut engine).unwrap();
    let read = answer(&at.harness, "coord-2", "read");
    assert!(
        read.contains("A\tnotes.txt") && !read.contains(".env"),
        "{read}"
    );
    // The worker named `.env`: its result taints the coordinator.
    let tainted = kinds(&at.harness, "coord-2", "task.tainted");
    assert_eq!(
        tainted[0]["source"],
        json!({ "kind": "worker", "task": "coord-2-w1" })
    );
    at.harness
        .stop_workers("coord-2", at.workers.as_ref(), "test")
        .unwrap();
    at.harness.close_task(task).unwrap();
}

#[test]
fn interrupting_the_coordinator_stops_its_workers_and_keeps_their_worktrees() {
    let Some(at) = setup() else { return };
    let mut task = coordinator(&at, "coord-3");
    let stop = task.agents_stop();
    // Long enough to be stopped in the middle, interrupted at once by SIGINT.
    let sleeper = format!(
        "{}|import time\nfor _ in range(1200): time.sleep(0.05)",
        write("avant.txt", "x\n")
    );
    let harness = Arc::clone(&at.harness);
    let coordinating = std::thread::spawn(move || {
        let mut engine = ScriptedEngine::new(vec![
            tool(
                "spawn",
                "spawn_task",
                json!({ "title": "Long", "prompt": sleeper }),
            ),
            tool("wait", "wait", json!({ "timeout": 120 })),
        ]);
        harness.run_turn(&mut task, "Lance", &mut engine).unwrap();
        task
    });
    eventually("the worker's long cell", || {
        kinds(&at.harness, "coord-3-w1", "kernel.exec").len() == 2
    });
    // The window's Interrompre: the wait ends, then the workers stop.
    while !coordinating.is_finished() {
        stop.store(true, Ordering::SeqCst);
        std::thread::sleep(Duration::from_millis(50));
    }
    let task = coordinating.join().unwrap();
    let waited = answer(&at.harness, "coord-3", "wait");
    assert!(waited.contains("Interrupted by the user"), "{waited}");
    let stopped = at
        .harness
        .stop_workers("coord-3", at.workers.as_ref(), "interrompu")
        .unwrap();
    assert_eq!(stopped, ["coord-3-w1"]);
    eventually("worker closed", || {
        at.workers.state("coord-3-w1") == WorkerState::Closed
    });
    let journaled = kinds(&at.harness, "coord-3", "worker.stopped");
    assert_eq!(journaled[0]["task"], "coord-3-w1");
    // Its worktree and what it wrote stay, for the user to read, apply or delete.
    let worktree = at.data.join("worktrees/coord-3-w1");
    assert!(worktree.join("avant.txt").exists());
    assert_eq!(kinds(&at.harness, "coord-3-w1", "task.closed").len(), 1);
    assert!(Path::new(&worktree).is_dir());
    // Nothing more to stop.
    let again = at.harness.stop_workers("coord-3", at.workers.as_ref(), "x");
    assert!(again.unwrap().is_empty());
    at.harness.close_task(task).unwrap();
}

/// Sub-agents of the coordinator: only there for its declared agents (`codex-review`).
struct NoAgents;

impl orcharness_kernel::harness::AgentSource for NoAgents {
    fn connect(
        &self,
        engine: &str,
        _worktree: &Path,
        _notes: &str,
        _rules: Option<&str>,
    ) -> Result<Box<dyn orcharness_kernel::engine::Engine>, String> {
        Err(format!("{engine} missing from the test"))
    }

    fn home_engine(&self) -> &str {
        "scripted"
    }
}

#[test]
fn a_worker_needs_a_repository_a_writing_agent_and_a_known_name() {
    let Some(at) = setup() else { return };
    // A folder worked in place has no worktree to copy: no worker tools at all.
    let folder = at.data.parent().unwrap().join("dossier");
    std::fs::create_dir_all(&folder).unwrap();
    let mut plain = at
        .harness
        .create_task_in_folder(&folder, "plain-1")
        .unwrap();
    assert!(!plain.can_run_workers());
    assert!(!plain.set_workers(at.workers.clone()));
    at.harness.close_task(plain).unwrap();

    let mut task = coordinator(&at, "coord-4");
    task.set_agents(Arc::new(NoAgents));
    at.harness.load_agents(&mut task).unwrap();
    let spawn = |id: &str, input: Value| tool(id, "spawn_task", input);
    let mut engine = ScriptedEngine::new(vec![
        // Shipped read-only: it reviews through `delegate`, it never writes.
        spawn(
            "review",
            json!({ "agent": "codex-review", "title": "R", "prompt": "p" }),
        ),
        spawn(
            "ghost",
            json!({ "agent": "fantome", "title": "R", "prompt": "p" }),
        ),
        spawn(
            "option",
            json!({ "title": "R", "prompt": "p", "base": "--output=/tmp/x" }),
        ),
        tool("nobody", "result", json!({ "task": "coord-4-w1" })),
    ]);
    at.harness
        .run_turn(&mut task, "Essaie", &mut engine)
        .unwrap();
    let said = |id| answer(&at.harness, "coord-4", id);
    assert!(
        said("review").contains("declared read-only"),
        "{}",
        said("review")
    );
    assert!(said("ghost").contains("no agent named `fantome`"));
    assert!(said("option").contains("is not a commit"));
    assert!(said("nobody").contains("no worker was started"));
    assert!(kinds(&at.harness, "coord-4", "worker.spawned").is_empty());
    assert!(!at.data.join("worktrees/coord-4-w1").exists());
    at.harness.close_task(task).unwrap();
}

/// A bench task's coordinator works on the case repository prepared in
/// `<data>/runs/<run>/repo`: its worker keeps that repository's Git dir.
#[test]
fn a_worker_of_a_bench_case_keeps_its_repository() {
    let Some(at) = setup() else { return };
    let repo = repo(&at.data.join("runs/case-1"));
    let mut task = at
        .harness
        .create_task_with(&repo, "case-1", "HEAD", PermissionMode::Auto, None)
        .unwrap();
    assert!(task.set_workers(at.workers.clone()));
    let mut engine = ScriptedEngine::new(vec![
        tool(
            "spawn",
            "spawn_task",
            json!({ "title": "Partie", "prompt": write("w.txt", "w\n") }),
        ),
        tool("wait", "wait", json!({})),
    ]);
    at.harness
        .run_turn(&mut task, "Répartis", &mut engine)
        .unwrap();
    let waited = answer(&at.harness, "case-1", "wait");
    assert!(
        waited.contains("case-1-w1 · Partie (turn 1): done"),
        "{waited}"
    );
    let created = &kinds(&at.harness, "case-1-w1", "task.created")[0];
    let common = Path::new(created["commonDir"].as_str().unwrap());
    assert_eq!(
        orcharness_kernel::sandbox::resolve_existing(common).unwrap(),
        orcharness_kernel::sandbox::resolve_existing(&repo.join(".git")).unwrap()
    );
    at.workers.stop("case-1-w1");
    eventually("worker closed", || {
        at.workers.state("case-1-w1") == WorkerState::Closed
    });
    at.harness.close_task(task).unwrap();
}

/// The host of a kernel-isolated coordinator: its workers run on `scripted`, never on
/// `native`, whose own tools would act outside the kernel.
struct KernelWorkers(Arc<Workers>);

impl WorkerSource for KernelWorkers {
    fn home_engine(&self) -> String {
        self.0.home_engine()
    }

    fn engines(&self) -> Vec<String> {
        vec!["scripted".into()]
    }

    fn withheld(&self) -> Vec<String> {
        vec!["native".into()]
    }

    fn account(&self, engine: &str) -> Result<Option<String>, String> {
        self.0.account(engine)
    }

    fn start(&self, task: Task, start: WorkerStart) -> Result<(), String> {
        self.0.start(task, start)
    }

    fn state(&self, task_id: &str) -> WorkerState {
        self.0.state(task_id)
    }

    fn stop(&self, task_id: &str) {
        self.0.stop(task_id)
    }
}

/// The same coordinator's sub-agents, which also withhold `native`.
struct KernelAgents;

impl orcharness_kernel::harness::AgentSource for KernelAgents {
    fn connect(
        &self,
        engine: &str,
        _worktree: &Path,
        _notes: &str,
        _rules: Option<&str>,
    ) -> Result<Box<dyn orcharness_kernel::engine::Engine>, String> {
        Err(format!("{engine} missing from the test"))
    }

    fn home_engine(&self) -> &str {
        "scripted"
    }

    fn engines(&self) -> Vec<String> {
        vec!["scripted".into()]
    }

    fn withheld(&self) -> Vec<String> {
        vec!["native".into()]
    }
}

/// A kernel-isolated coordinator starts no worker on an engine acting outside its
/// kernel, by `engine` nor by a writing agent declared on one: refused with why, before
/// any task exists.
#[test]
fn a_kernel_coordinator_starts_no_native_worker() {
    let agents_dir = tempdir();
    std::fs::write(
        agents_dir.path().join("fixer.md"),
        "---\nname: fixer\ndescription: Fixes.\nmodel: native:default\naccess: write\n---\nFIX\n",
    )
    .unwrap();
    let user = agents_dir.path().to_path_buf();
    let Some(at) = setup_with(|config| config.user_agents = Some(user)) else {
        return;
    };
    let mut task = at
        .harness
        .create_task_with(&at.repo, "coord-native", "HEAD", PermissionMode::Auto, None)
        .unwrap();
    assert!(task.set_workers(Arc::new(KernelWorkers(at.workers.clone()))));
    task.set_agents(Arc::new(KernelAgents));
    at.harness.load_agents(&mut task).unwrap();
    assert!(task.declared_agents().find("fixer").is_none());
    let spawn = |id: &str, input: Value| tool(id, "spawn_task", input);
    let mut engine = ScriptedEngine::new(vec![
        spawn(
            "bare",
            json!({ "engine": "native", "title": "N", "prompt": "p" }),
        ),
        spawn(
            "named",
            json!({ "agent": "fixer", "title": "N", "prompt": "p" }),
        ),
    ]);
    at.harness
        .run_turn(&mut task, "Essaie", &mut engine)
        .unwrap();
    let said = |id| answer(&at.harness, "coord-native", id);
    assert!(
        said("bare")
            .contains("the engine `native` acts with its own tools, outside the isolated kernel")
            && said("bare").ends_with("the engines are: scripted"),
        "{}",
        said("bare")
    );
    assert!(
        said("named").contains("the agent `fixer` runs on an engine that acts with its own tools"),
        "{}",
        said("named")
    );
    assert!(kinds(&at.harness, "coord-native", "worker.spawned").is_empty());
    assert!(at.workers.started.lock().unwrap().is_empty());
    assert!(!at.data.join("worktrees/coord-native-w1").exists());
    at.harness.close_task(task).unwrap();
}

/// Without a model of its own, a worker on the coordinator's engine runs on the
/// coordinator's model and effort, never its fast tier; on another engine it keeps that
/// engine's defaults, and a model the call names wins.
#[test]
fn a_worker_inherits_the_coordinator_model_on_its_engine_only() {
    use orcharness_kernel::engine::ModelChoice;
    let Some(at) = setup() else { return };
    let mut task = coordinator(&at, "coord-m");
    task.set_model(&ModelChoice {
        model_context: Default::default(),
        model: Some("claude-fable-5-2".into()),
        effort: Some("medium".into()),
        fast: Some("fast".into()),
    });
    let spawn = |id: &str, extra: Value| {
        let mut input = json!({ "title": id, "prompt": write(&format!("{id}.txt"), "x\n") });
        for (key, value) in extra.as_object().unwrap() {
            input[key] = value.clone();
        }
        tool(id, "spawn_task", input)
    };
    let mut engine = ScriptedEngine::new(vec![
        spawn("same", json!({})),
        spawn("named", json!({ "model": "claude-haiku-5-5" })),
        spawn("other", json!({ "engine": "elsewhere" })),
        tool("wait", "wait", json!({})),
    ]);
    at.harness
        .run_turn(&mut task, "Répartis", &mut engine)
        .unwrap();
    let spawned = kinds(&at.harness, "coord-m", "worker.spawned");
    let ran_on = |title: &str| {
        let p = spawned.iter().find(|p| p["title"] == title).unwrap();
        (
            p["model"].as_str().map(str::to_owned),
            p["effort"].as_str().map(str::to_owned),
            p["modelInherited"] == true,
        )
    };
    assert_eq!(
        ran_on("same"),
        (
            Some("claude-fable-5-2".to_owned()),
            Some("medium".to_owned()),
            true
        )
    );
    assert_eq!(
        ran_on("named"),
        (Some("claude-haiku-5-5".to_owned()), None, false)
    );
    assert_eq!(ran_on("other"), (None, None, false));
    // What the host was asked to start them on.
    let started = at.workers.started.lock().unwrap();
    let same = started
        .iter()
        .find(|s| s.choice.model.as_deref() == Some("claude-fable-5-2"))
        .unwrap();
    assert_eq!(
        (same.choice.effort.as_deref(), same.choice.fast.clone()),
        (Some("medium"), None)
    );
}

/// A worker stopped by its coordinator ends its turn where it stands: the engine is
/// not given its interrupted cell back, so it neither runs it again nor goes on to
/// finish its change.
#[test]
fn a_stopped_worker_ends_its_turn_and_runs_nothing_more() {
    let Some(at) = setup() else { return };
    let mut task = coordinator(&at, "coord-s");
    // A cell before, a long one to be stopped in, and one after that must never run.
    let cells = format!(
        "{}|import time\nfor _ in range(1200): time.sleep(0.05)|{}",
        write("avant.txt", "x\n"),
        write("apres.txt", "y\n")
    );
    let mut engine = ScriptedEngine::new(vec![tool(
        "spawn",
        "spawn_task",
        json!({ "title": "Long", "prompt": cells }),
    )]);
    at.harness
        .run_turn(&mut task, "Lance", &mut engine)
        .unwrap();
    eventually("the worker's long cell", || {
        kinds(&at.harness, "coord-s-w1", "kernel.exec").len() == 2
    });
    let stopped = at
        .harness
        .stop_workers("coord-s", at.workers.as_ref(), "interrompu")
        .unwrap();
    assert_eq!(stopped, ["coord-s-w1"]);
    eventually("worker closed", || {
        at.workers.state("coord-s-w1") == WorkerState::Closed
    });
    let worktree = at.data.join("worktrees/coord-s-w1");
    assert!(worktree.join("avant.txt").exists());
    assert!(
        !worktree.join("apres.txt").exists(),
        "the cell after the interrupted one ran"
    );
    assert_eq!(kinds(&at.harness, "coord-s-w1", "kernel.exec").len(), 2);
    // The turn is cut, said as an interruption, and checkpointed where it stood.
    let failed = kinds(&at.harness, "coord-s-w1", "turn.failed");
    assert_eq!(failed.len(), 1, "{failed:?}");
    assert_eq!(failed[0]["reason"], "interrupted");
    assert!(
        failed[0]["error"]
            .as_str()
            .unwrap()
            .contains("turn stopped before its end"),
        "{failed:?}"
    );
    assert!(kinds(&at.harness, "coord-s-w1", "turn.finished").is_empty());
    assert_eq!(
        kinds(&at.harness, "coord-s-w1", "checkpoint.created").len(),
        1
    );
    // Its coordinator reads it as stopped before its end, not as done.
    let mut engine = ScriptedEngine::new(vec![tool("wait", "wait", json!({ "timeout": 5 }))]);
    at.harness
        .run_turn(&mut task, "Où en est-il ?", &mut engine)
        .unwrap();
    let waited = answer(&at.harness, "coord-s", "wait");
    assert!(
        waited.contains("stopped before the end of its turn"),
        "{waited}"
    );
    at.harness.close_task(task).unwrap();
}

/// A scripted coordinator the user interrupts between two of its tool calls: `act`
/// runs when the engine is asked for its step number `at`, as the window's button would.
struct InterruptedBetween {
    inner: ScriptedEngine,
    at: usize,
    asked: usize,
    act: Box<dyn FnMut() + Send>,
}

impl Engine for InterruptedBetween {
    fn name(&self) -> &str {
        "scripted"
    }

    fn start_turn(&mut self, consigne: &str) -> Result<(), EngineError> {
        self.inner.start_turn(consigne)
    }

    fn next(&mut self, last: Option<ToolResult>) -> Result<EngineStep, EngineError> {
        if self.asked == self.at {
            (self.act)();
        }
        self.asked += 1;
        self.inner.next(last)
    }
}

/// An interruption pressed between `spawn_task` and `wait`, where no cell runs and no
/// wait is in progress, is remembered until the turn ends: the wait answers at once
/// that the user interrupted, and no other worker starts. The next turn is free again.
#[test]
fn an_interruption_between_two_tools_holds_until_the_turn_ends() {
    let Some(at) = setup() else { return };
    let mut task = coordinator(&at, "coord-i");
    let sleeper = "import time\nfor _ in range(1200): time.sleep(0.05)";
    let spawn = |id: &str| tool(id, "spawn_task", json!({ "title": id, "prompt": sleeper }));
    let (harness, workers, control) = (
        Arc::clone(&at.harness),
        Arc::clone(&at.workers),
        task.turn_control(),
    );
    let mut engine = InterruptedBetween {
        inner: ScriptedEngine::new(vec![
            spawn("first"),
            tool("wait", "wait", json!({ "timeout": 120 })),
            spawn("second"),
            tool("read", "result", json!({ "task": "coord-i-w1" })),
        ]),
        // Asked for its second step: `spawn_task` answered, `wait` not requested yet.
        at: 1,
        asked: 0,
        act: Box::new(move || {
            // What the host does on Interrompre: the turn is told, its workers stop.
            control.interrupt();
            harness
                .stop_workers("coord-i", workers.as_ref(), "interrompu")
                .unwrap();
        }),
    };
    let started = Instant::now();
    at.harness
        .run_turn(&mut task, "Lance", &mut engine)
        .unwrap();
    assert!(
        started.elapsed() < Duration::from_secs(60),
        "the wait did not end at once"
    );
    let waited = answer(&at.harness, "coord-i", "wait");
    assert!(waited.contains("coord-i-w1"), "{waited}");
    assert!(waited.ends_with("Interrupted by the user."), "{waited}");
    let refused = answer(&at.harness, "coord-i", "second");
    assert!(
        refused.contains("the user interrupted this turn"),
        "{refused}"
    );
    assert_eq!(kinds(&at.harness, "coord-i", "worker.spawned").len(), 1);
    assert!(answer(&at.harness, "coord-i", "read").starts_with("Worker coord-i-w1"));
    eventually("worker closed", || {
        at.workers.state("coord-i-w1") == WorkerState::Closed
    });

    // A new message is a new turn: the interruption of the last one does not count.
    let mut engine = ScriptedEngine::new(vec![tool(
        "third",
        "spawn_task",
        json!({ "title": "third", "prompt": write("t.txt", "t\n") }),
    )]);
    at.harness
        .run_turn(&mut task, "Relance", &mut engine)
        .unwrap();
    assert!(answer(&at.harness, "coord-i", "third").contains("started"));
    eventually("third done", || {
        at.workers.state("coord-i-w2") == WorkerState::Idle
    });
    at.harness.close_task(task).unwrap();
}

/// Stopped before its first turn began, a worker asks nothing of its engine: the
/// stop holds for the session, it is not forgotten when the turn starts.
#[test]
fn a_stop_between_kernel_start_and_cell_dispatch_cannot_be_lost() {
    use orcharness_kernel::journal::Event;
    use orcharness_kernel::permissions::StaticApprover;
    use orcharness_kernel::EventSink;

    struct StopAtStart(Mutex<Option<(orcharness_kernel::harness::TurnControl, Interrupter)>>);
    impl EventSink for StopAtStart {
        fn publish(&self, event: &Event) {
            if event.kind == "kernel.started" {
                let guard = self.0.lock().unwrap();
                let (control, interrupter) = guard.as_ref().unwrap();
                control.stop("stopped during kernel startup");
                assert!(!interrupter.interrupt(), "no cell has been dispatched yet");
            }
        }
    }

    if python().is_none() {
        return;
    }
    let dir = tempdir();
    let repository = repo(dir.path());
    let sink = Arc::new(StopAtStart(Mutex::new(None)));
    let harness = Harness::open(
        HarnessConfig::new(dir.path().join("data")),
        Arc::new(StaticApprover(Decision::Allow)),
        sink.clone(),
    )
    .unwrap();
    let mut task = harness
        .create_task(&repository, "stop-start", "HEAD")
        .unwrap();
    *sink.0.lock().unwrap() = Some((task.turn_control(), task.interrupter()));
    let mut engine = ScriptedEngine::from_cells(&[
        "open('must-not-run', 'w').write('x')\nimport time\ntime.sleep(60)",
    ]);
    let started = Instant::now();
    let error = harness
        .run_turn(&mut task, "stop", &mut engine)
        .unwrap_err();
    assert_eq!(error.reason(), Some("interrupted"));
    assert!(started.elapsed() < Duration::from_secs(10));
    assert!(!task.worktree.path.join("must-not-run").exists());
    harness.close_task(task).unwrap();
}

#[test]
fn a_stopped_silent_cell_ends_even_if_the_interrupt_frame_was_missed() {
    if python().is_none() {
        return;
    }
    let dir = tempdir();
    let repository = repo(dir.path());
    let harness = Harness::open(
        HarnessConfig::new(dir.path().join("data")),
        Arc::new(orcharness_kernel::permissions::StaticApprover(
            Decision::Allow,
        )),
        Arc::new(orcharness_kernel::harness::NullSink),
    )
    .unwrap();
    let mut task = harness
        .create_task(&repository, "stop-silent", "HEAD")
        .unwrap();
    let started_file = task.worktree.path.join("started");
    let control = task.turn_control();
    let stopper = std::thread::spawn(move || {
        eventually("silent cell started", || started_file.exists());
        // Simulate an interrupt sent before the active execution ID was visible.
        control.stop("stop silent cell");
    });
    let mut engine = ScriptedEngine::from_cells(&[
        "open('started', 'w').write('x')\nimport time\ntime.sleep(60)",
    ]);
    let started = Instant::now();
    let error = harness
        .run_turn(&mut task, "stop", &mut engine)
        .unwrap_err();
    stopper.join().unwrap();
    assert_eq!(error.reason(), Some("interrupted"));
    assert!(started.elapsed() < Duration::from_secs(10));
    harness.close_task(task).unwrap();
}

#[test]
fn a_task_stopped_before_its_turn_runs_nothing_of_it() {
    let Some(at) = setup() else { return };
    let mut task = coordinator(&at, "coord-b");
    task.turn_control().stop("arrêtée avant de commencer");
    let mut engine = ScriptedEngine::new(vec![tool(
        "cell",
        "run_code",
        json!({ "code": write("jamais.txt", "x\n") }),
    )]);
    let error = at
        .harness
        .run_turn(&mut task, "Écris", &mut engine)
        .unwrap_err();
    assert_eq!(error.reason(), Some("interrupted"));
    assert!(error.to_string().contains("arrêtée avant de commencer"));
    assert!(kinds(&at.harness, "coord-b", "tool.requested").is_empty());
    assert!(!task.worktree.path.join("jamais.txt").exists());
    assert_eq!(
        kinds(&at.harness, "coord-b", "turn.failed")[0]["reason"],
        "interrupted"
    );
    at.harness.close_task(task).unwrap();
}

/// DEV-ESC-115: `result` masks the worker's own secret values whether it is named by its
/// task or by its plan node, and still once its task is closed (no longer open here);
/// the masking taints the coordinator.
#[test]
fn result_masks_the_worker_secrets_by_node_and_task_even_once_closed() {
    let Some(at) = setup() else { return };
    let mut task = coordinator(&at, "mask-1");
    let token = "npmXq7Lr2Vb9Tz4Kw8Mp3Hd6Ns1Jf5";
    // Its secret file, then the same value copied into an ordinary file of its diff.
    let cells = format!(
        "open('.npmrc', 'w').write('_authToken={token}\\n')|open('config.txt', 'w').write('token = {token}\\n')"
    );
    let plan = json!({ "tasks": [{ "id": "api", "title": "API", "prompt": cells }] });
    let mut engine = ScriptedEngine::new(vec![
        tool("plan", "plan_tasks", plan),
        tool("wait", "wait", json!({ "tasks": ["api"], "timeout": 60 })),
        tool("by-node", "result", json!({ "task": "api" })),
        tool("by-task", "result", json!({ "task": "mask-1-w1" })),
    ]);
    at.harness
        .run_turn(&mut task, "Planifie", &mut engine)
        .unwrap();
    for id in ["by-node", "by-task", "wait"] {
        let read = answer(&at.harness, "mask-1", id);
        assert!(!read.contains(token), "{id}: {read}");
    }
    let read = answer(&at.harness, "mask-1", "by-node");
    assert!(read.contains("config.txt"), "the diff is there: {read}");
    assert_eq!(read, answer(&at.harness, "mask-1", "by-task"));
    let masked = |harness: &Harness| {
        kinds(harness, "mask-1", "task.tainted")
            .iter()
            .any(|e| e.to_string().contains("\"kind\":\"masked\""))
    };
    assert!(
        masked(&at.harness),
        "the coordinator is tainted by the masking"
    );

    // Closed: its values are no longer in memory, they are read from its folder.
    at.workers.stop("mask-1-w1");
    eventually("the worker closed", || {
        at.workers.state("mask-1-w1") == WorkerState::Closed
    });
    let mut engine = ScriptedEngine::new(vec![tool("closed", "result", json!({ "task": "api" }))]);
    at.harness
        .run_turn(&mut task, "Relis", &mut engine)
        .unwrap();
    let read = answer(&at.harness, "mask-1", "closed");
    assert!(
        read.contains("config.txt") && !read.contains(token),
        "{read}"
    );
    at.harness.close_task(task).unwrap();
}

/// DEV-ESC-118: the app stopped between the creation of a worker's task and its
/// `worker.spawned`. The next `spawn_task` finds it again (journaled, not started again)
/// and starts its own worker on the next free id; a worktree left without any journal
/// is stepped over, never reused.
#[test]
fn a_worker_created_before_a_crash_is_found_again_and_its_id_never_reused() {
    let Some(at) = setup() else { return };
    let mut task = coordinator(&at, "orph");
    let spawn = |id: &str, file: &str| {
        tool(
            id,
            "spawn_task",
            json!({ "title": file, "prompt": write(file, "x\n") }),
        )
    };
    let mut engine = ScriptedEngine::new(vec![
        spawn("s1", "a.txt"),
        tool("w1", "wait", json!({ "timeout": 60 })),
    ]);
    at.harness
        .run_turn(&mut task, "Lance", &mut engine)
        .unwrap();
    let spawned_seq: i64 = at
        .harness
        .journal()
        .task_events("orph")
        .unwrap()
        .iter()
        .find(|e| e.kind == "worker.spawned")
        .unwrap()
        .seq;
    // The crash: `worker.spawned` never reached the disk.
    {
        let db = rusqlite::Connection::open(at.data.join("journal.sqlite3")).unwrap();
        db.execute("DELETE FROM events_fts WHERE rowid = ?1", [spawned_seq])
            .unwrap();
        db.execute("DELETE FROM events WHERE seq = ?1", [spawned_seq])
            .unwrap();
    }
    assert!(at.harness.workers_of("orph").unwrap().is_empty());

    let mut engine = ScriptedEngine::new(vec![
        spawn("s2", "b.txt"),
        tool("w2", "wait", json!({ "timeout": 60 })),
    ]);
    at.harness
        .run_turn(&mut task, "Relance", &mut engine)
        .unwrap();
    let said = answer(&at.harness, "orph", "s2");
    assert!(said.starts_with("Worker orph-w2 started"), "{said}");
    assert!(
        said.contains("Found again after a stop of the app, not started again: orph-w1"),
        "{said}"
    );
    let waited = answer(&at.harness, "orph", "w2");
    assert!(
        waited.contains("orph-w1") && waited.contains("orph-w2"),
        "{waited}"
    );
    let spawned = kinds(&at.harness, "orph", "worker.spawned");
    assert_eq!(spawned.len(), 2);
    assert_eq!(spawned[0]["task"], "orph-w1");
    assert_eq!(spawned[0]["recovered"], true);
    assert_eq!(
        at.workers.started.lock().unwrap().len(),
        2,
        "w1 never started twice"
    );

    // A creation cut before its `task.created`: only its folder exists.
    std::fs::create_dir_all(at.data.join("worktrees").join("orph-w3")).unwrap();
    let mut engine = ScriptedEngine::new(vec![spawn("s3", "c.txt")]);
    at.harness
        .run_turn(&mut task, "Encore", &mut engine)
        .unwrap();
    let said = answer(&at.harness, "orph", "s3");
    assert!(said.starts_with("Worker orph-w4 started"), "{said}");
    at.harness.close_task(task).unwrap();
}
