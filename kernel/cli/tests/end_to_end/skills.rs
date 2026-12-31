//! Skills (DEV-ESC-63): the user's, and the project's once trusted, listed the same
//! way for every engine, loaded in the kernel by `orcharness.skill`, their folders readable
//! by the kernel and never writable.
use crate::support::{git, python, repo, tempdir, Collect, Scripted};
use orcharness_kernel::engine::{Engine, EngineStep, ScriptedEngine};
use orcharness_kernel::permissions::{Confinement, Decision, PermissionMode};
use orcharness_kernel::{Harness, HarnessConfig, Task};
use serde_json::{json, Value};
use std::path::Path;
use std::sync::{Arc, Mutex};

/// Sub-agents of both engines: what each got with its instructions.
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

fn write(root: &Path, path: &str, text: &str) {
    let path = root.join(path);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
}

fn skill_md(name: &str, description: &str) -> String {
    format!(
        "---\nname: {name}\ndescription: {description}\n---\n# {name}\n\nRun scripts/hello.py.\n"
    )
}

/// A repository with a skill and a broken one, and a user's folder with one skill.
fn setup(dir: &Path) -> (std::path::PathBuf, std::path::PathBuf) {
    let repo = repo(dir);
    write(
        &repo,
        ".claude/skills/review/SKILL.md",
        &skill_md("review", "Reviews a diff."),
    );
    write(
        &repo,
        ".claude/skills/review/scripts/hello.py",
        "print('review-script-ok')\n",
    );
    write(
        &repo,
        ".agents/skills/broken/SKILL.md",
        "---\nname: broken\n---\nNo description.\n",
    );
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-q", "-m", "skills"]);
    let user = dir.join("config/orcharness/skills");
    write(&user, "notes/SKILL.md", &skill_md("notes", "Takes notes."));
    write(
        &user,
        "notes/scripts/hello.py",
        "print('notes-script-ok')\n",
    );
    (repo, user)
}

fn open(dir: &Path, user: &Path, approver: Arc<Scripted>) -> Harness {
    let mut config = HarnessConfig::new(dir.join("data"));
    config.user_skills = Some(user.to_path_buf());
    Harness::open(config, approver, Arc::new(Collect::default())).unwrap()
}

/// Runs `code` in one turn and returns what it printed.
fn printed(harness: &Harness, task: &mut Task, code: &str) -> String {
    let mut engine = ScriptedEngine::from_cells(&[code]);
    harness.run_turn(task, "Skill", &mut engine).unwrap();
    let events = harness.journal().task_events(&task.id).unwrap();
    let turn = task.turn();
    let mut out: String = events
        .iter()
        .filter(|e| e.kind == "kernel.output" && e.turn == Some(turn))
        .map(|e| e.payload["text"].as_str().unwrap_or("").to_owned())
        .collect();
    if let Some(result) = events.iter().rev().find(|e| e.kind == "kernel.result") {
        out += &result.payload["outcome"].to_string();
    }
    out
}

fn skills_loaded(harness: &Harness, task: &str) -> Vec<Value> {
    let events = harness.journal().task_events(task).unwrap();
    events
        .into_iter()
        .filter(|e| e.kind == "skills.loaded")
        .map(|e| e.payload)
        .collect()
}

/// What a cell tries on the folders of both skills, printed as JSON on its last line.
const ATTEMPTS: &str = r#"
import json, os, subprocess, sys
def attempt(action):
    try:
        action()
        return "written"
    except OSError:
        return "refused"
def run(path):
    done = subprocess.run([sys.executable, path], capture_output=True, text=True)
    return done.stdout.strip() or done.stderr.strip()
review, notes = orcharness.skill("review"), orcharness.skill("notes")
out = {
    "review files": review.files,
    "review read": "Run scripts/hello.py." in review.content,
    "review as text": review[:3] == "---" and "Run scripts/hello.py." in review and review["path"] == review.path,
    "notes read": open(os.path.join(notes.path, "SKILL.md")).read().startswith("---"),
    "review script": run(review.path + "/scripts/hello.py"),
    "notes script": run(os.path.join(notes.path, "scripts", "hello.py")),
    "review write": attempt(lambda: open(review.path + "/SKILL.md", "a").write("x")),
    "notes write": attempt(lambda: open(os.path.join(notes.path, "SKILL.md"), "a").write("x")),
    "notes new": attempt(lambda: open(os.path.join(notes.path, "new.txt"), "w").write("x")),
}
if os.name != "nt":
    out["review new"] = attempt(lambda: open(".claude/skills/review/new.txt", "w").write("x"))
    out["new skill"] = attempt(lambda: os.makedirs(".agents/skills/planted"))
