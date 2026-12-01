//! `combine` (flag `plan.combine`): a node of a plan whose worker starts with the
//! changes of the nodes it comes after already applied, three ways, without touching
//! any working copy; a conflict fails the node and starts nothing.
use crate::support::Collect;
use crate::workers::{
    answer, coordinator, eventually, kinds, setup, setup_with, tool, write, Gate, Setup, Workers,
};
use serde_json::{json, Value};
use std::path::Path;
use std::sync::Arc;
use termorcharness::engine::ScriptedEngine;
use termorcharness::flags::Flags;
use termorcharness::harness::{
    replay_plans, AssemblyRecovery, NodeState, WorkerSource, WorkerState,
};
use termorcharness::{Harness, HarnessConfig};

fn combining() -> Option<Setup> {
    setup_with(|config| {
        config.flags = Flags::load(&config.data_dir, None, &["plan.combine".to_owned()]).unwrap();
    })
}

/// Every task created as a worker of `coordinator`, whatever recorded it.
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

/// The task of `node`, from its `worker.spawned`.
fn task_of(harness: &Harness, coordinator: &str, node: &str) -> String {
    kinds(harness, coordinator, "worker.spawned")
        .into_iter()
        .find(|s| s["node"] == node)
        .and_then(|s| s["task"].as_str().map(str::to_owned))
        .unwrap_or_else(|| panic!("no worker for {node}"))
}

/// Every file of a folder but `.git`, with its bytes.
fn files(dir: &Path) -> Vec<(String, Vec<u8>)> {
    let mut all = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(at) = stack.pop() {
        for entry in std::fs::read_dir(&at).unwrap().flatten() {
            let path = entry.path();
            if entry.file_name() == ".git" {
                continue;
            }
            if path.is_dir() {
                stack.push(path);
            } else {
                let name = path.strip_prefix(dir).unwrap().display().to_string();
                all.push((name, std::fs::read(&path).unwrap()));
            }
        }
    }
    all.sort();
    all
}

fn idle(at: &Setup, tasks: &[&str]) {
    for task in tasks {
        eventually(&format!("{task} idle"), || {
            at.workers.state(task) == WorkerState::Idle
        });
    }
}

fn stop_all(at: &Setup, coordinator: &str) {
    for task in worker_tasks(&at.harness, coordinator) {
        at.workers.stop(&task);
    }
}

