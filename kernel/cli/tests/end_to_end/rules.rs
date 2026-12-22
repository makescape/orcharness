//! The project rules: read once by orcharness, each engine with the files it reads natively,
//! journaled with their digests, and given again when they change.
use crate::support::{git, python, repo, tempdir, Collect};
use orcharness_kernel::engine::{Engine, EngineError, EngineStep, ScriptedEngine, ToolResult};
use orcharness_kernel::harness::{Audience, NativeUserRules, RulesFor};
use orcharness_kernel::permissions::{Confinement, Decision, PermissionMode, StaticApprover};
use orcharness_kernel::{Harness, HarnessConfig};
use serde_json::json;
use std::path::Path;
use std::sync::{Arc, Mutex};

/// Keeps the consigne of each turn as the engine got it, and answers nothing.
/// `native`: it reads the project's files itself, as a native engine of the bench.
#[derive(Default)]
struct Heard(Vec<String>, bool);

impl Engine for Heard {
    fn name(&self) -> &str {
        "heard"
    }

    fn takes_rules(&self) -> bool {
        !self.1
    }

    fn start_turn(&mut self, consigne: &str) -> Result<(), EngineError> {
        self.0.push(consigne.to_owned());
        Ok(())
    }

    fn next(&mut self, _: Option<ToolResult>) -> Result<EngineStep, EngineError> {
        Ok(EngineStep::Done)
    }
}

/// Sub-agents of both engines: what each got for its instructions.
#[derive(Default)]
struct Agents(Mutex<Vec<(String, Option<String>)>>);

impl orcharness_kernel::harness::AgentSource for Agents {
    fn connect(
        &self,
        engine: &str,
        _worktree: &Path,
        _notes: &str,
        rules: Option<&str>,
    ) -> Result<Box<dyn Engine>, String> {
        let mut heard = self.0.lock().unwrap();
        heard.push((engine.to_owned(), rules.map(str::to_owned)));
        Ok(Box::new(ScriptedEngine::new(Vec::new())))
    }

    fn home_engine(&self) -> &str {
        "codex"
    }
}

fn open(dir: &Path, user: &Path) -> Harness {
    let mut config = HarnessConfig::new(dir.join("data"));
    config.user_rules = Some(user.to_path_buf());
    let approver = Arc::new(StaticApprover(Decision::Allow));
    Harness::open(config, approver, Arc::new(Collect::default())).unwrap()
}

