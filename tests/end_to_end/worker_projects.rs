use crate::{
    support::repo,
    workers::{coordinator, eventually, kinds, setup_with, tool},
};
use escape_harness::{
    engine::{EngineStep, ScriptedEngine},
    flags::Flags,
    permissions::{Answer, Decision, PermissionMode, Scope},
};
use serde_json::json;

#[test]
fn a_cross_project_worker_requires_its_own_card_and_applies_only_to_the_target() {
    let Some(at) = setup_with(|config| {
        config.flags =
            Flags::load(&config.data_dir, Some("orchestration.cross-project"), &[]).unwrap();
    }) else {
        return;
    };
    let target = tempfile::tempdir().unwrap();
    let target = repo(target.path());
    let grant = at
        .harness
        .allow_worker_project(&target, PermissionMode::Ask)
        .unwrap();
    let mut task = coordinator(&at, "coord-cross");
    let mut engine = ScriptedEngine::new(vec![
        tool("discover", "list_worker_projects", json!({})),
        tool(
            "cross",
            "spawn_task",
            json!({"project": grant.id, "title":"Worker", "prompt":"open('target.txt', 'w').write('only here')"}),
        ),
        EngineStep::Done,
    ]);
    std::thread::scope(|scope| {
        let running = scope.spawn(|| at.harness.run_turn(&mut task, "Cross-project", &mut engine));
        eventually("target approval", || !at.gate.cards().is_empty());
        let card = &at.gate.cards()[0];
        assert_eq!(card.input["target"], json!(grant.path));
        assert_eq!(card.input["permissionMode"], "ask");
        assert!(!card.groupable);
        assert!(kinds(&at.harness, "coord-cross-w1", "task.created").is_empty());
        let allow = Answer {
            decision: Decision::Allow,
            scope: Scope::Once,
        };
        at.gate.answer(&card.id, allow.clone());
        eventually("worker permission", || {
            at.gate
                .cards()
                .iter()
                .any(|card| card.task_id == "coord-cross-w1")
        });
        let worker_card = at
            .gate
            .cards()
            .into_iter()
            .find(|card| card.task_id == "coord-cross-w1")
            .unwrap();
        at.gate.answer(&worker_card.id, allow);
        running.join().unwrap().unwrap();
    });
    eventually("worker checkpoint", || {
        !kinds(&at.harness, "coord-cross-w1", "turn.finished").is_empty()
    });
    let created = &kinds(&at.harness, "coord-cross-w1", "task.created")[0];
    assert_eq!(created["repo"], json!(grant.path));
    assert_eq!(created["worker"]["project"]["id"], grant.id);
    assert!(!target.join("target.txt").exists());
    at.harness.apply_changes("coord-cross-w1").unwrap();
    assert_eq!(
        std::fs::read_to_string(target.join("target.txt")).unwrap(),
        "only here"
    );
    assert!(!at.repo.join("target.txt").exists());
    at.harness.revoke_worker_project(&grant.id).unwrap();
    assert!(at.harness.reopen_task("coord-cross-w1").is_err());
}

#[test]
fn a_grant_removed_while_its_request_waits_cannot_launch_a_worker() {
    let Some(at) = setup_with(|config| {
        config.flags =
            Flags::load(&config.data_dir, Some("orchestration.cross-project"), &[]).unwrap();
    }) else {
        return;
    };
    let target = tempfile::tempdir().unwrap();
    let grant = at
        .harness
        .allow_worker_project(&repo(target.path()), PermissionMode::Auto)
        .unwrap();
    let mut task = coordinator(&at, "coord-revoke");
    let mut engine = ScriptedEngine::new(vec![
        tool(
            "cross",
            "spawn_task",
            json!({"project": grant.id, "title":"Worker", "prompt":"never start"}),
        ),
        EngineStep::Done,
    ]);
    std::thread::scope(|scope| {
        let running = scope.spawn(|| at.harness.run_turn(&mut task, "Cross-project", &mut engine));
        eventually("target approval", || !at.gate.cards().is_empty());
        at.harness.revoke_worker_project(&grant.id).unwrap();
        at.gate.answer(
            &at.gate.cards()[0].id,
            Answer {
                decision: Decision::Allow,
                scope: Scope::Task,
            },
        );
        running.join().unwrap().unwrap();
    });
    assert!(kinds(&at.harness, "coord-revoke-w1", "task.created").is_empty());
    assert!(at.workers.started.lock().unwrap().is_empty());
}

#[test]
fn a_different_repository_at_the_authorized_path_is_not_the_same_project() {
    let Some(at) = setup_with(|config| {
        config.flags =
            Flags::load(&config.data_dir, Some("orchestration.cross-project"), &[]).unwrap();
    }) else {
        return;
    };
    let target = tempfile::tempdir().unwrap();
    let original = repo(target.path());
    let first = at
        .harness
        .allow_worker_project(&original, PermissionMode::Ask)
        .unwrap();
    std::fs::rename(&original, target.path().join("old")).unwrap();
    let second = at
        .harness
        .allow_worker_project(&repo(target.path()), PermissionMode::Ask)
        .unwrap();
    assert_ne!(first.id, second.id);
}
