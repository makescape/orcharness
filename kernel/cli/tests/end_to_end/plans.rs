//! The plan of an orchestration (DEV-ESC-72): three workers, one after the two others,
//! carried on across a stop of the harness in the middle, without a duplicate.
use crate::support::Collect;
use crate::workers::{answer, coordinator, eventually, kinds, setup, tool, write, Gate, Workers};
use orcharness_kernel::engine::ScriptedEngine;
use orcharness_kernel::harness::{replay_plans, NodeState, WorkerSource, WorkerState};
use orcharness_kernel::{Harness, HarnessConfig};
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
        matches!(ran, Err(orcharness_kernel::HarnessError::Stopped(_))),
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

/// A plan an earlier version declared automatic is read back but never advanced: no
/// worker starts for it, and it does not keep the coordinator from a new plan.
#[test]
fn a_plan_of_a_removed_feature_is_never_advanced() {
    let Some(at) = setup() else { return };
    let mut task = coordinator(&at, "plan-retired");
    at.harness
        .journal()
        .append(
            "plan-retired",
            Some(1),
            "plan.declared",
            json!({ "plan": "p1", "automatic": {}, "nodes": [
                { "id": "a", "title": "a", "prompt": write("a.txt", "a\n") }
            ]}),
        )
        .unwrap();
    let mut engine = ScriptedEngine::new(vec![tool("wait", "wait", json!({"timeout":1}))]);
    at.harness
        .run_turn(&mut task, "Continue", &mut engine)
        .unwrap();
    assert!(worker_tasks(&at.harness, "plan-retired").is_empty());
    assert!(kinds(&at.harness, "plan-retired", "plan.attempt_intent").is_empty());
    assert!(kinds(&at.harness, "plan-retired", "plan.node").is_empty());

    let plan = json!({"tasks": [{"id":"b", "title":"b", "prompt":write("b.txt", "b\n")}]});
    let mut engine = ScriptedEngine::new(vec![tool("plan", "plan_tasks", plan)]);
    at.harness.run_turn(&mut task, "Plan", &mut engine).unwrap();
    let said = answer(&at.harness, "plan-retired", "plan");
    assert!(said.contains("Plan p2 declared"), "{said}");
    assert_eq!(
        worker_tasks(&at.harness, "plan-retired"),
        ["plan-retired-w1"]
    );
    at.harness
        .stop_workers("plan-retired", at.workers.as_ref(), "end test")
        .unwrap();
    at.harness.close_task(task).unwrap();
}

/// `wait` never advises resuming a paused plan that only a removed feature could advance:
/// `harness_plan_control` refuses that resume, so `wait` says to declare a new plan.
#[test]
fn wait_does_not_advise_resuming_a_paused_retired_plan() {
    let Some(at) = setup() else { return };
    let mut task = coordinator(&at, "plan-retired-paused");
    at.harness
        .journal()
        .append(
            "plan-retired-paused",
            Some(1),
            "plan.declared",
            json!({ "plan": "p1", "automatic": {}, "nodes": [
                { "id": "a", "title": "a", "prompt": write("a.txt", "a\n") }
            ]}),
        )
        .unwrap();
    at.harness
        .journal()
        .append("plan-retired-paused", None, "plan.paused", json!({}))
        .unwrap();
    assert!(at
        .harness
        .set_plan_paused("plan-retired-paused", false)
        .is_err());
    let mut engine = ScriptedEngine::new(vec![tool("wait", "wait", json!({"timeout":1}))]);
    at.harness
        .run_turn(&mut task, "Continue", &mut engine)
        .unwrap();
    let said = answer(&at.harness, "plan-retired-paused", "wait");
    assert!(said.contains("admissions are paused"), "{said}");
    assert!(!said.contains("resume the plan"), "{said}");
    assert!(said.contains("Declare a new plan"), "{said}");
    at.harness.close_task(task).unwrap();
}

