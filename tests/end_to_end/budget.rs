//! Budgets and places (DEV-ESC-32): a turn over its budget stops after its
//! checkpoint, what it used stays journaled, and a turn without a free place of its
//! engine waits in line instead of starting.
use crate::support::{git, python, repo, tempdir, Collect};
use escape_harness::engine::{Engine, EngineError, EngineStep, ScriptedEngine, ToolResult};
use escape_harness::harness::Budget;
use escape_harness::permissions::{Decision, StaticApprover};
use escape_harness::usage::TokenUsage;
use escape_harness::{Harness, HarnessConfig, HarnessError, Task};
use serde_json::json;
use std::collections::BTreeMap;
use std::path::Path;
use std::sync::atomic::Ordering;
use std::sync::mpsc;
use std::sync::Arc;
use std::time::{Duration, Instant};

fn open(dir: &Path, budget: Budget, max_agents: &[(&str, usize)]) -> Harness {
    let mut config = HarnessConfig::new(dir.join("data"));
    config.python = python();
    config.budget = budget;
    config.max_agents = max_agents
        .iter()
        .map(|(engine, n)| (engine.to_string(), *n))
        .collect::<BTreeMap<_, _>>();
    Harness::open(
        config,
        Arc::new(StaticApprover(Decision::Allow)),
        Arc::new(Collect::default()),
    )
    .unwrap()
}

/// The tokens of the turn so far, as an engine reports them.
fn usage(input: u64, output: u64) -> EngineStep {
    EngineStep::Usage(vec![TokenUsage {
        model: Some("claude-opus-5-5".into()),
        input,
        output,
        ..TokenUsage::default()
    }])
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

fn last<'a>(events: &'a [escape_harness::journal::Event], kind: &str) -> &'a serde_json::Value {
    &events
        .iter()
        .rev()
        .find(|e| e.kind == kind)
        .unwrap()
        .payload
}

