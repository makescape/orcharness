//! The plan of an orchestration (DEV-ESC-72): three workers, one after the two others,
//! carried on across a stop of the harness in the middle, without a duplicate.
use crate::support::Collect;
use crate::workers::{answer, coordinator, eventually, kinds, setup, tool, write, Gate, Workers};
use serde_json::{json, Value};
use std::sync::atomic::Ordering;
use std::sync::Arc;
use termorcharness::engine::ScriptedEngine;
use termorcharness::harness::{replay_plans, NodeState, WorkerSource, WorkerState};
use termorcharness::{Harness, HarnessConfig};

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

/// DEV-ESC-116: interrupting the coordinator while it waits stops its workers, which
/// frees their places; no other node of the plan starts in their stead during that
/// turn. The node left stays pending and starts at the next turn.
/// A stop of the coordinator's turn alone (a close, a delete: no interruption, no
/// `agents_stop`) ends its `wait` at once instead of its 60 s.
#[test]
fn a_stop_of_the_turn_ends_wait_at_once() {
    let Some(at) = setup() else { return };
    let mut task = coordinator(&at, "plan-s");
    let plan = json!({ "tasks": [{ "id": "a", "title": "a", "prompt": "hang" }] });
    let mut engine = ScriptedEngine::new(vec![
        tool("plan", "plan_tasks", plan),
        tool("wait", "wait", json!({ "timeout": 60 })),
    ]);
    let control = task.turn_control();
    let harness = Arc::clone(&at.harness);
    let stop = std::thread::spawn(move || {
        eventually("the worker at work", || {
            worker_tasks(&harness, "plan-s").len() == 1
        });
        std::thread::sleep(std::time::Duration::from_millis(600));
        control.stop("la session a été fermée");
        std::time::Instant::now()
    });
    let ran = at.harness.run_turn(&mut task, "Planifie", &mut engine);
    let ended = std::time::Instant::now();
    let stopped_at = stop.join().unwrap();
    at.workers.release.store(true, Ordering::SeqCst);
    // From the stop itself: `wait` looks every 250 ms, then the checkpoint. A regression
    // waits out the 60 s.
    let after = ended.saturating_duration_since(stopped_at);
    assert!(
        after < std::time::Duration::from_secs(2),
        "wait ended {after:?} after the stop"
    );
    assert!(
        matches!(ran, Err(termorcharness::HarnessError::Stopped(_))),
        "{ran:?}"
    );
    let waited = answer(&at.harness, "plan-s", "wait");
    assert!(
        waited.contains("The turn was stopped (la session a été fermée)."),
        "{waited}"
    );
    at.harness.close_task(task).unwrap();
}

#[test]
fn an_interruption_during_wait_starts_no_other_node() {
    let Some(at) = setup() else { return };
    let mut task = coordinator(&at, "plan-i");
    let hang = |id: &str| json!({ "id": id, "title": id, "prompt": "hang" });
    let plan = json!({ "tasks": [
        hang("a"), hang("b"), hang("c"), hang("d"),
        { "id": "e", "title": "e", "prompt": write("e.txt", "e\n") },
    ]});
    let mut engine = ScriptedEngine::new(vec![
        tool("plan", "plan_tasks", plan),
        tool("wait", "wait", json!({ "timeout": 60 })),
    ]);
    let control = task.turn_control();
    let stop = task.agents_stop();
    let harness = Arc::clone(&at.harness);
    let workers = at.workers.clone();
    let interrupt = std::thread::spawn(move || {
        eventually("four workers at work", || {
            worker_tasks(&harness, "plan-i").len() == 4
        });
        std::thread::sleep(std::time::Duration::from_millis(600));
        // As the host does: the flags first, then the workers stopped. Their sessions
        // close at once, which frees their places, most often while `wait` sleeps between
        // two looks: the pause after which the plan used to move on unchecked.
        stop.store(true, Ordering::SeqCst);
        control.interrupt();
        workers.release.store(true, Ordering::SeqCst);
        harness
            .stop_workers("plan-i", workers.as_ref(), "interrompu")
            .unwrap();
    });
    at.harness
        .run_turn(&mut task, "Planifie", &mut engine)
        .unwrap();
    interrupt.join().unwrap();
    let waited = answer(&at.harness, "plan-i", "wait");
    assert!(waited.contains("Interrupted by the user."), "{waited}");
    assert_eq!(
        worker_tasks(&at.harness, "plan-i").len(),
        4,
        "e did not start after the interruption"
    );
    assert!(
        !kinds(&at.harness, "plan-i", "plan.node")
            .iter()
            .any(|n| n["node"] == "e"),
        "e stays pending"
    );

    // The next turn carries the plan on, once the stopped workers are closed.
    eventually("the four workers closed", || {
        (1..=4).all(|n| at.workers.state(&format!("plan-i-w{n}")) == WorkerState::Closed)
    });
    let mut engine = ScriptedEngine::new(vec![tool("wait", "wait", json!({ "timeout": 60 }))]);
    at.harness
        .run_turn(&mut task, "Continue", &mut engine)
        .unwrap();
    assert_eq!(worker_tasks(&at.harness, "plan-i").len(), 5, "e starts now");
    at.harness.close_task(task).unwrap();
}

#[test]
fn an_unresolved_plan_launch_intent_never_starts_a_replacement() {
    let Some(at) = setup() else { return };
    let mut task = coordinator(&at, "plan-intent");
    let plan = json!({"tasks": [
        {"id":"a", "title":"a", "prompt":write("a.txt", "a\n")},
        {"id":"b", "title":"b", "prompt":write("b.txt", "b\n"), "after":["a"]}
    ]});
    let mut engine = ScriptedEngine::new(vec![tool("plan", "plan_tasks", plan)]);
    at.harness.run_turn(&mut task, "Plan", &mut engine).unwrap();
    eventually("predecessor finished", || {
        at.workers.state("plan-intent-w1") == WorkerState::Idle
    });
    // SHA-256 of `p1\0b`: the host died after recording the claim, before a task was registered.
    let digest = "66f5a23e164fc4aa1cfc80aeb8f8d416bedcccfda99de89b968780a149fe06f1";
    assert!(
        at.harness
            .journal()
            .claim_plan_node(
                "plan-intent",
                1,
                digest,
                json!({"plan":"p1","node":"b","attempt":1})
            )
            .unwrap()
            .1
    );
    for attempt in 0..2 {
        if attempt == 1 {
            drop(task);
            task = at.harness.reopen_task("plan-intent").unwrap().task;
            assert!(task.set_workers(at.workers.clone()));
        }
        let mut engine = ScriptedEngine::new(vec![tool("wait", "wait", json!({"timeout":1}))]);
        at.harness
            .run_turn(&mut task, "Continue", &mut engine)
            .unwrap();
        assert!(answer(&at.harness, "plan-intent", "wait").contains("launch outcome unknown"));
        assert_eq!(worker_tasks(&at.harness, "plan-intent"), ["plan-intent-w1"]);
    }
    assert_eq!(
        kinds(&at.harness, "plan-intent", "plan.attempt_intent").len(),
        2
    );
}

