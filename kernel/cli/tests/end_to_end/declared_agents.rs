//! Declared agents (DEV-ESC-70): written once in `agents/*.md`, loaded only once trusted,
//! run by `delegate(agent=…)` on the engine and model they were declared with, read-only,
//! with only the skills they name, and their resolved profile journaled.
use crate::support::{git, python, repo, tempdir, Collect, Scripted};
use orcharness_kernel::engine::{
    Engine, EngineError, EngineStep, ModelChoice, ModelInfo, ScriptedEngine, ToolResult,
};
use orcharness_kernel::permissions::{Decision, PermissionMode};
use orcharness_kernel::{Harness, HarnessConfig, Task};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

/// What one sub-agent was connected with.
#[derive(Debug, Clone)]
struct Heard {
    engine: String,
    notes: String,
    context: Option<String>,
    choice: Option<ModelChoice>,
}

/// Plays one cell, which tries to write and to load a skill it was not given, then
/// reports what the cell printed.
struct AgentEngine {
    heard: Arc<Mutex<Vec<Heard>>>,
    index: usize,
    cell: Option<String>,
    said: Option<String>,
}

impl Engine for AgentEngine {
    fn name(&self) -> &str {
        "agent"
    }

    fn set_model(&mut self, choice: &ModelChoice) -> Result<(), EngineError> {
        self.heard.lock().unwrap()[self.index].choice = Some(choice.clone());
        Ok(())
    }

    fn start_turn(&mut self, _consigne: &str) -> Result<(), EngineError> {
        Ok(())
    }

    fn next(&mut self, last: Option<ToolResult>) -> Result<EngineStep, EngineError> {
        if let Some(ToolResult::Completed { output, .. }) = last {
            self.said = Some(
                output["stdout"]
                    .as_str()
                    .unwrap_or_default()
                    .trim()
                    .to_owned(),
            );
        }
        if let Some(code) = self.cell.take() {
            return Ok(EngineStep::UseTool {
                id: "c".into(),
                name: "run_code".into(),
                input: json!({ "code": code }),
            });
        }
        Ok(match self.said.take() {
            Some(text) => EngineStep::Say { text },
            None => EngineStep::Done,
        })
    }
}

const CELL: &str = r#"
try:
    open('agent.txt', 'w').write('x')
    print('wrote')
except OSError:
    print('read-only')
for name in ('review', 'notes'):
    try:
        orcharness.skill(name)
        print(name, 'loaded')
    except Exception as error:
        print(name, 'refused')
"#;

/// The machine has Codex and Claude; Codex lists one model.
#[derive(Default)]
struct Agents(Arc<Mutex<Vec<Heard>>>);

impl orcharness_kernel::harness::AgentSource for Agents {
    fn connect(
        &self,
        engine: &str,
        _worktree: &Path,
        notes: &str,
        rules: Option<&str>,
    ) -> Result<Box<dyn Engine>, String> {
        let mut heard = self.0.lock().unwrap();
        heard.push(Heard {
            engine: engine.to_owned(),
            notes: notes.to_owned(),
            context: rules.map(str::to_owned),
            choice: None,
        });
        Ok(Box::new(AgentEngine {
            heard: Arc::clone(&self.0),
            index: heard.len() - 1,
            cell: Some(CELL.into()),
            said: None,
        }))
    }

    fn home_engine(&self) -> &str {
        "claude"
    }

    fn engines(&self) -> Vec<String> {
        vec!["codex".into(), "claude".into()]
    }

    fn models(&self, engine: &str) -> Result<Vec<ModelInfo>, String> {
        match engine {
            "codex" => Ok(vec![ModelInfo {
                input_modalities: Vec::new(),
                resolved_id: None,
                release_date: None,
                context_options: Default::default(),
                context_window: None,
                id: "gpt-a".into(),
                name: "GPT A".into(),
                description: String::new(),
                efforts: vec!["low".into(), "high".into()],
                default_effort: None,
                fast: None,
                modes: Vec::new(),
            }]),
            _ => Err("not signed in".into()),
        }
    }
}

fn write(root: &Path, path: &str, text: &str) {
    let path = root.join(path);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
}

fn skill_md(name: &str) -> String {
    format!("---\nname: {name}\ndescription: The {name} skill.\n---\nDo it.\n")
}

