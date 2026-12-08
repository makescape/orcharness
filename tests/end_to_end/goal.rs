//! The goal loop (`docs/agents/goal-loop.md`) driven as the CLI and the host drive it:
//! `goal_next` after every turn, with a scripted engine whose prompts are kept.
use crate::support::{cell, harness_with_flags, python, repo, tempdir};
use serde_json::json;
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use termorcharness::engine::{Engine, EngineError, EngineStep, ToolResult};
use termorcharness::harness::{GoalAction, GoalLimits, GoalSpec, GoalStatus, GoalStep};
use termorcharness::permissions::PermissionMode;
use termorcharness::{Harness, Task};

fn code(text: &str) -> EngineStep {
    EngineStep::UseTool {
        id: format!("c-{}", text.len()),
        name: "run_code".into(),
        input: json!({ "code": text }),
    }
}

fn say(text: &str) -> EngineStep {
    EngineStep::Say { text: text.into() }
}

/// One script per turn, in order; a turn past the last does nothing.
struct Turns {
    scripts: VecDeque<Vec<EngineStep>>,
    current: VecDeque<EngineStep>,
    prompts: Arc<Mutex<Vec<String>>>,
}

impl Turns {
    fn new(scripts: Vec<Vec<EngineStep>>) -> (Self, Arc<Mutex<Vec<String>>>) {
        let prompts = Arc::new(Mutex::new(Vec::new()));
        let engine = Self {
            scripts: scripts.into(),
            current: VecDeque::new(),
            prompts: Arc::clone(&prompts),
        };
        (engine, prompts)
    }
}

impl Engine for Turns {
    fn name(&self) -> &str {
        "scripted"
    }
    fn start_turn(&mut self, prompt: &str) -> Result<(), EngineError> {
        self.prompts.lock().unwrap().push(prompt.to_owned());
        self.current = self.scripts.pop_front().unwrap_or_default().into();
        Ok(())
    }
    fn next(&mut self, _: Option<ToolResult>) -> Result<EngineStep, EngineError> {
        Ok(self.current.pop_front().unwrap_or(EngineStep::Done))
    }
}

/// What the CLI does: decide, run, wait, until the goal stops. At most `turns` turns.
fn drive(h: &Harness, t: &mut Task, engine: &mut dyn Engine, turns: usize) -> GoalStatus {
    let mut ran = 0;
    loop {
        match h.goal_next(t).unwrap() {
            GoalStep::Continue(prompt) => {
                assert!(ran < turns, "more turns than the script expects");
                ran += 1;
                h.run_turn(t, &prompt, engine).unwrap();
            }
            GoalStep::Wait(Some(delay)) => std::thread::sleep(delay),
            GoalStep::Wait(None) => {
                while t.has_rlm_jobs() {
                    h.collect_rlm_jobs(t).unwrap();
                    std::thread::sleep(Duration::from_millis(50));
                }
            }
            GoalStep::Idle => break,
        }
    }
    h.goal(&t.id).unwrap().unwrap().status
}

fn spec(objective: &str, checks: &[&str]) -> GoalSpec {
    GoalSpec {
        objective: objective.into(),
        checks: checks.iter().map(|c| c.to_string()).collect(),
        limits: None,
    }
}

fn kinds(h: &Harness, t: &Task, kind: &str) -> Vec<serde_json::Value> {
    h.journal()
        .task_events(&t.id)
        .unwrap()
        .into_iter()
        .filter(|e| e.kind == kind)
        .map(|e| e.payload)
        .collect()
}

#[test]
fn a_long_benchmark_objective_reaches_every_goal_turn_in_full() {
    let directory = tempdir();
    let h = harness_with_flags(directory.path(), &["runtime.goal"], Arc::default());
    let root = repo(directory.path());
    let mut task = h.create_task(&root, "long-goal", "HEAD").unwrap();
    let objective = format!(
        "{}\nVerify the final deliverable.",
        "Benchmark requirement.\n".repeat(240)
    );
    assert!(objective.chars().count() > 5300);
    assert_eq!(
        h.set_goal(&task.id, spec(&objective, &[]))
            .unwrap()
            .objective,
        objective
    );
    let (mut engine, prompts) = Turns::new(vec![
        vec![say("Still working.")],
        vec![say("Ready for the next check.")],
    ]);
    for _ in 0..2 {
        let GoalStep::Continue(prompt) = h.goal_next(&mut task).unwrap() else {
            panic!("the goal should continue");
        };
        h.run_turn(&mut task, &prompt, &mut engine).unwrap();
    }
    let prompts = prompts.lock().unwrap();
    assert_eq!(prompts.len(), 2);
    for prompt in prompts.iter() {
        assert!(prompt.contains(&format!("<objective>\n{objective}\n</objective>")));
    }
    h.close_task(task).unwrap();
}