/// With a paused retired plan and an open ordinary one, `wait` names the plan a resume
/// advances (the ordinary one) and says the retired one cannot be resumed.
#[test]
fn wait_names_the_plan_a_resume_advances_beside_a_retired_one() {
    let Some(at) = setup() else { return };
    let mut task = coordinator(&at, "plan-mixed-paused");
    let journal = at.harness.journal();
    journal
        .append(
            "plan-mixed-paused",
            Some(1),
            "plan.declared",
            json!({ "plan": "p1", "automatic": {}, "nodes": [
                { "id": "a", "title": "a", "prompt": write("a.txt", "a\n") }
            ]}),
        )
        .unwrap();
    journal
        .append("plan-mixed-paused", None, "plan.paused", json!({}))
        .unwrap();
    journal
        .append(
            "plan-mixed-paused",
            Some(1),
            "plan.declared",
            json!({ "plan": "p2", "nodes": [
                { "id": "b", "title": "b", "prompt": write("b.txt", "b\n") }
            ]}),
        )
        .unwrap();
    let mut engine = ScriptedEngine::new(vec![tool("wait", "wait", json!({"timeout":1}))]);
    at.harness
        .run_turn(&mut task, "Continue", &mut engine)
        .unwrap();
    let said = answer(&at.harness, "plan-mixed-paused", "wait");
    assert!(said.contains("admissions are paused"), "{said}");
    assert!(said.contains("Resuming advances plan p2 only"), "{said}");
    assert!(
        said.contains("plan p1 uses a removed orchestration feature")
            && said.contains("cannot be resumed"),
        "{said}"
    );
    assert!(!said.contains("resume the plan"), "{said}");
    assert!(worker_tasks(&at.harness, "plan-mixed-paused").is_empty());
    at.harness
        .set_plan_paused("plan-mixed-paused", false)
        .unwrap();
    at.harness.close_task(task).unwrap();
}

#[test]
fn a_mission_requires_an_operator_and_holds_when_process_stops_cannot_be_proven() {
    use orcharness_kernel::flags::Flags;
    use orcharness_kernel::harness::MissionOperatorDecision;

    let Some(at) = crate::workers::setup_with(|config| {
        config.flags = Flags::load(&config.data_dir, Some("missions"), &[]).unwrap();
    }) else {
        return;
    };
    let id = "mission-proof-held";
    let mut task = coordinator(&at, id);
    let node = json!({"id":"a","title":"A","prompt":"Write one file",
        "done_when":"Review confirms the completed file", "touches":["a.txt"]});
    let budget = json!({"tokens":10000,"microDollars":10000,"activeSeconds":120});
    let proposal = json!({"tasks":[node], "budget":budget});
    let invalid = json!({"tasks":[{"id":"a","title":"A","prompt":"No criteria"}], "budget":budget});
    let mut engine = ScriptedEngine::new(vec![
        tool("bad", "plan_tasks", invalid),
        tool("propose", "plan_tasks", proposal.clone()),
        tool("repeat", "plan_tasks", proposal),
        tool(
            "bypass",
            "spawn_task",
            json!({"title":"Other","prompt":"Write outside the plan"}),
        ),
    ]);
    at.harness
        .run_turn(&mut task, "Draft a mission", &mut engine)
        .unwrap();
    assert!(answer(&at.harness, id, "bad").contains("done_when"));
    assert!(answer(&at.harness, id, "propose").contains("awaits an operator decision"));
    assert!(answer(&at.harness, id, "bypass").contains("mission revision is open"));
    let pending = at.harness.mission_state(id).unwrap();
    assert_eq!(pending["state"], "awaiting_approval");
    assert_eq!(pending["plan"]["base"], task.worktree.base);
    assert_eq!(pending["plan"]["tasks"][0]["max_attempts"], 2);
    assert_eq!(kinds(&at.harness, id, "mission.revision_proposed").len(), 1);
    let decide = |revision: &Value, key, action| {
        let call: MissionOperatorDecision = serde_json::from_value(json!({
            "operator":"fixture-operator", "revision":revision, "idempotencyKey":key, "action":action
        })).unwrap();
        at.harness.decide_mission(id, call)
    };
    assert!(decide(&json!("stale"), "first", "approve").is_err());
    let approve = decide(&pending["revision"], "first", "approve").unwrap();
    assert_eq!(approve["state"], "held");
    assert_eq!(approve["approved"], false);
    assert!(approve["reason"].as_str().unwrap().contains("proves"));
    assert_eq!(
        decide(&pending["revision"], "first", "approve").unwrap(),
        approve
    );
    assert!(decide(&pending["revision"], "first", "cancel").is_err());
    let mut wait = ScriptedEngine::new(vec![tool("wait-held", "wait", json!({}))]);
    at.harness
        .run_turn(&mut task, "Read status", &mut wait)
        .unwrap();
    assert!(answer(&at.harness, id, "wait-held").contains("Mission is held"));
    let cancelled = decide(&pending["revision"], "second", "cancel").unwrap();
    assert_eq!(cancelled["state"], "cancelled");
    assert_eq!(at.harness.mission_state(id).unwrap()["state"], "cancelled");
    assert!(worker_tasks(&at.harness, id).is_empty());
    assert!(kinds(&at.harness, id, "plan.attempt_intent").is_empty());
    assert!(at.gate.cards().is_empty());
    at.harness.close_task(task).unwrap();
    let mut config = HarnessConfig::new(&at.data);
    config.flags = Flags::load(&config.data_dir, Some("missions"), &[]).unwrap();
    let reopened = Harness::open(config, at.gate.clone(), Arc::new(Collect::default())).unwrap();
    assert_eq!(reopened.mission_state(id).unwrap()["state"], "cancelled");
}
