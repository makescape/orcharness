//! Budgets and places (DEV-ESC-32): a turn over its budget stops after its
//! checkpoint, what it used stays journaled, and a turn without a free place of its
//! engine waits in line instead of starting.
use crate::support::{git, python, repo, tempdir, Collect};
use orcharness_kernel::engine::{Engine, EngineError, EngineStep, ScriptedEngine, ToolResult};
use orcharness_kernel::harness::Budget;
use orcharness_kernel::permissions::{Decision, StaticApprover};
use orcharness_kernel::usage::TokenUsage;
use orcharness_kernel::{Harness, HarnessConfig, HarnessError, Task};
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

fn last<'a>(events: &'a [orcharness_kernel::journal::Event], kind: &str) -> &'a serde_json::Value {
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
            input: json!({ "code": "orcharness.write_file('notes.md', 'avant')" }),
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
    assert!(failed["error"].as_str().unwrap().contains("1200 tokens"));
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

/// 300 000 uncached input tokens of GPT-6.2 Sol: 1.20 $ at its long-context rate,
/// 0.60 $ at the standard rate only.
fn long_request() -> ScriptedEngine {
    ScriptedEngine::new(vec![
        EngineStep::Usage(vec![TokenUsage {
            model: Some("gpt-6.2-sol".into()),
            input: 300_000,
            ..TokenUsage::default()
        }]),
        EngineStep::Say {
            text: "never said".into(),
        },
    ])
}