#[test]
fn automatic_combination_uses_accepted_checkpoints_after_a_worker_changes() {
    let Some(at) = setup_with(|config| {
        config.flags = Flags::load(
            &config.data_dir,
            Some("plan.combine,plan.auto-advance"),
            &[],
        )
        .unwrap();
    }) else {
        return;
    };
    let id = "auto-combine-frozen";
    let mut task = coordinator(&at, id);
    let mut engine = ScriptedEngine::new(vec![tool(
        "plan",
        "plan_tasks",
        json!({"tasks":[
            {"id":"a", "title":"A", "prompt":write("a.txt", "accepted\n")},
            {"id":"b", "title":"B", "prompt":write("b.txt", "accepted b\n")},
            {"id":"join", "title":"Join", "prompt":"x = 1", "after":["a","b"], "combine":true}
        ]}),
    )]);
    at.harness.run_turn(&mut task, "Plan", &mut engine).unwrap();
    at.harness.set_plan_paused(id, true).unwrap();
    idle(&at, &["auto-combine-frozen-w1", "auto-combine-frozen-w2"]);
    at.harness.advance_automatic_plans(&task).unwrap();
    assert!(at.harness.prepare_plan_assembly(&task, "p1").is_err());
    assert!(kinds(&at.harness, id, "plan.assembly_prepared").is_empty());
    let accepted = kinds(&at.harness, id, "plan.node")
        .into_iter()
        .find(|event| event["node"] == "a" && event["state"] == "done")
        .unwrap()["accepted"]["commit"]
        .as_str()
        .unwrap()
        .to_owned();

    at.workers.stop("auto-combine-frozen-w1");
    eventually("worker closed", || {
        at.workers.state("auto-combine-frozen-w1") == WorkerState::Closed
    });
    let mut worker = at
        .harness
        .reopen_task("auto-combine-frozen-w1")
        .unwrap()
        .task;
    let mut changed = ScriptedEngine::from_cells(&[write("a.txt", "later\n")]);
    let later = at
        .harness
        .run_turn(&mut worker, "Change", &mut changed)
        .unwrap()
        .checkpoint
        .commit;
    at.harness.close_task(worker).unwrap();
    assert_ne!(accepted, later);

    // The coordinator must see the accepted result, even when plan revision is off.
    let mut read = ScriptedEngine::new(vec![tool("read-accepted", "result", json!({"task":"a"}))]);
    at.harness
        .run_turn(&mut task, "Read result", &mut read)
        .unwrap();
    let result = answer(&at.harness, id, "read-accepted");
    assert!(result.contains(&accepted), "{result}");
    assert!(!result.contains(&later), "{result}");
    assert!(result.contains("+accepted"), "{result}");
    assert!(!result.contains("+later"), "{result}");

    at.harness.set_plan_paused(id, false).unwrap();
    at.harness.resume_automatic_plans(&task).unwrap();
    let joins = kinds(&at.harness, id, "worker.spawned");
    let join = joins.iter().find(|event| event["node"] == "join").unwrap();
    let merged = join["combine"]["merged"].as_array().unwrap();
    let a = merged.iter().find(|part| part["node"] == "a").unwrap();
    assert_eq!(a["to"], accepted);
    assert_ne!(a["to"], later);
    let path = at
        .data
        .join("worktrees")
        .join(join["task"].as_str().unwrap());
    assert_eq!(
        std::fs::read_to_string(path.join("a.txt")).unwrap(),
        "accepted\n"
    );
    assert_eq!(
        std::fs::read_to_string(path.join("b.txt")).unwrap(),
        "accepted b\n"
    );
    let join_id = join["task"].as_str().unwrap();
    let joined_base = join["combine"]["commit"].as_str().unwrap();
    idle(&at, &[join_id]);
    at.harness.advance_automatic_plans(&task).unwrap();
    assert_eq!(
        task.worktree
            .commit_of(&format!("refs/termorcharness/plans/{id}/{joined_base}"))
            .unwrap(),
        joined_base
    );
    let before = files(&task.worktree.path);
    let assembly = at.harness.prepare_plan_assembly(&task, "p1").unwrap();
    assert_eq!(assembly.inputs.len(), 3);
    assert_eq!(assembly.inputs[0]["commit"], accepted);
    assert_eq!(
        crate::support::git(&at.repo, &["show", &format!("{}:a.txt", assembly.commit)]),
        "accepted"
    );
    assert_eq!(
        crate::support::git(&at.repo, &["show", &format!("{}:b.txt", assembly.commit)]),
        "accepted b"
    );
    assert_eq!(
        files(&task.worktree.path),
        before,
        "assembly never changes the coordinator worktree"
    );
    assert_eq!(
        at.harness.prepare_plan_assembly(&task, "p1").unwrap(),
        assembly
    );
    assert_eq!(kinds(&at.harness, id, "plan.assembly_prepared").len(), 1);
    std::fs::write(task.worktree.path.join("coordinator.txt"), "local work\n").unwrap();
    let before_proposal = files(&task.worktree.path);
    let proposal = at.harness.propose_plan_assembly(&mut task, "p1").unwrap();
    assert_eq!(proposal.assembly, assembly);
    assert_eq!(files(&task.worktree.path), before_proposal);
    assert_eq!(
        crate::support::git(
            &at.repo,
            &["show", &format!("{}:coordinator.txt", proposal.candidate)]
        ),
        "local work"
    );
    assert_eq!(
        crate::support::git(
            &at.repo,
            &["show", &format!("{}:a.txt", proposal.candidate)]
        ),
        "accepted"
    );
    assert!(proposal.paths.contains(&"a.txt".to_owned()));
    std::fs::write(task.worktree.path.join("a.txt"), "different local work\n").unwrap();
    let conflict_before = files(&task.worktree.path);
    let conflict = at
        .harness
        .propose_plan_assembly(&mut task, "p1")
        .unwrap_err();
    assert!(conflict.to_string().contains("conflit"), "{conflict}");
    assert_eq!(files(&task.worktree.path), conflict_before);
    std::fs::remove_file(task.worktree.path.join("a.txt")).unwrap();
    assert_eq!(
        task.worktree
            .commit_of(&format!(
                "refs/termorcharness/plans/{id}/{}",
                assembly.commit
            ))
            .unwrap(),
        assembly.commit
    );
    at.workers.stop(join_id);
    eventually("join closed", || {
        at.workers.state(join_id) == WorkerState::Closed
    });
    crate::support::git(
        &at.repo,
        &["worktree", "remove", "--force", path.to_str().unwrap()],
    );
    crate::support::git(&at.repo, &["gc", "--prune=now"]);
    for image in [&proposal.before, &proposal.candidate] {
        assert_eq!(
            task.worktree
                .commit_of(&format!("refs/termorcharness/plans/{id}/{image}"))
                .unwrap(),
            *image
        );
    }
    assert_eq!(
        at.harness.prepare_plan_assembly(&task, "p1").unwrap(),
        assembly
    );
    let mut config = HarnessConfig::new(&at.data);
    config.flags = Flags::load(&at.data, Some("plan.combine,plan.auto-advance"), &[]).unwrap();
    let reopened = Harness::open(config, at.gate.clone(), Arc::new(Collect::default())).unwrap();
    let reopened_task = reopened.reopen_task(id).unwrap().task;
    assert_eq!(
        reopened
            .prepare_plan_assembly(&reopened_task, "p1")
            .unwrap(),
        assembly
    );
    assert_eq!(kinds(&at.harness, id, "plan.assembly_prepared").len(), 1);

    // Simulate a crash after an intent: no subsequent task mutation may run.
    let expected_ref = task.worktree.assembly_checkpoint_ref();
    let pending = at
        .harness
        .journal()
        .append(
            id,
            None,
            "plan.assembly_intent",
            json!({"proposal":proposal,"expectedRef":expected_ref}),
        )
        .unwrap();
    let mut blocked = ScriptedEngine::from_cells(&[write("blocked.txt", "unexpected\n")]);
    assert!(at
        .harness
        .run_turn(&mut task, "Blocked", &mut blocked)
        .unwrap_err()
        .to_string()
        .contains("assemblage interrompu"));
    assert!(at
        .harness
        .restore_checkpoint(&mut task, "base")
        .unwrap_err()
        .to_string()
        .contains("assemblage interrompu"));
    assert!(at
        .harness
        .delete_task(id)
        .unwrap_err()
        .to_string()
        .contains("assemblage interrompu"));
    assert!(at
        .harness
        .advance_automatic_plans(&task)
        .unwrap_err()
        .to_string()
        .contains("assemblage interrompu"));
    assert!(!task.worktree.path.join("blocked.txt").exists());
    std::fs::write(task.worktree.path.join("a.txt"), "partial\n").unwrap();
    assert!(at
        .harness
        .reconcile_plan_assembly(&mut task)
        .unwrap_err()
        .to_string()
        .contains("partiel"));
    assert_eq!(
        std::fs::read_to_string(task.worktree.path.join("a.txt")).unwrap(),
        "partial\n"
    );
    std::fs::remove_file(task.worktree.path.join("a.txt")).unwrap();
    assert_eq!(
        at.harness.reconcile_plan_assembly(&mut task).unwrap(),
        AssemblyRecovery::NotStarted
    );
    assert!(kinds(&at.harness, id, "plan.assembly_aborted")
        .iter()
        .any(|event| event["intentSeq"] == pending.seq));
    let checkpoint = at
        .harness
        .materialize_plan_assembly(&mut task, &proposal)
        .unwrap();
    assert_eq!(checkpoint.commit, proposal.candidate);
    assert_eq!(
        std::fs::read_to_string(task.worktree.path.join("a.txt")).unwrap(),
        "accepted\n"
    );
    assert_eq!(
        std::fs::read_to_string(task.worktree.path.join("coordinator.txt")).unwrap(),
        "local work\n"
    );
    // A lost receipt after the checkpoint update is safe to reconcile twice.
    at.harness
        .journal()
        .append(
            id,
            None,
            "plan.assembly_intent",
            json!({"proposal":proposal,"expectedRef":expected_ref}),
        )
        .unwrap();
    assert_eq!(
        at.harness.reconcile_plan_assembly(&mut task).unwrap(),
        AssemblyRecovery::Completed
    );
    assert_eq!(
        at.harness.reconcile_plan_assembly(&mut task).unwrap(),
        AssemblyRecovery::NothingPending
    );

    // Missing accepted evidence must not fall back to the newer worker turn.
    let finished = at
        .harness
        .journal()
        .task_events("auto-combine-frozen-w1")
        .unwrap()
        .into_iter()
        .find(|event| event.kind == "turn.finished" && event.payload["checkpoint"] == accepted)
        .unwrap()
        .seq;
    let db = rusqlite::Connection::open(at.data.join("journal.sqlite3")).unwrap();
    db.execute("DELETE FROM events_fts WHERE rowid = ?1", [finished])
        .unwrap();
    db.execute("DELETE FROM events WHERE seq = ?1", [finished])
        .unwrap();
    let mut read = ScriptedEngine::new(vec![tool(
        "missing-accepted",
        "result",
        json!({"task":"a"}),
    )]);
    at.harness
        .run_turn(&mut task, "Read damaged result", &mut read)
        .unwrap();
    let result = answer(&at.harness, id, "missing-accepted");
    assert!(
        result.contains("accepted evidence") && result.contains("missing"),
        "{result}"
    );
    assert!(!result.contains("+later"), "{result}");
    stop_all(&at, id);
}