#[test]
fn a_paused_plan_keeps_ready_steps_on_hold_across_reopen() {
    let Some(at) = setup() else { return };
    let mut task = coordinator(&at, "plan-paused");
    let plan = json!({"tasks": [
        {"id":"a", "title":"a", "prompt":write("a.txt", "a\n")},
        {"id":"b", "title":"b", "prompt":write("b.txt", "b\n"), "after":["a"]}
    ]});
    let mut engine = ScriptedEngine::new(vec![tool("plan", "plan_tasks", plan)]);
    at.harness.run_turn(&mut task, "Plan", &mut engine).unwrap();
    at.harness.set_plan_paused("plan-paused", true).unwrap();
    eventually("predecessor finished", || {
        at.workers.state("plan-paused-w1") == WorkerState::Idle
    });
    drop(task);
    task = at.harness.reopen_task("plan-paused").unwrap().task;
    assert!(task.set_workers(at.workers.clone()));
    assert!(at.harness.plan_is_paused("plan-paused").unwrap());
    let mut engine = ScriptedEngine::new(vec![tool("wait", "wait", json!({"timeout":1}))]);
    at.harness
        .run_turn(&mut task, "Continue", &mut engine)
        .unwrap();
    assert!(answer(&at.harness, "plan-paused", "wait").contains("admissions are paused"));
    assert_eq!(worker_tasks(&at.harness, "plan-paused"), ["plan-paused-w1"]);
    at.harness.set_plan_paused("plan-paused", false).unwrap();
    let mut engine = ScriptedEngine::new(vec![tool("wait", "wait", json!({"timeout":10}))]);
    at.harness
        .run_turn(&mut task, "Continue", &mut engine)
        .unwrap();
    assert_eq!(
        worker_tasks(&at.harness, "plan-paused"),
        ["plan-paused-w1", "plan-paused-w2"]
    );
}

fn automatic_flags(config: &mut HarnessConfig, extra: &str) {
    config.flags = termorcharness::flags::Flags::load(
        &config.data_dir,
        Some(&format!("plan.auto-advance,{extra}")),
        &[],
    )
    .unwrap();
}

fn two_steps() -> Value {
    json!({"tasks": [
        {"id":"a", "title":"a", "prompt":write("one.txt", "one\n")},
        {"id":"b", "title":"b", "prompt":write("two.txt", "two\n"), "after":["a"]}
    ]})
}

#[test]
fn automatic_worker_result_is_held_until_the_checkpoint_is_accepted() {
    let Some(at) = crate::workers::setup_with(|config| automatic_flags(config, "")) else {
        return;
    };
    let id = "plan-result-before-acceptance";
    let mut task = coordinator(&at, id);
    let mut engine = ScriptedEngine::new(vec![tool(
        "plan",
        "plan_tasks",
        json!({"tasks":[
            {"id":"a", "title":"A", "prompt":write("one.txt", "worker content\n")}
        ]}),
    )]);
    at.harness.run_turn(&mut task, "Plan", &mut engine).unwrap();
    at.harness.set_plan_paused(id, true).unwrap();
    eventually("worker finished", || {
        at.workers.state("plan-result-before-acceptance-w1") == WorkerState::Idle
    });
    assert!(!kinds(&at.harness, id, "plan.node")
        .iter()
        .any(|event| event["state"] == "done"));
    let mut read = ScriptedEngine::new(vec![tool("early", "result", json!({"task":"a"}))]);
    at.harness.run_turn(&mut task, "Read", &mut read).unwrap();
    let early = answer(&at.harness, id, "early");
    assert!(
        early.contains("no accepted automatic-plan checkpoint"),
        "{early}"
    );
    assert!(!early.contains("+worker content"), "{early}");

    at.harness.advance_automatic_plans(&task).unwrap();
    let mut read = ScriptedEngine::new(vec![tool("accepted", "result", json!({"task":"a"}))]);
    at.harness
        .run_turn(&mut task, "Read accepted", &mut read)
        .unwrap();
    let accepted = answer(&at.harness, id, "accepted");
    assert!(accepted.contains("accepted plan evidence"), "{accepted}");
    assert!(accepted.contains("+worker content"), "{accepted}");
    at.harness
        .stop_workers(id, at.workers.as_ref(), "end test")
        .unwrap();
    at.harness.close_task(task).unwrap();
}

#[test]
fn automatic_plan_recovery_refuses_invalid_or_unreadable_graphs_without_admission() {
    let Some(at) = crate::workers::setup_with(|config| automatic_flags(config, "")) else {
        return;
    };
    let cases = [
        ("empty", json!([])),
        (
            "missing",
            json!([{"id":"a","title":"A","prompt":"a","after":["missing"]}]),
        ),
        (
            "cycle",
            json!([{"id":"a","title":"A","prompt":"a","after":["b"]},
                         {"id":"b","title":"B","prompt":"b","after":["a"]}]),
        ),
        (
            "duplicate",
            json!([{"id":"a","title":"A","prompt":"a"},
                   {"id":"a","title":"B","prompt":"b"}]),
        ),
        ("unreadable", json!("bad")),
    ];
    for (name, nodes) in cases {
        let id = format!("invalid-plan-{name}");
        let mut task = coordinator(&at, &id);
        at.harness
            .journal()
            .append(
                &id,
                None,
                "plan.declared",
                json!({
                    "plan":"p1", "automatic":{}, "nodes":nodes
                }),
            )
            .unwrap();
        let error = at
            .harness
            .advance_automatic_plans(&task)
            .unwrap_err()
            .to_string();
        assert!(
            error.contains("invalide") || error.contains("illisible"),
            "{error}"
        );
        assert!(at.harness.plans_of(&id).is_err());
        assert!(worker_tasks(&at.harness, &id).is_empty());
        let mut engine = ScriptedEngine::new(vec![tool(
            "replace",
            "plan_tasks",
            json!({"tasks":[{"id":"new", "title":"New", "prompt":"x = 1"}]}),
        )]);
        let reason = match at.harness.run_turn(&mut task, "New plan", &mut engine) {
            Ok(_) => answer(&at.harness, &id, "replace"),
            Err(error) => error.to_string(),
        };
        assert!(
            reason.contains("invalide") || reason.contains("illisible"),
            "{reason}"
        );
        assert_eq!(kinds(&at.harness, &id, "plan.declared").len(), 1);
        assert!(worker_tasks(&at.harness, &id).is_empty());
        at.harness.close_task(task).unwrap();
    }
}