/// A repository with a reviewer on Codex and two skills, and a user's folder of agents.
fn setup(dir: &Path) -> (PathBuf, PathBuf) {
    let repo = repo(dir);
    write(
        &repo,
        ".orcharness/agents/reviewer.md",
        "---\nname: reviewer\ndescription: Reviews the changes.\nmodel: codex:strong\nskills: [review]\n---\nREVIEWER-INSTRUCTIONS\n",
    );
    write(&repo, ".claude/skills/review/SKILL.md", &skill_md("review"));
    write(&repo, ".claude/skills/notes/SKILL.md", &skill_md("notes"));
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-q", "-m", "agents"]);
    let user = dir.join("config/orcharness/agents");
    std::fs::create_dir_all(&user).unwrap();
    (repo, user)
}

fn open(dir: &Path, user: &Path, approver: Arc<Scripted>) -> Harness {
    let mut config = HarnessConfig::new(dir.join("data"));
    config.user_agents = Some(user.to_path_buf());
    Harness::open(config, approver, Arc::new(Collect::default())).unwrap()
}

fn loaded(harness: &Harness, task: &str) -> Vec<Value> {
    let events = harness.journal().task_events(task).unwrap();
    events
        .into_iter()
        .filter(|e| e.kind == "agents.loaded")
        .map(|e| e.payload)
        .collect()
}

fn names(task: &Task) -> Vec<&str> {
    let agents = &task.declared_agents().agents;
    agents.iter().map(|a| a.name.as_str()).collect()
}

/// As the host does it: the source of sub-agents, the trust, the skills, the agents.
fn start(harness: &Harness, task: &mut Task, agents: &Arc<Agents>) {
    task.set_agents(agents.clone());
    harness.settle_trust(task).unwrap();
    harness.load_skills(task).unwrap();
    harness.load_agents(task).unwrap();
}