try:
    orcharness.write_file(".claude/skills/review/SKILL.md", "changed")
    out["host write"] = "written"
except Exception as error:
    out["host write"] = str(error)
print(json.dumps(out))
"#;

#[test]
fn skills_are_listed_for_every_engine_loaded_in_the_kernel_and_never_written() {
    if python().is_none() {
        return;
    }
    let dir = tempdir();
    let (repo, user) = setup(dir.path());
    // The trust card is allowed; the write of the skill's folder is refused.
    let approver = Scripted::new(vec![Decision::Allow.into()]);
    let harness = open(dir.path(), &user, approver.clone());
    let mut task = harness
        .create_task_with(&repo, "skills-1", "HEAD", PermissionMode::Auto, None)
        .unwrap();

    // Before any trust: the user's skill only.
    let names = |task: &Task| -> Vec<String> {
        task.skills()
            .skills
            .iter()
            .map(|s| s.name.clone())
            .collect()
    };
    assert_eq!(names(&task), ["notes"]);
    let refused = printed(&harness, &mut task, "orcharness.skill('review')");
    assert!(refused.contains("no skill named `review`"), "{refused}");
    assert!(!task
        .project_context(orcharness_kernel::harness::RulesFor::Codex)
        .unwrap()
        .contains("review"));

    // Trusted: the project's skill, the broken one a warning, both journaled.
    harness.settle_trust(&mut task).unwrap();
    harness.load_skills(&mut task).unwrap();
    assert_eq!(names(&task), ["review", "notes"]);
    let loaded = skills_loaded(&harness, "skills-1");
    assert_eq!(loaded.len(), 2);
    let last = &loaded[1];
    assert_eq!(last["skills"][0]["path"], ".claude/skills/review");
    assert_eq!(last["skills"][0]["origin"], "project");
    assert_eq!(last["skills"][0]["sha256"].as_str().unwrap().len(), 64);
    assert_eq!(last["skills"][1]["origin"], "user");
    assert_eq!(last["warnings"][0]["path"], ".agents/skills/broken");
    assert!(last["warnings"][0]["reason"]
        .as_str()
        .unwrap()
        .contains("description is missing"));
    let context = task
        .project_context(orcharness_kernel::harness::RulesFor::Codex)
        .unwrap();
    assert!(context
        .contains("<skill name=\"review\" path=\".claude/skills/review\">Reviews a diff.</skill>"));
    assert!(context.contains("<skill name=\"notes\" path=\""));
    assert!(!context.contains("broken") && !context.contains("Run scripts/hello.py"));
    // Beside the short instructions (`claude.short_prompt`): the same skills and the same
    // hold of the kernel, for less, and the guides those instructions name can be read.
    let brief = task
        .short_context(orcharness_kernel::harness::RulesFor::Codex)
        .unwrap();
    assert!(brief.len() < context.len(), "{brief}");
    let kernel = |text: &str| text.split("\n\n").next().unwrap().to_owned();
    assert_eq!(kernel(&brief), kernel(&context));
    let list = |text: &str| text[text.find("<skill name=").unwrap()..].to_owned();
    assert_eq!(list(&brief), list(&context));
    assert!(brief.contains("orcharness.fetch("));
    // Background commands have no Windows backend yet.
    assert_eq!(brief.contains("orcharness.run("), harness.jobs_enabled());
    let guide = printed(
        &harness,
        &mut task,
        "print(orcharness.guide('images')[:40])",
    );
    assert!(guide.contains("To look at an image"), "{guide}");
    let unknown = printed(&harness, &mut task, "orcharness.guide('nothing')");
    assert!(unknown.contains("images, search, mcp, agents"), "{unknown}");

    // A Codex and a Claude sub-agent get the very same block, and load the skill too.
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
    harness.run_turn(&mut task, "Délègue", &mut engine).unwrap();
    let mut heard = agents.0.lock().unwrap().clone();
    heard.sort();
    // Only the kernel differs: theirs is read-only (DEV-ESC-101), and has neither background
    // commands nor web access, so no paragraph about `orcharness.run` (`kernel.jobs`) or about
    // `orcharness.fetch` and `orcharness.web_search` (`web.access`), nor about the git
    // commands a writable kernel would expect to work, nor about `orcharness.report`, which
    // a sub-agent puts in its report instead, nor about `orcharness.remember` (`memory.notes`):
    // it proposes no note.
    let jobs = context
        .split("\n\n")
        .find(|paragraph| paragraph.starts_with("Run builds, test suites"));
    // Background commands have no Windows backend yet (docs/agents/kernel-jobs.md): the
    // task's own kernel is told of them everywhere else.
    assert_eq!(jobs.is_some(), cfg!(not(windows)), "{context}");
    let shown = context.replacen(
        PermissionMode::Auto.kernel_note(
            Confinement::Sandbox,
            task.kernel_config().home.is_some(),
            task.reach(),
        ),
        PermissionMode::Plan.kernel_note(
            Confinement::Sandbox,
            task.kernel_config().home.is_some(),
            task.reach(),
        ),
        1,
    );
    let shown = shown.replacen(
        &format!(
            "{}\n\n",
            context
                .split("\n\n")
                .find(|paragraph| paragraph.contains("git directory is read-only"))
                .expect("the task's own kernel works in a linked worktree")
        ),
        "",
        1,
    );
    let shown = match jobs {
        Some(jobs) => shown.replacen(&format!("{jobs}\n\n"), "", 1),
        None => shown,
    };
    let web = shown
        .split("\n\n")
        .find(|paragraph| paragraph.contains("`orcharness.web_search("))
        .expect("the task's own kernel has web access")
        .to_owned();
    let shown = shown.replacen(&format!("{web}\n\n"), "", 1);
    let report = shown
        .split("\n\n")
        .find(|paragraph| paragraph.contains("`orcharness.report(kind, detail)`"))
        .expect("the task's own kernel may report a problem")
        .to_owned();
    let shown = shown.replacen(&format!("{report}\n\n"), "", 1);
    let remember = shown
        .split("\n\n")
        .find(|paragraph| paragraph.contains("`orcharness.remember(text)`"))
        .expect("the task's own kernel may propose a note")
        .to_owned();
    let shown = shown.replacen(&format!("{remember}\n\n"), "", 1);
    assert_ne!(shown, context);
    assert_eq!(
        heard,
        [
            ("claude".to_owned(), Some(shown.clone())),
            ("codex".to_owned(), Some(shown)),
        ]
    );

    // In the kernel: read, run, never written, by any means.
    let out = printed(&harness, &mut task, ATTEMPTS);
    let line = out
        .lines()
        .rev()
        .find(|l| l.starts_with('{') && l.contains("review files"));
    let got: Value = serde_json::from_str(line.unwrap_or("")).unwrap_or_else(|_| panic!("{out}"));
    let mut expected = json!({
        "review files": ["SKILL.md", "scripts/hello.py"],
        "review read": true, "review as text": true, "notes read": true,
        "review script": "review-script-ok", "notes script": "notes-script-ok",
        "review write": "refused", "notes write": "refused", "notes new": "refused",
        "host write": "aucune réponse",
    });
    if cfg!(unix) {
        expected["review new"] = json!("refused");
        expected["new skill"] = json!("refused");
    }
    assert_eq!(got, expected);
    let cards = approver.1.lock().unwrap().clone();
    let summaries: Vec<&str> = cards.iter().map(|c| c.summary.as_str()).collect();
    assert_eq!(
        summaries[1..],
        ["skill folder: .claude/skills/review/SKILL.md"]
    );
    let worktree = task.worktree.path.clone();
    assert_eq!(
        std::fs::read_to_string(worktree.join(".claude/skills/review/SKILL.md")).unwrap(),
        skill_md("review", "Reviews a diff.")
    );
    assert!(std::fs::read_to_string(user.join("notes/SKILL.md"))
        .unwrap()
        .ends_with("Run scripts/hello.py.\n"));

    // Reopened unchanged: nothing journaled again, the same skills.
    harness.close_task(task).unwrap();
    let task = harness.reopen_task("skills-1").unwrap().task;
    assert_eq!(names(&task), ["review", "notes"]);
    assert_eq!(skills_loaded(&harness, "skills-1").len(), 2);
    harness.close_task(task).unwrap();
}