#[test]
fn automatic_final_assembly_keeps_worktrees_on_conflict() {
    let Some(at) = setup_with(|config| {
        config.flags = Flags::load(&config.data_dir, Some("plan.auto-advance"), &[]).unwrap();
    }) else {
        return;
    };
    let id = "auto-final-conflict";
    let mut task = coordinator(&at, id);
    let mut engine = ScriptedEngine::new(vec![tool(
        "plan",
        "plan_tasks",
        json!({"tasks":[
            {"id":"a", "title":"A", "prompt":write("same.txt", "one\n")},
            {"id":"b", "title":"B", "prompt":write("same.txt", "two\n")}
        ]}),
    )]);
    at.harness.run_turn(&mut task, "Plan", &mut engine).unwrap();
    idle(&at, &["auto-final-conflict-w1", "auto-final-conflict-w2"]);
    at.harness.advance_automatic_plans(&task).unwrap();
    let paths = [
        &task.worktree.path,
        &at.data.join("worktrees/auto-final-conflict-w1"),
        &at.data.join("worktrees/auto-final-conflict-w2"),
    ];
    let before: Vec<_> = paths.iter().map(|path| files(path)).collect();
    assert!(at
        .harness
        .prepare_plan_assembly(&task, "p1")
        .unwrap_err()
        .to_string()
        .contains("same.txt"));
    assert_eq!(
        paths.iter().map(|path| files(path)).collect::<Vec<_>>(),
        before
    );
    let conflicts = kinds(&at.harness, id, "plan.assembly_conflict");
    assert_eq!(conflicts.len(), 1);
    assert_eq!(conflicts[0]["conflict"]["paths"][0], "same.txt");
    assert!(kinds(&at.harness, id, "plan.assembly_prepared").is_empty());
    stop_all(&at, id);
    at.harness.close_task(task).unwrap();
}

#[test]
fn sequential_automatic_plans_assemble_all_accepted_results() {
    let Some(at) = setup_with(|config| {
        config.flags = Flags::load(&config.data_dir, Some("plan.auto-advance"), &[]).unwrap();
    }) else {
        return;
    };
    let id = "auto-sequential-assembly";
    let mut task = coordinator(&at, id);
    for (node, file, worker) in [("first", "first.txt", 1), ("second", "second.txt", 2)] {
        let mut engine = ScriptedEngine::new(vec![tool(
            node,
            "plan_tasks",
            json!({"tasks":[{"id":node,"title":node,"prompt":write(file, node)}]}),
        )]);
        at.harness.run_turn(&mut task, "Plan", &mut engine).unwrap();
        let worker_id = format!("{id}-w{worker}");
        idle(&at, &[&worker_id]);
        at.harness.advance_automatic_plans(&task).unwrap();
        if worker == 1 {
            std::fs::write(task.worktree.path.join("between.txt"), "between").unwrap();
        }
    }
    std::fs::write(task.worktree.path.join("coordinator.txt"), "coordinator").unwrap();
    let before = files(&task.worktree.path);
    let proposal = at.harness.propose_plan_assembly(&mut task, "p2").unwrap();
    assert_eq!(proposal.assembly.prior.len(), 1);
    assert_eq!(proposal.assembly.prior[0].plan, "p1");
    assert_eq!(proposal.assembly.prior[0].inputs[0]["node"], "first");
    assert_eq!(proposal.assembly.inputs[0]["node"], "second");
    assert_ne!(proposal.assembly.prior[0].base, proposal.assembly.base);
    let mut config = HarnessConfig::new(&at.data);
    config.flags = Flags::load(&at.data, Some("plan.auto-advance"), &[]).unwrap();
    let reopened = Harness::open(config, at.gate.clone(), Arc::new(Collect::default())).unwrap();
    let reopened_task = reopened.reopen_task(id).unwrap().task;
    assert_eq!(
        reopened
            .prepare_plan_assembly(&reopened_task, "p2")
            .unwrap(),
        proposal.assembly
    );
    assert_eq!(files(&task.worktree.path), before);
    for (file, expected) in [
        ("first.txt", "first"),
        ("second.txt", "second"),
        ("coordinator.txt", "coordinator"),
        ("between.txt", "between"),
    ] {
        assert_eq!(
            crate::support::git(
                &at.repo,
                &["show", &format!("{}:{file}", proposal.candidate)]
            ),
            expected
        );
    }
    let mut altered = proposal.clone();
    altered.assembly.prior[0].inputs[0]["commit"] = json!("0".repeat(40));
    assert!(at
        .harness
        .materialize_plan_assembly(&mut task, &altered)
        .is_err());
    assert_eq!(files(&task.worktree.path), before);
    at.harness
        .materialize_plan_assembly(&mut task, &proposal)
        .unwrap();
    assert_eq!(
        std::fs::read_to_string(task.worktree.path.join("first.txt")).unwrap(),
        "first"
    );
    assert_eq!(
        std::fs::read_to_string(task.worktree.path.join("second.txt")).unwrap(),
        "second"
    );
    stop_all(&at, id);
    at.harness.close_task(task).unwrap();
}