// Background commands (`termorcharness.run`) have no Windows backend yet (docs/agents/kernel-jobs.md).
#[cfg(not(windows))]
#[test]
fn a_claim_is_accepted_only_once_the_checks_pass() {
    let Some(_) = python() else { return };
    let directory = tempdir();
    let h = harness_with_flags(directory.path(), &["runtime.goal"], Arc::default());
    let root = repo(directory.path());
    let mut t = h.create_task(&root, "goal-checks", "HEAD").unwrap();
    h.set_goal(&t.id, spec("Write ok in out.txt", &["grep -q ok out.txt"]))
        .unwrap();
    let (mut engine, prompts) = Turns::new(vec![
        vec![
            code("open('out.txt', 'w').write('ko')"),
            code("termorcharness.goal.complete('wrote out.txt')"),
        ],
        vec![
            code("open('out.txt', 'w').write('ok')"),
            code("termorcharness.goal.complete('fixed out.txt')"),
        ],
    ]);
    assert_eq!(drive(&h, &mut t, &mut engine, 2), GoalStatus::Completed);
    let prompts = prompts.lock().unwrap();
    assert!(prompts[0].starts_with("[goal] Continue working toward the active goal"));
    assert!(prompts[0].contains("<objective>\nWrite ok in out.txt\n</objective>"));
    assert!(prompts[0].contains("`grep -q ok out.txt`"));
    assert!(
        prompts[1].contains("one of its checks failed"),
        "{}",
        prompts[1]
    );
    assert!(prompts[1].contains("`grep -q ok out.txt`: failed, exit 1"));
    let checked = kinds(&h, &t, "goal.checked");
    assert_eq!(checked.len(), 2);
    assert_eq!(checked[0]["ok"], false);
    assert_eq!(checked[1]["ok"], true);
    // Each goal turn says so, and the checks never reach the model as its own commands.
    let started = kinds(&h, &t, "turn.started");
    assert_eq!(started[0]["goal"]["reason"], "started");
    assert_eq!(started[1]["goal"]["reason"], "checks_failed");
    assert!(started.iter().all(|s| s.get("rlmJobs").is_none()));
    h.close_task(t).unwrap();
}

// Background commands (`termorcharness.run`) have no Windows backend yet (docs/agents/kernel-jobs.md).
#[cfg(not(windows))]
#[test]
fn a_claim_on_an_unchanged_worktree_is_not_checked_again_and_three_block_the_goal() {
    let Some(_) = python() else { return };
    let directory = tempdir();
    let h = harness_with_flags(directory.path(), &["runtime.goal"], Arc::default());
    let root = repo(directory.path());
    let mut t = h.create_task(&root, "goal-unchanged", "HEAD").unwrap();
    h.set_goal(&t.id, spec("Make the check pass", &["false"]))
        .unwrap();
    let claim = || {
        vec![
            code("print('looking')"),
            code("termorcharness.goal.complete('done, I think')"),
        ]
    };
    let (mut engine, prompts) = Turns::new(vec![claim(), claim(), claim(), claim()]);
    assert_eq!(drive(&h, &mut t, &mut engine, 4), GoalStatus::Blocked);
    let prompts = prompts.lock().unwrap();
    assert!(prompts[2].contains("were not run again"), "{}", prompts[2]);
    let checked = kinds(&h, &t, "goal.checked");
    assert_eq!(checked.iter().filter(|c| c["skipped"] == true).count(), 3);
    assert_eq!(checked.iter().filter(|c| c["skipped"] != true).count(), 1);
    h.close_task(t).unwrap();
}

#[test]
fn three_turns_without_action_block_the_goal_with_the_last_answer() {
    let Some(_) = python() else { return };
    let directory = tempdir();
    let h = harness_with_flags(directory.path(), &["runtime.goal"], Arc::default());
    let root = repo(directory.path());
    let mut t = h.create_task(&root, "goal-idle", "HEAD").unwrap();
    h.set_goal(&t.id, spec("Deploy to production", &[]))
        .unwrap();
    let stuck = || vec![say("Operator action is required.")];
    let (mut engine, _) = Turns::new(vec![stuck(), stuck(), stuck()]);
    assert_eq!(drive(&h, &mut t, &mut engine, 3), GoalStatus::Blocked);
    let goal = h.goal(&t.id).unwrap().unwrap();
    assert_eq!(goal.reason.as_deref(), Some("Operator action is required."));
    h.close_task(t).unwrap();
}