#[test]
fn automatic_plan_reopens_and_advances_once_without_a_coordinator_turn() {
    let Some(at) = crate::workers::setup_with(|config| automatic_flags(config, "")) else {
        return;
    };
    let mut task = coordinator(&at, "plan-auto");
    let mut engine = ScriptedEngine::new(vec![tool("plan", "plan_tasks", two_steps())]);
    at.harness.run_turn(&mut task, "Plan", &mut engine).unwrap();
    eventually("predecessor finished", || {
        at.workers.state("plan-auto-w1") == WorkerState::Idle
    });
    drop(task);
    let mut tasks = Vec::new();
    for _ in 0..2 {
        let mut task = at.harness.reopen_task("plan-auto").unwrap().task;
        assert!(task.set_workers(at.workers.clone()));
        tasks.push(task);
    }

    let barrier = std::sync::Barrier::new(2);
    std::thread::scope(|threads| {
        for task in tasks {
            let harness = &at.harness;
            let barrier = &barrier;
            threads.spawn(move || {
                barrier.wait();
                harness.advance_automatic_plans(&task).unwrap();
            });
        }
    });
    assert_eq!(
        worker_tasks(&at.harness, "plan-auto"),
        ["plan-auto-w1", "plan-auto-w2"]
    );
    assert_eq!(kinds(&at.harness, "plan-auto", "turn.started").len(), 1);
    let starts = kinds(&at.harness, "plan-auto", "worker.spawned");
    assert_eq!(starts[1]["attempt"], 1);
    let accepted = kinds(&at.harness, "plan-auto", "plan.node");
    assert_eq!(
        accepted
            .iter()
            .filter(|event| event["state"] == "done" && event["node"] == "a")
            .count(),
        1
    );
    assert_eq!(
        accepted
            .iter()
            .find(|event| event["node"] == "a" && event["state"] == "done")
            .unwrap()["accepted"]["commit"],
        kinds(&at.harness, "plan-auto-w1", "turn.finished")[0]["checkpoint"]
    );
    let decisions = kinds(&at.harness, "plan-auto", "orchestration.decision");
    let advance = decisions
        .iter()
        .find(|event| event["decision"] == "advance" && event["scope"]["node"] == "b")
        .unwrap();
    assert_eq!(
        advance["dependencies"][0]["commit"],
        kinds(&at.harness, "plan-auto-w1", "turn.finished")[0]["checkpoint"]
    );
    assert!(advance["expectedEvidence"]
        .as_str()
        .is_some_and(|text| !text.is_empty()));
    at.harness
        .stop_workers("plan-auto", at.workers.as_ref(), "fin du test")
        .unwrap();
}

#[test]
fn automatic_completion_during_pause_stays_held_after_reopen_until_resume() {
    let Some(at) = crate::workers::setup_with(|config| automatic_flags(config, "")) else {
        return;
    };
    let id = "plan-auto-paused-completion";
    let mut task = coordinator(&at, id);
    let mut engine = ScriptedEngine::new(vec![tool(
        "plan",
        "plan_tasks",
        json!({"tasks":[
            {"id":"a", "title":"a", "prompt":"complete-on-release"},
            {"id":"b", "title":"b", "prompt":write("two.txt", "two\n"), "after":["a"]}
        ]}),
    )]);
    at.harness.run_turn(&mut task, "Plan", &mut engine).unwrap();
    eventually("predecessor started", || {
        !kinds(
            &at.harness,
            "plan-auto-paused-completion-w1",
            "turn.started",
        )
        .is_empty()
    });
    at.harness.set_plan_paused(id, true).unwrap();
    at.workers.release.store(true, Ordering::SeqCst);
    eventually("predecessor completed during pause", || {
        at.workers.state("plan-auto-paused-completion-w1") == WorkerState::Idle
    });
    at.harness.advance_automatic_plans(&task).unwrap();
    assert_eq!(
        worker_tasks(&at.harness, id),
        ["plan-auto-paused-completion-w1"]
    );
    assert!(kinds(&at.harness, id, "plan.node").iter().any(|event| {
        event["node"] == "a" && event["state"] == "done" && event["accepted"]["commit"].is_string()
    }));
    drop(task);
    let mut reopened = at.harness.reopen_task(id).unwrap().task;
    assert!(reopened.set_workers(at.workers.clone()));
    assert!(at.harness.plan_is_paused(id).unwrap());
    at.harness.advance_automatic_plans(&reopened).unwrap();
    assert_eq!(
        worker_tasks(&at.harness, id),
        ["plan-auto-paused-completion-w1"]
    );
    at.harness.set_plan_paused(id, false).unwrap();
    at.harness.resume_automatic_plans(&reopened).unwrap();
    assert_eq!(
        worker_tasks(&at.harness, id),
        [
            "plan-auto-paused-completion-w1",
            "plan-auto-paused-completion-w2"
        ]
    );
    assert_eq!(
        kinds(&at.harness, id, "plan.attempt_intent")
            .iter()
            .filter(|event| event["node"] == "b")
            .count(),
        1
    );
    at.harness
        .stop_workers(id, at.workers.as_ref(), "end test")
        .unwrap();
    at.harness.close_task(reopened).unwrap();
}

