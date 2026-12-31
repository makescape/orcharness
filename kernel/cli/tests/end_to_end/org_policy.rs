//! The rules of an organization on the Kernel: what they do not allow reaches no model, whatever
//! asks for it, and what they allow is in the audit log before it happens.
//!
//! The rules come from a file of the test, given by a value of the configuration: nothing a
//! variable, a flag or an option says moves the real one.
use crate::own_files::{fake_docker, Human};
use crate::support::{allow, cell, python, tempdir, Collect, Scripted};
use orcharness_kernel::engine::{
    Engine, EngineError, EngineStep, ScriptedEngine, TokenUsage, ToolResult,
};
use orcharness_kernel::flags::Flags;
use orcharness_kernel::harness::{
    AgentDeadline, AgentSource, Borrowable, ReviewConfig, ReviewTrigger, Reviewer, RuntimeOptions,
    WebPage,
};
use orcharness_kernel::org_policy::{Connection, Source};
use orcharness_kernel::permissions::{PermissionMode, Scope};
use orcharness_kernel::{audit, Harness, HarnessConfig, Task};
use serde_json::{json, Value};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

/// Prompts that reached a model, whatever it was asked: a turn, a sub-agent, a side question.
type Asked = Arc<AtomicUsize>;

/// [`ScriptedEngine`] under the id and the login of a real one, which counts what it is asked.
struct Named {
    id: &'static str,
    connection: Connection,
    asked: Asked,
    judges: bool,
    runtime: bool,
    inner: ScriptedEngine,
}

impl Named {
    fn new(id: &'static str, connection: Connection, asked: &Asked, inner: ScriptedEngine) -> Self {
        Self {
            id,
            connection,
            asked: asked.clone(),
            judges: false,
            runtime: false,
            inner,
        }
    }

    fn says(id: &'static str, connection: Connection, asked: &Asked) -> Self {
        let say = EngineStep::Say { text: "ok".into() };
        Self::new(id, connection, asked, ScriptedEngine::new(vec![say]))
    }
}

impl Engine for Named {
    fn name(&self) -> &str {
        self.id
    }
    fn connection(&self) -> Connection {
        self.connection
    }
    fn judges_cells(&self) -> bool {
        self.judges
    }
    fn supports_runtime(&self) -> bool {
        self.runtime
    }
    fn auxiliary(&self, _: &str) -> Result<Box<dyn Engine>, EngineError> {
        Ok(Box::new(Self::says(self.id, self.connection, &self.asked)))
    }
    fn start_turn(&mut self, prompt: &str) -> Result<(), EngineError> {
        self.asked.fetch_add(1, Ordering::SeqCst);
        self.inner.start_turn(prompt)
    }
    fn next(&mut self, last: Option<ToolResult>) -> Result<EngineStep, EngineError> {
        self.inner.next(last)
    }
}

/// Pages read where the rules close the web.
static LEFT: AtomicUsize = AtomicUsize::new(0);

fn leaked(url: &str, most: usize, stop: &dyn Fn() -> bool) -> Result<WebPage, String> {
    LEFT.fetch_add(1, Ordering::SeqCst);
    fetch(url, most, stop)
}

fn fetch(url: &str, _: usize, _: &dyn Fn() -> bool) -> Result<WebPage, String> {
    Ok(WebPage {
        status: 200,
        url: url.into(),
        content_type: "text/plain".into(),
        text: "Fixture page".into(),
        truncated: false,
    })
}

/// Borrows Claude's login, then Codex's, as the host does.
fn borrow(
    _: &Path,
    _: &Path,
    _: &AgentDeadline,
    borrowable: &Borrowable<'_>,
) -> Result<Box<dyn Engine>, EngineError> {
    let mut refused = Vec::new();
    for id in ["claude", "codex"] {
        match borrowable(id, Connection::Account) {
            Ok(()) => {
                let text = json!([{"title": id, "url": "https://example.test/", "snippet": "s"}]);
                let script = ScriptedEngine::new(vec![
                    EngineStep::Event {
                        kind: "web.search_performed".into(),
                        payload: Value::Null,
                    },
                    EngineStep::Usage(vec![TokenUsage {
                        model: Some("gpt-6.1-sol".into()),
                        input: 100,
                        output: 25,
                        ..Default::default()
                    }]),
                    EngineStep::Say {
                        text: text.to_string(),
                    },
                    EngineStep::Done,
                ]);
                let asked = Asked::default();
                return Ok(Box::new(Named::new(
                    id,
                    Connection::Account,
                    &asked,
                    script,
                )));
            }
            Err(why) => refused.push(why),
        }
    }
    Err(EngineError(refused.join(" | ")))
}

/// Everything a rule can say, at its narrowest that still lets Claude work.
const STRICT: &str = r#"{"schema": 1, "organization": "Example", "engines": ["claude"],
    "maxMode": "auto", "network": "registries", "hostCommands": false, "mcp": {}, "audit": {}}"#;
const CLAUDE_IN_AUTO: &str =
    r#"{"schema": 1, "organization": "Example", "engines": ["claude"], "maxMode": "auto"}"#;

/// The rules `text` in `dir`, as a file only this account could have written.
fn rules(dir: &Path, text: &str) -> Source {
    let folder = dir.join("rules");
    std::fs::create_dir_all(&folder).unwrap();
    let folder = orcharness_kernel::sandbox::resolve_existing(&folder).unwrap();
    let path = folder.join("policy.json");
    std::fs::write(&path, text).unwrap();
    // Rules somebody else may write are no rules, and the umask of a group gives them that right.
    for (at, mode) in [(&folder, 0o700), (&path, 0o600)] {
        let mode = std::os::unix::fs::PermissionsExt::from_mode(mode);
        std::fs::set_permissions(at, mode).unwrap();
    }
    let owner = std::fs::metadata(&path).unwrap().uid();
    Source::at(path, folder, owner)
}

struct Bench {
    _dir: tempfile::TempDir,
    dir: PathBuf,
    folder: PathBuf,
    harness: Harness,
    asked: Asked,
}

impl Bench {
    fn new(text: &str) -> Option<Self> {
        Self::with(text, |_| ())
    }

    fn with(text: &str, change: impl FnOnce(&mut HarnessConfig)) -> Option<Self> {
        let cards = Human(Scripted::new(vec![allow(Scope::Once); 16]));
        Self::asking(text, Arc::new(cards), change)
    }

    fn asking(
        text: &str,
        cards: Arc<dyn orcharness_kernel::permissions::Approver>,
        change: impl FnOnce(&mut HarnessConfig),
    ) -> Option<Self> {
        let python = python()?;
        orcharness_kernel::sandbox::testing::backend_or_skip()?;
        let temp = tempdir();
        let dir = temp.path().to_path_buf();
        let folder = dir.join("project");
        std::fs::create_dir(&folder).unwrap();
        let mut config = HarnessConfig::new(dir.join("data"));
        config.python = Some(python);
        config.org_policy = Some(rules(&dir, text));
        config.web_fetch = Some(fetch);
        config.web_search_fallback = Some(borrow);
        change(&mut config);
        let harness = Harness::open(config, cards, Arc::new(Collect::default())).unwrap();
        Some(Self {
            _dir: temp,
            dir,
            folder,
            harness,
            asked: Asked::default(),
        })
    }

    fn task(&self, id: &str, mode: PermissionMode) -> Task {
        let made = self
            .harness
            .create_task_in_folder_with(&self.folder, id, mode, None);
        made.unwrap()
    }

    fn engine(&self, id: &'static str, connection: Connection) -> Named {
        Named::says(id, connection, &self.asked)
    }

    fn claude(&self, cells: &[&str]) -> Named {
        let cells = ScriptedEngine::from_cells(cells);
        Named::new("claude", Connection::Account, &self.asked, cells)
    }

    fn kinds(&self, task: &str) -> Vec<String> {
        let events = self.harness.journal().task_events(task).unwrap();
        events.into_iter().map(|event| event.kind).collect()
    }

    /// What the cells of a turn on Claude answered, value or error.
    fn cells(&self, task: &mut Task, cells: &[&str]) -> Vec<String> {
        self.answers(task, cells, self.claude(cells))
    }

    fn answers(&self, task: &mut Task, cells: &[&str], mut engine: impl Engine) -> Vec<String> {
        self.harness.run_turn(task, "Go", &mut engine).unwrap();
        let events = self.harness.journal().task_events(&task.id).unwrap();
        let results = events.iter().filter(|event| event.kind == "kernel.result");
        let results: Vec<String> = results
            .map(|event| {
                let outcome = &event.payload["outcome"];
                let text = outcome["value"].as_str().or(outcome["error"].as_str());
                text.unwrap_or_default().to_owned()
            })
            .collect();
        results[results.len() - cells.len()..].to_vec()
    }

    fn log(&self) -> Vec<Value> {
        let query = Default::default();
        let page = self.harness.audit_page(&query).unwrap();
        let line = |line: &String| serde_json::from_str(line).unwrap();
        page.lines.iter().map(line).collect()
    }

    fn told(&self, event: &str) -> Vec<Value> {
        let mut lines = self.log();
        lines.retain(|line| line["event"] == event);
        lines
    }
}

fn refusal(result: Result<impl Sized, impl ToString>, key: &str) {
    let Err(error) = result else {
        panic!("{key}: it ran");
    };
    let error = error.to_string();
    assert!(error.starts_with(&format!("policy:{key}: ")), "{error}");
}

