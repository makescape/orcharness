//! The plan of an orchestration (DEV-ESC-72): three workers, one after the two others,
//! carried on across a stop of the harness in the middle, without a duplicate.
use crate::support::Collect;
use crate::workers::{answer, coordinator, eventually, kinds, setup, tool, write, Gate, Workers};
use escape_harness::engine::ScriptedEngine;
use escape_harness::harness::{replay_plans, NodeState, WorkerSource, WorkerState};
use escape_harness::{Harness, HarnessConfig};
use serde_json::{json, Value};
use std::sync::atomic::Ordering;
use std::sync::Arc;

fn plan(c: &str) -> Value {
    json!({ "tasks": [
        { "id": "a", "title": "Partie A", "prompt": write("a.txt", "a\n") },
        { "id": "b", "title": "Partie B", "prompt": "hang" },
        { "id": "c", "title": "Assemblage", "prompt": c, "after": ["a", "b"] },
    ]})
}

/// Every task a worker of `coordinator` was created as, whatever recorded it.
fn worker_tasks(harness: &Harness, coordinator: &str) -> Vec<String> {
    harness
        .journal()
        .kinds_since(0, &["task.created"])
        .unwrap()
        .into_iter()
        .filter(|e| e.payload["worker"]["coordinator"] == coordinator)
        .map(|e| e.task_id)
        .collect()
}

#[test]
fn a_plan_carries_on_after_a_restart_without_starting_a_task_twice() {
    let Some(at) = setup() else { return };
    let mut task = coordinator(&at, "plan-1");
    let mut engine = ScriptedEngine::new(vec![tool(
        "plan",
        "plan_tasks",
        plan(&write("c.txt", "c\n")),
    )]);
    at.harness
        .run_turn(&mut task, "Planifie", &mut engine)
        .unwrap();
    let declared = kinds(&at.harness, "plan-1", "plan.declared");
    assert_eq!(declared.len(), 1);
    assert_eq!(declared[0]["plan"], "p1");
    assert_eq!(declared[0]["nodes"][2]["after"], json!(["a", "b"]));
    let said = answer(&at.harness, "plan-1", "plan");
    assert!(said.contains("Plan p1 declared"), "{said}");
    assert!(
        said.contains("c · Assemblage: not started, waits for a"),
        "{said}"
    );
    // a and b at once, c after them.
    assert_eq!(
        worker_tasks(&at.harness, "plan-1"),
        ["plan-1-w1", "plan-1-w2"]
    );
    eventually("a done, b in its turn", || {
        at.workers.state("plan-1-w1") == WorkerState::Idle
            && !kinds(&at.harness, "plan-1-w2", "turn.started").is_empty()
    });

    // The app stops: b is cut in the middle of its turn. A new harness on the same data,
    // a host that runs nothing yet.
    drop(task);
    let gate = Arc::new(Gate::default());
    let harness = Arc::new(
        Harness::open(
            HarnessConfig::new(&at.data),
            gate.clone(),
            Arc::new(Collect::default()),
        )
        .unwrap(),
    );
    let workers = Workers::new(&harness, &gate);
    let reopened = harness.reopen_task("plan-1").unwrap();
    assert!(
        reopened
            .recap
            .contains("plan of workers p1 (a, b, c) is not finished"),
        "{}",
        reopened.recap
    );
    let mut task = reopened.task;
    assert!(task.set_workers(workers.clone()));
    let mut engine = ScriptedEngine::new(vec![
        tool("wait", "wait", json!({ "timeout": 5 })),
        // Declared again by a model that forgot: refused, nothing starts twice.
        tool("again", "plan_tasks", plan("x")),
    ]);
    harness
        .run_turn(&mut task, "Continue", &mut engine)
        .unwrap();
    let waited = answer(&harness, "plan-1", "wait");
    assert!(
        waited.contains("a · Partie A: done (worker plan-1-w1)"),
        "{waited}"
    );
    assert!(
        waited.contains("b · Partie B: stopped before the end of its turn (worker plan-1-w2)"),
        "{waited}"
    );
    assert!(
        waited.contains("only the user can resume its session"),
        "{waited}"
    );
    assert!(
        waited.contains("c · Assemblage: not started, waits for b (interrupted)"),
        "{waited}"
    );
    let again = answer(&harness, "plan-1", "again");
    assert!(again.contains("the plan p1 is not over"), "{again}");
    assert_eq!(kinds(&harness, "plan-1", "plan.refused").len(), 1);
    assert_eq!(
        worker_tasks(&harness, "plan-1").len(),
        2,
        "b does not start again by itself"
    );
    let nodes = kinds(&harness, "plan-1", "plan.node");
    let states: Vec<(&str, &str)> = nodes
        .iter()
        .map(|n| (n["node"].as_str().unwrap(), n["state"].as_str().unwrap()))
        .collect();
    assert!(
        states.contains(&("a", "done")) && states.contains(&("b", "interrupted")),
        "{states:?}"
    );

    // The user resumes b's session, the same task: it does its work.
    let mut b = harness.reopen_task("plan-1-w2").unwrap().task;
    let mut resumed = ScriptedEngine::from_cells(&[write("b.txt", "b\n")]);
    harness.run_turn(&mut b, "Reprends", &mut resumed).unwrap();
    harness.close_task(b).unwrap();

    // The coordinator waits again: c starts now, after the two others, once.
    let mut engine = ScriptedEngine::new(vec![
        tool("wait2", "wait", json!({ "timeout": 60 })),
        tool("read", "result", json!({ "task": "plan-1-w3" })),
    ]);
    harness
        .run_turn(&mut task, "Continue", &mut engine)
        .unwrap();
    assert_eq!(
        worker_tasks(&harness, "plan-1"),
        ["plan-1-w1", "plan-1-w2", "plan-1-w3"],
        "exactly three tasks"
    );
    assert!(!at.data.join("worktrees/plan-1-w4").exists());
    let events = harness.journal().task_events("plan-1").unwrap();
    let seq = |kind: &str, node: &str, state: Option<&str>| {
        events
            .iter()
            .find(|e| {
                e.kind == kind
                    && e.payload["node"] == node
                    && state.is_none_or(|s| e.payload["state"] == s)
            })
            .map(|e| e.seq)
            .unwrap_or_else(|| panic!("{kind} {node} {state:?}"))
    };
    let c_started = seq("worker.spawned", "c", None);
    assert!(c_started > seq("plan.node", "a", Some("done")));
    assert!(c_started > seq("plan.node", "b", Some("done")));
    let b_done = harness.journal().task_events("plan-1-w2").unwrap();
    let b_finished = b_done.iter().rfind(|e| e.kind == "turn.finished").unwrap();
    assert!(
        c_started > b_finished.seq,
        "c starts after b's work is done"
    );
    // c learns where the changes of a and b are, its own copy not holding them.
    let started = workers.started.lock().unwrap();
    assert_eq!(started.len(), 1, "this host started c alone");
    assert!(started[0]
        .prompt
        .contains("comes after other tasks of the same plan"));
    assert!(started[0].prompt.contains("- a · Partie A: `git diff "));
    assert!(started[0].prompt.contains("- b · Partie B: `git diff "));
    drop(started);
    let read = answer(&harness, "plan-1", "read");
    assert!(read.contains("A\tc.txt"), "{read}");

    // The plan as the journal alone says it: every node done, each on its own task.
    let plans = replay_plans(&events);
    assert_eq!(plans.len(), 1);
    let tasks: Vec<_> = plans[0]
        .nodes
        .iter()
        .map(|n| n.task.clone().unwrap())
        .collect();
    assert_eq!(tasks, ["plan-1-w1", "plan-1-w2", "plan-1-w3"]);
    assert!(plans[0].nodes.iter().all(|n| n.state == NodeState::Done));
    assert!(plans[0].finished());

    workers.stop("plan-1-w3");
    eventually("c closed", || {
        workers.state("plan-1-w3") == WorkerState::Closed
    });
    harness.close_task(task).unwrap();
    // The first harness's b, still in its turn, ends now.
    at.workers.release.store(true, Ordering::SeqCst);
    at.workers.stop("plan-1-w1");
    at.workers.stop("plan-1-w2");
}