/// « Not now »: no skill of the project is listed nor loaded, the user's still are.
/// A skill changed after the trust is dropped at the next message, and the engine told.
#[test]
fn without_trust_no_skill_of_the_project_is_listed_nor_loaded() {
    if python().is_none() {
        return;
    }
    let dir = tempdir();
    let (repo, user) = setup(dir.path());
    let declined = Decision::Deny {
        reason: "pas maintenant".into(),
    };
    let approver = Scripted::new(vec![declined.into()]);
    let harness = open(dir.path(), &user, approver);
    let mut task = harness
        .create_task_with(&repo, "skills-2", "HEAD", PermissionMode::Auto, None)
        .unwrap();
    harness.settle_trust(&mut task).unwrap();
    harness.load_skills(&mut task).unwrap();
    let names: Vec<&str> = task
        .skills()
        .skills
        .iter()
        .map(|s| s.name.as_str())
        .collect();
    assert_eq!(names, ["notes"]);
    assert!(!task
        .project_context(orcharness_kernel::harness::RulesFor::Codex)
        .unwrap()
        .contains("review"));
    let out = printed(&harness, &mut task, "print(orcharness.skill('review'))");
    assert!(out.contains("no skill named `review`"), "{out}");
    let out = printed(
        &harness,
        &mut task,
        "print(orcharness.skill('notes').files)",
    );
    assert!(out.contains("['SKILL.md', 'scripts/hello.py']"), "{out}");
    harness.close_task(task).unwrap();

    // Trusted in another session, then changed in this one: gone at the next message.
    let approver = Scripted::new(vec![Decision::Allow.into()]);
    let harness = open(dir.path(), &user, approver);
    let mut task = harness
        .create_task_with(&repo, "skills-3", "HEAD", PermissionMode::Auto, None)
        .unwrap();
    harness.settle_trust(&mut task).unwrap();
    harness.load_skills(&mut task).unwrap();
    assert_eq!(task.skills().skills.len(), 2);
    std::fs::write(
        task.worktree
            .path
            .join(".claude/skills/review/scripts/hello.py"),
        "print('changed')\n",
    )
    .unwrap();
    struct Heard(Vec<String>);
    impl Engine for Heard {
        fn name(&self) -> &str {
            "heard"
        }
        fn start_turn(
            &mut self,
            consigne: &str,
        ) -> Result<(), orcharness_kernel::engine::EngineError> {
            self.0.push(consigne.to_owned());
            Ok(())
        }
        fn next(
            &mut self,
            _: Option<orcharness_kernel::engine::ToolResult>,
        ) -> Result<EngineStep, orcharness_kernel::engine::EngineError> {
            Ok(EngineStep::Done)
        }
    }
    let mut engine = Heard(Vec::new());
    harness.run_turn(&mut task, "Suite", &mut engine).unwrap();
    assert!(engine.0[0].starts_with("Operator note: The skills available changed"));
    assert!(!engine.0[0].contains("name=\"review\"") && engine.0[0].contains("name=\"notes\""));
    let names: Vec<&str> = task
        .skills()
        .skills
        .iter()
        .map(|s| s.name.as_str())
        .collect();
    assert_eq!(names, ["notes"]);
    harness.close_task(task).unwrap();
}