#[test]
fn automatic_plan_keeps_the_first_accepted_checkpoint_after_pause_and_new_worker_turn() {
    let Some(at) = crate::workers::setup_with(|config| automatic_flags(config, "")) else {
        return;
    };
    let mut task = coordinator(&at, "plan-frozen");
    std::fs::write(task.worktree.path.join("base.txt"), "at declaration").unwrap();
    let mut engine = ScriptedEngine::new(vec![tool("plan", "plan_tasks", two_steps())]);
    at.harness.run_turn(&mut task, "Plan", &mut engine).unwrap();
    at.harness.set_plan_paused("plan-frozen", true).unwrap();
    eventually("predecessor finished", || {
        at.workers.state("plan-frozen-w1") == WorkerState::Idle
    });
    let first = kinds(&at.harness, "plan-frozen-w1", "turn.finished")[0]["checkpoint"]
        .as_str()
        .unwrap()
        .to_owned();
    at.harness.advance_automatic_plans(&task).unwrap();
    assert_eq!(worker_tasks(&at.harness, "plan-frozen"), ["plan-frozen-w1"]);

    at.workers.stop("plan-frozen-w1");
    eventually("worker closed", || {
        at.workers.state("plan-frozen-w1") == WorkerState::Closed
    });
    let mut worker = at.harness.reopen_task("plan-frozen-w1").unwrap().task;
    let mut engine = ScriptedEngine::from_cells(&[write("one.txt", "later\n")]);
    let later = at
        .harness
        .run_turn(&mut worker, "Change", &mut engine)
        .unwrap()
        .checkpoint
        .commit;
    at.harness.close_task(worker).unwrap();
    assert_ne!(first, later);
    std::fs::write(task.worktree.path.join("base.txt"), "after declaration").unwrap();
    crate::support::git(&at.repo, &["gc", "--prune=now"]);
    assert_eq!(
        task.worktree
            .commit_of(&format!("refs/termorcharness/plans/plan-frozen/{first}"))
            .unwrap(),
        first
    );

    at.harness.set_plan_paused("plan-frozen", false).unwrap();
    at.harness.resume_automatic_plans(&task).unwrap();
    let started = kinds(&at.harness, "plan-frozen", "worker.spawned");
    let prompt = started[1]["prompt"].as_str().unwrap();
    assert!(prompt.contains(&first), "{prompt}");
    assert!(!prompt.contains(&later), "{prompt}");
    let base = started[1]["base"].as_str().unwrap();
    assert_eq!(
        crate::support::git(&at.repo, &["show", &format!("{base}:base.txt")]),
        "at declaration"
    );
    assert_eq!(kinds(&at.harness, "plan-frozen", "turn.started").len(), 1);
    at.harness
        .stop_workers("plan-frozen", at.workers.as_ref(), "fin du test")
        .unwrap();
}

#[test]
fn automatic_plan_rejects_a_stale_result_and_an_unresolved_launch_intent() {
    let Some(at) = crate::workers::setup_with(|config| automatic_flags(config, "")) else {
        return;
    };
    let mut task = coordinator(&at, "plan-stale");
    let mut engine = ScriptedEngine::new(vec![tool(
        "plan",
        "plan_tasks",
        json!({"tasks": [
            {"id":"a", "title":"a", "prompt":"hang"},
            {"id":"b", "title":"b", "prompt":write("two.txt", "two\n"), "after":["a"]}
        ]}),
    )]);
    at.harness.run_turn(&mut task, "Plan", &mut engine).unwrap();
    let journal = at.harness.journal();
    journal.append(
        "plan-stale", None, "plan.node",
        json!({"plan":"p1","node":"a","task":"old-attempt","state":"done",
            "accepted":{"attempt":1,"turn":1,"base":task.worktree.base,"commit":task.worktree.base}}),
    ).unwrap();
    at.harness.advance_automatic_plans(&task).unwrap();
    assert_eq!(worker_tasks(&at.harness, "plan-stale"), ["plan-stale-w1"]);

    let digest = "66f5a23e164fc4aa1cfc80aeb8f8d416bedcccfda99de89b968780a149fe06f1";
    let (intent, fresh) = journal
        .claim_plan_node(
            "plan-stale",
            1,
            digest,
            json!({"plan":"p1","node":"b","attempt":1}),
        )
        .unwrap();
    assert!(fresh);
    at.workers.release.store(true, Ordering::SeqCst);
    eventually("attempt failed", || {
        at.workers.state("plan-stale-w1") == WorkerState::Idle
    });
    at.workers.stop("plan-stale-w1");
    eventually("worker closed", || {
        at.workers.state("plan-stale-w1") == WorkerState::Closed
    });
    let mut worker = at.harness.reopen_task("plan-stale-w1").unwrap().task;
    let mut engine = ScriptedEngine::from_cells(&[write("one.txt", "one\n")]);
    at.harness
        .run_turn(&mut worker, "Resume", &mut engine)
        .unwrap();
    at.harness.close_task(worker).unwrap();

    at.harness.advance_automatic_plans(&task).unwrap();
    let plan = &at.harness.plans_of("plan-stale").unwrap()[0];
    assert_eq!(plan.nodes[0].state, NodeState::Done);
    assert_eq!(plan.nodes[1].state, NodeState::Uncertain);
    assert_eq!(worker_tasks(&at.harness, "plan-stale"), ["plan-stale-w1"]);

    // Reconcile an original worker registered before the host lost the start
    // acknowledgement, without calling WorkerSource::start again.
    journal
        .append(
            "plan-stale-w2",
            None,
            "task.created",
            json!({"base":task.worktree.base,"permissionMode":"auto",
            "worker":{"coordinator":"plan-stale","plan":"p1","node":"b","attempt":1,"intentSeq":intent.seq,"title":"b"}}),
        )
        .unwrap();
    at.harness.advance_automatic_plans(&task).unwrap();
    at.harness.advance_automatic_plans(&task).unwrap();
    let plan = &at.harness.plans_of("plan-stale").unwrap()[0];
    assert_eq!(plan.nodes[1].task.as_deref(), Some("plan-stale-w2"));
    assert_eq!(plan.nodes[1].state, NodeState::Interrupted);
    assert_eq!(at.workers.started.lock().unwrap().len(), 1);
    assert_eq!(kinds(&at.harness, "plan-stale", "worker.spawned").len(), 2);
}

#[test]
fn automatic_plan_holds_after_permission_change_and_incomplete_budget() {
    use termorcharness::harness::Budget;
    use termorcharness::permissions::PermissionMode;

    let Some(at) = crate::workers::setup_with(|config| {
        automatic_flags(config, "orchestration.pool");
    }) else {
        return;
    };
    let mut task = coordinator(&at, "plan-guarded");
    let mut engine = ScriptedEngine::new(vec![tool("plan", "plan_tasks", two_steps())]);
    at.harness.run_turn(&mut task, "Plan", &mut engine).unwrap();
    eventually("predecessor finished", || {
        at.workers.state("plan-guarded-w1") == WorkerState::Idle
    });

    at.harness
        .set_mode(&mut task, PermissionMode::Plan)
        .unwrap();
    assert!(at
        .harness
        .advance_automatic_plans(&task)
        .unwrap_err()
        .to_string()
        .contains("permissions"));
    at.harness
        .set_mode(&mut task, PermissionMode::Auto)
        .unwrap();
    at.harness
        .set_coordinator_pool(
            "plan-guarded",
            Budget {
                tokens: Some(100),
                usd: None,
            },
        )
        .unwrap();
    assert!(at
        .harness
        .advance_automatic_plans(&task)
        .unwrap_err()
        .to_string()
        .contains("incomplète"));

    assert_eq!(
        worker_tasks(&at.harness, "plan-guarded"),
        ["plan-guarded-w1"]
    );
    assert_eq!(
        kinds(&at.harness, "plan-guarded", "plan.attempt_intent").len(),
        1
    );
    at.harness
        .stop_workers("plan-guarded", at.workers.as_ref(), "fin du test")
        .unwrap();
}