#[test]
fn sequential_automatic_plans_preserve_worktrees_on_cross_plan_conflict() {
    let Some(at) = setup_with(|config| {
        config.flags = Flags::load(&config.data_dir, Some("plan.auto-advance"), &[]).unwrap();
    }) else {
        return;
    };
    let id = "auto-sequential-conflict";
    let mut task = coordinator(&at, id);
    for (node, content, worker) in [("first", "one", 1), ("second", "two", 2)] {
        let mut engine = ScriptedEngine::new(vec![tool(
            node,
            "plan_tasks",
            json!({"tasks":[{"id":node,"title":node,"prompt":write("same.txt", content)}]}),
        )]);
        at.harness.run_turn(&mut task, "Plan", &mut engine).unwrap();
        let worker_id = format!("{id}-w{worker}");
        idle(&at, &[&worker_id]);
        at.harness.advance_automatic_plans(&task).unwrap();
    }
    let paths = [
        &task.worktree.path,
        &at.data.join("worktrees/auto-sequential-conflict-w1"),
        &at.data.join("worktrees/auto-sequential-conflict-w2"),
    ];
    let before: Vec<_> = paths.iter().map(|path| files(path)).collect();
    let error = at.harness.prepare_plan_assembly(&task, "p2").unwrap_err();
    assert!(error.to_string().contains("same.txt"), "{error}");
    assert_eq!(
        paths.iter().map(|path| files(path)).collect::<Vec<_>>(),
        before
    );
    let conflicts = kinds(&at.harness, id, "plan.assembly_conflict");
    assert_eq!(conflicts.last().unwrap()["plan"], "p2");
    assert_eq!(
        conflicts.last().unwrap()["conflict"]["paths"][0],
        "same.txt"
    );
    stop_all(&at, id);
    at.harness.close_task(task).unwrap();
}

#[test]
fn sequential_plans_reuse_a_previously_materialized_checkpoint() {
    let Some(at) = setup_with(|config| {
        config.flags = Flags::load(&config.data_dir, Some("plan.auto-advance"), &[]).unwrap();
    }) else {
        return;
    };
    let id = "auto-sequential-materialized";
    let mut task = coordinator(&at, id);
    for (node, file, number) in [("first", "first.txt", 1), ("second", "second.txt", 2)] {
        let prompt = if number == 1 {
            write(file, node)
        } else {
            format!(
                "{}|{}",
                write("first.txt", "first and second"),
                write(file, node)
            )
        };
        let mut engine = ScriptedEngine::new(vec![tool(
            node,
            "plan_tasks",
            json!({"tasks":[
                {"id":node,"title":node,"prompt":prompt}
            ]}),
        )]);
        at.harness.run_turn(&mut task, "Plan", &mut engine).unwrap();
        let worker = format!("{id}-w{number}");
        idle(&at, &[&worker]);
        at.harness.advance_automatic_plans(&task).unwrap();
        if number == 1 {
            let first = at.harness.propose_plan_assembly(&mut task, "p1").unwrap();
            at.harness
                .materialize_plan_assembly(&mut task, &first)
                .unwrap();
        }
    }
    let proposal = at.harness.propose_plan_assembly(&mut task, "p2").unwrap();
    assert_eq!(proposal.assembly.prior.len(), 1);
    at.harness
        .materialize_plan_assembly(&mut task, &proposal)
        .unwrap();
    for (file, expected) in [("first.txt", "first and second"), ("second.txt", "second")] {
        assert_eq!(
            std::fs::read_to_string(task.worktree.path.join(file)).unwrap(),
            expected
        );
    }
    stop_all(&at, id);
    at.harness.close_task(task).unwrap();
}

#[test]
fn flag_off_a_plan_that_combines_is_refused_whole() {
    let Some(at) = setup() else { return };
    let mut task = coordinator(&at, "comb-0");
    let plan = json!({ "tasks": [
        { "id": "a", "title": "A", "prompt": write("a.txt", "a\n") },
        { "id": "b", "title": "B", "prompt": "x = 1", "after": ["a"], "combine": false },
    ]});
    let mut engine = ScriptedEngine::new(vec![tool("plan", "plan_tasks", plan)]);
    at.harness.run_turn(&mut task, "Plan", &mut engine).unwrap();
    let said = answer(&at.harness, "comb-0", "plan");
    assert!(
        said.contains("`b` sets `combine`, which needs the experimental flag `plan.combine`"),
        "{said}"
    );
    assert_eq!(kinds(&at.harness, "comb-0", "plan.refused").len(), 1);
    assert!(kinds(&at.harness, "comb-0", "plan.declared").is_empty());
    assert!(
        worker_tasks(&at.harness, "comb-0").is_empty(),
        "nothing started"
    );
    at.harness.close_task(task).unwrap();
}