#[test]
fn a_turn_over_its_budget_stops_after_its_checkpoint() {
    if python().is_none() {
        return;
    }
    let dir = tempdir();
    let repo = repo(dir.path());
    let budget = Budget {
        tokens: Some(1000),
        usd: None,
    };
    let harness = open(dir.path(), budget, &[]);
    let mut task = harness.create_task(&repo, "budget-1", "HEAD").unwrap();
    let mut engine = ScriptedEngine::new(vec![
        usage(500, 0),
        EngineStep::UseTool {
            id: "c1".into(),
            name: "run_code".into(),
            input: json!({ "code": "escape.write_file('notes.md', 'avant')" }),
        },
        usage(800, 50),
        usage(1100, 100),
        EngineStep::Say {
            text: "never said".into(),
        },
    ]);
    let error = harness
        .run_turn(&mut task, "Écris", &mut engine)
        .unwrap_err();
    assert!(matches!(error, HarnessError::Budget(_)), "{error}");

    let events = harness.journal().task_events("budget-1").unwrap();
    let kinds: Vec<&str> = events.iter().map(|e| e.kind.as_str()).collect();
    assert_eq!(kinds.iter().filter(|k| **k == "budget.warning").count(), 1);
    assert!(!kinds.contains(&"engine.message"), "the turn stopped first");
    let at = |kind: &str| kinds.iter().position(|k| *k == kind).unwrap();
    assert!(at("budget.warning") < at("budget.exceeded"));
    assert!(at("budget.exceeded") < at("checkpoint.created"));
    assert!(at("checkpoint.created") < at("turn.failed"));
    let failed = last(&events, "turn.failed");
    assert_eq!(failed["reason"], "budget");
    assert!(failed["error"].as_str().unwrap().contains("1200 jetons"));
    // Each report is journaled with the total so far, even as the turn fails.
    let spent = last(&events, "budget.usage");
    assert_eq!(
        (spent["tokens"].as_u64(), spent["added"]["tokens"].as_u64()),
        (Some(1200), Some(350))
    );
    assert_eq!(spent["priced"], true);
    // The worktree and its checkpoint keep what the turn wrote.
    let checkpoint = last(&events, "checkpoint.created")["commit"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(
        git(&repo, &["show", &format!("{checkpoint}:notes.md")]),
        "avant"
    );
    assert_eq!(
        std::fs::read_to_string(task.worktree.path.join("notes.md")).unwrap(),
        "avant"
    );

    // No turn starts while the budget is spent: its engine never runs.
    let mut next = ScriptedEngine::new(vec![usage(10, 0)]);
    let refused = harness
        .run_turn(&mut task, "Encore", &mut next)
        .unwrap_err();
    assert!(matches!(refused, HarnessError::Budget(_)));
    let events = harness.journal().task_events("budget-1").unwrap();
    assert_eq!(last(&events, "turn.failed")["reason"], "budget");
    assert_eq!(
        last(&events, "budget.usage")["tokens"],
        1200,
        "nothing counted"
    );

    // Reopened, the task reads what it spent from its journal, its budget too.
    harness.close_task(task).unwrap();
    let mut task = harness.reopen_task("budget-1").unwrap().task;
    assert_eq!(task.spend().tokens(), 1200);
    assert_eq!(task.spend().budget().tokens, Some(1000));
    assert!(harness.run_turn(&mut task, "Encore", &mut next).is_err());
    // A larger budget lets it go on, the total kept across turns.
    let larger = Budget {
        tokens: Some(5000),
        usd: None,
    };
    harness.set_budget(&mut task, larger).unwrap();
    harness.run_turn(&mut task, "Encore", &mut next).unwrap();
    assert_eq!(task.spend().tokens(), 1210);
    harness.close_task(task).unwrap();
}

/// Reports its tokens, then fails, as an engine whose turn breaks.
#[derive(Default)]
struct Breaks {
    sent: bool,
}

impl Engine for Breaks {
    fn name(&self) -> &str {
        "breaks"
    }
    fn start_turn(&mut self, _consigne: &str) -> Result<(), EngineError> {
        Ok(())
    }
    fn next(&mut self, _last: Option<ToolResult>) -> Result<EngineStep, EngineError> {
        match std::mem::replace(&mut self.sent, true) {
            false => Ok(EngineStep::Usage(vec![TokenUsage {
                model: Some("local-model".into()),
                input: 40,
                ..TokenUsage::default()
            }])),
            true => Err(EngineError("tour en échec".into())),
        }
    }
}

#[test]
fn a_failed_turn_keeps_its_usage_and_an_unknown_price_is_said() {
    if python().is_none() {
        return;
    }
    let dir = tempdir();
    let repo = repo(dir.path());
    let budget = Budget {
        tokens: None,
        usd: Some(0.01),
    };
    let harness = open(dir.path(), budget, &[]);
    let mut task = harness.create_task(&repo, "budget-2", "HEAD").unwrap();
    let error = harness
        .run_turn(&mut task, "Calcule", &mut Breaks::default())
        .unwrap_err();
    assert!(error.to_string().contains("tour en échec"));
    let events = harness.journal().task_events("budget-2").unwrap();
    assert_eq!(last(&events, "turn.failed").get("reason"), None);
    let spent = last(&events, "budget.usage");
    assert_eq!(
        (spent["tokens"].as_u64(), spent["priced"].as_bool()),
        (Some(40), Some(false))
    );
    let unpriced = last(&events, "budget.unpriced");
    assert_eq!(unpriced["model"], "local-model");
    assert_eq!(unpriced["usdApplies"], false);
    // The budget in dollars no longer applies: the next turn runs.
    let mut engine = ScriptedEngine::new(vec![]);
    harness.run_turn(&mut task, "Encore", &mut engine).unwrap();
    // An engine that reports nothing is said, since the task has a budget.
    let events = harness.journal().task_events("budget-2").unwrap();
    assert_eq!(last(&events, "budget.unmeasured")["engine"], "scripted");
    harness.close_task(task).unwrap();
}

/// Holds its turn until the test lets it end.
struct Held(mpsc::Receiver<()>);

impl Engine for Held {
    fn name(&self) -> &str {
        "scripted"
    }
    fn start_turn(&mut self, _consigne: &str) -> Result<(), EngineError> {
        Ok(())
    }
    fn next(&mut self, _last: Option<ToolResult>) -> Result<EngineStep, EngineError> {
        let _ = self.0.recv_timeout(Duration::from_secs(60));
        Ok(EngineStep::Done)
    }
}

fn until(what: &str, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(30);
    while !done() {
        assert!(Instant::now() < deadline, "attendu en vain : {what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn run(
    harness: &Arc<Harness>,
    mut task: Task,
    mut engine: impl Engine + 'static,
) -> std::thread::JoinHandle<(Task, Result<(), String>)> {
    let harness = Arc::clone(harness);
    std::thread::spawn(move || {
        let ran = harness.run_turn(&mut task, "Travaille", &mut engine);
        (task, ran.map(drop).map_err(|e| e.to_string()))
    })
}

#[test]
fn a_turn_without_a_free_place_waits_in_line_instead_of_starting() {
    if python().is_none() {
        return;
    }
    let dir = tempdir();
    let repo = repo(dir.path());
    let harness = Arc::new(open(dir.path(), Budget::default(), &[("scripted", 1)]));
    let first = harness.create_task(&repo, "place-a", "HEAD").unwrap();
    let second = harness.create_task(&repo, "place-b", "HEAD").unwrap();
    let third = harness.create_task(&repo, "place-c", "HEAD").unwrap();

    let (release, held) = mpsc::channel();
    let a = run(&harness, first, Held(held));
    until("a tient la place", || {
        harness
            .engine_places()
            .iter()
            .any(|p| p.running == ["place-a"])
    });
    let b = run(&harness, second, ScriptedEngine::new(vec![]));
    until("b en file", || {
        kinds(&harness, "place-b").contains(&"turn.queued".to_owned())
    });
    // In line, b's engine has not started: nothing after its place was asked.
    let queued = harness.journal().task_events("place-b").unwrap();
    assert_eq!(last(&queued, "turn.queued")["limit"], 1);
    assert!(!kinds(&harness, "place-b").contains(&"turn.placed".to_owned()));

    // A turn interrupted in line leaves it, and says so.
    let stop = third.agents_stop();
    let c = run(&harness, third, ScriptedEngine::new(vec![]));
    until("c en file", || {
        kinds(&harness, "place-c").contains(&"turn.queued".to_owned())
    });
    stop.store(true, Ordering::SeqCst);
    let (third, ran) = c.join().unwrap();
    assert!(ran.unwrap_err().contains("file d'attente"));
    let events = harness.journal().task_events("place-c").unwrap();
    assert_eq!(last(&events, "turn.failed")["reason"], "interrupted");

    release.send(()).unwrap();
    let (first, ran) = a.join().unwrap();
    ran.unwrap();
    let (second, ran) = b.join().unwrap();
    ran.unwrap();
    let order = kinds(&harness, "place-b");
    let at = |kind: &str| order.iter().position(|k| k == kind).unwrap();
    assert!(at("turn.queued") < at("turn.placed"));
    assert!(at("turn.placed") < at("turn.finished"));
    assert!(harness
        .engine_places()
        .iter()
        .all(|p| p.running.is_empty() && p.queued.is_empty()));
    for task in [first, second, third] {
        harness.close_task(task).unwrap();
    }
}

#[test]
#[cfg(feature = "orchestration")]
fn a_worker_gets_the_budget_of_its_coordinator_which_lends_its_place_while_it_waits() {
    use crate::workers::{answer, coordinator, kinds, setup_with, tool, write};
    use escape_harness::harness::WorkerSource;
    let budget = Budget {
        tokens: Some(5000),
        usd: None,
    };
    let Some(at) = setup_with(|config| {
        config.budget = budget.clone();
        config.max_agents = BTreeMap::from([("scripted".to_owned(), 1)]);
    }) else {
        return;
    };
    let mut task = coordinator(&at, "lend-1");
    let mut engine = ScriptedEngine::new(vec![
        tool(
            "spawn",
            "spawn_task",
            json!({ "title": "Notes", "prompt": write("w.txt", "un\n") }),
        ),
        // One place for the coordinator and its worker: it waits without holding it.
        tool("wait", "wait", json!({ "timeout": 30 })),
    ]);
    at.harness
        .run_turn(&mut task, "Délègue", &mut engine)
        .unwrap();
    let waited = answer(&at.harness, "lend-1", "wait");
    assert!(
        waited.contains("lend-1-w1 · Notes (turn 1): done"),
        "{waited}"
    );
    let set = kinds(&at.harness, "lend-1-w1", "budget.set");
    assert_eq!(
        set.last().unwrap()["tokens"],
        5000,
        "its own budget, the same limits"
    );
    assert!(at
        .harness
        .engine_places()
        .iter()
        .all(|p| p.running.is_empty()));
    at.workers.stop("lend-1-w1");
    at.harness.close_task(task).unwrap();
}

/// A sub-agent that reports its tokens (`measured`) or not, then answers.
struct Reporting(bool, bool);

impl Engine for Reporting {
    fn name(&self) -> &str {
        "agent"
    }
    fn start_turn(&mut self, _consigne: &str) -> Result<(), EngineError> {
        Ok(())
    }
    fn next(&mut self, _last: Option<ToolResult>) -> Result<EngineStep, EngineError> {
        let (measured, said) = (self.0, std::mem::replace(&mut self.1, true));
        Ok(match (measured, said) {
            (true, false) => {
                self.0 = false;
                self.1 = false;
                usage(120, 30)
            }
            (_, false) => EngineStep::Say {
                text: "Rapport".into(),
            },
            (_, true) => EngineStep::Done,
        })
    }
}

struct Agents;

impl escape_harness::harness::AgentSource for Agents {
    fn connect(
        &self,
        engine: &str,
        _worktree: &Path,
        _notes: &str,
        _rules: Option<&str>,
    ) -> Result<Box<dyn Engine>, String> {
        Ok(Box::new(Reporting(engine == "codex", false)))
    }

    fn home_engine(&self) -> &str {
        "codex"
    }
}

#[test]
fn what_sub_agents_use_counts_in_their_task_and_an_unmeasured_one_is_said() {
    if python().is_none() {
        return;
    }
    let dir = tempdir();
    let repo = repo(dir.path());
    let budget = Budget {
        tokens: Some(100),
        usd: None,
    };
    let harness = open(dir.path(), budget, &[]);
    let mut task = harness.create_task(&repo, "agents-b", "HEAD").unwrap();
    task.set_agents(Arc::new(Agents));
    let agents = json!({ "agents": [
        { "engine": "codex", "title": "Revue", "prompt": "Relis" },
        { "engine": "claude", "title": "Audit", "prompt": "Audite" },
    ] });
    let mut engine = ScriptedEngine::new(vec![
        EngineStep::UseTool {
            id: "d1".into(),
            name: "delegate".into(),
            input: agents,
        },
        EngineStep::Say {
            text: "never said".into(),
        },
    ]);
    let error = harness
        .run_turn(&mut task, "Délègue", &mut engine)
        .unwrap_err();
    assert!(matches!(error, HarnessError::Budget(_)), "{error}");
    let events = harness.journal().task_events("agents-b").unwrap();
    let spent = last(&events, "budget.usage");
    assert_eq!(
        (spent["source"].as_str(), spent["tokens"].as_u64()),
        (Some("agent"), Some(150))
    );
    assert_eq!(spent["agentId"], "d1-1");
    let unmeasured: Vec<_> = events
        .iter()
        .filter(|e| e.kind == "budget.unmeasured")
        .map(|e| (e.payload["source"].clone(), e.payload["agentId"].clone()))
        .collect();
    // The second sub-agent, then the task's own engine: neither said its tokens.
    assert_eq!(
        unmeasured,
        vec![
            (json!("agent"), json!("d1-2")),
            (json!("engine"), json!(null))
        ]
    );
    assert_eq!(last(&events, "turn.failed")["reason"], "budget");
    assert!(events.iter().any(|e| e.kind == "checkpoint.created"));
    harness.close_task(task).unwrap();
}