#[test]
fn automatic_plan_holds_a_local_budget_after_a_failed_partially_measured_turn() {
    use termorcharness::engine::{Engine, EngineError, EngineStep, ToolResult};
    use termorcharness::harness::Budget;
    use termorcharness::usage::TokenUsage;

    struct FailsAfterUsage(bool);
    impl Engine for FailsAfterUsage {
        fn name(&self) -> &str {
            "partial-usage"
        }
        fn start_turn(&mut self, _: &str) -> Result<(), EngineError> {
            Ok(())
        }
        fn next(&mut self, _: Option<ToolResult>) -> Result<EngineStep, EngineError> {
            if std::mem::replace(&mut self.0, true) {
                Err(EngineError("engine failed after a partial report".into()))
            } else {
                Ok(EngineStep::Usage(vec![TokenUsage {
                    input: 10,
                    ..TokenUsage::default()
                }]))
            }
        }
    }

    let Some(at) = crate::workers::setup_with(|config| automatic_flags(config, "")) else {
        return;
    };
    let id = "plan-local-incomplete";
    let mut task = coordinator(&at, id);
    at.harness
        .run_turn(
            &mut task,
            "Plan",
            &mut ScriptedEngine::new(vec![
                EngineStep::Usage(vec![TokenUsage {
                    input: 1,
                    ..TokenUsage::default()
                }]),
                tool("plan", "plan_tasks", two_steps()),
            ]),
        )
        .unwrap();
    eventually("predecessor finished", || {
        at.workers.state("plan-local-incomplete-w1") == WorkerState::Idle
    });
    at.harness
        .set_budget(
            &mut task,
            Budget {
                tokens: Some(100),
                usd: None,
            },
        )
        .unwrap();
    assert!(at
        .harness
        .run_turn(&mut task, "Fail", &mut FailsAfterUsage(false))
        .is_err());
    assert!(at
        .harness
        .advance_automatic_plans(&task)
        .unwrap_err()
        .to_string()
        .contains("incomplète"));
    at.harness.close_task(task).unwrap();
    let task = at.harness.reopen_task(id).unwrap().task;
    if let Err(error) = at.harness.advance_automatic_plans(&task) {
        assert!(error.to_string().contains("incomplète"));
    }
    assert_eq!(worker_tasks(&at.harness, id), ["plan-local-incomplete-w1"]);
    assert_eq!(kinds(&at.harness, id, "budget.unmeasured").len(), 1);
    at.harness.close_task(task).unwrap();
}

#[test]
fn automatic_plan_holds_when_a_local_budget_is_added_after_unmeasured_usage() {
    use termorcharness::harness::Budget;

    let Some(at) = crate::workers::setup_with(|config| automatic_flags(config, "")) else {
        return;
    };
    let id = "plan-late-budget";
    let mut task = coordinator(&at, id);
    at.harness
        .run_turn(
            &mut task,
            "Plan",
            &mut ScriptedEngine::new(vec![tool("plan", "plan_tasks", two_steps())]),
        )
        .unwrap();
    eventually("predecessor finished", || {
        at.workers.state("plan-late-budget-w1") == WorkerState::Idle
    });
    assert_eq!(kinds(&at.harness, id, "budget.unmeasured").len(), 1);
    at.harness
        .set_budget(
            &mut task,
            Budget {
                tokens: Some(100),
                usd: None,
            },
        )
        .unwrap();
    assert!(at
        .harness
        .advance_automatic_plans(&task)
        .unwrap_err()
        .to_string()
        .contains("incomplète"));
    assert_eq!(worker_tasks(&at.harness, id), ["plan-late-budget-w1"]);
    at.harness.close_task(task).unwrap();
}

#[test]
fn automatic_plan_ignores_registrations_from_a_deleted_coordinator_with_the_same_id() {
    let Some(at) = crate::workers::setup_with(|config| automatic_flags(config, "")) else {
        return;
    };
    let id = "plan-id-reused";
    let mut first = coordinator(&at, id);
    let mut engine = ScriptedEngine::new(vec![tool("plan", "plan_tasks", two_steps())]);
    at.harness
        .run_turn(&mut first, "Plan", &mut engine)
        .unwrap();
    eventually("old worker finished", || {
        at.workers.state("plan-id-reused-w1") == WorkerState::Idle
    });
    at.harness.close_task(first).unwrap();
    at.harness.delete_task(id).unwrap();

    let mut second = coordinator(&at, id);
    let mut engine = ScriptedEngine::new(vec![tool("plan", "plan_tasks", two_steps())]);
    at.harness
        .run_turn(&mut second, "Another plan", &mut engine)
        .unwrap();
    let plan = &at.harness.plans_of(id).unwrap()[0];
    assert_eq!(plan.nodes[0].task.as_deref(), Some("plan-id-reused-w2"));
    assert_eq!(at.workers.started.lock().unwrap().len(), 2);
    let announced = kinds(&at.harness, id, "worker.spawned");
    assert_eq!(announced.len(), 1);
    assert_eq!(announced[0]["task"], "plan-id-reused-w2");
    at.workers.stop("plan-id-reused-w1");
    at.harness
        .stop_workers(id, at.workers.as_ref(), "fin du test")
        .unwrap();
}

fn initial_revision_worker(
    at: &crate::workers::Setup,
    id: &str,
    extra: usize,
) -> termorcharness::Task {
    let mut task = coordinator(at, id);
    let mut nodes = vec![json!({"id":"a", "title":"a", "prompt":write("one.txt", "one\n")})];
    for index in 0..extra {
        nodes.push(json!({
            "id":format!("block-{index}"), "title":"blocked", "prompt":"hang", "after":["a"]
        }));
    }
    let mut engine = ScriptedEngine::new(vec![tool("plan", "plan_tasks", json!({"tasks":nodes}))]);
    at.harness.run_turn(&mut task, "Plan", &mut engine).unwrap();
    if extra != 0 {
        at.harness.set_plan_paused(id, true).unwrap();
    }
    eventually("predecessor finished", || {
        at.workers.state(&format!("{id}-w1")) == WorkerState::Idle
    });
    at.harness.advance_automatic_plans(&task).unwrap();
    task
}