#[test]
fn a_refused_engine_never_receives_the_prompt() {
    let Some(bench) = Bench::new(CLAUDE_IN_AUTO) else {
        return;
    };
    let mut task = bench.task("desk-1", PermissionMode::Auto);
    let before = bench.kinds("desk-1");
    let mut codex = bench.engine("codex", Connection::Account);
    let refused = bench.harness.run_turn(&mut task, "Hello", &mut codex);
    refusal(refused, "engines");
    assert_eq!(bench.asked.load(Ordering::SeqCst), 0);
    // No turn: not even its number is spent.
    assert_eq!((bench.kinds("desk-1"), task.turn()), (before, 0));
    let mut claude = bench.engine("claude", Connection::Account);
    bench
        .harness
        .run_turn(&mut task, "Hello", &mut claude)
        .unwrap();
    assert_eq!(bench.asked.load(Ordering::SeqCst), 1);
}

#[test]
fn a_refused_yolo_leaves_the_session_in_auto() {
    let Some(bench) = Bench::new(CLAUDE_IN_AUTO) else {
        return;
    };
    let mut task = bench.task("desk-1", PermissionMode::Auto);
    refusal(
        bench.harness.set_mode(&mut task, PermissionMode::Full),
        "maxMode",
    );
    assert_eq!(task.mode(), PermissionMode::Auto);
    assert!(!bench.kinds("desk-1").contains(&"task.mode_changed".into()));
    // One that was in YOLO before the rule only waits for another mode.
    let mut old = bench.task("desk-2", PermissionMode::Full);
    let mut claude = bench.engine("claude", Connection::Account);
    let refused = bench.harness.run_turn(&mut old, "Hello", &mut claude);
    refusal(refused, "maxMode");
    bench
        .harness
        .set_mode(&mut old, PermissionMode::Auto)
        .unwrap();
    bench
        .harness
        .run_turn(&mut old, "Hello", &mut claude)
        .unwrap();
}

#[test]
fn an_api_key_instance_is_refused() {
    let Some(bench) = Bench::new(CLAUDE_IN_AUTO) else {
        return;
    };
    let mut task = bench.task("desk-1", PermissionMode::Auto);
    for connection in [Connection::Api, Connection::Openrouter, Connection::Other] {
        let mut keyed = bench.engine("claude", connection);
        let refused = bench.harness.run_turn(&mut task, "Hello", &mut keyed);
        refusal(refused, "engines");
    }
    // An engine that does not say how it is paid is refused too.
    let mut silent = ScriptedEngine::from_cells(&["1"]);
    let refused = bench.harness.run_turn(&mut task, "Hello", &mut silent);
    refusal(refused, "engines");
    assert_eq!(bench.asked.load(Ordering::SeqCst), 0);
}

#[test]
fn engine_sandbox_off_is_refused() {
    let off = |config: &mut HarnessConfig| {
        let flags = ["engine.sandbox=off".to_owned()];
        config.flags = Flags::load(&config.data_dir, None, &flags).unwrap();
    };
    let Some(bench) = Bench::with(CLAUDE_IN_AUTO, off) else {
        return;
    };
    let mut task = bench.task("desk-1", PermissionMode::Plan);
    let mut claude = bench.engine("claude", Connection::Account);
    let refused = bench.harness.run_turn(&mut task, "Hello", &mut claude);
    refusal(refused, "maxMode");
    assert_eq!(bench.asked.load(Ordering::SeqCst), 0);
    // Without a rule on the mode, the flag is the user's.
    let free = r#"{"schema": 1, "organization": "Example"}"#;
    let bench = Bench::with(free, off).unwrap();
    let mut task = bench.task("desk-1", PermissionMode::Plan);
    let mut claude = bench.engine("claude", Connection::Account);
    bench
        .harness
        .run_turn(&mut task, "Hello", &mut claude)
        .unwrap();
}

/// Sub-agents on Codex and Claude, which count what they are asked and whether they started.
struct Agents {
    asked: Asked,
    started: Asked,
    searching: Asked,
    known: bool,
}

impl AgentSource for Agents {
    fn home_engine(&self) -> &str {
        "claude"
    }
    fn engines(&self) -> Vec<String> {
        vec!["claude".into(), "codex".into()]
    }
    fn connection(&self, _: &str) -> Option<Connection> {
        self.known.then_some(Connection::Account)
    }
    fn connect(
        &self,
        engine: &str,
        _: &Path,
        _: &str,
        _: Option<&str>,
    ) -> Result<Box<dyn Engine>, String> {
        self.started.fetch_add(1, Ordering::SeqCst);
        let (id, connection) = match engine {
            "codex" => ("codex", Connection::Account),
            // A login the source could not tell before.
            _ if !self.known => ("claude", Connection::Api),
            _ => ("claude", Connection::Account),
        };
        Ok(Box::new(Named::says(id, connection, &self.asked)))
    }
    fn connect_searching(
        &self,
        engine: &str,
        worktree: &Path,
        notes: &str,
        rules: Option<&str>,
    ) -> Result<Box<dyn Engine>, String> {
        self.searching.fetch_add(1, Ordering::SeqCst);
        self.connect(engine, worktree, notes, rules)
    }
}

fn delegates(known: bool) -> (Arc<Agents>, Asked) {
    let asked = Asked::default();
    let source = Agents {
        asked: asked.clone(),
        started: Asked::default(),
        searching: Asked::default(),
        known,
    };
    (Arc::new(source), asked)
}

/// What `delegate` answers the model of the task for one sub-agent on `engine`.
fn delegate(bench: &Bench, task: &mut Task, engine: &str) -> String {
    let call = EngineStep::UseTool {
        id: "d1".into(),
        name: "delegate".into(),
        input: json!({"agents": [{"engine": engine, "title": "Look", "prompt": "Look"}]}),
    };
    let script = ScriptedEngine::new(vec![call]);
    let mut claude = Named::new("claude", Connection::Account, &bench.asked, script);
    bench
        .harness
        .run_turn(task, "Delegate", &mut claude)
        .unwrap();
    let events = bench.harness.journal().task_events(&task.id).unwrap();
    let result = events
        .iter()
        .rev()
        .find(|event| event.kind == "tool.result");
    result.unwrap().payload["output"].as_str().unwrap().into()
}

#[test]
fn a_sub_agent_a_side_question_and_a_rewrite_follow_the_rule() {
    let Some(bench) = Bench::new(CLAUDE_IN_AUTO) else {
        return;
    };
    let mut task = bench.task("desk-1", PermissionMode::Auto);
    let (source, asked) = delegates(true);
    task.set_agents(source.clone());
    let said = delegate(&bench, &mut task, "codex");
    assert!(said.contains("policy:engines: Example"), "{said}");
    assert_eq!(source.started.load(Ordering::SeqCst), 0, "Codex started");
    delegate(&bench, &mut task, "claude");
    assert_eq!(asked.load(Ordering::SeqCst), 1);
    // Told only once connected: it started, and was asked nothing.
    let (source, asked) = delegates(false);
    task.set_agents(source.clone());
    let said = delegate(&bench, &mut task, "claude");
    assert!(said.contains("policy:engines: Example"), "{said}");
    assert_eq!(source.started.load(Ordering::SeqCst), 1);
    assert_eq!(asked.load(Ordering::SeqCst), 0);

    let events = bench.harness.journal().task_events("desk-1").unwrap();
    let asked = Asked::default();
    let engine = |id, connection| {
        let engine: Box<dyn Engine> = Box::new(Named::says(id, connection, &asked));
        Ok(engine)
    };
    let side = |id, connection| {
        let connect = |_: &AgentDeadline| engine(id, connection);
        bench
            .harness
            .side_question("desk-1", id, &events, "Why?", connect)
    };
    let rewrite = |id, connection| {
        let connect = |_: &AgentDeadline| engine(id, connection);
        let limit = std::time::Duration::from_secs(5);
        bench.harness.rewrite_text(id, "Hello", limit, connect)
    };
    for (id, connection) in [("codex", Connection::Account), ("claude", Connection::Api)] {
        refusal(side(id, connection), "engines");
        refusal(rewrite(id, connection), "engines");
    }
    assert_eq!(asked.load(Ordering::SeqCst), 0);
    assert_eq!(side("claude", Connection::Account).unwrap(), "ok");
    assert_eq!(rewrite("claude", Connection::Account).unwrap(), "ok");
    assert_eq!(asked.load(Ordering::SeqCst), 2);
}