#[test]
fn combine_without_dependencies_is_refused_whole() {
    let Some(at) = combining() else { return };
    let mut task = coordinator(&at, "comb-1");
    let plan = json!({ "tasks": [
        { "id": "a", "title": "A", "prompt": "x = 1" },
        { "id": "b", "title": "B", "prompt": "x = 2", "combine": true },
    ]});
    let mut engine = ScriptedEngine::new(vec![tool("plan", "plan_tasks", plan)]);
    at.harness.run_turn(&mut task, "Plan", &mut engine).unwrap();
    let said = answer(&at.harness, "comb-1", "plan");
    assert!(
        said.contains("`b` sets `combine` but comes after no task"),
        "{said}"
    );
    assert!(kinds(&at.harness, "comb-1", "plan.declared").is_empty());
    assert!(worker_tasks(&at.harness, "comb-1").is_empty());
    at.harness.close_task(task).unwrap();
}

#[test]
fn a_combining_worker_starts_with_both_changes_and_yields_one_change_with_its_own() {
    let Some(at) = combining() else { return };
    let mut task = coordinator(&at, "comb-2");
    // The coordinator's own folder has a change of its own, not committed.
    std::fs::write(task.worktree.path.join("coord.txt"), "c\n").unwrap();
    // `a` names `.env`: its context is tainted. `z` changes nothing.
    let seen = "termorcharness.write_file('seen.txt', open('a.txt').read() + open('b.txt').read() + open('coord.txt').read())";
    let plan = json!({ "tasks": [
        { "id": "a", "title": "A", "prompt": format!("name = '.env'|{}", write("a.txt", "a\n")) },
        { "id": "z", "title": "Rien", "prompt": "x = 1" },
        { "id": "b", "title": "B", "prompt": write("b.txt", "b\n") },
        { "id": "c", "title": "Ensemble", "prompt": seen, "after": ["b", "z", "a"], "combine": true },
    ]});
    let mut engine = ScriptedEngine::new(vec![tool("plan", "plan_tasks", plan)]);
    at.harness.run_turn(&mut task, "Plan", &mut engine).unwrap();
    let declared = kinds(&at.harness, "comb-2", "plan.declared");
    assert_eq!(declared[0]["nodes"][3]["combine"], true);
    assert!(
        declared[0]["nodes"][0].get("combine").is_none(),
        "additive only"
    );
    idle(&at, &["comb-2-w1", "comb-2-w2", "comb-2-w3"]);

    // Nothing of the coordinator's folder or of its workers' moves while combining.
    let own = task.worktree.path.clone();
    let folders = |at: &Setup| -> Vec<_> {
        let mut dirs = vec![at.repo.clone(), own.clone()];
        dirs.extend((1..=3).map(|n| at.data.join(format!("worktrees/comb-2-w{n}"))));
        dirs.iter().map(|d| files(d)).collect()
    };
    let before = folders(&at);
    let mut engine = ScriptedEngine::new(vec![
        tool("wait", "wait", json!({ "timeout": 60 })),
        tool("read", "result", json!({ "task": "comb-2-w4" })),
    ]);
    at.harness
        .run_turn(&mut task, "Attends", &mut engine)
        .unwrap();
    assert_eq!(before, folders(&at), "no working copy touched");

    let c = task_of(&at.harness, "comb-2", "c");
    assert_eq!(c, "comb-2-w4");
    let spawned = kinds(&at.harness, "comb-2", "worker.spawned");
    let spawned = spawned.iter().find(|s| s["node"] == "c").unwrap();
    let combine = &spawned["combine"];
    let merged: Vec<(&str, bool)> = combine["merged"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| (m["node"].as_str().unwrap(), m["applied"].as_bool().unwrap()))
        .collect();
    assert_eq!(
        merged,
        [("a", true), ("z", false), ("b", true)],
        "in the order of the plan, the empty change a no-op"
    );
    assert_eq!(combine["base"], spawned["base"]);
    let events = at.harness.journal().task_events(&c).unwrap();
    let created = &events
        .iter()
        .find(|e| e.kind == "task.created")
        .unwrap()
        .payload;
    assert_eq!(
        created["base"], spawned["base"],
        "its base is the coordinator's folder"
    );
    assert_eq!(created["worker"]["combine"], *combine);

    // Its worktree started with both changes and the coordinator's; its own work on top.
    let read = answer(&at.harness, "comb-2", "read");
    for added in ["A\ta.txt", "A\tb.txt", "A\tseen.txt"] {
        assert!(read.contains(added), "{added}: {read}");
    }
    assert!(!read.contains("coord.txt"), "in its base already: {read}");
    let worktree = at.data.join(format!("worktrees/{c}"));
    assert_eq!(
        std::fs::read_to_string(worktree.join("seen.txt")).unwrap(),
        "a\nb\nc\n"
    );
    // The model of the worker read what its copy already holds.
    let started = at.workers.started.lock().unwrap();
    let prompt = &started.last().unwrap().prompt;
    assert!(prompt.contains("already applied in your copy"), "{prompt}");
    assert!(prompt.contains("- z · Rien: no change"), "{prompt}");
    drop(started);

    // Tainted from its creation by the change of `a`.
    let tainted = kinds(&at.harness, &c, "task.tainted");
    assert!(
        tainted
            .iter()
            .any(|t| t["source"] == json!({ "kind": "worker", "task": "comb-2-w1" })),
        "{tainted:?}"
    );
    assert!(!tainted
        .iter()
        .any(|t| t["source"] == json!({ "kind": "worker", "task": "comb-2-w3" })));

    // One change for the human: the pieces and the integration, applied at once.
    stop_all(&at, "comb-2");
    eventually("c closed", || at.workers.state(&c) == WorkerState::Closed);
    let applied = at.harness.apply_changes(&c).unwrap();
    let mut files_applied = applied.files.clone();
    files_applied.sort();
    assert_eq!(files_applied, ["a.txt", "b.txt", "seen.txt"]);
    assert_eq!(
        std::fs::read_to_string(at.repo.join("a.txt")).unwrap(),
        "a\n"
    );
    assert_eq!(
        std::fs::read_to_string(at.repo.join("b.txt")).unwrap(),
        "b\n"
    );
    at.harness.close_task(task).unwrap();
}