fn revision_of(at: &crate::workers::Setup, id: &str) -> Value {
    let receipts = kinds(&at.harness, id, "plan.node");
    let proof = receipts
        .iter()
        .find(|event| event["node"] == "a" && event["state"] == "done")
        .unwrap();
    json!({"revision":{
        "plan":"p1", "reason":"The accepted result exposed the need for a compatibility check.",
        "scope":"Compatibility evidence in compat.txt in the existing project.",
        "expectedEvidence":"The compatibility result recorded in compat.txt.",
        "evidence":{
            "node":"a", "checkpoint":proof["accepted"]["commit"], "intentSeq":proof["accepted"]["intentSeq"]
        },
        "task":{"id":"compat", "title":"Compatibility", "prompt":write("compat.txt", "compatible\n"), "after":["a"]}
    }})
}

fn allow_revision(card: &termorcharness::permissions::Card, at: &crate::workers::Setup) {
    use termorcharness::permissions::{Answer, Decision, Scope};
    assert!(!card.groupable);
    at.gate.answer(
        &card.id,
        Answer {
            decision: Decision::Allow,
            scope: Scope::Task,
        },
    );
}

#[test]
fn plan_revision_asks_in_auto_mode_and_reopens_a_durable_approval_exactly_once() {
    let Some(at) = crate::workers::setup_with(|config| automatic_flags(config, "plan.revision"))
    else {
        return;
    };
    let id = "plan-revision-reopen";
    let mut task = initial_revision_worker(&at, id, 0);
    let input = revision_of(&at, id);
    let control = task.turn_control();
    std::thread::scope(|scope| {
        scope.spawn(|| {
            eventually("revision approval card", || !at.gate.cards().is_empty());
            let cards = at.gate.cards();
            assert_eq!(cards[0].input["proposal"]["revision"], input["revision"]);
            assert_eq!(at.harness.plans_of(id).unwrap()[0].nodes.len(), 1);
            assert_eq!(worker_tasks(&at.harness, id).len(), 1);
            control.interrupt();
            allow_revision(&cards[0], &at);
        });
        let mut engine = ScriptedEngine::new(vec![
            tool("proof", "result", json!({"task":"a"})),
            tool("revision", "plan_tasks", input.clone()),
        ]);
        at.harness
            .run_turn(&mut task, "Propose a compatibility check", &mut engine)
            .unwrap();
    });
    let proof = answer(&at.harness, id, "proof");
    assert!(
        proof.contains("accepted plan evidence")
            && proof.contains(
                input["revision"]["evidence"]["checkpoint"]
                    .as_str()
                    .unwrap()
            )
    );
    assert!(kinds(&at.harness, id, "plan.revised").is_empty());
    assert_eq!(kinds(&at.harness, id, "plan.revision_proposed").len(), 1);
    assert!(kinds(&at.harness, id, "permission.decided")
        .iter()
        .any(|event| event["by"] == "human" && event["scope"] == "once"));

    at.harness.close_task(task).unwrap();
    at.workers.stop("plan-revision-reopen-w1");
    eventually("old worker closed", || {
        at.workers.state("plan-revision-reopen-w1") == WorkerState::Closed
    });
    let mut config = HarnessConfig::new(&at.data);
    automatic_flags(&mut config, "plan.revision");
    let harness =
        Arc::new(Harness::open(config, at.gate.clone(), Arc::new(Collect::default())).unwrap());
    let workers = Workers::new(&harness, &at.gate);
    let mut task = harness.reopen_task(id).unwrap().task;
    assert!(task.set_workers(workers.clone()));
    harness.advance_automatic_plans(&task).unwrap();
    assert_eq!(
        worker_tasks(&harness, id),
        ["plan-revision-reopen-w1", "plan-revision-reopen-w2"]
    );
    assert_eq!(harness.plans_of(id).unwrap()[0].nodes.len(), 2);
    assert_eq!(kinds(&harness, id, "turn.started").len(), 2);
    let started = kinds(&harness, id, "worker.spawned");
    let prompt = started[1]["prompt"].as_str().unwrap();
    assert!(prompt.contains("Human-approved scope: Compatibility evidence"));
    assert!(prompt.contains("Expected evidence: The compatibility result"));

    let mut engine = ScriptedEngine::new(vec![tool("duplicate", "plan_tasks", input)]);
    harness
        .run_turn(&mut task, "Repeat the same proposal", &mut engine)
        .unwrap();
    assert!(answer(&harness, id, "duplicate").contains("approved and added"));
    assert_eq!(at.gate.cards().len(), 1);
    assert_eq!(kinds(&harness, id, "plan.revised").len(), 1);
    assert_eq!(kinds(&harness, id, "plan.attempt_intent").len(), 2);
    harness
        .stop_workers(id, workers.as_ref(), "fin du test")
        .unwrap();
}