/// What the engine got of each turn.
struct Heard(ScriptedEngine, Vec<String>);

impl Engine for Heard {
    fn name(&self) -> &str {
        "heard"
    }

    fn start_turn(&mut self, consigne: &str) -> Result<(), orcharness_kernel::engine::EngineError> {
        self.1.push(consigne.to_owned());
        self.0.start_turn(consigne)
    }

    fn next(
        &mut self,
        last: Option<orcharness_kernel::engine::ToolResult>,
    ) -> Result<EngineStep, orcharness_kernel::engine::EngineError> {
        self.0.next(last)
    }
}

#[test]
fn a_skill_command_reaches_the_engine_with_the_skill_md() {
    let dir = tempdir();
    let (repo, user) = setup(dir.path());
    let harness = open(dir.path(), &user, Scripted::new(Vec::new()));
    let mut task = harness.create_task(&repo, "skills-cmd", "HEAD").unwrap();
    let mut engine = Heard(ScriptedEngine::new(Vec::new()), Vec::new());
    harness
        .run_turn(&mut task, "/skill:notes x", &mut engine)
        .unwrap();
    let sent = engine.1.last().unwrap();
    assert!(sent.contains("<skill name=\"notes\""), "{sent}");
    assert!(
        sent.contains("# notes") && sent.ends_with("</skill>\n\nx"),
        "{sent}"
    );
    // The journal keeps the message as the user wrote it.
    let events = harness.journal().task_events(&task.id).unwrap();
    let started = events.iter().find(|e| e.kind == "turn.started").unwrap();
    assert_eq!(started.payload["consigne"], "/skill:notes x");
    harness.close_task(task).unwrap();
}