// Background commands (`termorcharness.run`) have no Windows backend yet (docs/agents/kernel-jobs.md).
#[cfg(not(windows))]
#[test]
fn a_turn_that_only_started_a_command_waits_for_it() {
    let Some(_) = python() else { return };
    let directory = tempdir();
    let h = harness_with_flags(directory.path(), &["runtime.goal"], Arc::default());
    let root = repo(directory.path());
    let mut t = h.create_task(&root, "goal-wait", "HEAD").unwrap();
    h.set_goal(&t.id, spec("Build", &["test -f built"]))
        .unwrap();
    let (mut engine, prompts) = Turns::new(vec![
        vec![code("termorcharness.run('sleep 0.5 && touch built')")],
        vec![
            code("import os; print(os.path.exists('built'))"),
            code("termorcharness.goal.complete('built')"),
        ],
    ]);
    assert_eq!(drive(&h, &mut t, &mut engine, 2), GoalStatus::Completed);
    let judged = kinds(&h, &t, "goal.judged");
    assert_eq!(judged[0]["outcome"], "waiting");
    let started = kinds(&h, &t, "turn.started");
    assert_eq!(started[1]["goal"]["reason"], "waited");
    // The command's end opens the next turn's prompt, once.
    let prompts = prompts.lock().unwrap();
    assert!(
        prompts[1].contains("[Termorcharness background commands finished]"),
        "{}",
        prompts[1]
    );
    h.close_task(t).unwrap();
}

#[test]
fn a_spent_limit_gets_one_wrap_up_turn_then_stops() {
    let Some(_) = python() else { return };
    let directory = tempdir();
    let h = harness_with_flags(directory.path(), &["runtime.goal"], Arc::default());
    let root = repo(directory.path());
    let mut t = h.create_task(&root, "goal-limit", "HEAD").unwrap();
    let mut goal = spec("A long refactor", &[]);
    goal.limits = Some(GoalLimits {
        continuations: 2,
        ..GoalLimits::default()
    });
    h.set_goal(&t.id, goal).unwrap();
    let work = || vec![code("print('step')")];
    let (mut engine, prompts) = Turns::new(vec![work(), work(), vec![say("Progress: two steps.")]]);
    assert_eq!(drive(&h, &mut t, &mut engine, 3), GoalStatus::BudgetLimited);
    let prompts = prompts.lock().unwrap();
    assert_eq!(prompts.len(), 3);
    assert!(
        prompts[2].contains("has reached its limit"),
        "{}",
        prompts[2]
    );
    // No resume past a spent limit.
    assert!(h.control_goal(&t.id, GoalAction::Resume).is_err());
    h.close_task(t).unwrap();
}