#[test]
fn durable_revision_returns_before_the_answer_and_reopens_without_a_model_turn() {
    use termorcharness::permissions::{Decision, Scope};
    let Some(at) = crate::workers::setup_with(|config| automatic_flags(config, "plan.revision"))
    else {
        return;
    };
    at.gate.use_durable_revisions();
    let id = "durable-plan-revision";
    let mut task = initial_revision_worker(&at, id, 0);
    let input = revision_of(&at, id);
    let mut engine = ScriptedEngine::new(vec![
        tool("revision", "plan_tasks", input.clone()),
        tool("retry", "plan_tasks", input),
    ]);
    at.harness
        .run_turn(&mut task, "Propose a check", &mut engine)
        .unwrap();
    assert!(answer(&at.harness, id, "revision").contains("awaiting human approval"));
    assert_eq!(at.harness.pending_plan_revision_cards().unwrap().len(), 1);
    assert!(at.gate.cards().is_empty());
    assert!(kinds(&at.harness, id, "plan.revised").is_empty());
    at.harness.close_task(task).unwrap();
    at.workers.stop("durable-plan-revision-w1");
    eventually("previous worker closed", || {
        at.workers.state("durable-plan-revision-w1") == WorkerState::Closed
    });

    let mut config = HarnessConfig::new(&at.data);
    automatic_flags(&mut config, "plan.revision");
    let harness =
        Arc::new(Harness::open(config, at.gate.clone(), Arc::new(Collect::default())).unwrap());
    let card = harness
        .pending_plan_revision_cards()
        .unwrap()
        .pop()
        .unwrap();
    let approved = termorcharness::permissions::Answer {
        decision: Decision::Allow,
        scope: Scope::Task,
    };
    assert_eq!(
        harness
            .answer_plan_revision_card(&card.id, &approved)
            .unwrap()
            .as_deref(),
        Some(id)
    );
    harness
        .answer_plan_revision_card(&card.id, &approved)
        .unwrap();
    assert!(harness
        .answer_plan_revision_card(
            &card.id,
            &Decision::Deny {
                reason: "different".into()
            }
            .into()
        )
        .is_err());
    let decisions = kinds(&harness, id, "permission.decided");
    assert_eq!(
        decisions
            .iter()
            .filter(|d| d["cardId"] == card.id && d["scope"] == "once")
            .count(),
        1
    );
    assert!(harness.pending_plan_revision_cards().unwrap().is_empty());
    let workers = Workers::new(&harness, &at.gate);
    let mut task = harness.reopen_task(id).unwrap().task;
    assert!(task.set_workers(workers.clone()));
    harness.advance_automatic_plans(&task).unwrap();
    harness.advance_automatic_plans(&task).unwrap();
    assert_eq!(kinds(&harness, id, "plan.revised").len(), 1);
    assert_eq!(kinds(&harness, id, "turn.started").len(), 2);
    assert_eq!(
        worker_tasks(&harness, id),
        ["durable-plan-revision-w1", "durable-plan-revision-w2"]
    );
    harness
        .stop_workers(id, workers.as_ref(), "fin du test")
        .unwrap();
}

#[test]
fn plan_revision_rejects_stale_evidence_and_an_existing_node_without_approval() {
    let Some(at) = crate::workers::setup_with(|config| automatic_flags(config, "plan.revision"))
    else {
        return;
    };
    let id = "plan-revision-stale";
    let mut task = initial_revision_worker(&at, id, 0);
    let mut stale = revision_of(&at, id);
    stale["revision"]["evidence"]["intentSeq"] = json!(1);
    let mut replaces = revision_of(&at, id);
    replaces["revision"]["task"]["id"] = json!("a");
    let mut engine = ScriptedEngine::new(vec![
        tool("stale", "plan_tasks", stale),
        tool("replaces", "plan_tasks", replaces),
    ]);
    at.harness
        .run_turn(&mut task, "Invalid revisions", &mut engine)
        .unwrap();
    assert!(answer(&at.harness, id, "stale").contains("current accepted checkpoint and intent"));
    assert!(answer(&at.harness, id, "replaces").contains("two tasks"));
    assert!(at.gate.cards().is_empty());
    assert!(kinds(&at.harness, id, "plan.revision_proposed").is_empty());
    assert_eq!(at.harness.plans_of(id).unwrap()[0].nodes.len(), 1);
    at.harness
        .stop_workers(id, at.workers.as_ref(), "fin du test")
        .unwrap();
}

#[test]
fn plan_revision_holds_a_human_decision_when_the_shared_budget_changes() {
    use termorcharness::harness::Budget;
    let Some(at) = crate::workers::setup_with(|config| {
        automatic_flags(config, "plan.revision,orchestration.pool");
    }) else {
        return;
    };
    let id = "plan-revision-budget";
    let mut task = initial_revision_worker(&at, id, 0);
    let input = revision_of(&at, id);
    std::thread::scope(|scope| {
        scope.spawn(|| {
            eventually("revision approval card", || !at.gate.cards().is_empty());
            at.harness
                .set_coordinator_pool(
                    id,
                    Budget {
                        tokens: Some(10),
                        usd: None,
                    },
                )
                .unwrap();
            allow_revision(&at.gate.cards()[0], &at);
        });
        let mut engine = ScriptedEngine::new(vec![tool("revision", "plan_tasks", input)]);
        at.harness
            .run_turn(&mut task, "Propose a compatibility check", &mut engine)
            .unwrap();
    });
    assert!(answer(&at.harness, id, "revision").contains("awaiting revalidation"));
    assert!(kinds(&at.harness, id, "plan.revised").is_empty());
    let holds = kinds(&at.harness, id, "plan.revision_held");
    assert!(!holds.is_empty());
    assert_eq!(kinds(&at.harness, id, "plan.attempt_intent").len(), 1);
    at.harness
        .set_coordinator_pool(id, Budget::default())
        .unwrap();
    at.harness.advance_automatic_plans(&task).unwrap();
    assert_eq!(kinds(&at.harness, id, "plan.revised").len(), 1);
    assert_eq!(kinds(&at.harness, id, "plan.attempt_intent").len(), 2);
    at.harness
        .stop_workers(id, at.workers.as_ref(), "fin du test")
        .unwrap();
}

#[test]
fn plan_revision_respects_total_capacity_and_is_off_by_default() {
    let Some(full) = crate::workers::setup_with(|config| automatic_flags(config, "plan.revision"))
    else {
        return;
    };
    let mut task = initial_revision_worker(&full, "plan-revision-full", 7);
    let input = revision_of(&full, "plan-revision-full");
    let mut engine = ScriptedEngine::new(vec![tool("revision", "plan_tasks", input)]);
    full.harness
        .run_turn(&mut task, "Over capacity", &mut engine)
        .unwrap();
    assert!(answer(&full.harness, "plan-revision-full", "revision").contains("no worker remains"));
    assert!(full.gate.cards().is_empty());
    full.harness
        .stop_workers("plan-revision-full", full.workers.as_ref(), "fin du test")
        .unwrap();

    let Some(disabled) = crate::workers::setup_with(|config| automatic_flags(config, "")) else {
        return;
    };
    let mut task = initial_revision_worker(&disabled, "plan-revision-disabled", 0);
    let input = revision_of(&disabled, "plan-revision-disabled");
    let mut engine = ScriptedEngine::new(vec![tool("revision", "plan_tasks", input)]);
    disabled
        .harness
        .run_turn(&mut task, "Flag off", &mut engine)
        .unwrap();
    assert!(
        answer(&disabled.harness, "plan-revision-disabled", "revision")
            .contains("requires plan.revision")
    );
    assert!(disabled.gate.cards().is_empty());
    assert!(kinds(
        &disabled.harness,
        "plan-revision-disabled",
        "plan.revision_proposed"
    )
    .is_empty());
    disabled
        .harness
        .stop_workers(
            "plan-revision-disabled",
            disabled.workers.as_ref(),
            "fin du test",
        )
        .unwrap();
}