#[test]
fn a_long_request_crosses_the_dollar_limit() {
    if python().is_none() {
        return;
    }
    let dir = tempdir();
    let repo = repo(dir.path());
    let usd = Budget {
        tokens: None,
        usd: Some(1.0),
    };
    let harness = open(dir.path(), usd, &[]);
    let mut task = harness.create_task(&repo, "budget-tiers", "HEAD").unwrap();
    let error = harness
        .run_turn(&mut task, "Lis", &mut long_request())
        .unwrap_err();
    assert!(matches!(error, HarnessError::Budget(_)), "{error}");
    let events = harness.journal().task_events("budget-tiers").unwrap();
    let spent = last(&events, "budget.usage");
    assert!(
        (spent["usd"].as_f64().unwrap() - 1.2).abs() < 1e-9,
        "{spent}"
    );
    assert_eq!(spent["estimated"], true);
    assert_eq!(last(&events, "budget.exceeded")["limit"], "usd");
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
        assert!(Instant::now() < deadline, "waited in vain: {what}");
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
    until("a holds the place", || {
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
    assert!(ran.unwrap_err().contains("while queued"));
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
    use orcharness_kernel::harness::WorkerSource;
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

impl orcharness_kernel::harness::AgentSource for Agents {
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

/// What the usage page counts of a task is what its budget counted, its long request's
/// floor included; a sub-agent counts under its own engine; and all of it stays the same
/// once the task is deleted (`usage.retained`).
#[test]
fn the_usage_of_a_task_is_its_budget_and_outlives_its_deletion() {
    use orcharness_kernel::harness::usage_summary::{self, Summary};
    if python().is_none() {
        return;
    }
    let dir = tempdir();
    let repo = repo(dir.path());
    let harness = open(dir.path(), Budget::default(), &[]);
    let mut task = harness.create_task(&repo, "usage-1", "HEAD").unwrap();
    task.set_agents(Arc::new(Agents));
    let sol = |input, output| {
        EngineStep::Usage(vec![TokenUsage {
            model: Some("gpt-6.2-sol".into()),
            input,
            output,
            ..TokenUsage::default()
        }])
    };
    let agents = json!({ "agents": [{ "engine": "codex", "title": "Revue", "prompt": "Relis" }] });
    let mut engine = ScriptedEngine::new(vec![
        sol(300_000, 0),
        EngineStep::UseTool {
            id: "d1".into(),
            name: "delegate".into(),
            input: agents,
        },
        // The output of the long request, reported apart: priced at its tier.
        sol(300_000, 100_000),
        EngineStep::Say {
            text: "Fini".into(),
        },
    ]);
    harness
        .run_turn(&mut task, "Travaille", &mut engine)
        .unwrap();
    harness.close_task(task).unwrap();
    let read = || -> Summary {
        let mut kinds = vec![usage_summary::USAGE, usage_summary::RETAINED];
        kinds.extend(usage_summary::STARTS);
        let events = harness
            .journal()
            .kinds_between(i64::MIN, i64::MAX, &kinds)
            .unwrap();
        usage_summary::summarize(&events, 0, i64::MAX, |engine| {
            Some(
                if engine.contains("codex") {
                    "chatgpt"
                } else {
                    engine
                }
                .to_owned(),
            )
        })
    };

    let events = harness.journal().task_events("usage-1").unwrap();
    let reports: Vec<_> = events.iter().filter(|e| e.kind == "budget.usage").collect();
    let engines: Vec<_> = reports
        .iter()
        .map(|e| e.payload["engine"].clone())
        .collect();
    assert_eq!(
        engines,
        [json!("scripted"), json!("codex"), json!("scripted")]
    );
    let before = read();
    let total: f64 = before
        .buckets
        .iter()
        .filter_map(|b| b.counts.cost_usd)
        .sum();
    let budget = reports.last().unwrap().payload["usd"].as_f64().unwrap();
    assert!((total - budget).abs() < 1e-9, "{total} {budget}");
    let sol = before
        .buckets
        .iter()
        .find(|b| b.model.as_deref() == Some("gpt-6.2-sol"))
        .unwrap();
    // 300 000 input tokens at the long-context rate, then 100 000 output at it too.
    assert!((sol.counts.cost_usd.unwrap() - 2.7).abs() < 1e-9, "{sol:?}");
    assert_eq!(sol.provider.as_deref(), Some("scripted"));
    let agent = before
        .buckets
        .iter()
        .find(|b| b.model.as_deref() == Some("claude-opus-5-5"))
        .unwrap();
    assert_eq!(agent.provider.as_deref(), Some("chatgpt"));
    assert_eq!((agent.counts.input, agent.counts.output), (120, 30));

    harness.delete_task("usage-1").unwrap();

    assert!(harness.journal().task_events("usage-1").unwrap().is_empty());
    assert_eq!(read(), before);
}

/// Plays its steps, one list per turn, and keeps each tool result as the model reads it.
struct Reads {
    turns: std::collections::VecDeque<Vec<EngineStep>>,
    queue: std::collections::VecDeque<EngineStep>,
    read: Vec<String>,
}

impl Reads {
    fn new(turns: Vec<Vec<EngineStep>>) -> Self {
        Self {
            turns: turns.into(),
            queue: Default::default(),
            read: Vec::new(),
        }
    }
}

impl Engine for Reads {
    fn name(&self) -> &str {
        "reads"
    }
    fn start_turn(&mut self, _consigne: &str) -> Result<(), EngineError> {
        self.queue = self.turns.pop_front().unwrap_or_default().into();
        Ok(())
    }
    fn next(&mut self, last: Option<ToolResult>) -> Result<EngineStep, EngineError> {
        if let Some(result) = last {
            self.read
                .push(orcharness_kernel::engine::render_result_with_note(&result).1);
        }
        Ok(self.queue.pop_front().unwrap_or(EngineStep::Done))
    }
}

fn write(id: &str) -> EngineStep {
    EngineStep::UseTool {
        id: id.into(),
        name: "run_code".into(),
        input: json!({ "code": format!("orcharness.write_file('{id}.txt', 'x')") }),
    }
}

#[test]
fn a_request_step_limit_stops_before_the_second_tool_and_expires_after_the_checkpoint() {
    if python().is_none() {
        return;
    }
    let dir = tempdir();
    let repo = repo(dir.path());
    let harness = open(dir.path(), Budget::default(), &[]);
    let mut task = harness.create_task(&repo, "one-step", "HEAD").unwrap();
    let mut engine = Reads::new(vec![
        vec![write("first"), write("never")],
        vec![write("second"), write("third")],
    ]);
    let error = task
        .with_turn_limits(Some(1), None, |task| {
            harness.run_turn(task, "First", &mut engine)
        })
        .unwrap_err();
    assert!(matches!(error, HarnessError::StepLimit(1, _)), "{error}");
    assert!(task.worktree.path.join("first.txt").is_file());
    assert!(!task.worktree.path.join("never.txt").exists());
    assert!(engine.read[0].contains("That was the last tool call"));
    let events = harness.journal().task_events("one-step").unwrap();
    assert_eq!(
        last(&events, "turn.started")["turnLimits"],
        json!({"maxSteps": 1})
    );
    assert_eq!(last(&events, "turn.failed")["reason"], "tool_call_limit");
    assert!(events.iter().any(|e| e.kind == "checkpoint.created"));
    harness.run_turn(&mut task, "Next", &mut engine).unwrap();
    assert!(task.worktree.path.join("third.txt").is_file());
}

#[test]
fn a_request_cost_limit_counts_deltas_and_keeps_the_task_budget() {
    let dir = tempdir();
    let repo = repo(dir.path());
    let budget = Budget {
        tokens: None,
        usd: Some(12.0),
    };
    let harness = open(dir.path(), budget.clone(), &[]);
    let mut task = harness.create_task(&repo, "one-cost", "HEAD").unwrap();
    let billed = |cost_usd| {
        EngineStep::Usage(vec![TokenUsage {
            cost_usd: Some(cost_usd),
            ..Default::default()
        }])
    };
    let mut engine = Reads::new(vec![
        vec![billed(1.0)],
        vec![billed(0.125), billed(0.125), billed(0.25), write("never")],
        vec![billed(2.0)],
    ]);
    harness.run_turn(&mut task, "Earlier", &mut engine).unwrap();
    let error = task
        .with_turn_limits(None, Some(0.25), |task| {
            harness.run_turn(task, "First", &mut engine)
        })
        .unwrap_err();
    assert!(
        matches!(error, HarnessError::Budget(_)) && error.to_string().contains("maxCostUsd"),
        "{error}"
    );
    assert_eq!(task.spend().usd(), Some(1.25));
    assert_eq!(task.spend().budget(), &budget);
    assert!(!task.worktree.path.join("never.txt").exists());
    let events = harness.journal().task_events("one-cost").unwrap();
    assert_eq!(
        last(&events, "turn.started")["turnLimits"],
        json!({"maxCostUsd": 0.25})
    );
    assert_eq!(last(&events, "budget.turn_exceeded")["maxCostUsd"], 0.25);
    assert_eq!(last(&events, "turn.failed")["reason"], "budget");
    harness.run_turn(&mut task, "Next", &mut engine).unwrap();
    assert_eq!(task.spend().usd(), Some(3.25));
}

#[test]
fn a_request_cost_limit_cannot_silently_run_unmeasured() {
    let dir = tempdir();
    let repo = repo(dir.path());
    let harness = open(dir.path(), Budget::default(), &[]);
    let mut task = harness.create_task(&repo, "no-cost", "HEAD").unwrap();
    let mut engine = Reads::new(vec![
        vec![],
        vec![EngineStep::Usage(Vec::new())],
        vec![
            EngineStep::Usage(vec![TokenUsage {
                model: Some("no-known-price".into()),
                input: 12,
                ..Default::default()
            }]),
            write("never"),
        ],
    ]);
    for reason in ["missing engine usage", "missing engine usage", "no price"] {
        let error = task
            .with_turn_limits(None, Some(1.0), |task| {
                harness.run_turn(task, "First", &mut engine)
            })
            .unwrap_err();
        assert!(
            matches!(error, HarnessError::Budget(_)) && error.to_string().contains(reason),
            "{error}"
        );
    }
    assert!(!task.worktree.path.join("never.txt").exists());
}

const BUDGET_NOTE: &str = "[orcharness] By the usage the engine reported so far";

/// The model is told of 80 % of its budget with the next tool result, once in the turn;
/// `budget.warning` and the stop at the limit are as before.
#[test]
fn the_model_is_told_of_eighty_percent_with_the_next_tool_result_only() {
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
    let mut task = harness.create_task(&repo, "budget-note", "HEAD").unwrap();
    let mut engine = Reads::new(vec![vec![
        usage(500, 0),
        write("c1"),
        usage(800, 50),
        write("c2"),
        write("c3"),
        usage(1100, 100),
        EngineStep::Say {
            text: "never said".into(),
        },
    ]]);
    let error = harness
        .run_turn(&mut task, "Écris", &mut engine)
        .unwrap_err();
    assert!(matches!(error, HarnessError::Budget(_)), "{error}");

    // Three results reached the model; only the one after the crossing has the note.
    assert_eq!(engine.read.len(), 3, "{:?}", engine.read);
    let noted: Vec<bool> = engine
        .read
        .iter()
        .map(|text| text.contains(BUDGET_NOTE))
        .collect();
    assert_eq!(noted, [false, true, false], "{:?}", engine.read);
    let note = &engine.read[1];
    assert_eq!(note.matches(BUDGET_NOTE).count(), 1);
    assert!(
        note.contains("--- turn limit ---\n[orcharness] Turn elapsed: ")
            && note.ends_with(
                "s.\n[orcharness] By the usage the engine reported so far, this task has used 850 tokens of its budget of 1000 tokens (85 %). Reports can lag, so the real figure may already be higher. When a budget limit is reached, the turn is stopped after its checkpoint, even before your final answer. Wrap up: finish the step in progress, check your work, then give your final answer. The user can then raise the budget and continue the task."
        ),
        "{note}"
    );
    // The third call ran, after the note.
    assert!(task.worktree.path.join("c3.txt").exists());

    // The journal is as before: one warning at 850, then the stop at the limit.
    let events = harness.journal().task_events("budget-note").unwrap();
    let kinds: Vec<&str> = events.iter().map(|e| e.kind.as_str()).collect();
    assert_eq!(kinds.iter().filter(|k| **k == "budget.warning").count(), 1);
    assert_eq!(
        last(&events, "budget.warning"),
        &json!({ "limit": "tokens", "used": 850.0, "budget": 1000.0, "ratio": 0.8 })
    );
    let at = |kind: &str| kinds.iter().position(|k| *k == kind).unwrap();
    assert!(at("budget.warning") < at("budget.exceeded"));
    assert!(at("budget.exceeded") < at("checkpoint.created"));
    assert!(at("checkpoint.created") < at("turn.failed"));
    assert_eq!(last(&events, "turn.failed")["reason"], "budget");
    assert!(!kinds.contains(&"engine.message"), "the turn stopped first");
}

/// A turn that starts above 80 % (crossed in an earlier turn, the task reopened since) is
/// told on its first tool result, before the note on the calls left; no new warning.
#[test]
fn a_reopened_task_above_eighty_percent_is_told_on_its_first_tool_result() {
    if python().is_none() {
        return;
    }
    let dir = tempdir();
    let repo = repo(dir.path());
    let mut config = HarnessConfig::new(dir.path().join("data"));
    config.python = python();
    config.budget = Budget {
        tokens: Some(1000),
        usd: None,
    };
    config.max_tool_calls = 2;
    let harness = Harness::open(
        config,
        Arc::new(StaticApprover(Decision::Allow)),
        Arc::new(Collect::default()),
    )
    .unwrap();
    let mut task = harness.create_task(&repo, "budget-later", "HEAD").unwrap();
    // The first turn crosses the share after its last tool result, as an engine that
    // reports only at the end of its prompt: that turn cannot be told.
    let mut engine = Reads::new(vec![
        vec![
            write("c1"),
            usage(850, 0),
            EngineStep::Say {
                text: "fini".into(),
            },
        ],
        vec![
            write("d1"),
            write("d2"),
            EngineStep::Say {
                text: "fini".into(),
            },
        ],
    ]);
    harness.run_turn(&mut task, "Écris", &mut engine).unwrap();
    assert_eq!(engine.read.len(), 1);
    assert!(!engine.read[0].contains(BUDGET_NOTE), "{}", engine.read[0]);
    let warnings = |harness: &Harness| {
        kinds(harness, "budget-later")
            .iter()
            .filter(|k| *k == "budget.warning")
            .count()
    };
    assert_eq!(warnings(&harness), 1);

    harness.close_task(task).unwrap();
    let mut task = harness.reopen_task("budget-later").unwrap().task;
    assert_eq!(task.spend().tokens(), 850);
    engine.read.clear();
    harness
        .run_turn(&mut task, "Continue", &mut engine)
        .unwrap();
    assert_eq!(engine.read.len(), 2, "{:?}", engine.read);
    let first = &engine.read[0];
    let budget_at = first.find(BUDGET_NOTE).expect(first);
    let calls_at = first.find("[orcharness] 1 tool call left").expect(first);
    assert!(budget_at < calls_at, "{first}");
    assert!(first.contains("850 tokens of its budget of 1000 tokens (85 %)"));
    assert_eq!(first.matches("--- turn limit ---").count(), 1, "{first}");
    // Told once in the turn: the last result has the calls note only.
    assert!(!engine.read[1].contains(BUDGET_NOTE), "{}", engine.read[1]);
    assert!(engine.read[1].contains("That was the last tool call"));
    // Nothing journaled anew for the note.
    assert_eq!(warnings(&harness), 1);
    harness.close_task(task).unwrap();
}
