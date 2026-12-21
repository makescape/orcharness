use super::*;

fn bound(directory: &std::path::Path, running: usize) -> (Harness, Arc<Scripted>, Task) {
    let executor = Arc::new(Scripted {
        repo: repository(directory, true),
        conflict: true,
        ask: true,
        ..Default::default()
    });
    let data = directory.join("harness-data");
    let mut config = HarnessConfig::new(&data);
    config.flags =
        crate::flags::Flags::load(&data, Some("missions,orchestration.systems"), &[]).unwrap();
    config.mission_executor = Some(executor.clone());
    let harness = Harness::open(
        config,
        Arc::new(StaticApprover(Decision::Allow)),
        Arc::new(NullSink),
    )
    .unwrap();
    // Import follows no link, in the package's parent folders either (`/var` is one on
    // macOS): the package is named where it lies, as every import test names it.
    let package = orcharness_kernel_platform::canonicalize(directory)
        .unwrap()
        .join("package");
    std::fs::create_dir(&package).unwrap();
    std::fs::write(package.join("orchestrator.md"), "Coordinate changes.").unwrap();
    std::fs::write(
        package.join("system.json"),
        json!({
            "schemaVersion": 1, "id":"limited", "version":"1.0", "name":"Limited",
            "orchestrator":"orchestrator.md",
            "delegation":{"maxWorkers":2,"maxRunning":running}
        })
        .to_string(),
    )
    .unwrap();
    harness.import_system(&package).unwrap();
    let task = start_bound_task(
        &harness,
        &executor,
        "mission-test",
        Some(harness.bind_system("limited").unwrap()),
    );
    (harness, executor, task)
}

#[test]
fn a_bound_system_caps_concurrent_mission_workers_even_during_a_question() {
    let directory = tempfile::tempdir().unwrap();
    let (harness, executor, task) = bound(directory.path(), 1);
    let draft = propose_fixture(&harness, &task, &revisions_fixture(&executor, false));
    revision_decision(&harness, &draft["revision"], "approve", "initial").unwrap();
    harness.sweep_missions().unwrap();
    harness.sweep_missions().unwrap();
    assert_eq!(executor.calls("launch"), ["a"]);
    assert!(
        harness.mission_state(&task.id).unwrap()["execution"]["trials"][0]["phase"]["question"]
            ["id"]
            .is_string()
    );
}

#[test]
fn disabled_system_delegation_cannot_be_bypassed_by_a_mission() {
    let directory = tempfile::tempdir().unwrap();
    let (harness, executor, task) = bound(directory.path(), 0);
    assert!(harness
        .propose_mission(&task, 1, "plan", &revisions_fixture(&executor, false))
        .is_err());
    assert!(executor.calls("launch").is_empty());
}

#[test]
fn revoking_the_bound_package_after_approval_prevents_a_launch() {
    let directory = tempfile::tempdir().unwrap();
    let (harness, executor, task) = bound(directory.path(), 1);
    let draft = propose_fixture(&harness, &task, &revisions_fixture(&executor, true));
    revision_decision(&harness, &draft["revision"], "approve", "initial").unwrap();
    harness.revoke_system("limited").unwrap();
    harness.sweep_missions().unwrap();
    assert!(executor.calls("launch").is_empty());
    assert_eq!(
        harness.mission_state(&task.id).unwrap()["state"],
        "authority_changed"
    );
}

#[test]
fn an_engine_slot_is_shared_by_explicit_and_inherited_workers_but_not_other_engines() {
    let directory = tempfile::tempdir().unwrap();
    let executor = Arc::new(Scripted {
        repo: repository(directory.path(), true),
        conflict: true,
        ask: true,
        project_limits: Mutex::new(MissionLimits {
            default_engine: Some("scripted".into()),
            engine_slots: [("scripted".to_owned(), 1), ("second".to_owned(), 1)].into(),
            ..Default::default()
        }),
        ..Default::default()
    });
    let harness = open(&directory.path().join("harness-data"), &executor);
    let task = start_scripted_task(&harness, &executor, "mission-test");
    let mut proposal = revised_with_independent(&executor, &["c"]);
    proposal["tasks"][1]["after"] = json!([]);
    proposal["tasks"][1]["engine"] = json!("scripted");
    proposal["tasks"][2]["engine"] = json!("unapproved");
    assert!(harness
        .propose_mission(&task, 1, "plan", &proposal)
        .is_err());
    proposal["tasks"][2]["engine"] = json!("second");
    let draft = propose_fixture(&harness, &task, &proposal);
    revision_decision(&harness, &draft["revision"], "approve", "initial").unwrap();
    harness.sweep_missions().unwrap();
    assert_eq!(executor.calls("launch"), ["a", "c"]);
}