#[test]
fn a_plan_whose_tasks_wait_for_each_other_is_refused_and_journaled() {
    let Some(at) = setup() else { return };
    let mut task = coordinator(&at, "plan-2");
    let cyclic = json!({ "tasks": [
        { "id": "a", "title": "A", "prompt": "x", "after": ["b"] },
        { "id": "b", "title": "B", "prompt": "y", "after": ["a"] },
    ]});
    let mut engine = ScriptedEngine::new(vec![tool("plan", "plan_tasks", cyclic)]);
    at.harness
        .run_turn(&mut task, "Planifie", &mut engine)
        .unwrap();
    let said = answer(&at.harness, "plan-2", "plan");
    assert!(said.contains("wait for each other (a → b → a)"), "{said}");
    let refused = kinds(&at.harness, "plan-2", "plan.refused");
    assert_eq!(refused.len(), 1);
    assert_eq!(refused[0]["toolId"], "plan");
    assert!(kinds(&at.harness, "plan-2", "plan.declared").is_empty());
    assert!(worker_tasks(&at.harness, "plan-2").is_empty());
    at.harness.close_task(task).unwrap();
}

/// After `plan_tasks` a model names the nodes it declared: `wait` and `result` take a
/// node id as the task of its worker, and say so of a node whose worker has not started.
#[test]
fn wait_and_result_take_the_id_of_a_plan_node() {
    let Some(at) = setup() else { return };
    let mut task = coordinator(&at, "plan-n");
    let mut engine = ScriptedEngine::new(vec![
        tool("plan", "plan_tasks", plan(&write("c.txt", "c\n"))),
        // b never ends: only a is waited for, by its node id.
        tool("wait", "wait", json!({ "tasks": ["a"], "timeout": 30 })),
        tool("read", "result", json!({ "task": "a" })),
        tool("by-task", "result", json!({ "task": "plan-n-w1" })),
        tool("early", "result", json!({ "task": "c" })),
        tool("nope", "wait", json!({ "tasks": ["z"], "timeout": 1 })),
    ]);
    at.harness
        .run_turn(&mut task, "Planifie", &mut engine)
        .unwrap();
    let waited = answer(&at.harness, "plan-n", "wait");
    assert!(waited.contains("plan-n-w1"), "{waited}");
    let read = answer(&at.harness, "plan-n", "read");
    assert!(read.starts_with("Worker plan-n-w1"), "{read}");
    assert!(read.contains("a.txt"), "{read}");
    assert_eq!(read, answer(&at.harness, "plan-n", "by-task"));
    let early = answer(&at.harness, "plan-n", "early");
    assert!(
        early.contains("the node `c` of plan p1 has no worker yet (state: pending)"),
        "{early}"
    );
    let nope = answer(&at.harness, "plan-n", "nope");
    assert!(
        nope.contains("z is not a worker of this session")
            && nope.contains("a → plan-n-w1")
            && nope.contains("c → not started"),
        "{nope}"
    );
    at.workers.release.store(true, Ordering::SeqCst);
}