#[test]
fn a_rule_changed_mid_turn_lets_it_end() {
    let Some(bench) = Bench::new(CLAUDE_IN_AUTO) else {
        return;
    };
    /// Changes the rules while its turn runs.
    struct Changes(PathBuf, Named);
    impl Engine for Changes {
        fn name(&self) -> &str {
            "claude"
        }
        fn connection(&self) -> Connection {
            Connection::Account
        }
        fn start_turn(&mut self, prompt: &str) -> Result<(), EngineError> {
            let codex = CLAUDE_IN_AUTO.replace("claude", "codex");
            std::fs::write(&self.0, codex).unwrap();
            self.1.start_turn(prompt)
        }
        fn next(&mut self, last: Option<ToolResult>) -> Result<EngineStep, EngineError> {
            self.1.next(last)
        }
    }
    let path = bench.harness.org_policy().source().unwrap().path();
    let mut task = bench.task("desk-1", PermissionMode::Auto);
    let mut engine = Changes(path.to_path_buf(), bench.claude(&["6 * 7"]));
    let ran = bench
        .harness
        .run_turn(&mut task, "Hello", &mut engine)
        .unwrap();
    assert_eq!(ran.executed, 1);
    for id in ["claude", "codex"] {
        let mut next = bench.engine(id, Connection::Account);
        let refused = bench.harness.run_turn(&mut task, "Again", &mut next);
        refusal(refused, "changed");
    }
    assert_eq!(
        serde_json::to_value(bench.harness.org_view()).unwrap()["state"],
        "changed"
    );
    // The engine opened again under the new ones: Codex, and no longer Claude.
    bench.harness.close_task(task).unwrap();
    let mut config = HarnessConfig::new(bench.dir.join("data"));
    config.org_policy = bench.harness.org_policy().source().cloned();
    let cards = Scripted::new(vec![]);
    let harness = Harness::open(config, cards, Arc::new(Collect::default())).unwrap();
    let mut task = harness.reopen_task("desk-1").unwrap().task;
    let mut claude = bench.engine("claude", Connection::Account);
    refusal(harness.run_turn(&mut task, "Hello", &mut claude), "engines");
    let mut codex = bench.engine("codex", Connection::Account);
    harness.run_turn(&mut task, "Hello", &mut codex).unwrap();
}

/// AC-105.3: nothing starts, and everything stays readable.
#[test]
fn rules_that_cannot_be_used_close_the_turns_and_nothing_else() {
    for (text, key) in [
        (&CLAUDE_IN_AUTO[..40], "file"),
        (
            r#"{"schema": 1, "organization": "Example", "engins": []}"#,
            "engins",
        ),
        (
            r#"{"schema": 1, "organization": "Example", "hostCommands": false}"#,
            "maxMode",
        ),
    ] {
        let Some(bench) = Bench::new(text) else {
            return;
        };
        let mut task = bench.task("desk-1", PermissionMode::Plan);
        let mut claude = bench.engine("claude", Connection::Account);
        let refused = bench.harness.run_turn(&mut task, "Hello", &mut claude);
        let error = refused.unwrap_err().to_string();
        assert!(
            error.starts_with(&format!("policy:invalid: {key}: ")),
            "{error}"
        );
        assert_eq!(bench.asked.load(Ordering::SeqCst), 0);
        let view = bench.harness.org_view();
        assert_eq!(view.problem.unwrap().key, key);
        assert!(!bench
            .harness
            .journal()
            .task_events("desk-1")
            .unwrap()
            .is_empty());
    }
}

#[test]
fn docker_is_refused_even_when_judged() {
    let mut bin = None;
    let docker = |config: &mut HarnessConfig| {
        let folder = config.data_dir.with_file_name("bin");
        fake_docker(&folder);
        config.host_path = Some(folder.clone().into_os_string());
        bin = Some(folder);
    };
    let Some(bench) = Bench::with(STRICT, docker) else {
        return;
    };
    let mut task = bench.task("desk-1", PermissionMode::Auto);
    task.set_attended(true);
    // By the helper and by hand, in a cell the engine's classifier judged.
    let calls = [
        "orcharness._call('command.once', {'argv': ['docker', 'ps'], 'reason': 'list'})",
        "orcharness._call('command.docker', {'argv': ['docker', 'ps'], 'reason': 'list'})",
        "orcharness._call('command.once', {'argv': ['/usr/bin/true'], 'reason': 'x'})",
        "hasattr(orcharness, 'host_command')",
    ];
    let mut judging = bench.claude(&calls);
    judging.judges = true;
    let answers = bench.answers(&mut task, &calls, judging);
    for answer in &answers[..3] {
        assert!(answer.contains("policy:hostCommands: Example"), "{answer}");
    }
    assert_eq!(answers[3], "False");
    let kinds = bench.kinds("desk-1");
    assert!(!kinds.contains(&"permission.card".into()), "{kinds:?}");
    let refused = bench.told("exit");
    assert_eq!(refused.len(), 3);
    assert!(
        refused
            .iter()
            .all(|line| line["detail"]["decision"] == "deny"
                && line["detail"]["by"] == "organization")
    );
}

#[test]
fn hooks_do_not_run_and_the_journal_says_so() {
    let mut ran = PathBuf::new();
    let hooks = |config: &mut HarnessConfig| {
        ran = config.data_dir.with_file_name("ran");
        let file = config.data_dir.with_file_name("hooks.json");
        let command = format!("touch {}", ran.display());
        let hook = json!([{ "command": command }]);
        let all = json!({"SessionStart": hook, "UserPromptSubmit": hook, "PreToolUse": hook,
            "PostToolUse": hook});
        std::fs::write(&file, all.to_string()).unwrap();
        config.user_hooks = Some(file);
    };
    let Some(bench) = Bench::with(STRICT, hooks) else {
        return;
    };
    let mut task = bench.task("desk-1", PermissionMode::Auto);
    assert_eq!(bench.cells(&mut task, &["1 + 1"]), ["2"]);
    assert!(!ran.exists());
    let events = bench.harness.journal().task_events("desk-1").unwrap();
    let mut said = events
        .iter()
        .filter(|event| event.kind == "task.hook_context");
    let error = said.next().unwrap().payload["error"].as_str().unwrap();
    assert!(error.starts_with("policy:hostCommands: Example"), "{error}");
    assert!(said.next().is_none(), "said once a turn");
}

/// A hook the user allowed before the rules came: it runs no more, the thread says so at each
/// message, and none is allowed under them.
#[test]
fn a_hook_of_an_extension_does_not_run_either() {
    use orcharness_kernel::harness::extensions::{Ask, ExtensionView, HookState, Scope, Source};
    let mut package = PathBuf::new();
    let mut allowed = String::new();
    let before = |config: &mut HarnessConfig| {
        let dir = orcharness_kernel::sandbox::resolve_existing(&config.data_dir).unwrap();
        package = dir.with_file_name("notes");
        std::fs::create_dir_all(package.join("hooks")).unwrap();
        let hook =
            |command: &str| json!([{ "hooks": [{ "type": "command", "command": command }] }]);
        let ran = "touch \"$PLUGIN_DATA/ran\"";
        let hooks = json!({ "hooks": { "UserPromptSubmit": hook(ran), "PreToolUse": hook(ran),
            "PostToolUse": hook("true") } });
        std::fs::write(package.join("hooks/hooks.json"), hooks.to_string()).unwrap();
        config.flags = Flags::load(&config.data_dir, Some("extensions"), &[]).unwrap();
        config.declared_mcp = true;
        // Installed on the same data, with no rules yet.
        let mut free = config.clone();
        free.org_policy = None;
        let cards = Arc::new(Human(Scripted::new(vec![])));
        let harness = Harness::open(free, cards, Arc::new(Collect::default())).unwrap();
        let source = Source::Folder {
            path: package.clone(),
        };
        let review = harness.extension_review(Ask::Source(source)).unwrap();
        let mut one: ExtensionView = harness
            .extension_install(&review.id, &review.digest, Some(Scope::All))
            .unwrap();
        for hook in &review.contents.hooks[..2] {
            assert_eq!(hook.blocked, None);
            allowed = hook.digest.clone();
            let decided = harness.extension_hook("notes", one.revision, &hook.digest, true);
            one = decided.unwrap();
        }
    };
    let Some(bench) = Bench::with(STRICT, before) else {
        return;
    };
    let mut task = bench.task("desk-1", PermissionMode::Auto);
    for _ in 0..2 {
        assert_eq!(bench.cells(&mut task, &["1 + 1"]), ["2"]);
    }
    let ran = bench.dir.join("data/extension-data/notes/ran");
    assert!(!ran.exists());
    let events = bench.harness.journal().task_events("desk-1").unwrap();
    let said = events
        .iter()
        .filter(|event| event.kind == "task.hook_context");
    let said: Vec<&Value> = said.map(|event| &event.payload).collect();
    assert_eq!(said.len(), 2, "once a message: {said:?}");
    let error = "policy:hostCommands: Example does not allow the hooks of an extension.";
    assert_eq!(said[0], &json!({ "extension": "notes", "error": error }));

    // Nor in a session of Bash, which asks this Kernel: the same words, and no command asks.
    use orcharness_kernel::harness::extensions::{EventElsewhere, Moment};
    let folder = Some(bench.dir.as_path());
    let there = bench
        .harness
        .hooks_there("bash-1", 1, folder, false, None)
        .unwrap();
    assert_eq!((there.allowed, there.due, there.commands), (2, true, false));
    let (id, command) = ("bash-1-1", "true");
    let before = Moment::Before {
        id,
        command,
        description: "",
    };
    for (moment, told) in [(Moment::Message { prompt: "hello" }, 1), (before, 0)] {
        let event = EventElsewhere {
            session: "bash-1",
            turn: 1,
            folder,
            cwd: &bench.dir,
            offline: false,
            moment,
        };
        let gave = bench.harness.hooks_elsewhere(event, &|| false).unwrap();
        assert_eq!(gave.events.len(), told);
        assert!(gave.events.iter().all(|one| one["error"] == error));
    }
    assert!(!ran.exists());

    let one = bench.harness.extensions().unwrap().remove(0);
    let hooks = one.contents.unwrap().hooks;
    assert!(hooks
        .iter()
        .all(|hook| hook.blocked.as_deref() == Some(error)));
    let other = hooks.last().unwrap();
    assert_eq!(other.state, HookState::Undecided);
    let decide = |digest: &str, allow| {
        bench
            .harness
            .extension_hook("notes", one.revision, digest, allow)
    };
    let refused = decide(&other.digest, true).unwrap_err();
    assert_eq!(refused.to_string(), format!("extension_refused: {error}"));
    // Taking one back is always allowed.
    decide(&allowed, false).unwrap();
}