#[test]
fn a_conflict_fails_the_node_with_its_paths_and_starts_nothing_after_it() {
    let Some(at) = combining() else { return };
    let mut task = coordinator(&at, "comb-3");
    let plan = json!({ "tasks": [
        { "id": "a", "title": "A", "prompt": write("data.csv", "ville,ventes\nLyon,4\nNantes,5\n") },
        { "id": "b", "title": "B", "prompt": write("data.csv", "ville,ventes\nLyon,9\nNantes,5\n") },
        { "id": "c", "title": "Ensemble", "prompt": "x = 1", "after": ["a", "b"], "combine": true },
        { "id": "d", "title": "Après", "prompt": "x = 2", "after": ["c"] },
    ]});
    let mut engine = ScriptedEngine::new(vec![
        tool("plan", "plan_tasks", plan),
        tool("wait", "wait", json!({ "timeout": 60 })),
    ]);
    at.harness.run_turn(&mut task, "Plan", &mut engine).unwrap();
    let nodes = kinds(&at.harness, "comb-3", "plan.node");
    let failed = nodes
        .iter()
        .find(|n| n["node"] == "c" && n["state"] == "failed")
        .unwrap_or_else(|| panic!("{nodes:?}"));
    assert!(failed["task"].is_null(), "no worker task");
    assert_eq!(failed["conflict"]["node"], "b");
    assert_eq!(failed["conflict"]["paths"], json!(["data.csv"]));
    let error = failed["error"].as_str().unwrap();
    assert!(error.contains("the change of `b` conflicts"), "{error}");
    assert!(error.contains("data.csv"), "{error}");
    assert_eq!(
        worker_tasks(&at.harness, "comb-3"),
        ["comb-3-w1", "comb-3-w2"],
        "neither c nor d has a task"
    );
    let plans = replay_plans(&at.harness.journal().task_events("comb-3").unwrap());
    assert!(plans[0].over() && !plans[0].finished());
    assert_eq!(plans[0].nodes[3].state, NodeState::Pending);
    let waited = answer(&at.harness, "comb-3", "wait");
    assert!(
        waited.contains("c · Ensemble: could not start: combine:"),
        "{waited}"
    );
    stop_all(&at, "comb-3");
    at.harness.close_task(task).unwrap();
}

#[test]
fn a_diamond_applies_each_change_once() {
    let Some(at) = combining() else { return };
    let mut task = coordinator(&at, "comb-4");
    // b reworks what a wrote; c leaves it: merged whole, c would bring a's line back.
    let plan = json!({ "tasks": [
        { "id": "a", "title": "A", "prompt": write("a.txt", "a\n") },
        { "id": "b", "title": "B", "prompt": format!("{}|{}", write("a.txt", "a, revu par b\n"), write("b.txt", "b\n")), "after": ["a"], "combine": true },
        { "id": "c", "title": "C", "prompt": write("c.txt", "c\n"), "after": ["a"], "combine": true },
        { "id": "d", "title": "D", "prompt": write("d.txt", "d\n"), "after": ["b", "c"], "combine": true },
    ]});
    let mut engine = ScriptedEngine::new(vec![
        tool("plan", "plan_tasks", plan),
        tool("wait", "wait", json!({ "timeout": 120 })),
    ]);
    at.harness.run_turn(&mut task, "Plan", &mut engine).unwrap();
    let d = task_of(&at.harness, "comb-4", "d");
    idle(&at, &[&d]);
    let spawned = kinds(&at.harness, "comb-4", "worker.spawned");
    let spawned = spawned.iter().find(|s| s["node"] == "d").unwrap();
    let merged: Vec<(&str, &str)> = spawned["combine"]["merged"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| (m["node"].as_str().unwrap(), m["part"].as_str().unwrap()))
        .collect();
    assert_eq!(merged, [("a", "whole"), ("b", "own"), ("c", "own")]);
    let worktree = at.data.join(format!("worktrees/{d}"));
    let read = |name: &str| std::fs::read_to_string(worktree.join(name)).unwrap();
    assert_eq!(read("a.txt"), "a, revu par b\n");
    assert_eq!(
        (read("b.txt"), read("c.txt"), read("d.txt")),
        ("b\n".into(), "c\n".into(), "d\n".into())
    );
    let plans = replay_plans(&at.harness.journal().task_events("comb-4").unwrap());
    assert!(plans[0].finished(), "{:?}", plans[0]);
    stop_all(&at, "comb-4");
    at.harness.close_task(task).unwrap();
}