#[test]
fn a_human_turn_breaks_an_idle_streak_and_a_failed_turn_pauses_the_goal() {
    let Some(_) = python() else { return };
    let directory = tempdir();
    let h = harness_with_flags(directory.path(), &["runtime.goal"], Arc::default());
    let root = repo(directory.path());
    let mut t = h.create_task(&root, "goal-human", "HEAD").unwrap();
    h.set_goal(&t.id, spec("Answer the user", &[])).unwrap();
    let (mut engine, _) = Turns::new(vec![
        vec![say("Waiting.")],
        vec![say("Still waiting.")],
        vec![say("Here is the answer to your question.")],
        vec![say("Waiting.")],
        vec![say("Waiting.")],
    ]);
    for _ in 0..2 {
        let GoalStep::Continue(prompt) = h.goal_next(&mut t).unwrap() else {
            panic!("the goal goes on")
        };
        h.run_turn(&mut t, &prompt, &mut engine).unwrap();
    }
    // A human turn: not one of the goal's, it resets the streak.
    let GoalStep::Continue(_) = h.goal_next(&mut t).unwrap() else {
        panic!("the goal goes on")
    };
    t.clear_goal_turn();
    h.run_turn(&mut t, "What is the status?", &mut engine)
        .unwrap();
    // Two more idle turns do not block it: the streak restarted.
    for _ in 0..2 {
        let GoalStep::Continue(prompt) = h.goal_next(&mut t).unwrap() else {
            panic!("the goal goes on after a human turn")
        };
        h.run_turn(&mut t, &prompt, &mut engine).unwrap();
    }
    assert_eq!(h.goal(&t.id).unwrap().unwrap().status, GoalStatus::Active);
    let judged: Vec<_> = kinds(&h, &t, "goal.judged")
        .into_iter()
        .map(|j| j["outcome"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(judged, ["idle", "idle", "human", "idle"]);
    // A failed turn (here: an interrupted one) pauses it, with the reason.
    h.journal()
        .append(
            &t.id,
            Some(99),
            "turn.failed",
            json!({"error": "stop", "reason": "interrupted"}),
        )
        .unwrap();
    assert_eq!(h.goal_next(&mut t).unwrap(), GoalStep::Idle);
    let goal = h.goal(&t.id).unwrap().unwrap();
    assert_eq!(goal.status, GoalStatus::Paused);
    assert_eq!(goal.reason.as_deref(), Some("tour interrompu"));
    // Resumed by the user: it goes on.
    h.control_goal(&t.id, GoalAction::Resume).unwrap();
    assert!(matches!(
        h.goal_next(&mut t).unwrap(),
        GoalStep::Continue(_)
    ));
    t.clear_goal_turn();
    h.close_task(t).unwrap();
}

#[test]
fn the_model_cannot_claim_before_working_nor_in_plan_mode_and_may_block() {
    let Some(_) = python() else { return };
    let directory = tempdir();
    let h = harness_with_flags(directory.path(), &["runtime.goal"], Arc::default());
    let root = repo(directory.path());
    let mut t = h.create_task(&root, "goal-claim", "HEAD").unwrap();
    assert_eq!(
        cell(&h, &mut t, "termorcharness.goal.get()")["value"],
        json!(null)
    );
    assert!(
        cell(&h, &mut t, "termorcharness.goal.complete('x')")["error"]
            .as_str()
            .unwrap()
            .contains("no active goal")
    );
    h.set_goal(&t.id, spec("Ship it", &[])).unwrap();
    let early = cell(&h, &mut t, "termorcharness.goal.complete('done')");
    assert!(
        early["error"]
            .as_str()
            .unwrap()
            .contains("nothing was done"),
        "{early}"
    );
    let got = cell(&h, &mut t, "termorcharness.goal.get()['objective']");
    assert_eq!(got["value"], "'Ship it'");
    h.set_mode(&mut t, PermissionMode::Plan).unwrap();
    let planned = cell(&h, &mut t, "termorcharness.goal.complete('done')");
    assert!(
        planned["error"].as_str().unwrap().contains("plan mode"),
        "{planned}"
    );
    cell(
        &h,
        &mut t,
        "termorcharness.goal.block('needs the production password')",
    );
    let goal = h.goal(&t.id).unwrap().unwrap();
    assert_eq!(goal.status, GoalStatus::Blocked);
    assert_eq!(
        goal.reason.as_deref(),
        Some("needs the production password")
    );
    assert_eq!(h.goal_next(&mut t).unwrap(), GoalStep::Idle);
    // Another goal is refused until this one is cleared.
    assert!(h.set_goal(&t.id, spec("Other", &[])).is_err());
    h.control_goal(&t.id, GoalAction::Clear).unwrap();
    h.set_goal(&t.id, spec("Other", &[])).unwrap();
    h.close_task(t).unwrap();
}

#[test]
fn without_the_flag_there_is_no_goal() {
    let Some(_) = python() else { return };
    let directory = tempdir();
    let h = harness_with_flags(directory.path(), &[], Arc::default());
    let root = repo(directory.path());
    let mut t = h.create_task(&root, "goal-off", "HEAD").unwrap();
    assert!(h.set_goal(&t.id, spec("Anything", &[])).is_err());
    assert_eq!(h.goal_next(&mut t).unwrap(), GoalStep::Idle);
    let missing = cell(&h, &mut t, "termorcharness.goal");
    assert!(
        missing["error"]
            .as_str()
            .unwrap()
            .contains("AttributeError"),
        "{missing}"
    );
    h.close_task(t).unwrap();
}

#[test]
fn a_reopened_session_pauses_its_goal() {
    let Some(_) = python() else { return };
    let directory = tempdir();
    let h = harness_with_flags(directory.path(), &["runtime.goal"], Arc::default());
    let root = repo(directory.path());
    let t = h.create_task(&root, "goal-reopen", "HEAD").unwrap();
    h.set_goal(&t.id, spec("Long work", &[])).unwrap();
    h.goal_reopened(&t.id).unwrap();
    let goal = h.goal(&t.id).unwrap().unwrap();
    assert_eq!(goal.status, GoalStatus::Paused);
    h.close_task(t).unwrap();
}

/// A goal turn that cannot start (here a permission file that does not read) pauses the
/// goal with the error, once, as `run --goal` drives it: no turn is asked for again.
#[test]
fn a_goal_turn_that_cannot_start_pauses_the_goal() {
    let directory = tempdir();
    let h = harness_with_flags(directory.path(), &["runtime.goal"], Arc::default());
    let root = repo(directory.path());
    let mut task = h.create_task(&root, "goal-unstarted", "HEAD").unwrap();
    h.set_goal(&task.id, spec("Do the work.", &[])).unwrap();
    std::fs::write(
        directory.path().join("data/mcp.json"),
        "{ \"permissions\": {} }",
    )
    .unwrap();
    let (mut engine, prompts) = Turns::new(vec![]);
    let mut attempts = 0;
    // The CLI's loop (`goal_loop` in `src/bin/termorcharness/runs.rs`).
    loop {
        match h.goal_next(&mut task).unwrap() {
            GoalStep::Continue(prompt) => {
                attempts += 1;
                assert!(
                    attempts < 3,
                    "the goal asked again for a turn that cannot start"
                );
                let error = h.run_turn(&mut task, &prompt, &mut engine).unwrap_err();
                assert!(h
                    .goal_turn_unstarted(&mut task, &error.to_string())
                    .unwrap());
            }
            GoalStep::Wait(_) => panic!("nothing to wait for"),
            GoalStep::Idle => break,
        }
    }
    assert_eq!(attempts, 1);
    assert!(prompts.lock().unwrap().is_empty());
    let goal = h.goal(&task.id).unwrap().unwrap();
    assert_eq!(goal.status, GoalStatus::Paused);
    let reason = goal.reason.unwrap();
    assert!(
        reason.starts_with("le tour n'a pas pu partir") && reason.contains("mcp.json"),
        "{reason}"
    );
    assert!(kinds(&h, &task, "turn.started").is_empty());
    // A turn that started and failed is the journal's to tell: nothing pending here.
    assert!(!h.goal_turn_unstarted(&mut task, "x").unwrap());
}

/// A goal turn whose checkpoint fails (a leftover lock of its private index) has not
/// started either, though it got past the turn's other preparations: the goal pauses
/// after one attempt, with no `turn.started`.
#[test]
fn a_goal_turn_whose_checkpoint_fails_pauses_the_goal() {
    let directory = tempdir();
    let h = harness_with_flags(directory.path(), &["runtime.goal"], Arc::default());
    let root = repo(directory.path());
    let mut task = h.create_task(&root, "goal-locked", "HEAD").unwrap();
    h.set_goal(&task.id, spec("Do the work.", &[])).unwrap();
    let scratch = directory.path().join("data/scratch/goal-locked");
    std::fs::create_dir_all(&scratch).unwrap();
    std::fs::write(scratch.join("checkpoint.index.lock"), "").unwrap();
    let (mut engine, prompts) = Turns::new(vec![]);
    let mut attempts = 0;
    loop {
        match h.goal_next(&mut task).unwrap() {
            GoalStep::Continue(prompt) => {
                attempts += 1;
                assert!(
                    attempts < 3,
                    "the goal asked again for a turn that cannot start"
                );
                let error = h.run_turn(&mut task, &prompt, &mut engine).unwrap_err();
                assert!(h
                    .goal_turn_unstarted(&mut task, &error.to_string())
                    .unwrap());
            }
            GoalStep::Wait(_) => panic!("nothing to wait for"),
            GoalStep::Idle => break,
        }
    }
    assert_eq!(attempts, 1);
    assert!(prompts.lock().unwrap().is_empty());
    let goal = h.goal(&task.id).unwrap().unwrap();
    assert_eq!(goal.status, GoalStatus::Paused);
    assert!(goal
        .reason
        .unwrap()
        .starts_with("le tour n'a pas pu partir"));
    assert!(kinds(&h, &task, "turn.started").is_empty());
}