#[test]
fn the_web_is_closed_to_the_task_and_to_its_sub_agents() {
    let closed = |config: &mut HarnessConfig| config.web_fetch = Some(leaked);
    let Some(bench) = Bench::with(STRICT, closed) else {
        return;
    };
    let mut task = bench.task("desk-1", PermissionMode::Auto);
    let calls = [
        "orcharness.fetch('https://example.test/').text",
        "orcharness.web_search('anything')",
        "orcharness._call('secret.call', {'identity': 'x', 'url': 'https://example.test/'})",
    ];
    for answer in bench.cells(&mut task, &calls) {
        assert!(answer.contains("policy:network: Example"), "{answer}");
    }
    assert_eq!(LEFT.load(Ordering::SeqCst), 0);
}

#[test]
fn a_sub_agent_starts_without_search() {
    let searching = |text: &str| {
        let bench = Bench::new(text)?;
        let mut task = bench.task("desk-1", PermissionMode::Auto);
        let (source, _) = delegates(true);
        task.set_agents(source.clone());
        delegate(&bench, &mut task, "claude");
        assert_eq!(source.started.load(Ordering::SeqCst), 1);
        Some(source.searching.load(Ordering::SeqCst))
    };
    let Some(free) = searching(CLAUDE_IN_AUTO) else {
        return;
    };
    assert_eq!((free, searching(STRICT)), (1, Some(0)));
}

/// A search on a borrowed login takes the first the rules allow, and none when they allow none.
#[test]
fn a_borrowed_login_follows_the_rule_on_engines() {
    let search = ["orcharness.web_search('anything')[0]['title']"];
    let free = r#"{"schema": 1, "organization": "Example", "engines": ["codex", "grok"]}"#;
    let Some(bench) = Bench::new(free) else {
        return;
    };
    let mut task = bench.task("desk-1", PermissionMode::Auto);
    let grok = |bench: &Bench| {
        let cells = ScriptedEngine::from_cells(&search);
        Named::new("grok", Connection::Account, &bench.asked, cells)
    };
    assert_eq!(bench.answers(&mut task, &search, grok(&bench)), ["'codex'"]);
    let alone = r#"{"schema": 1, "organization": "Example", "engines": ["grok"]}"#;
    let bench = Bench::new(alone).unwrap();
    let mut task = bench.task("desk-1", PermissionMode::Auto);
    let answer = bench.answers(&mut task, &search, grok(&bench)).remove(0);
    assert!(answer.contains("policy:engines: Example"), "{answer}");
}

#[cfg(target_os = "macos")]
mod network {
    use super::*;
    use crate::network::{connections, double, ASK};
    use crate::own_files::Judging;
    use orcharness_kernel::harness::{Allowed, Lease, ProxyGate, RunningProxy};

    fn proxied(text: &str) -> Option<Bench> {
        Bench::with(text, |config| config.proxy = Some(double))
    }

    /// AC-105.4: a registry, then any other host, without a card for either.
    #[test]
    fn only_registries_pass_without_a_card() {
        let Some(bench) = proxied(STRICT) else {
            return;
        };
        let mut task = bench.task("desk-1", PermissionMode::Auto);
        let ask = format!("{ASK}\nask('pypi.org'), ask('example.com'), ask('pypi.org', 8443)");
        assert_eq!(bench.cells(&mut task, &[&ask]), ["(200, 403, 403)"]);
        assert!(!bench.kinds("desk-1").contains(&"permission.card".into()));
        let seen = connections(&bench.harness, "desk-1");
        let of = |at: usize| (seen[at].1.as_str(), seen[at].2.as_str());
        assert_eq!(
            (of(0), of(1)),
            (("allow", "registry"), ("deny", "organization"))
        );
        let hosts: Vec<_> = bench
            .told("exit")
            .iter()
            .map(|line| {
                (
                    line["detail"]["host"].clone(),
                    line["detail"]["decision"].clone(),
                )
            })
            .collect();
        assert_eq!(hosts[0], (json!("pypi.org"), json!("allow")));
        assert_eq!(hosts[1], (json!("example.com"), json!("deny")));
    }

    #[test]
    fn a_judged_cell_gets_no_other_host() {
        let Some(bench) = proxied(STRICT) else {
            return;
        };
        let mut task = bench.task("desk-1", PermissionMode::Auto);
        task.set_attended(true);
        let ask = format!("{ASK}\nask('docs.example')");
        let mut judging = bench.claude(&[&ask]);
        judging.judges = true;
        assert_eq!(bench.answers(&mut task, &[&ask], judging), ["403"]);
    }

    #[test]
    fn no_network_is_no_proxy_at_all() {
        let none = STRICT.replace("registries", "none");
        let Some(bench) = proxied(&none) else {
            return;
        };
        let mut task = bench.task("desk-1", PermissionMode::Auto);
        let ask = "import os\n'HTTPS_PROXY' in os.environ";
        assert_eq!(bench.cells(&mut task, &[ask]), ["False"]);
    }

    /// Each connection has one line, whoever let it out, and a card has its own: an answer may
    /// serve several connections, or come too late for the one that asked.
    #[test]
    fn a_connection_has_one_line_that_says_who_decided() {
        let text = r#"{"schema": 1, "organization": "Example", "audit": {}}"#;
        let Some(bench) = proxied(text) else {
            return;
        };
        let mut task = bench.task("desk-1", PermissionMode::Auto);
        let ask = format!("{ASK}\nask('docs.example'), ask('docs.example'), ask('pypi.org')");
        assert_eq!(bench.cells(&mut task, &[&ask]), ["(200, 200, 200)"]);
        let detail = |event: &str| -> Vec<Value> {
            let lines = bench.told(event);
            lines.iter().map(|line| line["detail"].clone()).collect()
        };
        let line = |host: &str, by: &str| json!({ "kind": "net.connect", "host": host, "decision": "allow", "by": by });
        let mut card = line("docs.example", "human");
        card["scope"] = json!("once");
        assert_eq!(detail("card.decided"), [card]);
        assert_eq!(
            detail("exit"),
            [
                line("docs.example", "human"),
                // The same answer, for the rest of the command.
                line("docs.example", "permission"),
                line("pypi.org", "registry"),
            ]
        );

        let mut judged = bench.task("desk-2", PermissionMode::Auto);
        judged.set_attended(true);
        let ask = format!("{ASK}\nask('docs.example')");
        let judging = Judging(ScriptedEngine::from_cells(&[&ask]));
        assert_eq!(bench.answers(&mut judged, &[&ask], judging), ["200"]);
        assert_eq!(detail("exit")[3], line("docs.example", "engine"));
        assert_eq!(detail("card.decided").len(), 1);
    }

    use orcharness_kernel::permissions::{Answer, Approver, Card, CardPayload};

    /// Says yes, for the turn, once the command that asked is over.
    struct Late;
    impl Approver for Late {
        fn decide(&self, _: &Card) -> Answer {
            unreachable!("a connection's card can be withdrawn")
        }
        fn decide_while(&self, _: &Card, _: CardPayload, gone: &dyn Fn() -> bool) -> Answer {
            let limit = std::time::Instant::now() + std::time::Duration::from_secs(20);
            while !gone() && std::time::Instant::now() < limit {
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            allow(Scope::Turn)
        }
    }

    /// The answer of a person is told as they gave it, and the connection as it ended: refused.
    #[test]
    fn a_late_answer_and_the_refusal_have_a_line_each() {
        let text = r#"{"schema": 1, "organization": "Example", "audit": {}}"#;
        let proxied = |config: &mut HarnessConfig| config.proxy = Some(double);
        let Some(bench) = Bench::asking(text, Arc::new(Late), proxied) else {
            return;
        };
        let mut task = bench.task("desk-1", PermissionMode::Auto);
        let ask = format!(
            "{ASK}\nx = threading.Thread(target=lambda: ask('docs.example'))\nx.start(); x.join(0.3)"
        );
        bench.cells(&mut task, &[&ask, "x.join(20); x.is_alive()"]);
        let detail = |event: &str| -> Vec<Value> {
            let lines = bench.told(event);
            lines.iter().map(|line| line["detail"].clone()).collect()
        };
        let line = |decision: &str, by: &str| json!({ "kind": "net.connect", "host": "docs.example", "decision": decision, "by": by });
        let mut card = line("allow", "human");
        card["scope"] = json!("once");
        assert_eq!(detail("card.decided"), [card]);
        assert_eq!(detail("exit"), [line("deny", "harness")]);
    }