#[test]
fn same_engine_review_borrows_the_stopped_workers_only_slot() {
    let directory = tempfile::tempdir().unwrap();
    let executor = Arc::new(Scripted {
        repo: repository(directory.path(), false),
        project_limits: Mutex::new(MissionLimits {
            default_engine: Some("scripted".into()),
            engine_slots: [("scripted".to_owned(), 1)].into(),
            ..Default::default()
        }),
        ..Default::default()
    });
    let harness = open(directory.path(), &executor);
    seed(&harness, &executor);
    for _ in 0..5 {
        harness.sweep_ready_missions().unwrap();
    }
    assert_eq!(
        harness.mission_state("mission-test").unwrap()["state"],
        "verified"
    );
    assert_eq!(executor.calls("verify"), ["a", "b"]);
    assert_eq!(executor.calls("final-review"), ["b"]);
}

#[test]
fn only_the_operator_can_raise_limits_and_changed_limits_need_fresh_approval() {
    let directory = tempfile::tempdir().unwrap();
    let executor = Arc::new(Scripted {
        repo: repository(directory.path(), false),
        ..Default::default()
    });
    let harness = open(&directory.path().join("harness-data"), &executor);
    let task = start_scripted_task(&harness, &executor, "mission-test");
    let mut proposal = revised_with_independent(&executor, &["c", "d", "e", "f", "g", "h", "i"]);
    assert!(harness
        .propose_mission(&task, 1, "plan", &proposal)
        .is_err());
    executor.project_limits.lock().unwrap().max_nodes = 9;
    proposal["limits"] = json!({"maxRunning":99});
    assert!(harness
        .propose_mission(&task, 1, "plan", &proposal)
        .is_err());
    proposal.as_object_mut().unwrap().remove("limits");
    let draft = propose_fixture(&harness, &task, &proposal);
    assert_eq!(draft["plan"]["limits"]["maxNodes"], 9);
    executor.project_limits.lock().unwrap().max_running = 1;
    let result = revision_decision(&harness, &draft["revision"], "approve", "initial").unwrap();
    assert_eq!(result["state"], "held");
    harness.sweep_missions().unwrap();
    assert!(executor.calls("launch").is_empty());
}

#[test]
fn exhausting_session_slots_does_not_strand_the_already_launched_worker() {
    let directory = tempfile::tempdir().unwrap();
    let executor = Arc::new(Scripted {
        repo: repository(directory.path(), true),
        conflict: true,
        project_limits: Mutex::new(MissionLimits {
            max_sessions: 1,
            ..Default::default()
        }),
        ..Default::default()
    });
    let harness = open(directory.path(), &executor);
    seed(&harness, &executor);
    for _ in 0..5 {
        harness.sweep_ready_missions().unwrap();
    }
    let view = harness.mission_state("mission-test").unwrap();
    assert_eq!(executor.calls("launch"), ["a"]);
    assert_eq!(executor.calls("stop"), ["a"]);
    assert!(view["execution"]["integrated"]["a"].is_object());
    assert_eq!(view["state"], "held");
    assert_eq!(
        view["execution"]["admissionHolds"]["b"],
        "worker sessions exhausted"
    );
    assert_eq!(view["execution"]["ledger"]["reservations"], json!({}));
}

#[test]
fn committed_budget_warns_once_at_eighty_percent_including_reservations_across_restart() {
    let directory = tempfile::tempdir().unwrap();
    let executor = Arc::new(Scripted {
        repo: repository(directory.path(), true),
        conflict: true,
        budget_limit: Some(100),
        ..Default::default()
    });
    let harness = open(directory.path(), &executor);
    seed(&harness, &executor);
    harness.sweep_missions().unwrap();
    drop(harness);
    let restarted = open(directory.path(), &executor);
    restarted.sweep_ready_missions().unwrap();
    let events = restarted.mission_events("mission-test").unwrap();
    let warnings: Vec<_> = events
        .iter()
        .filter_map(|event| event.payload.get("budgetWarning"))
        .collect();
    assert_eq!(warnings.len(), 1);
    assert_eq!(warnings[0]["committed"], json!(amounts(80)));
    assert_eq!(warnings[0]["limit"], json!(amounts(100)));
    let first = events
        .iter()
        .find(|event| event.payload.get("budgetWarning").is_some())
        .unwrap();
    assert_eq!(first.payload["ledger"]["spent"], json!(amounts(0)));
    assert_eq!(
        first.payload["ledger"]["reservations"]
            .as_object()
            .unwrap()
            .len(),
        2
    );
}
