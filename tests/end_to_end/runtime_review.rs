use super::*;
use std::path::Path;
use termorcharness::engine::ModelChoice;
use termorcharness::harness::{AgentSource, ReviewConfig, ReviewTrigger, Reviewer};
use termorcharness::permissions::PermissionMode;

fn enable(h: &termorcharness::Harness, task: &mut termorcharness::Task) {
    h.configure_runtime(
        task,
        RuntimeOptions {
            verify: true,
            ..Default::default()
        },
    )
    .unwrap();
    h.set_verification_checks(
        task,
        &[VerificationCheck {
            name: "assertion".into(),
            code: "True".into(),
        }],
    )
    .unwrap();
}

#[test]
fn automatic_plan_coordinator_cannot_apply_a_candidate_changed_after_verification() {
    use crate::workers::{coordinator, eventually, setup_with, tool, write};
    use serde_json::json;
    use termorcharness::harness::{WorkerSource, WorkerState};

    let Some(at) = setup_with(|config| {
        config.flags =
            termorcharness::flags::Flags::load(&config.data_dir, Some("plan.auto-advance"), &[])
                .unwrap();
    }) else {
        return;
    };
    let id = "candidate-after-review";
    let mut task = coordinator(&at, id);
    let mut plan = ScriptedEngine::new(vec![tool(
        "plan",
        "plan_tasks",
        json!({"tasks":[
            {"id":"a", "title":"a", "prompt":write("one.txt", "one\n")}
        ]}),
    )]);
    at.harness.run_turn(&mut task, "Plan", &mut plan).unwrap();
    eventually("worker finished", || {
        at.workers.state("candidate-after-review-w1") == WorkerState::Idle
    });
    at.harness.advance_automatic_plans(&task).unwrap();

    enable(&at.harness, &mut task);
    at.harness
        .configure_review(
            &task,
            &ReviewConfig {
                trigger: ReviewTrigger::Always,
                ..Default::default()
            },
        )
        .unwrap();
    let mut actor = Runtime::new(
        r#"{"status":"ready","summary":"checked"}"#,
        &["open('one.txt', 'w', newline='').write('one\\n')"],
    );
    assert_eq!(
        at.harness
            .run_turn(&mut task, "Integrate and verify", &mut actor)
            .unwrap()
            .completion,
        Some(CompletionStatus::Verified)
    );
    // The same bytes and a valid verification do not establish that the
    // accepted worker checkpoint was assembled.
    assert!(at
        .harness
        .apply_changes(id)
        .unwrap_err()
        .to_string()
        .contains("filiation"));
    let proposal = at.harness.propose_plan_assembly(&mut task, "p1").unwrap();
    at.harness
        .materialize_plan_assembly(&mut task, &proposal)
        .unwrap();
    assert!(at
        .harness
        .apply_changes(id)
        .unwrap_err()
        .to_string()
        .contains("filiation"));
    let mut actor = Runtime::new(r#"{"status":"ready","summary":"verified assembly"}"#, &[]);
    assert_eq!(
        at.harness
            .run_turn(&mut task, "Verify assembly", &mut actor)
            .unwrap()
            .completion,
        Some(CompletionStatus::Verified)
    );

    at.harness
        .configure_runtime(
            &mut task,
            RuntimeOptions {
                verify: false,
                ..Default::default()
            },
        )
        .unwrap();
    at.harness
        .run_turn(
            &mut task,
            "Change after review",
            &mut ScriptedEngine::from_cells(&[
                "open('one.txt', 'w', newline='').write('changed\\n')",
            ]),
        )
        .unwrap();
    assert!(at
        .harness
        .apply_changes(id)
        .unwrap_err()
        .to_string()
        .contains("arbre exact"));
    assert!(!at.repo.join("one.txt").exists());

    enable(&at.harness, &mut task);
    let mut actor = Runtime::new(
        r#"{"status":"ready","summary":"checked again"}"#,
        &["open('one.txt', 'w', newline='').write('one\\n')"],
    );
    assert_eq!(
        at.harness
            .run_turn(&mut task, "Restore and verify", &mut actor)
            .unwrap()
            .completion,
        Some(CompletionStatus::Verified)
    );
    at.harness.apply_changes(id).unwrap();
    assert_eq!(
        std::fs::read_to_string(at.repo.join("one.txt")).unwrap(),
        "one\n"
    );
    at.harness.close_task(task).unwrap();
}

#[test]
fn sequential_plans_require_verification_of_the_complete_assembled_tree() {
    use crate::workers::{coordinator, eventually, setup_with, tool, write};
    use serde_json::json;
    use termorcharness::harness::{WorkerSource, WorkerState};

    let Some(at) = setup_with(|config| {
        config.flags =
            termorcharness::flags::Flags::load(&config.data_dir, Some("plan.auto-advance"), &[])
                .unwrap();
    }) else {
        return;
    };
    let id = "candidate-sequential-review";
    let mut task = coordinator(&at, id);
    for (node, file, number) in [("one", "one.txt", 1), ("two", "two.txt", 2)] {
        let mut engine = ScriptedEngine::new(vec![tool(
            node,
            "plan_tasks",
            json!({"tasks":[
                {"id":node,"title":node,"prompt":write(file, node)}
            ]}),
        )]);
        at.harness.run_turn(&mut task, "Plan", &mut engine).unwrap();
        let worker = format!("{id}-w{number}");
        eventually("worker finished", || {
            at.workers.state(&worker) == WorkerState::Idle
        });
        at.harness.advance_automatic_plans(&task).unwrap();
    }
    let proposal = at.harness.propose_plan_assembly(&mut task, "p2").unwrap();
    at.harness
        .materialize_plan_assembly(&mut task, &proposal)
        .unwrap();
    assert!(at.harness.apply_changes(id).is_err());
    enable(&at.harness, &mut task);
    at.harness
        .configure_review(
            &task,
            &ReviewConfig {
                trigger: ReviewTrigger::Always,
                ..Default::default()
            },
        )
        .unwrap();
    let mut actor = Runtime::new(r#"{"status":"ready","summary":"verified assembly"}"#, &[]);
    assert_eq!(
        at.harness
            .run_turn(&mut task, "Verify", &mut actor)
            .unwrap()
            .completion,
        Some(CompletionStatus::Verified)
    );
    // A changed earlier accepted result invalidates the whole verified manifest.
    let events = at.harness.journal().task_events(id).unwrap();
    let first = events
        .iter()
        .find(|event| {
            event.kind == "plan.node"
                && event.payload["plan"] == "p1"
                && event.payload["state"] == "done"
        })
        .unwrap();
    let second = events
        .iter()
        .find(|event| {
            event.kind == "plan.node"
                && event.payload["plan"] == "p2"
                && event.payload["state"] == "done"
        })
        .unwrap();
    let mut changed = first.payload.clone();
    changed["accepted"]["commit"] = second.payload["accepted"]["commit"].clone();
    let db = rusqlite::Connection::open(at.data.join("journal.sqlite3")).unwrap();
    db.execute(
        "UPDATE events SET payload = ?1 WHERE seq = ?2",
        rusqlite::params![changed.to_string(), first.seq],
    )
    .unwrap();
    assert!(at
        .harness
        .apply_changes(id)
        .unwrap_err()
        .to_string()
        .contains("filiation"));
    db.execute(
        "UPDATE events SET payload = ?1 WHERE seq = ?2",
        rusqlite::params![first.payload.to_string(), first.seq],
    )
    .unwrap();
    at.harness.apply_changes(id).unwrap();
    assert_eq!(
        std::fs::read_to_string(at.repo.join("one.txt")).unwrap(),
        "one"
    );
    assert_eq!(
        std::fs::read_to_string(at.repo.join("two.txt")).unwrap(),
        "two"
    );
    at.workers.stop(&format!("{id}-w1"));
    at.workers.stop(&format!("{id}-w2"));
    at.harness.close_task(task).unwrap();
}

#[test]
fn a_check_that_changes_the_tree_cannot_verify_the_candidate() {
    if python().is_none() {
        return;
    }
    let dir = tempdir();
    let repo = repo(dir.path());
    let h = harness(
        dir.path(),
        Arc::new(StaticApprover(Decision::Allow)),
        Arc::new(Collect::default()),
    );
    let mut task = h.create_task(&repo, "changing-check", "HEAD").unwrap();
    enable(&h, &mut task);
    h.set_verification_checks(
        &task,
        &[VerificationCheck {
            name: "writes".into(),
            code: "open('new.txt', 'w', newline='').write('changed') and True".into(),
        }],
    )
    .unwrap();
    h.configure_review(
        &task,
        &ReviewConfig {
            trigger: ReviewTrigger::Always,
            ..Default::default()
        },
    )
    .unwrap();
    let mut actor = Runtime::new(r#"{"status":"ready","summary":"checked"}"#, &[]);
    assert_eq!(
        h.run_turn(&mut task, "Complete", &mut actor)
            .unwrap()
            .completion,
        Some(CompletionStatus::Unverified)
    );
    let events = h.journal().task_events(&task.id).unwrap();
    let result = events
        .iter()
        .rev()
        .find(|event| event.kind == "verification.finished")
        .unwrap();
    assert_eq!(result.payload["treeUnchanged"], false);
    h.close_task(task).unwrap();
}

#[test]
fn a_manual_request_survives_reopening_and_is_consumed_once() {
    if python().is_none() {
        return;
    }
    let dir = tempdir();
    let repo = repo(dir.path());
    let h = harness(
        dir.path(),
        Arc::new(StaticApprover(Decision::Allow)),
        Arc::new(Collect::default()),
    );
    let mut task = h.create_task(&repo, "manual-review", "HEAD").unwrap();
    enable(&h, &mut task);
    h.configure_review(
        &task,
        &ReviewConfig {
            trigger: ReviewTrigger::Manual,
            ..Default::default()
        },
    )
    .unwrap();
    let mut actor = Runtime::new(r#"{"status":"ready","summary":"checked"}"#, &[]);
    assert_eq!(
        h.run_turn(&mut task, "Complete", &mut actor)
            .unwrap()
            .completion,
        Some(CompletionStatus::Unverified)
    );
    h.request_review(&task).unwrap();
    h.close_task(task).unwrap();
    let mut task = h.reopen_task("manual-review").unwrap().task;
    enable(&h, &mut task);
    assert_eq!(
        h.run_turn(&mut task, "Review now", &mut actor)
            .unwrap()
            .completion,
        Some(CompletionStatus::Verified)
    );
    assert_eq!(
        h.run_turn(&mut task, "Continue", &mut actor)
            .unwrap()
            .completion,
        Some(CompletionStatus::Unverified)
    );
    let events = h.journal().task_events(&task.id).unwrap();
    assert_eq!(
        events
            .iter()
            .filter(|e| e.kind == "runtime.auxiliary_started")
            .count(),
        1
    );
    assert_eq!(
        events
            .iter()
            .filter(|e| e.kind == "verification.request_consumed")
            .count(),
        1
    );
    h.close_task(task).unwrap();
}

#[test]
fn failure_trigger_skips_passing_checks_and_honors_zero_corrections() {
    if python().is_none() {
        return;
    }
    let dir = tempdir();
    let repo = repo(dir.path());
    let h = harness(
        dir.path(),
        Arc::new(StaticApprover(Decision::Allow)),
        Arc::new(Collect::default()),
    );
    let mut task = h.create_task(&repo, "failure-review", "HEAD").unwrap();
    enable(&h, &mut task);
    h.configure_review(
        &task,
        &ReviewConfig {
            trigger: ReviewTrigger::OnFailure,
            max_corrections: 0,
            ..Default::default()
        },
    )
    .unwrap();
    let mut actor = Runtime::new(r#"{"status":"needs_work","summary":"check failed"}"#, &[]);
    assert_eq!(
        h.run_turn(&mut task, "Complete", &mut actor)
            .unwrap()
            .completion,
        Some(CompletionStatus::Unverified)
    );
    h.set_verification_checks(
        &task,
        &[VerificationCheck {
            name: "fails".into(),
            code: "False".into(),
        }],
    )
    .unwrap();
    assert_eq!(
        h.run_turn(&mut task, "Try", &mut actor).unwrap().completion,
        Some(CompletionStatus::CorrectionsExhausted)
    );
    let events = h.journal().task_events(&task.id).unwrap();
    assert_eq!(
        events
            .iter()
            .filter(|e| e.kind == "runtime.auxiliary_started")
            .count(),
        1
    );
    assert_eq!(actor.calls.lock().unwrap().len(), 2);
    h.close_task(task).unwrap();
}

struct Source {
    choices: Arc<Mutex<Vec<ModelChoice>>>,
    fail: bool,
}
struct Other {
    actor: ScriptedEngine,
    choices: Arc<Mutex<Vec<ModelChoice>>>,
}
impl Engine for Other {
    fn name(&self) -> &str {
        "other-review"
    }
    fn set_model(&mut self, choice: &ModelChoice) -> Result<(), EngineError> {
        self.choices.lock().unwrap().push(choice.clone());
        Ok(())
    }
    fn set_mode(&mut self, mode: PermissionMode) -> Result<(), EngineError> {
        assert_eq!(mode, PermissionMode::Plan);
        Ok(())
    }
    fn start_turn(&mut self, prompt: &str) -> Result<(), EngineError> {
        self.actor.start_turn(prompt)
    }
    fn next(&mut self, last: Option<ToolResult>) -> Result<EngineStep, EngineError> {
        self.actor.next(last)
    }
}
impl AgentSource for Source {
    fn home_engine(&self) -> &str {
        "runtime-test"
    }
    fn engines(&self) -> Vec<String> {
        vec!["codex".into(), "other".into()]
    }
    fn connect(
        &self,
        engine: &str,
        _: &Path,
        _: &str,
        _: Option<&str>,
    ) -> Result<Box<dyn Engine>, String> {
        if self.fail {
            return Err("reviewer offline".into());
        }
        assert!(engine == "codex" || engine == "other");
        let actor = ScriptedEngine::new(vec![
            EngineStep::UseTool {
                id: "write-attempt".into(),
                name: "run_code".into(),
                input: serde_json::json!({"code":"open('forbidden.txt', 'w', newline='').write('no')"}),
            },
            EngineStep::Usage(vec![termorcharness::usage::TokenUsage {
                model: Some("claude-opus-5-5".into()),
                output: 10,
                ..Default::default()
            }]),
            EngineStep::Say {
                text: r#"{"status":"ready","summary":"checked read-only"}"#.into(),
            },
        ]);
        Ok(Box::new(Other {
            actor,
            choices: Arc::clone(&self.choices),
        }))
    }
}

#[test]
fn another_reviewer_gets_its_model_read_only_kernel_and_shared_budget() {
    if python().is_none() {
        return;
    }
    let dir = tempdir();
    let repo = repo(dir.path());
    let h = harness(
        dir.path(),
        Arc::new(StaticApprover(Decision::Allow)),
        Arc::new(Collect::default()),
    );
    let mut task = h.create_task(&repo, "other-review", "HEAD").unwrap();
    enable(&h, &mut task);
    let choices = Arc::default();
    task.set_agents(Arc::new(Source {
        choices: Arc::clone(&choices),
        fail: false,
    }));
    h.configure_review(
        &task,
        &ReviewConfig {
            trigger: ReviewTrigger::Always,
            reviewer: Reviewer::Engine {
                engine: "other".into(),
                model: Some("claude-opus-5-5".into()),
                effort: Some("medium".into()),
            },
            ..Default::default()
        },
    )
    .unwrap();
    let mut actor = Runtime::new("parent reviewer must not run", &[]);
    assert_eq!(
        h.run_turn(&mut task, "Complete", &mut actor)
            .unwrap()
            .completion,
        Some(CompletionStatus::Verified)
    );
    assert_eq!(choices.lock().unwrap()[0].effort.as_deref(), Some("medium"));
    assert!(!task.worktree.path.join("forbidden.txt").exists());
    let events = h.journal().task_events(&task.id).unwrap();
    assert!(events
        .iter()
        .any(|e| e.kind == "runtime.auxiliary_result" && e.payload["output"]["status"] != "ok"));
    assert!(events
        .iter()
        .any(|e| e.kind == "budget.usage" && e.payload["added"]["tokens"] == 10));
    h.close_task(task).unwrap();
}

#[test]
fn codex_review_uses_the_declared_agent_and_an_offline_reviewer_never_falls_back() {
    if python().is_none() {
        return;
    }
    let dir = tempdir();
    let repo = repo(dir.path());
    let h = harness(
        dir.path(),
        Arc::new(StaticApprover(Decision::Allow)),
        Arc::new(Collect::default()),
    );
    let mut task = h.create_task(&repo, "declared-review", "HEAD").unwrap();
    enable(&h, &mut task);
    task.set_agents(Arc::new(Source {
        choices: Arc::default(),
        fail: false,
    }));
    h.load_agents(&mut task).unwrap();
    h.configure_review(
        &task,
        &ReviewConfig {
            trigger: ReviewTrigger::Always,
            reviewer: Reviewer::Agent {
                name: "codex-review".into(),
            },
            ..Default::default()
        },
    )
    .unwrap();
    let mut actor = Runtime::new(r#"{"status":"ready","summary":"parent"}"#, &[]);
    h.run_turn(&mut task, "Review", &mut actor).unwrap();
    let events = h.journal().task_events(&task.id).unwrap();
    assert!(events.iter().any(|e| e.kind == "runtime.auxiliary_started"
        && e.payload["reviewer"]["name"] == "codex-review"));
    task.set_agents(Arc::new(Source {
        choices: Arc::default(),
        fail: true,
    }));
    assert!(h
        .run_turn(&mut task, "Review again", &mut actor)
        .unwrap_err()
        .to_string()
        .contains("reviewer offline"));
    h.close_task(task).unwrap();
}

#[test]
fn the_review_runs_on_a_failed_check_by_default() {
    assert_eq!(ReviewConfig::default().trigger, ReviewTrigger::OnFailure);
    let config: ReviewConfig = serde_json::from_str("{}").unwrap();
    assert_eq!(config.trigger, ReviewTrigger::OnFailure);
    // The bench sends the trigger alone: the reviewer gets the default 24 cells, not the former 8.
    let config: ReviewConfig = serde_json::from_str(r#"{"trigger":"always"}"#).unwrap();
    assert_eq!(config.max_cells, 24);
}

#[test]
fn review_configuration_rejects_unknown_fields_and_unsafe_limits() {
    assert!(serde_json::from_str::<ReviewConfig>(r#"{"command":"arbitrary"}"#).is_err());
    assert!(ReviewConfig {
        max_corrections: 3,
        ..Default::default()
    }
    .validate()
    .is_err());
    assert!(ReviewConfig {
        max_cells: 33,
        ..Default::default()
    }
    .validate()
    .is_err());
    assert!(ReviewConfig {
        reviewer: Reviewer::Agent {
            name: String::new()
        },
        ..Default::default()
    }
    .validate()
    .is_err());
}