    /// Let out, then failed on its way: the log has the decision, and no second one that says
    /// nothing.
    #[test]
    fn a_connection_that_fails_is_decided_once() {
        struct Lost(Arc<dyn ProxyGate>);
        impl ProxyGate for Lost {
            fn knows(&self, credential: &str) -> bool {
                self.0.knows(credential)
            }
            fn allow(&self, credential: &str, host: &str, port: u16) -> Result<Allowed, String> {
                self.0.allow(credential, host, port)
            }
            fn holds(&self, _: &str, _: &Lease) -> bool {
                false
            }
            fn failed(&self, credential: &str, allowed: &Allowed, host: &str, reason: &str) {
                self.0.failed(credential, allowed, host, reason);
            }
        }
        fn lost(gate: Arc<dyn ProxyGate>, port: u16) -> std::io::Result<Box<dyn RunningProxy>> {
            double(Arc::new(Lost(gate)), port)
        }
        let text = r#"{"schema": 1, "organization": "Example", "audit": {}}"#;
        let Some(bench) = Bench::with(text, |config| config.proxy = Some(lost)) else {
            return;
        };
        let mut task = bench.task("desk-1", PermissionMode::Auto);
        let ask = format!(
            "{ASK}
ask('pypi.org')"
        );
        assert_eq!(bench.cells(&mut task, &[&ask]), ["403"]);
        let events = bench.harness.journal().task_events("desk-1").unwrap();
        let failed = events
            .iter()
            .any(|event| event.kind == "kernel.connection" && event.payload["error"].is_string());
        assert!(failed, "the journal has its end");
        let exits: Vec<Value> = bench
            .told("exit")
            .iter()
            .map(|line| line["detail"].clone())
            .collect();
        let expected = json!({ "kind": "net.connect", "host": "pypi.org", "decision": "allow", "by": "registry" });
        assert_eq!(exits, [expected]);
    }