/// Sub-agents whose engine runs one cell, whatever it is asked.
struct Cells(String);

impl orcharness_kernel::harness::AgentSource for Cells {
    fn connect(
        &self,
        _engine: &str,
        _worktree: &Path,
        _notes: &str,
        _rules: Option<&str>,
    ) -> Result<Box<dyn Engine>, String> {
        Ok(Box::new(ScriptedEngine::from_cells(&[self.0.as_str()])))
    }

    fn home_engine(&self) -> &str {
        "claude"
    }
}

/// A Codex sub-agent of a Claude session reads Codex's own user skills in its sandboxed
/// kernel and loads them, and can neither read nor load Claude's.
#[test]
fn a_cross_engine_sub_agent_reads_its_own_engine_s_skills_only() {
    if python().is_none() || orcharness_kernel::sandbox::backend().is_none() {
        return;
    }
    let dir = tempdir();
    let repo = repo(dir.path());
    let homes = dir.path().join("homes");
    let mut scripts = Vec::new();
    for (home, name) in [("claude", "cx"), ("codex", "dx")] {
        let skill = homes.join(home).join("skills").join(name);
        write(&skill, "SKILL.md", &skill_md(name, "Runs."));
        write(
            &skill,
            "scripts/hello.py",
            &format!("print('{name}-script')\n"),
        );
        let script =
            orcharness_kernel_platform::canonicalize(skill.join("scripts/hello.py")).unwrap();
        scripts.push(script.display().to_string());
    }
    let mut config = HarnessConfig::new(dir.path().join("data"));
    config.native_user_skills = ["claude", "codex"]
        .into_iter()
        .map(|engine| orcharness_kernel::harness::NativeUserSkills {
            engine: orcharness_kernel::harness::RulesFor::of(engine),
            dir: homes.join(engine).join("skills"),
        })
        .collect();
    let harness = Harness::open(
        config,
        Scripted::new(Vec::new()),
        Arc::new(Collect::default()),
    )
    .unwrap();
    let identity = orcharness_kernel::harness::Identity {
        engine: Some("claude".into()),
        ..Default::default()
    };
    let mut task = harness
        .create_task_as(&repo, "cross-1", "HEAD", PermissionMode::Auto, identity)
        .unwrap();
    let cell = format!(
        "for path in {scripts:?}:\n    try:\n        print(open(path).read().strip())\n    \
         except Exception as error:\n        print('refused', type(error).__name__)\n\
         for name in ['cx', 'dx']:\n    try:\n        orcharness.skill(name)\n        \
         print('loaded', name)\n    except Exception:\n        print('no skill', name)\n"
    );
    task.set_agents(Arc::new(Cells(cell)));
    let delegate = json!({ "agents": [{ "engine": "codex", "title": "A", "prompt": "Lis" }] });
    let mut engine = ScriptedEngine::new(vec![EngineStep::UseTool {
        id: "d1".into(),
        name: "delegate".into(),
        input: delegate,
    }]);
    harness.run_turn(&mut task, "Un", &mut engine).unwrap();
    let events = harness.journal().task_events("cross-1").unwrap();
    let output: String = events
        .iter()
        .filter(|e| e.kind == "agent.output")
        .map(|e| e.payload["text"].as_str().unwrap_or("").to_owned())
        .collect();
    assert!(
        output.contains("dx-script") && !output.contains("cx-script"),
        "{output}"
    );
    assert!(output.contains("refused"), "{output}");
    assert!(
        output.contains("loaded dx") && output.contains("no skill cx"),
        "{output}"
    );
    harness.close_task(task).unwrap();
}