#[test]
fn every_engine_gets_the_same_rules_and_hears_of_a_change_at_the_next_message() {
    if python().is_none() || orcharness_kernel::sandbox::backend().is_none() {
        return;
    }
    let dir = tempdir();
    let repo = repo(dir.path());
    std::fs::write(repo.join("AGENTS.md"), "Use tabs. See @docs/style.md\n").unwrap();
    std::fs::create_dir_all(repo.join("docs")).unwrap();
    std::fs::write(repo.join("docs/style.md"), "Short names.\n").unwrap();
    std::fs::create_dir_all(repo.join("app")).unwrap();
    std::fs::write(repo.join("app/CLAUDE.md"), "App rule.\n").unwrap();
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-q", "-m", "rules"]);
    let user = dir.path().join("config/orcharness/AGENTS.md");
    std::fs::create_dir_all(user.parent().unwrap()).unwrap();
    std::fs::write(&user, "Answer in French.\n").unwrap();

    let harness = open(dir.path(), &user);
    // Opened on `app`: the root's rules, then those of the folder of the session.
    let mut task = harness
        .create_task_with(
            &repo.join("app"),
            "rules-1",
            "HEAD",
            PermissionMode::Auto,
            None,
        )
        .unwrap();
    let files: Vec<&str> = task.rules().files.iter().map(|f| f.path.as_str()).collect();
    assert_eq!(&files[1..], ["AGENTS.md", "docs/style.md", "app/CLAUDE.md"]);
    let block = task
        .rules()
        .block(orcharness_kernel::harness::RulesFor::Codex)
        .unwrap()
        .to_owned();
    for rule in [
        "Answer in French.",
        "Use tabs.",
        "Short names.",
        "App rule.",
    ] {
        assert!(block.contains(rule), "{rule}: {block}");
    }
    let events = harness.journal().task_events("rules-1").unwrap();
    let created = &events
        .iter()
        .find(|e| e.kind == "task.created")
        .unwrap()
        .payload;
    assert_eq!(created["rules"]["dir"], "app");
    assert_eq!(created["rules"]["files"][1]["path"], "AGENTS.md");
    assert_eq!(
        created["rules"]["files"][1]["sha256"]
            .as_str()
            .unwrap()
            .len(),
        64
    );
    assert_eq!(created["rules"]["files"][0]["origin"], "user");
    assert_eq!(created["rules"]["truncated"], false);

    // A Codex and a Claude sub-agent get the very block of the task.
    let agents = Arc::new(Agents::default());
    task.set_agents(agents.clone());
    let delegate = json!({ "agents": [
        { "engine": "codex", "title": "A", "prompt": "Relis" },
        { "engine": "claude", "title": "B", "prompt": "Relis" },
    ] });
    let mut engine = ScriptedEngine::new(vec![EngineStep::UseTool {
        id: "d1".into(),
        name: "delegate".into(),
        input: delegate,
    }]);
    harness.run_turn(&mut task, "Un", &mut engine).unwrap();
    let mut heard = agents.0.lock().unwrap().clone();
    heard.sort();
    // After their read-only kernel (DEV-ESC-101) and what its Python is (DEV-ESC-83), as
    // the task's engine reads them.
    let python = harness.kernel_python().unwrap().note().unwrap();
    let kernel = PermissionMode::Plan.kernel_note(
        Confinement::Sandbox,
        task.kernel_config().home.is_some(),
        task.reach(),
    );
    let visibility = if cfg!(target_os = "linux") {
        let parent = task
            .project_context(orcharness_kernel::harness::RulesFor::Codex)
            .unwrap();
        let note = parent
            .split("\n\n")
            .find(|p| p.starts_with("The Linux sandbox may hide other Orcharness worktrees"))
            .unwrap();
        assert!(note.contains("do not prune"));
        format!("{note}\n\n")
    } else {
        String::new()
    };
    let context = format!("{kernel}\n\n{visibility}{python}\n\n{block}");
    assert_eq!(
        heard,
        [
            ("claude".to_owned(), Some(context.clone())),
            ("codex".to_owned(), Some(context)),
        ]
    );

    // Unchanged: nothing ahead of the message. Changed in the worktree: the new
    // rules come with the next message only, and the journal says so before it.
    let mut engine = Heard::default();
    harness.run_turn(&mut task, "Deux", &mut engine).unwrap();
    std::fs::write(task.worktree.path.join("AGENTS.md"), "Use spaces.\n").unwrap();
    harness.run_turn(&mut task, "Trois", &mut engine).unwrap();
    harness.run_turn(&mut task, "Quatre", &mut engine).unwrap();
    assert_eq!(engine.0[0], "Deux");
    assert!(engine.0[1].starts_with("Operator note: The project rules changed"));
    assert!(engine.0[1].contains("Use spaces.") && !engine.0[1].contains("Use tabs."));
    assert!(engine.0[1].ends_with("\n\nTrois"));
    assert_eq!(engine.0[2], "Quatre");
    let events = harness.journal().task_events("rules-1").unwrap();
    let kinds: Vec<&str> = events.iter().map(|e| e.kind.as_str()).collect();
    let changed = kinds
        .iter()
        .position(|k| *k == "task.rules_changed")
        .unwrap();
    assert_eq!(
        kinds.iter().filter(|k| **k == "task.rules_changed").count(),
        1
    );
    let third = events
        .iter()
        .position(|e| e.kind == "turn.started" && e.turn == Some(3))
        .unwrap();
    assert!(changed < third);
    assert_eq!(
        events[changed].payload["files"][1]["path"], "AGENTS.md",
        "docs/style.md is no longer included"
    );
    assert_eq!(
        events[changed].payload["files"].as_array().unwrap().len(),
        3
    );

    // A native engine is not told: its prompt stays as shipped. The journal still says it.
    std::fs::write(task.worktree.path.join("AGENTS.md"), "Use both.\n").unwrap();
    let mut native = Heard(Vec::new(), true);
    harness.run_turn(&mut task, "Cinq", &mut native).unwrap();
    assert_eq!(native.0, ["Cinq"]);

    // Reopened: read again; only a change is journaled, and the engine starts over with them.
    harness.close_task(task).unwrap();
    let task = harness.reopen_task("rules-1").unwrap().task;
    harness.close_task(task).unwrap();
    std::fs::write(&user, "Answer in English.\n").unwrap();
    let task = harness.reopen_task("rules-1").unwrap().task;
    assert!(task
        .rules()
        .block(orcharness_kernel::harness::RulesFor::Codex)
        .unwrap()
        .contains("Answer in English."));
    let events = harness.journal().task_events("rules-1").unwrap();
    let changes = events
        .iter()
        .filter(|e| e.kind == "task.rules_changed")
        .count();
    assert_eq!(changes, 3);
    harness.close_task(task).unwrap();

    // The user's file unreadable: the task stops there, before anything is made.
    std::fs::remove_file(&user).unwrap();
    std::fs::create_dir_all(&user).unwrap();
    let refused = harness.create_task_with(&repo, "rules-2", "HEAD", PermissionMode::Auto, None);
    assert!(refused.is_err());
    assert!(!dir.path().join("data/worktrees/rules-2").exists());
}

#[test]
fn each_engine_gets_the_user_file_its_agent_reads_natively() {
    let dir = tempdir();
    let repo = repo(dir.path());
    let home = dir.path().join("home");
    for (path, text) in [
        (".claude/CLAUDE.md", "Claude user rule."),
        (".codex/AGENTS.override.md", "Codex override."),
        (".codex/AGENTS.md", "Codex rule, overridden."),
    ] {
        std::fs::create_dir_all(home.join(path).parent().unwrap()).unwrap();
        std::fs::write(home.join(path), text).unwrap();
    }
    let mut config = HarnessConfig::new(dir.path().join("data"));
    config.native_user_rules = vec![
        NativeUserRules {
            audience: Audience::Claude,
            candidates: vec![home.join(".claude/CLAUDE.md")],
        },
        NativeUserRules {
            audience: Audience::Codex,
            candidates: vec![
                home.join(".codex/AGENTS.override.md"),
                home.join(".codex/AGENTS.md"),
            ],
        },
    ];
    let approver = Arc::new(StaticApprover(Decision::Allow));
    let harness = Harness::open(config, approver, Arc::new(Collect::default())).unwrap();
    let task = harness.create_task(&repo, "natives", "HEAD").unwrap();
    let block = |engine| task.rules().block(engine).unwrap_or_default().to_owned();
    let (claude, codex) = (block(RulesFor::Claude), block(RulesFor::Codex));
    assert!(claude.contains("Claude user rule.") && !claude.contains("Codex"));
    assert!(codex.contains("Codex override.") && !codex.contains("overridden"));
    assert!(!codex.contains("Claude user rule."));
    assert_eq!(task.rules().block(RulesFor::Other), None);
    harness.close_task(task).unwrap();
}