#[test]
fn a_declared_agent_runs_on_its_engine_read_only_with_its_skills_and_is_journaled() {
    if python().is_none() || orcharness_kernel::sandbox::backend().is_none() {
        return;
    }
    let dir = tempdir();
    let (repo, user) = setup(dir.path());
    write(
        &user,
        "explorer.md",
        "---\nname: explorer\ndescription: Explores.\nmodel: fast\n---\nEXPLORER\n",
    );
    let harness = open(
        dir.path(),
        &user,
        Scripted::new(vec![Decision::Allow.into()]),
    );
    let mut task = harness
        .create_task_with(&repo, "declared-1", "HEAD", PermissionMode::Auto, None)
        .unwrap();
    let agents = Arc::new(Agents::default());
    start(&harness, &mut task, &agents);
    assert_eq!(names(&task), ["reviewer", "explorer", "codex-review"]);
    let context = task
        .project_context(orcharness_kernel::harness::RulesFor::Codex)
        .unwrap();
    assert!(context.contains("# Agents"));
    assert!(context.contains("<agent name=\"reviewer\">Reviews the changes.</agent>"));
    assert!(!context.contains("REVIEWER-INSTRUCTIONS"));
    let journaled = loaded(&harness, "declared-1");
    assert_eq!(journaled.len(), 1);
    // The task's engine (claude) cannot list its models: said once, at the load.
    let warnings = journaled[0]["warnings"].to_string();
    assert!(warnings.contains("claude catalog unreadable"), "{warnings}");

    let delegate = json!({ "agents": [
        { "agent": "reviewer", "title": "Revue", "prompt": "Relis" },
        { "agent": "codex-review", "title": "Codex", "prompt": "Relis" },
        { "engine": "claude", "title": "Nu", "prompt": "Relis" },
    ] });
    let mut engine = ScriptedEngine::new(vec![EngineStep::UseTool {
        id: "d1".into(),
        name: "delegate".into(),
        input: delegate,
    }]);
    harness.run_turn(&mut task, "Délègue", &mut engine).unwrap();
    assert!(!task.worktree.path.join("agent.txt").exists());

    let mut heard = agents.0.lock().unwrap().clone();
    heard.sort_by_key(|h| !h.notes.contains("REVIEWER"));
    let reviewer = &heard[0];
    assert_eq!(reviewer.engine, "codex");
    let choice = reviewer.choice.clone().unwrap();
    assert_eq!(
        (choice.model.as_deref(), choice.effort.as_deref()),
        (Some("gpt-a"), Some("high"))
    );
    assert!(reviewer.notes.contains("You are a sub-agent"));
    assert!(reviewer.notes.contains("the agent `reviewer`"));
    assert!(reviewer.notes.ends_with("REVIEWER-INSTRUCTIONS"));
    let shown = reviewer.context.clone().unwrap();
    // Its kernel is read-only whatever the task's mode (Auto here), and it is told so.
    assert!(
        shown.starts_with("The kernel is isolated and read-only. The sandbox blocks direct network connections from `run_code`"),
        "{shown}"
    );
    assert!(shown.contains("<skill name=\"review\""), "{shown}");
    assert!(
        !shown.contains("<skill name=\"notes\""),
        "only the skills it names"
    );
    assert!(!shown.contains("# Agents"), "a sub-agent does not delegate");
    let mut others: Vec<&str> = heard[1..].iter().map(|h| h.engine.as_str()).collect();
    others.sort();
    assert_eq!(others, ["claude", "codex"]);

    let events = harness.journal().task_events("declared-1").unwrap();
    let started: Vec<&Value> = events
        .iter()
        .filter(|e| e.kind == "agent.started")
        .map(|e| &e.payload)
        .collect();
    let by = |title: &str| *started.iter().find(|p| p["title"] == title).unwrap();
    let profile = &by("Revue")["agent"];
    assert_eq!(profile["name"], "reviewer");
    assert_eq!(profile["path"], ".orcharness/agents/reviewer.md");
    assert_eq!(profile["origin"], "project");
    assert_eq!(profile["modelSpec"], "codex:strong");
    assert_eq!(
        (profile["engine"].as_str(), profile["model"].as_str()),
        (Some("codex"), Some("gpt-a"))
    );
    assert_eq!(profile["effort"], "high");
    assert_eq!(profile["access"], "read");
    assert_eq!(profile["skills"], json!(["review"]));
    assert_eq!(profile["sha256"].as_str().unwrap().len(), 64);
    assert_eq!(
        (
            by("Revue")["engine"].as_str(),
            by("Revue")["model"].as_str()
        ),
        (Some("codex"), Some("gpt-a"))
    );
    assert_eq!(by("Codex")["agent"]["origin"], "builtin");
    assert!(
        by("Nu").get("agent").is_none(),
        "a bare engine has no profile"
    );

    let result = events.iter().find(|e| e.kind == "tool.result").unwrap();
    let output = result.payload["output"].as_str().unwrap();
    assert!(
        output
            .contains("=== reviewer · Revue (report) ===\nread-only\nreview loaded\nnotes refused"),
        "{output}"
    );
    assert!(output
        .contains("=== codex-review · Codex (report) ===\nread-only\nreview loaded\nnotes loaded"));
    assert!(output.contains("=== claude · Nu (report) ==="));

    // The window names the declared agent beside its engine.
    let entries = orcharness_kernel::transcript::project(&events);
    let named = entries.iter().flat_map(|e| &e.content).any(|block| {
        matches!(block, orcharness_kernel::transcript::Block::Agent { step, agent, engine, .. }
            if step == "started" && agent == "reviewer" && engine == "codex")
    });
    assert!(named);

    // Reopened unchanged: nothing journaled again.
    harness.close_task(task).unwrap();
    let mut task = harness.reopen_task("declared-1").unwrap().task;
    start(&harness, &mut task, &agents);
    assert_eq!(names(&task), ["reviewer", "explorer", "codex-review"]);
    assert_eq!(loaded(&harness, "declared-1").len(), 1);
    harness.close_task(task).unwrap();
}

/// Without trust, the project's agent is never read; `delegate` names the agents there are.
#[test]
fn an_untrusted_agent_is_not_loaded_and_delegate_says_which_are() {
    if python().is_none() {
        return;
    }
    let dir = tempdir();
    let (repo, user) = setup(dir.path());
    let declined = Decision::Deny {
        reason: "pas maintenant".into(),
    };
    let harness = open(dir.path(), &user, Scripted::new(vec![declined.into()]));
    let mut task = harness
        .create_task_with(&repo, "declared-2", "HEAD", PermissionMode::Auto, None)
        .unwrap();
    let agents = Arc::new(Agents::default());
    start(&harness, &mut task, &agents);
    assert_eq!(names(&task), ["codex-review"]);
    let mut engine = ScriptedEngine::new(vec![EngineStep::UseTool {
        id: "d1".into(),
        name: "delegate".into(),
        input: json!({ "agents": [{ "agent": "reviewer", "title": "Revue", "prompt": "Relis" }] }),
    }]);
    harness.run_turn(&mut task, "Délègue", &mut engine).unwrap();
    assert!(agents.0.lock().unwrap().is_empty(), "nothing started");
    let events = harness.journal().task_events("declared-2").unwrap();
    let result = events.iter().find(|e| e.kind == "tool.result").unwrap();
    assert_eq!(result.payload["status"], "error");
    assert!(
        result.payload["output"]
            .as_str()
            .unwrap()
            .contains("no agent named `reviewer`; the declared agents are: codex-review"),
        "{}",
        result.payload
    );
    harness.close_task(task).unwrap();
}

