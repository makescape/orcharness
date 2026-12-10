use super::*;
use orcharness_kernel::engine::ModelChoice;
use orcharness_kernel::harness::{AgentSource, ReviewConfig, ReviewTrigger, Reviewer};
use orcharness_kernel::permissions::PermissionMode;
use std::path::Path;

fn enable(h: &orcharness_kernel::Harness, task: &mut orcharness_kernel::Task) {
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
            EngineStep::Usage(vec![orcharness_kernel::usage::TokenUsage {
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

/// A reviewer whose engine plays one cell, then says it is ready.
struct CellReviewer(String);
impl AgentSource for CellReviewer {
    fn home_engine(&self) -> &str {
        "runtime-test"
    }
    fn engines(&self) -> Vec<String> {
        vec!["codex".into()]
    }
    fn connect(
        &self,
        _: &str,
        _: &Path,
        _: &str,
        _: Option<&str>,
    ) -> Result<Box<dyn Engine>, String> {
        let actor = ScriptedEngine::new(vec![
            EngineStep::UseTool {
                id: "skills".into(),
                name: "run_code".into(),
                input: serde_json::json!({ "code": self.0 }),
            },
            EngineStep::Say {
                text: r#"{"status":"ready","summary":"checked"}"#.into(),
            },
        ]);
        Ok(Box::new(Other {
            actor,
            choices: Arc::default(),
        }))
    }
}

/// A declared reviewer that lists its skills loads those only in its kernel, as its
/// instructions list them: `notes` is refused.
#[test]
fn a_declared_reviewer_loads_only_the_skills_it_lists() {
    if python().is_none() {
        return;
    }
    let dir = tempdir();
    let repo = repo(dir.path());
    let write = |path: &str, text: &str| {
        let path = repo.join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    };
    write(
        ".orcharness/agents/reviewer.md",
        "---\nname: reviewer\ndescription: Reviews.\nmodel: codex:strong\nskills: [review]\n---\nREVIEW\n",
    );
    for name in ["review", "notes"] {
        write(
            &format!(".claude/skills/{name}/SKILL.md"),
            &format!("---\nname: {name}\ndescription: The {name} skill.\n---\nDo it.\n"),
        );
    }
    for args in [
        &["add", "."][..],
        &[
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@t",
            "commit",
            "-q",
            "-m",
            "r",
        ],
    ] {
        assert!(std::process::Command::new("git")
            .arg("-C")
            .arg(&repo)
            .args(args)
            .status()
            .unwrap()
            .success());
    }
    let h = harness(
        dir.path(),
        Arc::new(StaticApprover(Decision::Allow)),
        Arc::new(Collect::default()),
    );
    let mut task = h.create_task(&repo, "listed-review", "HEAD").unwrap();
    enable(&h, &mut task);
    let cell =
        "for name in ['review', 'notes']:\n    try:\n        orcharness.skill(name)\n        \
                print('loaded', name)\n    except Exception:\n        print('refused', name)\n";
    task.set_agents(Arc::new(CellReviewer(cell.into())));
    h.settle_trust(&mut task).unwrap();
    h.load_skills(&mut task).unwrap();
    h.load_agents(&mut task).unwrap();
    h.configure_review(
        &task,
        &ReviewConfig {
            trigger: ReviewTrigger::Always,
            reviewer: Reviewer::Agent {
                name: "reviewer".into(),
            },
            ..Default::default()
        },
    )
    .unwrap();
    let mut actor = Runtime::new(r#"{"status":"ready","summary":"parent"}"#, &[]);
    h.run_turn(&mut task, "Review", &mut actor).unwrap();
    let events = h.journal().task_events(&task.id).unwrap();
    let output: String = events
        .iter()
        .filter(|e| e.kind == "runtime.auxiliary_result")
        .map(|e| e.payload.to_string())
        .collect();
    assert!(output.contains("loaded review"), "{output}");
    assert!(
        output.contains("refused notes") && !output.contains("loaded notes"),
        "{output}"
    );
    h.close_task(task).unwrap();
}

/// A reviewer on Codex whose own user rules file does not read is refused with that
/// error, as `delegate` refuses such a sub-agent, rather than reviewing with another file.
#[test]
fn a_reviewer_whose_own_rules_file_does_not_read_is_refused_with_its_error() {
    if python().is_none() || orcharness_kernel::sandbox::testing::backend_or_skip().is_none() {
        return;
    }
    let dir = tempdir();
    let repo = repo(dir.path());
    let codex = dir.path().join("codex/AGENTS.md");
    std::fs::create_dir_all(&codex).unwrap();
    let mut config = orcharness_kernel::HarnessConfig::new(dir.path().join("data"));
    config.native_user_rules = vec![orcharness_kernel::harness::NativeUserRules {
        audience: orcharness_kernel::harness::Audience::Codex,
        candidates: vec![codex],
    }];
    let h = orcharness_kernel::Harness::open(
        config,
        Arc::new(StaticApprover(Decision::Allow)),
        Arc::new(Collect::default()),
    )
    .unwrap();
    let mut task = h.create_task(&repo, "rules-review", "HEAD").unwrap();
    enable(&h, &mut task);
    task.set_agents(Arc::new(CellReviewer("print(1)".into())));
    h.configure_review(
        &task,
        &ReviewConfig {
            trigger: ReviewTrigger::Always,
            reviewer: Reviewer::Engine {
                engine: "codex".into(),
                model: None,
                effort: None,
            },
            ..Default::default()
        },
    )
    .unwrap();
    let mut actor = Runtime::new(r#"{"status":"ready","summary":"parent"}"#, &[]);
    let error = h
        .run_turn(&mut task, "Review", &mut actor)
        .unwrap_err()
        .to_string();
    assert!(
        error.contains("reviewer") && error.contains("unreadable user rules"),
        "{error}"
    );
    let events = h.journal().task_events(&task.id).unwrap();
    assert!(!events.iter().any(|e| e.kind == "runtime.auxiliary_started"));
    h.close_task(task).unwrap();
}