/// The relay scenario: worker A writes half its work, then its account's weekly quota
/// runs out; B finishes. The plan never marks A failed and the integration waits. A late
/// result of the old A is not taken. The harness restarts in the middle of the relay; A
/// goes on, on its relay, from the file it already wrote; then only the integration starts,
/// on the results accepted for A and B.
#[test]
fn an_automatic_plan_waits_for_a_worker_relayed_after_its_quota_ran_out() {
    let flags = "quota.fallback";
    let Some(at) = crate::workers::setup_with(|config| automatic_flags(config, flags)) else {
        return;
    };
    let id = "plan-relay";
    let mut task = coordinator(&at, id);
    let mut engine = ScriptedEngine::new(vec![tool(
        "plan",
        "plan_tasks",
        json!({"tasks": [
            {"id":"a", "title":"A", "prompt":"quota-refused"},
            {"id":"b", "title":"B", "prompt":write("two.txt", "two\n")},
            {"id":"c", "title":"Intégration", "prompt":write("three.txt", "three\n"), "after":["a","b"]}
        ]}),
    )]);
    at.harness.run_turn(&mut task, "Plan", &mut engine).unwrap();
    let (a, b) = ("plan-relay-w1", "plan-relay-w2");
    eventually("A refused, B done", || {
        at.workers.state(a) == WorkerState::Idle && at.workers.state(b) == WorkerState::Idle
    });
    let failed = kinds(&at.harness, a, "turn.failed");
    assert_eq!(failed[0]["refusal"]["kind"], "quota");
    at.harness.advance_automatic_plans(&task).unwrap();
    let plan = &at.harness.plans_of(id).unwrap()[0];
    assert_eq!(
        plan.nodes[0].state,
        NodeState::Working,
        "A awaits its relay"
    );
    assert_eq!(plan.nodes[1].state, NodeState::Done);
    assert_eq!(
        plan.nodes[2].state,
        NodeState::Pending,
        "the integration waits"
    );
    assert_eq!(worker_tasks(&at.harness, id).len(), 2);
    assert!(!kinds(&at.harness, id, "plan.node")
        .iter()
        .any(|node| node["node"] == "a" && node["state"] == "failed"));

    // A late end of the refused turn, after its failure: never A's result.
    let journal = at.harness.journal();
    let late_seq = journal
        .append(
            a,
            Some(1),
            "turn.finished",
            json!({ "checkpoint": task.worktree.base, "completion": null }),
        )
        .unwrap();
    // The relay decides and switches the worker's engine, then the daemon stops.
    let failed_seq = journal
        .task_events(a)
        .unwrap()
        .into_iter()
        .find(|e| e.kind == "turn.failed")
        .unwrap()
        .seq;
    journal
        .append(
            a,
            None,
            "engine.scripted.quota_fallback",
            json!({"decision":"switch","from":"scripted","to":"scripted-b","home":"scripted",
                "cause":{"failedSeq":failed_seq,"refusal":{"kind":"quota","limit":"seven_day"}}}),
        )
        .unwrap();
    journal
        .append(
            a,
            None,
            "task.engine_changed",
            json!({"from":"scripted","to":"scripted","fromInstance":"scripted","toInstance":"scripted-b"}),
        )
        .unwrap();
    at.workers.stop(a);
    at.workers.stop(b);
    eventually("old sessions closed", || {
        at.workers.state(a) == WorkerState::Closed && at.workers.state(b) == WorkerState::Closed
    });
    drop(task);

    // A new harness on the same data: the plan still waits for A, the late end ignored.
    let gate = Arc::new(Gate::default());
    let mut config = HarnessConfig::new(&at.data);
    automatic_flags(&mut config, flags);
    let harness =
        Arc::new(Harness::open(config, gate.clone(), Arc::new(Collect::default())).unwrap());
    let workers = Workers::new(&harness, &gate);
    let mut task = harness.reopen_task(id).unwrap().task;
    assert!(task.set_workers(workers.clone()));
    harness.advance_automatic_plans(&task).unwrap();
    let plan = &harness.plans_of(id).unwrap()[0];
    assert_eq!(
        plan.nodes[0].state,
        NodeState::Working,
        "{:?}",
        plan.nodes[0]
    );
    assert_eq!(plan.nodes[2].state, NodeState::Pending);
    assert_eq!(worker_tasks(&harness, id).len(), 2);

    // The relay resumes A: same task, same worktree, the half already there.
    let mut relayed = harness.reopen_task(a).unwrap().task;
    let mut engine = ScriptedEngine::from_cells(&[
        "text = open('partial.txt').read()\ntermorcharness.write_file('done.txt', text + 'fin\\n')",
    ]);
    harness
        .run_turn(&mut relayed, "Continue on the relay", &mut engine)
        .unwrap();
    assert_eq!(
        std::fs::read_to_string(relayed.worktree.path.join("done.txt")).unwrap(),
        "moitié\nfin\n"
    );
    harness.close_task(relayed).unwrap();

    // Now A's result is accepted, and the integration starts on A's and B's.
    harness.advance_automatic_plans(&task).unwrap();
    let accepted = kinds(&harness, id, "plan.node");
    let a_done = accepted
        .iter()
        .find(|node| node["node"] == "a" && node["state"] == "done")
        .expect("A accepted");
    let finished = kinds(&harness, a, "turn.finished");
    let relayed_commit = finished.last().unwrap()["checkpoint"].clone();
    assert_eq!(a_done["accepted"]["commit"], relayed_commit);
    assert_ne!(a_done["accepted"]["commit"], json!(task.worktree.base));
    assert!(harness
        .journal()
        .task_events(a)
        .unwrap()
        .iter()
        .any(|e| e.seq == late_seq.seq));
    assert_eq!(
        worker_tasks(&harness, id).len(),
        3,
        "the integration started"
    );
    let c = "plan-relay-w3";
    eventually("integration done", || workers.state(c) == WorkerState::Idle);
    harness.advance_automatic_plans(&task).unwrap();
    let plan = &harness.plans_of(id).unwrap()[0];
    assert!(
        plan.nodes.iter().all(|node| node.state == NodeState::Done),
        "{:?}",
        plan.nodes
    );
    harness
        .stop_workers(id, workers.as_ref(), "fin du test")
        .unwrap();
}