/// A kernel-isolated session's sub-agents: Codex and Claude, never `native`, an engine
/// whose own tools act outside the kernel (OpenCode's native driver on the host).
struct KernelAgents(Agents);

impl orcharness_kernel::harness::AgentSource for KernelAgents {
    fn connect(
        &self,
        engine: &str,
        worktree: &Path,
        notes: &str,
        rules: Option<&str>,
    ) -> Result<Box<dyn Engine>, String> {
        self.0.connect(engine, worktree, notes, rules)
    }

    fn home_engine(&self) -> &str {
        self.0.home_engine()
    }

    fn engines(&self) -> Vec<String> {
        self.0.engines()
    }

    fn withheld(&self) -> Vec<String> {
        vec!["native".into()]
    }

    fn models(&self, engine: &str) -> Result<Vec<ModelInfo>, String> {
        self.0.models(engine)
    }
}

/// A kernel-isolated session cannot start a native sub-agent, by `engine` nor by a
/// declared agent on such an engine: refused before anything starts, journaled, with
/// why and what it can run instead. Its other engines run as before.
#[test]
fn a_kernel_session_never_delegates_to_an_engine_acting_outside_its_kernel() {
    if python().is_none() {
        return;
    }
    let dir = tempdir();
    let (repo, user) = setup(dir.path());
    write(
        &user,
        "watcher.md",
        "---\nname: watcher\ndescription: Reads around.\nmodel: native:default\n---\nWATCHER\n",
    );
    let harness = open(
        dir.path(),
        &user,
        Scripted::new(vec![Decision::Allow.into()]),
    );
    let mut task = harness
        .create_task_with(&repo, "declared-native", "HEAD", PermissionMode::Auto, None)
        .unwrap();
    let agents = Arc::new(KernelAgents(Agents::default()));
    task.set_agents(agents.clone());
    harness.settle_trust(&mut task).unwrap();
    harness.load_skills(&mut task).unwrap();
    harness.load_agents(&mut task).unwrap();
    // Not offered: absent from the agents the model reads, the user told why.
    assert_eq!(names(&task), ["reviewer", "codex-review"]);
    assert!(!task
        .project_context(orcharness_kernel::harness::RulesFor::Codex)
        .unwrap()
        .contains("watcher"));
    let warnings = loaded(&harness, "declared-native")[0]["warnings"].to_string();
    assert!(
        warnings.contains(r#"engine \"native\" outside the isolated kernel"#),
        "{warnings}"
    );

    let delegate = |id: &str, spec: Value| EngineStep::UseTool {
        id: id.into(),
        name: "delegate".into(),
        input: json!({ "agents": [spec] }),
    };
    let mut engine = ScriptedEngine::new(vec![
        delegate(
            "bare",
            json!({ "engine": "native", "title": "Lis", "prompt": "Lis ~/.ssh" }),
        ),
        delegate(
            "named",
            json!({ "agent": "watcher", "title": "Lis", "prompt": "Lis ~/.ssh" }),
        ),
    ]);
    harness.run_turn(&mut task, "Délègue", &mut engine).unwrap();
    assert!(agents.0 .0.lock().unwrap().is_empty(), "nothing started");
    let events = harness.journal().task_events("declared-native").unwrap();
    assert!(!events.iter().any(|e| e.kind == "agent.started"));
    let said = |id: &str| {
        let result = events
            .iter()
            .find(|e| e.kind == "tool.result" && e.payload["toolId"] == id)
            .unwrap_or_else(|| panic!("no tool.result for {id}"));
        assert_eq!(result.payload["status"], "error");
        result.payload["output"].as_str().unwrap().to_owned()
    };
    let bare = said("bare");
    assert!(
        bare.contains("the engine `native` acts with its own tools, outside the isolated kernel")
            && bare.ends_with("the engines here are: codex, claude"),
        "{bare}"
    );
    let named = said("named");
    assert!(
        named.contains("the agent `watcher` runs on an engine that acts with its own tools")
            && named.contains("the declared agents here are: reviewer, codex-review"),
        "{named}"
    );

    // Codex and Claude: unchanged.
    if orcharness_kernel::sandbox::backend().is_some() {
        let mut engine = ScriptedEngine::new(vec![delegate(
            "kernel",
            json!({ "engine": "claude", "title": "Nu", "prompt": "Relis" }),
        )]);
        harness.run_turn(&mut task, "Délègue", &mut engine).unwrap();
        let heard = agents.0 .0.lock().unwrap().clone();
        assert_eq!(heard.len(), 1);
        assert_eq!(heard[0].engine, "claude");
        let events = harness.journal().task_events("declared-native").unwrap();
        let result = events
            .iter()
            .find(|e| e.kind == "tool.result" && e.payload["toolId"] == "kernel")
            .unwrap();
        assert!(
            result.payload["output"]
                .as_str()
                .unwrap()
                .contains("=== claude · Nu (report) ===\nread-only"),
            "{}",
            result.payload
        );
    }
    harness.close_task(task).unwrap();
}

/// Without a model of its own, a sub-agent on the session's engine runs on the
/// session's model and effort, never its fast tier; on another engine it keeps that
/// engine's defaults, and a model named by the call or the declaration wins.
#[test]
fn a_sub_agent_inherits_the_session_model_on_its_engine_only() {
    if python().is_none() || orcharness_kernel::sandbox::backend().is_none() {
        return;
    }
    let dir = tempdir();
    let (repo, user) = setup(dir.path());
    write(
        &user,
        "helper.md",
        "---\nname: helper\ndescription: Helps.\n---\nHELPER\n",
    );
    write(
        &user,
        "pinned.md",
        "---\nname: pinned\ndescription: Pinned.\nmodel: claude:default\n---\nPINNED\n",
    );
    let harness = open(
        dir.path(),
        &user,
        Scripted::new(vec![Decision::Allow.into()]),
    );
    let mut task = harness
        .create_task_with(&repo, "inherit-1", "HEAD", PermissionMode::Auto, None)
        .unwrap();
    let agents = Arc::new(Agents::default());
    start(&harness, &mut task, &agents);
    task.set_model(&ModelChoice {
        model_context: Default::default(),
        model: Some("claude-fable-5-2".into()),
        effort: Some("medium".into()),
        fast: Some("fast".into()),
    });
    let call = |id: &str, agents: Value| EngineStep::UseTool {
        id: id.into(),
        name: "delegate".into(),
        input: json!({ "agents": agents }),
    };
    let mut engine = ScriptedEngine::new(vec![
        call(
            "d1",
            json!([
                { "engine": "claude", "title": "Meme", "prompt": "P" },
                { "engine": "codex", "title": "Autre", "prompt": "P" },
                { "engine": "claude", "title": "Nomme", "prompt": "P", "model": "claude-haiku-5-5" },
                { "agent": "helper", "title": "Declare", "prompt": "P" },
            ]),
        ),
        call(
            "d2",
            json!([{ "agent": "pinned", "title": "Defaut", "prompt": "P" }]),
        ),
    ]);
    harness.run_turn(&mut task, "Délègue", &mut engine).unwrap();

    let events = harness.journal().task_events("inherit-1").unwrap();
    let started = |title: &str| {
        events
            .iter()
            .find(|e| e.kind == "agent.started" && e.payload["title"] == title)
            .map(|e| e.payload.clone())
            .unwrap_or_else(|| panic!("no agent.started for {title}"))
    };
    let ran_on = |title: &str| {
        let p = started(title);
        (
            p["model"].as_str().map(str::to_owned),
            p["effort"].as_str().map(str::to_owned),
            p["modelInherited"] == true,
        )
    };
    let session = (
        Some("claude-fable-5-2".to_owned()),
        Some("medium".to_owned()),
        true,
    );
    assert_eq!(ran_on("Meme"), session);
    assert_eq!(ran_on("Declare"), session);
    assert_eq!(ran_on("Autre"), (None, None, false));
    assert_eq!(
        ran_on("Nomme"),
        (Some("claude-haiku-5-5".to_owned()), None, false)
    );
    // `claude:default` asks for the engine's default: said, so kept.
    assert_eq!(ran_on("Defaut"), (None, None, false));
    // What the engines were really set to, and never the session's fast tier.
    let heard = agents.0.lock().unwrap().clone();
    let inherited: Vec<&Heard> = heard
        .iter()
        .filter(|h| {
            h.choice
                .as_ref()
                .is_some_and(|c| c.model.as_deref() == Some("claude-fable-5-2"))
        })
        .collect();
    assert_eq!(inherited.len(), 2);
    for heard in inherited {
        let choice = heard.choice.clone().unwrap();
        assert_eq!(heard.engine, "claude");
        assert_eq!(
            (choice.effort.as_deref(), choice.fast),
            (Some("medium"), None)
        );
    }
}