#[test]
fn a_combining_node_is_combined_once_across_restarts() {
    let Some(at) = combining() else { return };
    let mut task = coordinator(&at, "comb-5");
    let plan = json!({ "tasks": [
        { "id": "a", "title": "A", "prompt": write("a.txt", "a\n") },
        { "id": "b", "title": "B", "prompt": write("b.txt", "b\n") },
        { "id": "c", "title": "Ensemble", "prompt": "x = 1", "after": ["a", "b"], "combine": true },
    ]});
    let mut engine = ScriptedEngine::new(vec![tool("plan", "plan_tasks", plan)]);
    at.harness.run_turn(&mut task, "Plan", &mut engine).unwrap();
    idle(&at, &["comb-5-w1", "comb-5-w2"]);
    assert_eq!(worker_tasks(&at.harness, "comb-5").len(), 2, "c not yet");

    // The app stops between « dependencies done » and « combiner started ».
    drop(task);
    let reopen = |at: &Setup| {
        let gate = Arc::new(Gate::default());
        let mut config = HarnessConfig::new(&at.data);
        config.flags = Flags::load(&at.data, None, &["plan.combine".to_owned()]).unwrap();
        let harness =
            Arc::new(Harness::open(config, gate.clone(), Arc::new(Collect::default())).unwrap());
        let workers = Workers::new(&harness, &gate);
        let mut task = harness.reopen_task("comb-5").unwrap().task;
        assert!(task.set_workers(workers.clone()));
        let mut engine = ScriptedEngine::new(vec![tool("wait", "wait", json!({ "timeout": 60 }))]);
        harness
            .run_turn(&mut task, "Continue", &mut engine)
            .unwrap();
        (harness, workers, task)
    };
    let (harness, workers, task) = reopen(&at);
    let c = task_of(&harness, "comb-5", "c");
    assert_eq!(worker_tasks(&harness, "comb-5").len(), 3);
    let spawned = kinds(&harness, "comb-5", "worker.spawned");
    let combined = spawned.iter().find(|s| s["node"] == "c").unwrap()["combine"]["commit"].clone();
    assert!(combined.is_string());
    let worktree = at.data.join(format!("worktrees/{c}"));
    assert!(worktree.join("a.txt").is_file() && worktree.join("b.txt").is_file());
    eventually("c idle", || workers.state(&c) == WorkerState::Idle);
    workers.stop(&c);
    eventually("c closed", || workers.state(&c) == WorkerState::Closed);
    harness.close_task(task).unwrap();
    drop(harness);

    // Again after it started: never combined or started a second time.
    let (harness, workers, task) = reopen(&at);
    assert_eq!(worker_tasks(&harness, "comb-5").len(), 3);
    let spawned: Vec<Value> = kinds(&harness, "comb-5", "worker.spawned")
        .into_iter()
        .filter(|s| s["node"] == "c")
        .collect();
    assert_eq!(spawned.len(), 1, "one start of c");
    assert_eq!(spawned[0]["combine"]["commit"], combined);
    assert!(workers.started.lock().unwrap().is_empty());
    harness.close_task(task).unwrap();
    stop_all(&at, "comb-5");
}

#[test]
fn a_rebased_dependency_is_combined_from_its_new_base() {
    let Some(at) = setup_with(|config| {
        config.flags = Flags::load(
            &config.data_dir,
            None,
            &["plan.combine".to_owned(), "changes.rebase".to_owned()],
        )
        .unwrap();
    }) else {
        return;
    };
    let mut task = coordinator(&at, "comb-6");
    let plan = json!({ "tasks": [
        { "id": "a", "title": "A", "prompt": write("a.txt", "a\n") },
        { "id": "c", "title": "Ensemble", "prompt": "x = 1", "after": ["a"], "combine": true },
    ]});
    let mut engine = ScriptedEngine::new(vec![tool("plan", "plan_tasks", plan)]);
    at.harness.run_turn(&mut task, "Plan", &mut engine).unwrap();
    let a = task_of(&at.harness, "comb-6", "a");
    idle(&at, &[&a]);
    at.workers.stop(&a);
    eventually("a closed", || at.workers.state(&a) == WorkerState::Closed);

    // The project moves after the coordinator froze its folder; `a` is rebased on it.
    std::fs::write(at.repo.join("project.txt"), "p\n").unwrap();
    let git = |args: &[&str]| {
        let out = std::process::Command::new("git")
            .arg("-C")
            .arg(&at.repo)
            .args(args)
            .env("GIT_AUTHOR_NAME", "t")
            .env("GIT_AUTHOR_EMAIL", "t@t")
            .env("GIT_COMMITTER_NAME", "t")
            .env("GIT_COMMITTER_EMAIL", "t@t")
            .output()
            .unwrap();
        assert!(out.status.success(), "git {args:?}: {out:?}");
        String::from_utf8_lossy(&out.stdout).trim().to_owned()
    };
    git(&["add", "project.txt"]);
    git(&["commit", "-q", "-m", "project moved"]);
    let head = git(&["rev-parse", "HEAD"]);
    let rebased = at.harness.rebase_task(&a, false).unwrap();
    assert_eq!(rebased.new_base, head);

    let mut engine = ScriptedEngine::new(vec![tool("wait", "wait", json!({ "timeout": 60 }))]);
    at.harness
        .run_turn(&mut task, "Attends", &mut engine)
        .unwrap();
    let c = task_of(&at.harness, "comb-6", "c");
    let spawned = kinds(&at.harness, "comb-6", "worker.spawned");
    let spawned = spawned.iter().find(|s| s["node"] == "c").unwrap();
    let part = &spawned["combine"]["merged"][0];
    assert_eq!(part["node"], "a");
    assert_eq!(
        part["from"],
        head.as_str(),
        "its current base, not its first"
    );
    assert_eq!(part["to"], rebased.commit.as_str());
    assert_eq!(part["applied"], true);
    // Only `a`'s own change: the project's move is not brought into the coordinator's folder.
    let worktree = at.data.join(format!("worktrees/{c}"));
    assert_eq!(
        std::fs::read_to_string(worktree.join("a.txt")).unwrap(),
        "a\n"
    );
    assert!(!worktree.join("project.txt").exists());
    // Its own base stays the coordinator's frozen folder.
    assert_eq!(spawned["combine"]["base"], spawned["base"]);
    assert_ne!(spawned["base"], head.as_str());
    eventually("c idle", || at.workers.state(&c) == WorkerState::Idle);
    stop_all(&at, "comb-6");
    at.harness.close_task(task).unwrap();
}