/// A Claude session whose Codex rules file does not read starts, and a Codex
/// sub-agent is refused with that error rather than given another file in its place.
#[test]
fn a_sub_agent_whose_own_rules_file_does_not_read_is_refused_with_its_error() {
    let dir = tempdir();
    let repo = repo(dir.path());
    let codex = dir.path().join("codex/AGENTS.md");
    std::fs::create_dir_all(&codex).unwrap();
    let own = dir.path().join("own/AGENTS.md");
    write(dir.path(), "own/AGENTS.md", "Own rule.");
    let mut config = HarnessConfig::new(dir.path().join("data"));
    config.user_rules = Some(own);
    config.native_user_rules = vec![orcharness_kernel::harness::NativeUserRules {
        audience: orcharness_kernel::harness::Audience::Codex,
        candidates: vec![codex],
    }];
    let harness = Harness::open(
        config,
        Scripted::new(Vec::new()),
        Arc::new(Collect::default()),
    )
    .unwrap();
    let identity = orcharness_kernel::harness::Identity {
        engine: Some("claude".into()),
        ..Default::default()
    };
    let mut task = harness
        .create_task_as(&repo, "rules-sub", "HEAD", PermissionMode::Auto, identity)
        .unwrap();
    task.set_agents(Arc::new(Cells("print(1)".into())));
    let delegate = json!({ "agents": [{ "engine": "codex", "title": "A", "prompt": "Lis" }] });
    let mut engine = ScriptedEngine::new(vec![EngineStep::UseTool {
        id: "d1".into(),
        name: "delegate".into(),
        input: delegate,
    }]);
    harness.run_turn(&mut task, "Un", &mut engine).unwrap();
    let events = harness.journal().task_events("rules-sub").unwrap();
    let refused = events
        .iter()
        .find(|e| e.kind == "tool.result" && e.payload["toolId"] == "d1")
        .unwrap();
    assert_eq!(refused.payload["status"], "error");
    assert!(
        refused.payload["output"]
            .as_str()
            .unwrap()
            .contains("unreadable user rules"),
        "{refused:?}"
    );
    assert!(!events.iter().any(|e| e.kind == "agent.started"));
    harness.close_task(task).unwrap();
}

/// An engine that reads the short instructions, or not.
struct Reading(orcharness_kernel::engine::ScriptedEngine, bool);

impl orcharness_kernel::engine::Engine for Reading {
    fn name(&self) -> &str {
        "reading"
    }
    fn start_turn(&mut self, consigne: &str) -> Result<(), orcharness_kernel::engine::EngineError> {
        self.0.start_turn(consigne)
    }
    fn next(
        &mut self,
        last: Option<orcharness_kernel::engine::ToolResult>,
    ) -> Result<orcharness_kernel::engine::EngineStep, orcharness_kernel::engine::EngineError> {
        self.0.next(last)
    }
    fn short_instructions(&self) -> bool {
        self.1
    }
}

/// The journal says which instructions a session read, and the model is told nothing of it.
#[test]
fn the_journal_tells_the_short_instructions_from_the_full_ones() {
    if python().is_none() {
        return;
    }
    let dir = tempdir();
    let folder = dir.path().join("project");
    std::fs::create_dir(&folder).unwrap();
    let user = dir.path().join("user");
    std::fs::create_dir(&user).unwrap();
    let harness = open(dir.path(), &user, Scripted::new(vec![]));
    let mut task = harness
        .create_task_in_folder_with(&folder, "variant", PermissionMode::Auto, None)
        .unwrap();
    for short in [false, true, true] {
        let cells = orcharness_kernel::engine::ScriptedEngine::from_cells(&["1"]);
        let mut engine = Reading(cells, short);
        harness.run_turn(&mut task, "Go", &mut engine).unwrap();
    }
    let events = harness.journal().task_events("variant").unwrap();
    let read: Vec<_> = events
        .iter()
        .filter(|event| event.kind == "task.capabilities")
        .map(|event| event.payload["scope"]["shortInstructions"].clone())
        .collect();
    assert_eq!(read, [serde_json::Value::Null, json!(true)]);
}