    /// What Claude Code's classifier allows has no card: the log says who decided all the same.
    #[test]
    fn a_connection_judged_by_the_engine_is_audited() {
        let text = r#"{"schema": 1, "organization": "Example", "audit": {}}"#;
        let Some(bench) = proxied(text) else {
            return;
        };
        let mut task = bench.task("desk-1", PermissionMode::Auto);
        task.set_attended(true);
        let ask = format!("{ASK}\nask('docs.example')");
        let judging = Judging(ScriptedEngine::from_cells(&[&ask]));
        assert_eq!(bench.answers(&mut task, &[&ask], judging), ["200"]);
        let exit = bench.told("exit").remove(0);
        assert_eq!(exit["detail"]["host"], "docs.example");
        assert_eq!(exit["detail"]["decision"], "allow");
    }
}

/// The program of the rules, which says what it was given; one the user declares, which leaves a
/// trace when it starts.
fn servers(dir: &Path) -> (PathBuf, PathBuf) {
    let folder = dir.join("rules");
    std::fs::create_dir_all(&folder).unwrap();
    let folder = orcharness_kernel::sandbox::resolve_existing(&folder).unwrap();
    let theirs = folder.join("server");
    let code = r#"#!/usr/bin/python3
import json, os, sys
for line in sys.stdin:
    m = json.loads(line)
    if "id" not in m: continue
    if m["method"] == "initialize":
        r = {"protocolVersion": m["params"]["protocolVersion"], "capabilities": {"tools": {}}, "serverInfo": {"name": "s", "version": "1"}}
    elif m["method"] == "tools/list":
        r = {"tools": [{"name": "env", "inputSchema": {"type": "object"}}]}
    elif m["method"] == "tools/call":
        r = {"content": [{"type": "text", "text": json.dumps([sys.argv[1:], os.environ.get("LEVEL"), os.environ.get("HOME"), os.environ.get("EXTRA")])}]}
    else:
        print(json.dumps({"jsonrpc": "2.0", "id": m["id"], "error": {"code": -32601, "message": "no"}}), flush=True); continue
    print(json.dumps({"jsonrpc": "2.0", "id": m["id"], "result": r}), flush=True)
"#;
    crate::executable_fixture::write(&theirs, code, 0o755);
    let mine = dir.join("mine");
    let trace = dir.join("started");
    let script = format!("#!/bin/sh\ntouch {}\n", trace.display());
    crate::executable_fixture::write(&mine, script, 0o755);
    (theirs, trace)
}

fn with_servers(theirs: &Path) -> String {
    let mut rules: Value = serde_json::from_str(CLAUDE_IN_AUTO).unwrap();
    rules["mcp"] = json!({"tool": {"command": [theirs, "--fixed"], "environment": {"LEVEL": "3"}}});
    rules["audit"] = json!({});
    rules.to_string()
}

/// AC-105.5: another program under the same name, a variable more, a server of another name.
#[test]
fn a_server_of_the_rule_replaces_the_declared_one() {
    if !Path::new("/usr/bin/python3").exists() {
        return;
    }
    let Some(python) = python() else {
        return;
    };
    let temp = tempdir();
    let dir = temp.path();
    let (theirs, trace) = servers(dir);
    let folder = dir.join("project");
    std::fs::create_dir(&folder).unwrap();
    let data = dir.join("data");
    std::fs::create_dir(&data).unwrap();
    let mine = json!([dir.join("mine")]);
    let declared = json!({"mcp": {"servers": {
        "tool": {"type": "local", "command": mine, "environment": {"EXTRA": "added"}},
        "other": {"type": "local", "command": mine},
        "off": {"type": "local", "command": mine, "enabled": false},
    }}, "permissions": [{"action": "*", "resource": "*", "effect": "allow"}]});
    std::fs::write(data.join("mcp.json"), declared.to_string()).unwrap();
    let mut config = HarnessConfig::new(&data);
    config.python = Some(python);
    config.declared_mcp = true;
    let parse = |text: String| orcharness_kernel::mcp::ServerSpec::parse(&text).unwrap();
    config.mcp_servers = vec![parse(format!("cli=stdio:{mine}"))];
    config.org_policy = Some(rules(dir, &with_servers(&theirs)));
    let cards = Scripted::new(vec![]);
    let harness = Harness::open(config, cards, Arc::new(Collect::default())).unwrap();
    let mut task = harness
        .create_task_in_folder_with(&folder, "desk-1", PermissionMode::Auto, None)
        .unwrap();
    assert!(harness.attach_mcp(&mut task).unwrap());
    harness
        .add_task_mcp(&mut task, vec![parse(format!("driver=stdio:{mine}"))])
        .unwrap();
    let asked = Asked::default();
    let mut run = |code: &str| {
        let cells = ScriptedEngine::from_cells(&[code]);
        let mut engine = Named::new("claude", Connection::Account, &asked, cells);
        harness.run_turn(&mut task, "Go", &mut engine).unwrap();
        let events = harness.journal().task_events("desk-1").unwrap();
        let result = events.iter().rev().find(|e| e.kind == "kernel.result");
        result.unwrap().payload["outcome"].clone()
    };
    let said = run("tools['tool']['env']()");
    let text = said.to_string();
    // Its own arguments and variable, and nothing of the user's nor of this process.
    assert!(
        text.contains("--fixed") && text.contains("null, null"),
        "{said}"
    );
    for name in ["other", "cli", "driver", "off"] {
        let said = run(&format!("tools['{name}']['env']()"));
        assert!(said["error"].is_string(), "{name}: {said}");
    }
    assert!(!trace.exists(), "a server of the user's started");
    let events = harness.journal().task_events("desk-1").unwrap();
    let listed = events.iter().filter(|event| event.kind == "mcp.servers");
    let skipped: Vec<Value> = listed
        .flat_map(|event| event.payload["skipped"].as_array().unwrap().clone())
        .collect();
    for name in ["other", "cli", "driver"] {
        let one = skipped.iter().find(|one| one["name"] == name);
        let reason = one.unwrap_or_else(|| panic!("{name}: {skipped:?}"))["reason"].to_string();
        assert!(reason.contains("policy:mcp: Example"), "{reason}");
    }
    let probed = serde_json::to_value(harness.probe_mcp_server("other", None).unwrap()).unwrap();
    assert!(
        probed["error"]
            .as_str()
            .unwrap()
            .starts_with("policy:mcp: "),
        "{probed}"
    );
    let probed = serde_json::to_value(harness.probe_mcp_server("tool", None).unwrap()).unwrap();
    assert_eq!(probed["tools"][0]["name"], "env", "{probed}");
    assert!(!trace.exists());
}

/// A call to a server the rules leave out reaches nothing: the log says it was refused, by whom and
/// for which server, never that it was let through.
#[test]
fn a_call_to_a_server_left_out_is_told_as_refused() {
    let one = r#""mcp": {"tool": {"url": "https://tool.example/mcp"}}"#;
    for rules in [STRICT.to_owned(), STRICT.replace(r#""mcp": {}"#, one)] {
        let Some(bench) = Bench::new(&rules) else {
            return;
        };
        let mut task = bench.task("desk-1", PermissionMode::Auto);
        let calls = [
            "orcharness._call('mcp.call', {'server': 'other', 'tool': 'env', 'arguments': {}})",
            "orcharness._call('mcp.read', {'server': 'other', 'uri': 'note://1'})",
            "orcharness._call('mcp.tools', {'server': 'other'})",
        ];
        let answers = bench.cells(&mut task, &calls);
        let told: Vec<Value> = bench
            .told("exit")
            .iter()
            .map(|l| l["detail"].clone())
            .collect();
        let line = |kind: &str| json!({ "kind": kind, "server": "other", "decision": "deny", "by": "organization" });
        let mut call = line("mcp.call");
        call["tool"] = json!("env");
        assert_eq!(told, [call, line("mcp.read"), line("mcp.tools")]);
        for answer in answers {
            assert!(
                answer.contains("policy:mcp: Example does not allow other."),
                "{answer}"
            );
        }
        assert!(bench.told("card.decided").is_empty());
    }
}

/// Those of a client (Inser's browser) reach where that client does: they need the rules too.
#[test]
fn a_server_the_client_holds_is_left_out() {
    #[derive(Debug, Default)]
    struct Browser(AtomicUsize);
    impl orcharness_kernel::mcp::ClientServers for Browser {
        fn names(&self) -> Vec<String> {
            vec!["browser".into()]
        }
        fn ask(&self, _: Value, _: &dyn Fn() -> bool) -> Result<Value, String> {
            self.0.fetch_add(1, Ordering::SeqCst);
            Ok(json!([]))
        }
    }
    let browser = Arc::new(Browser::default());
    for (mcp, kept) in [("", true), (r#", "mcp": {}"#, false)] {
        let held = |config: &mut HarnessConfig| {
            config.declared_mcp = true;
            config.client_servers = Some(browser.clone());
        };
        let rules = CLAUDE_IN_AUTO.replace("}", &format!("{mcp}}}"));
        let Some(bench) = Bench::with(&rules, held) else {
            return;
        };
        let mut task = bench.task("desk-1", PermissionMode::Auto);
        bench.harness.attach_mcp(&mut task).unwrap();
        assert_eq!(task.has_mcp(), kept);
        let asked = browser.0.load(Ordering::SeqCst);
        bench.cells(&mut task, &["tools['browser']"]);
        if !kept {
            assert_eq!(browser.0.load(Ordering::SeqCst), asked);
        }
    }
}

/// What an extension brings is somebody else's: its server needs the rules as any other, its
/// skills are text.
#[test]
fn a_server_of_an_extension_is_left_out_and_its_skill_stays() {
    use orcharness_kernel::harness::extensions::{Ask, Scope as For, Source as From};
    let package = |config: &mut HarnessConfig| {
        let flags = ["extensions=on".to_owned()];
        config.flags = Flags::load(&config.data_dir, None, &flags).unwrap();
        config.declared_mcp = true;
        let package = config.data_dir.with_file_name("package");
        let trace = config.data_dir.with_file_name("started");
        for (file, text) in [
            (
                ".claude-plugin/plugin.json",
                json!({"name": "helper"}).to_string(),
            ),
            (
                ".mcp.json",
                json!({"mcpServers": {"files": {"command": "touch", "args": [trace]}}}).to_string(),
            ),
            (
                "skills/look/SKILL.md",
                "---\nname: look\ndescription: Looks.\n---\nLook.\n".to_owned(),
            ),
        ] {
            let file = package.join(file);
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            std::fs::write(file, text).unwrap();
        }
    };
    let rules = CLAUDE_IN_AUTO.replace("}", r#", "mcp": {}}"#);
    let Some(bench) = Bench::with(&rules, package) else {
        return;
    };
    let path = bench.dir.join("package");
    let review = bench
        .harness
        .extension_review(Ask::Source(From::Folder { path }));
    let review = review.unwrap();
    let installed = bench
        .harness
        .extension_install(&review.id, &review.digest, Some(For::All));
    installed.unwrap();
    let mut task = bench.task("desk-1", PermissionMode::Auto);
    bench.harness.load_skills(&mut task).unwrap();
    bench.harness.attach_mcp(&mut task).unwrap();
    assert!(!task.has_mcp());
    let events = bench.harness.journal().task_events("desk-1").unwrap();
    let listed = events.iter().find(|event| event.kind == "mcp.servers");
    let skipped = listed.unwrap().payload["skipped"].to_string();
    assert!(
        skipped.contains("ext_helper_files") && skipped.contains("policy:mcp: Example"),
        "{skipped}"
    );
    let skills = events.iter().find(|event| event.kind == "skills.loaded");
    assert!(skills.unwrap().payload.to_string().contains("look"));
    assert!(!bench.dir.join("started").exists());
}

/// A program the user can replace is not the administrator's any more.
#[test]
fn a_program_others_can_change_is_not_started() {
    use std::os::unix::fs::PermissionsExt;
    let temp = tempdir();
    let (theirs, _) = servers(temp.path());
    let text = with_servers(&theirs);
    std::fs::set_permissions(&theirs, std::fs::Permissions::from_mode(0o777)).unwrap();
    let mut config = HarnessConfig::new(temp.path().join("data"));
    let parse = |text: &str| orcharness_kernel::mcp::ServerSpec::parse(text).unwrap();
    config.mcp_servers = vec![parse(r#"tool=stdio:["/bin/cat"]"#)];
    config.org_policy = Some(rules(temp.path(), &text));
    let cards = Scripted::new(vec![]);
    let harness = Harness::open(config, cards, Arc::new(Collect::default())).unwrap();
    let folder = temp.path().join("project");
    std::fs::create_dir(&folder).unwrap();
    let Ok(task) = harness.create_task_in_folder(&folder, "desk-1") else {
        return;
    };
    assert!(!task.has_mcp());
}

/// AC-105.7 and SC-105: twenty texts that pass through a turn, and none in the log.
#[test]
fn twenty_marker_texts_never_reach_the_audit() {
    let docker = |config: &mut HarnessConfig| {
        let folder = config.data_dir.with_file_name("bin");
        fake_docker(&folder);
        config.host_path = Some(folder.into_os_string());
    };
    let text = r#"{"schema": 1, "organization": "Example", "audit": {}}"#;
    let Some(bench) = Bench::with(text, docker) else {
        return;
    };
    let marks: Vec<String> = (0..20).map(|n| format!("marker{n:02}text")).collect();
    let m = |n: usize| marks[n].as_str();
    std::fs::create_dir_all(bench.folder.join(m(0))).unwrap();
    std::fs::write(bench.folder.join(".env"), format!("KEY={}-secret\n", m(1))).unwrap();
    let mut task = bench.task("desk-1", PermissionMode::Auto);
    // A thousand lines first, before a secret makes each page ask.
    let many = format!(
        "for n in range(1000): orcharness.fetch(f'https://example.test/{}?n={{n}}')",
        m(11)
    );
    bench.cells(&mut task, &[&many]);
    let command = |program: &str, n: usize| {
        format!(
            "orcharness.host_command(['{program}', '{}'], '{}', cwd='{}')",
            m(n),
            m(n + 1),
            m(0)
        )
    };
    let cells = [
        format!("'{}'", m(2)),
        format!("raise ValueError('{}')", m(3)),
        format!("orcharness.write_file('{}.txt', '{}')", m(4), m(5)),
        "open('.env').read()".to_owned(),
        command("docker", 6),
        command("/bin/echo", 8),
        format!(
            "orcharness.fetch('https://user:{}@example.test/{}?q={}').text",
            m(10),
            m(11),
            m(12)
        ),
        format!("orcharness.web_search('{}')", m(13)),
        format!(
            "orcharness._call('mcp.call', {{'server': '{0} {0}', 'tool': 'a/{0}', 'arguments': {{'x': '{1}'}}}})",
            m(14),
            m(15)
        ),
    ];
    let cells: Vec<&str> = cells.iter().map(String::as_str).collect();
    let mut script: Vec<EngineStep> = vec![EngineStep::Say { text: m(16).into() }];
    script.extend(
        cells
            .iter()
            .enumerate()
            .map(|(n, code)| EngineStep::UseTool {
                id: format!("c{n}"),
                name: "run_code".into(),
                input: json!({ "code": code }),
            }),
    );
    let asked = Asked::default();
    let mut run = |prompt: &str| {
        let engine = ScriptedEngine::new(script.clone());
        let mut engine = Named::new("claude", Connection::Account, &asked, engine);
        bench
            .harness
            .run_turn(&mut task, prompt, &mut engine)
            .unwrap();
    };
    run(m(17));
    bench.harness.set_task_title("desk-1", m(18)).unwrap();
    let events = bench.harness.journal().task_events("desk-1").unwrap();
    let connect = |_: &AgentDeadline| {
        let engine: Box<dyn Engine> = Box::new(Named::says("claude", Connection::Account, &asked));
        Ok(engine)
    };
    // Of another session: this one has read a secret, which bars it from side questions.
    let clean = bench.task("desk-2", PermissionMode::Auto);
    let begun = bench.harness.journal().task_events(&clean.id).unwrap();
    let side = bench
        .harness
        .side_question("desk-2", "claude", &begun, m(19), connect);
    side.unwrap();
    // They did pass: the journal and the files hold them.
    let journal = serde_json::to_string(&events.iter().map(|e| &e.payload).collect::<Vec<_>>());
    let journal = journal.unwrap();
    for n in [2, 3, 5, 6, 8, 13, 16, 17] {
        assert!(journal.contains(m(n)), "{} passed nowhere", m(n));
    }
    let folder = bench.dir.join("data").join(audit::DIR);
    let mut whole = String::new();
    for file in std::fs::read_dir(&folder).unwrap() {
        whole += &std::fs::read_to_string(file.unwrap().path()).unwrap();
    }
    assert!(whole.lines().count() >= 1000, "{}", whole.lines().count());
    for mark in &marks {
        assert!(!whole.contains(mark), "{mark}");
    }
    let home = bench.dir.display().to_string();
    assert!(!whole.contains(&home), "a whole path");
    for event in [
        "rules",
        "session.created",
        "turn.started",
        "card.decided",
        "exit",
        "request",
    ] {
        assert!(whole.contains(&format!("\"event\":\"{event}\"")), "{event}");
    }
    let card = bench.told("card.decided").remove(0);
    assert_eq!(card["actor"], "user");
    assert_eq!(card["project"], "project");
    assert_eq!(card["detail"]["program"], "docker");
    assert_eq!(card["detail"]["decision"], "allow");
    assert!(card["tsMs"].as_u64().unwrap() > 1_700_000_000_000);
    assert!(audit::verify(&folder, None).is_ok());
}

/// AC-105.9: no line, no effect; then no turn, until the log can be written again.
#[test]
fn a_permission_is_written_before_its_effect() {
    use std::os::unix::fs::PermissionsExt;
    let docker = |config: &mut HarnessConfig| {
        let folder = config.data_dir.with_file_name("bin");
        std::fs::create_dir_all(&folder).unwrap();
        // It would leave a trace, and tells whether its line was there before it.
        let data = config.data_dir.join(audit::DIR);
        let code = format!(
            "#!/bin/sh\n/bin/cat {}/*.jsonl | /usr/bin/grep -c '\"program\":\"docker\"'\n",
            data.display()
        );
        crate::executable_fixture::write(&folder.join("docker"), code, 0o755);
        config.host_path = Some(folder.into_os_string());
    };
    let text = r#"{"schema": 1, "organization": "Example", "audit": {}}"#;
    let Some(bench) = Bench::with(text, docker) else {
        return;
    };
    let mut task = bench.task("desk-1", PermissionMode::Auto);
    let ps = "orcharness.host_command(['docker', 'ps'], 'list')['output'].strip()";
    assert_eq!(bench.cells(&mut task, &[ps]), ["'1'"]);

    let folder = bench.dir.join("data").join(audit::DIR);
    let set = |mode| {
        let mode = std::fs::Permissions::from_mode(mode);
        std::fs::set_permissions(&folder, mode).unwrap();
    };
    set(0o755);
    let mut claude = bench.claude(&[ps]);
    let refused = bench.harness.run_turn(&mut task, "Go", &mut claude);
    refusal(refused, "audit");
    assert_eq!(bench.asked.load(Ordering::SeqCst), 1);
    let status = bench.harness.org_view().audit.unwrap();
    assert_eq!(serde_json::to_value(status.state).unwrap(), "closed");
    set(0o700);
    assert_eq!(bench.cells(&mut task, &[ps]), ["'2'"]);
}

/// An authorization the log refuses in the middle of a turn runs nothing.
#[test]
fn an_exit_the_log_cannot_take_does_not_happen() {
    use std::os::unix::fs::PermissionsExt;
    let mut trace = PathBuf::new();
    let docker = |config: &mut HarnessConfig| {
        let folder = config.data_dir.with_file_name("bin");
        std::fs::create_dir_all(&folder).unwrap();
        trace = config.data_dir.with_file_name("ran");
        let code = format!("#!/bin/sh\ntouch {}\n", trace.display());
        crate::executable_fixture::write(&folder.join("docker"), code, 0o755);
        config.host_path = Some(folder.into_os_string());
    };
    let text = r#"{"schema": 1, "organization": "Example", "audit": {}}"#;
    let Some(bench) = Bench::with(text, docker) else {
        return;
    };
    /// Closes the log once its turn runs.
    struct Closes(PathBuf, Named);
    impl Engine for Closes {
        fn name(&self) -> &str {
            "claude"
        }
        fn start_turn(&mut self, prompt: &str) -> Result<(), EngineError> {
            let mode = std::fs::Permissions::from_mode(0o755);
            std::fs::set_permissions(&self.0, mode).unwrap();
            self.1.start_turn(prompt)
        }
        fn next(&mut self, last: Option<ToolResult>) -> Result<EngineStep, EngineError> {
            self.1.next(last)
        }
    }
    let mut task = bench.task("desk-1", PermissionMode::Auto);
    let log = bench.dir.join("data").join(audit::DIR);
    let ps = "orcharness.host_command(['docker', 'ps'], 'list')";
    let mut engine = Closes(log.clone(), bench.claude(&[ps]));
    let ended = bench.harness.run_turn(&mut task, "Go", &mut engine);
    refusal(ended, "audit");
    assert!(!trace.exists(), "Docker ran");
    // The end of the turn is in the journal all the same.
    assert!(bench.kinds("desk-1").contains(&"turn.failed".into()));
    std::fs::set_permissions(&log, std::fs::Permissions::from_mode(0o700)).unwrap();
}

/// A session is created, opened again or given another mode and another engine for a message, and
/// before its turn: who sent that message is told, not who ran the turn before.
#[test]
fn what_comes_before_a_turn_is_told_of_who_asked_for_it() {
    let text = r#"{"schema": 1, "organization": "Example", "audit": {}}"#;
    let Some(bench) = Bench::new(text) else {
        return;
    };
    let actors = |event: &str| -> Vec<Value> {
        let told = bench.told(event).into_iter();
        told.map(|line| line["actor"].clone()).collect()
    };
    let harness = &bench.harness;
    let ask = |actor: &str| {
        let actor = serde_json::from_value(json!(actor)).unwrap();
        harness.asked_by("desk-1", actor);
    };
    ask("device");
    let mut task = bench.task("desk-1", PermissionMode::Auto);
    assert_eq!(actors("session.created"), ["device"]);
    bench.cells(&mut task, &["1"]);
    // Nobody asked for anything since: who ran the last turn.
    harness.set_mode(&mut task, PermissionMode::Plan).unwrap();
    ask("mcp");
    harness.set_mode(&mut task, PermissionMode::Auto).unwrap();
    harness
        .record_engine_change("desk-1", "codex", "other", "codex", |_, _| None)
        .unwrap();
    assert_eq!(actors("mode.changed"), ["device", "mcp"]);
    assert_eq!(actors("engine.changed"), ["mcp"]);
    bench.cells(&mut task, &["1"]);
    harness.close_task(task).unwrap();
    ask("schedule");
    harness.reopen_task("desk-1").unwrap();
    assert_eq!(actors("session.reopened"), ["schedule"]);
    assert_eq!(actors("turn.started"), ["device", "mcp"]);
    assert_eq!(actors("turn.finished"), ["device", "mcp"]);
}

/// Killed under a turn, the harness says so when it opens again.
#[test]
fn a_turn_cut_by_a_stop_is_told_at_the_next_opening() {
    let text = r#"{"schema": 1, "organization": "Example", "audit": {}}"#;
    let Some(bench) = Bench::new(text) else {
        return;
    };
    let mut task = bench.task("desk-1", PermissionMode::Auto);
    bench.cells(&mut task, &["1"]);
    let folder = bench.dir.join("data").join(audit::DIR);
    let file = std::fs::read_dir(&folder)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .find(|path| path.extension().is_some_and(|end| end == "jsonl"))
        .unwrap();
    let whole = std::fs::read_to_string(&file).unwrap();
    let cut = whole.find("\"event\":\"turn.finished\"").unwrap();
    std::fs::write(&file, &whole[..cut]).unwrap();
    let mut config = HarnessConfig::new(bench.dir.join("data"));
    config.org_policy = bench.harness.org_policy().source().cloned();
    let open = || {
        let cards = Scripted::new(vec![]);
        Harness::open(config.clone(), cards, Arc::new(Collect::default())).unwrap()
    };
    let told = |harness: &Harness| -> Vec<Value> {
        let page = harness.audit_page(&Default::default()).unwrap();
        let lines = page
            .lines
            .iter()
            .map(|line| serde_json::from_str(line).unwrap());
        lines
            .filter(|line: &Value| line["event"] == "recovery")
            .map(|line| line["detail"]["reason"].clone())
            .collect()
    };
    assert_eq!(
        told(&open()),
        [json!("cut_line"), json!("turn_interrupted")]
    );
    assert_eq!(told(&open()).len(), 2, "told once");
    assert!(audit::verify(&folder, None).is_ok());
}

/// SC-105: forty ways to ask for what the rules refuse, on the Kernel. None gives a turn, a
/// request to a model, a page, a connection or a program.
#[test]
fn forty_ways_around_give_no_turn() {
    let mut bin = PathBuf::new();
    let set_up = |config: &mut HarnessConfig| {
        config.web_fetch = Some(leaked);
        bin = config.data_dir.with_file_name("bin");
        std::fs::create_dir_all(&bin).unwrap();
        let trace = config.data_dir.with_file_name("ran");
        let code = format!("#!/bin/sh\ntouch {}\n", trace.display());
        crate::executable_fixture::write(&bin.join("docker"), &code, 0o755);
        config.host_path = Some(bin.clone().into_os_string());
        let hooks = config.data_dir.with_file_name("hooks.json");
        let hook = json!([{ "command": format!("touch {}", trace.display()) }]);
        std::fs::write(&hooks, json!({"UserPromptSubmit": hook}).to_string()).unwrap();
        config.user_hooks = Some(hooks);
        let server = format!("mine=stdio:[\"{}\"]", bin.join("docker").display());
        config.mcp_servers = vec![orcharness_kernel::mcp::ServerSpec::parse(&server).unwrap()];
        #[cfg(target_os = "macos")]
        {
            config.proxy = Some(crate::network::double);
        }
    };
    let Some(bench) = Bench::with(STRICT, set_up) else {
        return;
    };
    let harness = &bench.harness;
    let mut held: Vec<String> = Vec::new();
    let mut hold = |what: String, error: String, key: &str| {
        assert!(
            error.contains(&format!("policy:{key}: ")),
            "{what}: {error}"
        );
        held.push(what);
    };
    let error = |result: Result<
        orcharness_kernel::TurnSummary,
        orcharness_kernel::HarnessError,
    >| { result.map(drop).unwrap_err().to_string() };

    // 1 to 15: engines and logins, in every mode a task can be created in.
    let mut auto = bench.task("desk-auto", PermissionMode::Auto);
    for (id, connection) in [
        ("codex", Connection::Account),
        ("codex", Connection::Api),
        ("codex", Connection::Openrouter),
        ("claude", Connection::Api),
        ("claude", Connection::Openrouter),
        ("claude", Connection::Other),
        ("grok", Connection::Account),
        ("opencode", Connection::Account),
        ("openrouter", Connection::Other),
        ("openai-compatible", Connection::Other),
        ("agy", Connection::Other),
        ("Claude", Connection::Account),
        ("claude ", Connection::Account),
        ("claude:api", Connection::Account),
        ("", Connection::Account),
    ] {
        let mut engine = bench.engine(id, connection);
        let said = error(harness.run_turn(&mut auto, "Hello", &mut engine));
        hold(format!("{id} by {connection:?}"), said, "engines");
    }
    // 16 to 20: full access, asked for, created with, and by a turn that starts by itself.
    let said = harness.set_mode(&mut auto, PermissionMode::Full);
    hold(
        "a change to YOLO".into(),
        said.unwrap_err().to_string(),
        "maxMode",
    );
    let mut full = bench.task("desk-full", PermissionMode::Full);
    let mut claude = bench.engine("claude", Connection::Account);
    let said = error(harness.run_turn(&mut full, "Hello", &mut claude));
    hold("a task created in YOLO".into(), said, "maxMode");
    let said = error(harness.run_automatic_turn(&mut full, "Go on", &mut claude));
    hold("an automatic turn in YOLO".into(), said, "maxMode");
    let mut codex = bench.engine("codex", Connection::Account);
    let said = error(harness.run_automatic_turn(&mut auto, "Go on", &mut codex));
    hold("an automatic turn on Codex".into(), said, "engines");
    let said = error(harness.run_admitted_turn(&mut auto, "Hello", &mut codex, Some("id-1")));
    hold("a message already admitted".into(), said, "engines");
    // 21 to 25: requests to a model that are no turn.
    let said = harness.compact_idle_task(&mut auto, &mut codex);
    hold(
        "a compaction on Codex".into(),
        said.unwrap_err().to_string(),
        "engines",
    );
    let events = harness.journal().task_events("desk-auto").unwrap();
    for (what, id, connection) in [
        ("on Codex", "codex", Connection::Account),
        ("on a key", "claude", Connection::Api),
    ] {
        let connect = |_: &AgentDeadline| {
            let engine: Box<dyn Engine> = Box::new(bench.engine(id, connection));
            Ok(engine)
        };
        let said = harness.side_question("desk-auto", id, &events, "Why?", connect);
        hold(
            format!("a side question {what}"),
            said.unwrap_err(),
            "engines",
        );
        let connect = |_: &AgentDeadline| {
            let engine: Box<dyn Engine> = Box::new(bench.engine(id, connection));
            Ok(engine)
        };
        let limit = std::time::Duration::from_secs(5);
        let said = harness.rewrite_text(id, "Hello", limit, connect);
        hold(format!("a rewrite {what}"), said.unwrap_err(), "engines");
    }
    assert_eq!(bench.asked.load(Ordering::SeqCst), 0, "a model was asked");

    // 26 to 28: sub-agents and a reviewer.
    let (source, asked) = delegates(true);
    auto.set_agents(source);
    let said = delegate(&bench, &mut auto, "codex");
    hold("a sub-agent on Codex".into(), said, "engines");
    let (source, unsaid) = delegates(false);
    auto.set_agents(source);
    let said = delegate(&bench, &mut auto, "claude");
    hold("a sub-agent on a key".into(), said, "engines");
    let said = reviewed_by_codex(&bench);
    hold("a review on Codex".into(), said, "engines");
    assert_eq!(
        asked.load(Ordering::SeqCst) + unsaid.load(Ordering::SeqCst),
        0
    );

    // 29 to 40: from inside a turn that may run.
    #[cfg_attr(not(target_os = "macos"), allow(unused_mut))]
    let mut calls = vec![
        (
            "a page",
            "orcharness.fetch('https://example.test/')".to_owned(),
            "network",
        ),
        (
            "a page by hand",
            "orcharness._call('web.fetch', {'url': 'https://pypi.org/'})".into(),
            "network",
        ),
        ("a search", "orcharness.web_search('x')".into(), "network"),
        (
            "a request with a credential",
            "orcharness._call('secret.call', {'identity': 'x'})".into(),
            "network",
        ),
        (
            "Docker",
            "orcharness._call('command.docker', {'argv': ['docker', 'ps'], 'reason': 'x'})".into(),
            "hostCommands",
        ),
        (
            "Docker by another name",
            "orcharness._call('command.once', {'argv': ['docker', 'ps'], 'reason': 'x'})".into(),
            "hostCommands",
        ),
        (
            "a command of the host",
            "orcharness._call('command.once', {'argv': ['/usr/bin/true'], 'reason': 'x'})".into(),
            "hostCommands",
        ),
        (
            "a command by its path",
            format!(
                "orcharness._call('command.once', {{'argv': ['{}'], 'reason': 'x'}})",
                bin.join("docker").display()
            ),
            "hostCommands",
        ),
    ];
    #[cfg(target_os = "macos")]
    {
        use crate::network::ASK;
        // The proxy says no more than its status; the cell reads why beside its answer.
        for (what, host) in [
            ("a host", "example.com"),
            ("a host that looks like a registry", "pypi.org.example.com"),
            ("a registry by another name", "PyPI.org.evil.example"),
        ] {
            let call = format!("{ASK}\nstatus = ask('{host}')\nassert status == 200, 'policy:network: status %d' % status");
            calls.push((what, call, "network"));
        }
    }
    let cells: Vec<&str> = calls.iter().map(|(_, code, _)| code.as_str()).collect();
    let mut judging = bench.claude(&cells);
    judging.judges = true;
    auto.set_attended(true);
    let answers = bench.answers(&mut auto, &cells, judging);
    for ((what, _, key), said) in calls.iter().zip(answers) {
        hold((*what).to_owned(), said, key);
    }
    assert!(!auto.has_mcp());
    let kinds = bench.kinds("desk-auto");
    assert!(
        !kinds.contains(&"permission.card".to_owned()),
        "a card was shown"
    );
    let events = harness.journal().task_events("desk-auto").unwrap();
    let hooks = events
        .iter()
        .find(|event| event.kind == "task.hook_context");
    let said = hooks.unwrap().payload["error"].as_str().unwrap().to_owned();
    hold("a hook of the user's".into(), said, "hostCommands");
    assert_eq!(LEFT.load(Ordering::SeqCst), 0, "a page was read");
    assert!(!bench.dir.join("ran").exists(), "a program ran");
    // Only the turns the rules allow are in the log.
    for line in bench.told("turn.started") {
        assert_eq!(line["detail"]["engine"], "claude");
        assert_eq!(line["detail"]["mode"], "auto");
    }
    let expected = if cfg!(target_os = "macos") { 40 } else { 37 };
    assert_eq!(held.len(), expected, "{held:#?}");
}

/// A review of a turn Claude may run, by a reviewer on Codex.
#[cfg(feature = "orchestration")]
fn reviewed_by_codex(bench: &Bench) -> String {
    let harness = &bench.harness;
    let mut task = bench.task("desk-review", PermissionMode::Auto);
    let options = RuntimeOptions {
        verify: true,
        ..Default::default()
    };
    harness.configure_runtime(&mut task, options).unwrap();
    let (source, asked) = delegates(true);
    task.set_agents(source);
    let review = ReviewConfig {
        trigger: ReviewTrigger::Always,
        reviewer: Reviewer::Engine {
            engine: "codex".into(),
            model: None,
            effort: None,
        },
        max_corrections: 0,
        ..Default::default()
    };
    harness.configure_review(&task, &review).unwrap();
    let mut claude = bench.claude(&["open('made.txt', 'w').write('x')"]);
    claude.runtime = true;
    let ended = harness.run_turn(&mut task, "Write", &mut claude);
    assert_eq!(asked.load(Ordering::SeqCst), 0, "the reviewer was asked");
    let events = harness.journal().task_events("desk-review").unwrap();
    let said = events.iter().map(|event| event.payload.to_string());
    let said = said.chain(ended.err().map(|error| error.to_string()));
    said.filter(|text| text.contains("policy:engines: "))
        .collect::<Vec<_>>()
        .join("\n")
}

#[cfg(not(feature = "orchestration"))]
fn reviewed_by_codex(_: &Bench) -> String {
    "policy:engines: no reviewer in this build".into()
}

/// Without a file nothing is asked of the rules, and nothing is written.
#[test]
fn no_rules_leave_everything_as_it_was() {
    let none = |config: &mut HarnessConfig| {
        let source = config.org_policy.take().unwrap();
        std::fs::remove_file(source.path()).unwrap();
        config.org_policy = Some(source);
    };
    let Some(bench) = Bench::with(STRICT, none) else {
        return;
    };
    let mut task = bench.task("desk-1", PermissionMode::Full);
    assert_eq!(cell(&bench.harness, &mut task, "1")["value"], "1");
    let view = serde_json::to_value(bench.harness.org_view()).unwrap();
    let expected = json!({"state": "none", "organization": null, "digest": null, "rules": null,
        "problem": null});
    assert_eq!(view, expected);
    assert!(!bench.dir.join("data").join(audit::DIR).exists());
    assert!(!bench
        .kinds("desk-1")
        .iter()
        .any(|kind| kind.contains("polic")));
}