/// Commits of the coordinator's repository a combination wrote, reachable or not.
fn combination_commits(repo: &Path) -> usize {
    let git = |args: &[&str]| {
        let out = std::process::Command::new("git")
            .arg("-C")
            .arg(repo)
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success(), "git {args:?}: {out:?}");
        String::from_utf8_lossy(&out.stdout).into_owned()
    };
    git(&[
        "cat-file",
        "--batch-all-objects",
        "--batch-check=%(objecttype) %(objectname)",
    ])
    .lines()
    .filter_map(|line| line.strip_prefix("commit "))
    .filter(|id| git(&["log", "-1", "--format=%s", id]).contains("combinaison de"))
    .count()
}

/// The app stops after the combining node's task was created and before its
/// `worker.spawned` was journaled: everything journaled from that entry on is
/// lost. Resumed, the node keeps that one task, whose folder holds the combined
/// tree; nothing is combined again and the worker is not started a second time.
#[test]
fn a_crash_between_the_combining_task_and_its_start_resumes_on_that_task() {
    let Some(at) = combining() else { return };
    let mut task = coordinator(&at, "comb-7");
    let plan = json!({ "tasks": [
        { "id": "a", "title": "A", "prompt": write("a.txt", "a\n") },
        { "id": "b", "title": "B", "prompt": write("b.txt", "b\n") },
        { "id": "c", "title": "Ensemble", "prompt": "x = 1", "after": ["a", "b"], "combine": true },
    ]});
    let mut engine = ScriptedEngine::new(vec![tool("plan", "plan_tasks", plan)]);
    at.harness.run_turn(&mut task, "Plan", &mut engine).unwrap();
    idle(&at, &["comb-7-w1", "comb-7-w2"]);
    let mut engine = ScriptedEngine::new(vec![tool("wait", "wait", json!({ "timeout": 60 }))]);
    at.harness
        .run_turn(&mut task, "Attends", &mut engine)
        .unwrap();
    let c = task_of(&at.harness, "comb-7", "c");
    let created = at.harness.journal().task_events(&c).unwrap();
    let combined = created
        .iter()
        .find(|e| e.kind == "task.created")
        .map(|e| e.payload["worker"]["combine"].clone())
        .unwrap();
    assert!(combined["commit"].is_string(), "{combined}");
    stop_all(&at, "comb-7");
    eventually("c closed", || at.workers.state(&c) == WorkerState::Closed);
    at.harness.close_task(task).unwrap();
    let spawned_seq = at
        .harness
        .journal()
        .task_events("comb-7")
        .unwrap()
        .into_iter()
        .find(|e| e.kind == "worker.spawned" && e.payload["node"] == "c")
        .unwrap()
        .seq;
    let commits = combination_commits(&at.repo);
    assert_eq!(
        commits, 2,
        "one combination so far: a commit per part, a then b"
    );

    // The crash: `worker.spawned` of c and everything after it never reached the disk.
    {
        let db = rusqlite::Connection::open(at.data.join("journal.sqlite3")).unwrap();
        db.execute("DELETE FROM events_fts WHERE rowid >= ?1", [spawned_seq])
            .unwrap();
        db.execute("DELETE FROM events WHERE seq >= ?1", [spawned_seq])
            .unwrap();
    }
    let events = at.harness.journal().task_events("comb-7").unwrap();
    assert!(!events
        .iter()
        .any(|e| e.kind == "worker.spawned" && e.payload["node"] == "c"));
    let kept = at.harness.journal().task_events(&c).unwrap();
    assert!(kept.iter().any(|e| e.kind == "task.created"));
    assert!(
        !kept.iter().any(|e| e.kind == "turn.started"),
        "cut before c ran"
    );

    let gate = Arc::new(Gate::default());
    let mut config = HarnessConfig::new(&at.data);
    config.flags = Flags::load(&at.data, None, &["plan.combine".to_owned()]).unwrap();
    let harness =
        Arc::new(Harness::open(config, gate.clone(), Arc::new(Collect::default())).unwrap());
    let workers = Workers::new(&harness, &gate);
    let mut task = harness.reopen_task("comb-7").unwrap().task;
    assert!(task.set_workers(workers.clone()));
    let mut engine = ScriptedEngine::new(vec![tool("wait", "wait", json!({ "timeout": 5 }))]);
    harness
        .run_turn(&mut task, "Continue", &mut engine)
        .unwrap();

    let ours: Vec<String> = worker_tasks(&harness, "comb-7");
    assert_eq!(
        ours,
        ["comb-7-w1", "comb-7-w2", c.as_str()],
        "one task for c"
    );
    let spawned: Vec<Value> = kinds(&harness, "comb-7", "worker.spawned")
        .into_iter()
        .filter(|s| s["node"] == "c")
        .collect();
    assert_eq!(spawned.len(), 1);
    assert_eq!(spawned[0]["task"], c.as_str());
    assert_eq!(spawned[0]["recovered"], true);
    assert_eq!(
        spawned[0]["combine"], combined,
        "what its creation journaled"
    );
    assert!(
        workers.started.lock().unwrap().is_empty(),
        "not started a second time: the user resumes it"
    );
    let worktree = at.data.join(format!("worktrees/{c}"));
    assert_eq!(
        std::fs::read_to_string(worktree.join("a.txt")).unwrap(),
        "a\n"
    );
    assert_eq!(
        std::fs::read_to_string(worktree.join("b.txt")).unwrap(),
        "b\n"
    );
    assert_eq!(
        combination_commits(&at.repo),
        commits,
        "nothing combined twice"
    );
    harness.close_task(task).unwrap();
}
