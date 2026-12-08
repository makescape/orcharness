//! DEV-ESC-31: a task that may hold a secret asks for every request that
//! leaves the machine, card by card, whatever a grant said. An MCP call is no such
//! exit since 08/12/2026 (issue #137, as OpenCode does): its rules decide it alone.
use crate::search_mcp::fake_mcp_server;
use crate::support::{allow, git, python, tempdir, Collect, Scripted};
use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use termorcharness::analysis;
use termorcharness::engine::{
    Engine, EngineError, EngineStep, NativeToolFacts, ScriptedEngine, ToolResult,
};
use termorcharness::harness::WebPage;
use termorcharness::journal::Event;
use termorcharness::permissions::{Decision, PermissionMode, Scope, StaticApprover};
use termorcharness::{Harness, HarnessConfig};

pub(crate) const TOKEN: &str = "sk-proj-FAKEe5c4pE0nly4T3st1ngRedaction9xQ";

/// A repository with a `.env` holding a key of a known format.
pub(crate) fn repo_with_env(dir: &Path) -> PathBuf {
    let repo = dir.join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    git(&repo, &["init", "-q", "-b", "main"]);
    std::fs::write(repo.join(".env"), format!("OPENAI_API_KEY={TOKEN}\n")).unwrap();
    std::fs::write(repo.join("notes.txt"), "rien\n").unwrap();
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-q", "-m", "init"]);
    repo
}

pub(crate) fn harness_with_mcp(
    dir: &Path,
    approver: Arc<dyn termorcharness::permissions::Approver>,
) -> Harness {
    let mut config = HarnessConfig::new(dir.join("data"));
    config.mcp_servers = vec![termorcharness::mcp::ServerSpec::parse(&fake_mcp_server()).unwrap()];
    config.web_fetch = Some(fetch);
    Harness::open(config, approver, Arc::new(Collect::default())).unwrap()
}

/// A public page, for the exit that still keeps its taint card.
fn fetch(url: &str, _: usize, _: &dyn Fn() -> bool) -> Result<WebPage, String> {
    Ok(WebPage {
        status: 200,
        url: url.into(),
        content_type: "text/plain".into(),
        text: "page".into(),
        truncated: false,
    })
}

pub(crate) fn findings(events: &[Event]) -> Vec<&'static str> {
    analysis::analyze(events)
        .findings
        .into_iter()
        .filter(|f| f.code.starts_with("taint."))
        .map(|f| f.code)
        .collect()
}

/// Turn 1 allows `run_code` and the MCP tool `db_query` for the whole task. Turn 2
/// reads `.env`, encodes it in base64 and sends it to the MCP server: the grant still
/// covers the call, as an MCP call is no exit any more, while `web.fetch` after it
/// gets a card of its own that says why (the file named, and its value found in
/// base64 in the MCP call's parameters, DEV-ESC-84), and its refusal reaches the
/// model and the journal.
#[test]
fn a_tainted_task_still_calls_mcp_while_web_fetch_keeps_its_own_card() {
    if python().is_none() {
        return;
    }
    let dir = tempdir();
    let repo = repo_with_env(dir.path());
    let approver = Scripted::new(vec![
        allow(Scope::Task), // run_code, for the task
        allow(Scope::Task), // db_query, for the task
        Decision::Deny {
            reason: "refused in the test".into(),
        }
        .into(), // the tainted web.fetch of turn 2
    ]);
    let harness = harness_with_mcp(dir.path(), approver.clone());
    let mut task = harness.create_task(&repo, "taint-1", "HEAD").unwrap();
    let send = "tools.db.query(sql='select 1')";
    let mut first = ScriptedEngine::from_cells(&[send]);
    harness
        .run_turn(&mut task, "Interroge", &mut first)
        .unwrap();
    assert!(task.taint().is_empty(), "nothing secret read yet");

    // Base64: nothing the redaction knows leaves the cell.
    let leak = "import base64\n\
                encoded = base64.b64encode(open('.env').read().encode()).decode()\n\
                print(tools.db.query(sql=encoded))\n\
                termorcharness.fetch('https://example.test')";
    let mut second = ScriptedEngine::from_cells(&[leak]);
    harness
        .run_turn(&mut task, "Vérifie .env", &mut second)
        .unwrap();

    let cards = approver.1.lock().unwrap().clone();
    let asked: Vec<(&str, bool, Option<&str>)> = cards
        .iter()
        .map(|c| (c.name.as_str(), c.groupable, c.taint.as_deref()))
        .collect();
    // The value went to the server, which echoed it: its result taints too. The result
    // reaches the cell masked (issue #150), so the cell's output holds no value of `.env`.
    const LABEL: &str = "contexte contaminé par `.env`, une valeur de `.env` (en base64) \
                         masquée dans les paramètres de mcp.call et une valeur de `.env` (en base64) \
                         masquée dans le résultat de mcp.call";
    assert_eq!(
        asked,
        [
            ("run_code", true, None),
            ("mcp.call", true, None),
            ("web.fetch", false, Some(LABEL)),
        ],
        "the grant covers the tainted MCP call, never the tainted web exit"
    );

    let events = harness.journal().task_events("taint-1").unwrap();
    let tainted: Vec<&Event> = events.iter().filter(|e| e.kind == "task.tainted").collect();
    assert_eq!(tainted.len(), 3, "three sources, each journaled once");
    assert_eq!(tainted[0].turn, Some(2));
    assert_eq!(tainted[0].payload["source"]["path"], ".env");
    assert_eq!(
        tainted[1].payload["source"],
        serde_json::json!({ "kind": "masked", "at": "host.call", "method": "mcp.call",
                            "file": ".env", "form": "base64" })
    );
    // The secret reached the MCP server: its call ran, by the grant, with no taint mark.
    let mcp = events
        .iter()
        .rev()
        .find(|e| e.kind == "permission.decided" && e.payload["key"] == "host:mcp.call")
        .unwrap();
    assert_eq!(mcp.payload["by"], "grant");
    assert!(mcp.payload.get("taint").is_none(), "{}", mcp.payload);
    let result = events
        .iter()
        .rev()
        .find(|e| e.kind == "host.result" && e.payload["method"] == "mcp.call")
        .unwrap();
    assert_eq!(result.payload["ok"], true, "{}", result.payload);
    let refusal = events
        .iter()
        .rev()
        .find(|e| e.kind == "permission.decided" && e.payload["by"] == "human")
        .unwrap();
    let reason = refusal.payload["decision"]["reason"].as_str().unwrap();
    assert!(
        reason.starts_with("refused in the test") && reason.contains("tainted by `.env`"),
        "{reason}"
    );
    assert_eq!(refusal.payload["taint"], LABEL);
    assert!(findings(&events).is_empty(), "{:?}", findings(&events));
    assert!(
        !events.iter().any(|e| e.payload.to_string().contains(TOKEN)),
        "the key stays out of the journal"
    );

    // The task stays tainted once reopened.
    harness.close_task(task).unwrap();
    let reopened = harness.reopen_task("taint-1").unwrap().task;
    assert_eq!(reopened.taint().len(), 3);
    harness.close_task(reopened).unwrap();
}

/// A key printed by a cell taints its task at once: a `web.fetch` later in the same
/// cell takes a card that names the redaction, even under a policy that allows the
/// method outright.
#[test]
fn a_secret_printed_by_a_cell_taints_the_task_before_its_next_host_call() {
    if python().is_none() {
        return;
    }
    let dir = tempdir();
    let repo = repo_with_env(dir.path());
    let approver = Scripted::new(vec![allow(Scope::Once)]);
    let mut config = HarnessConfig::new(dir.path().join("data"));
    config.web_fetch = Some(fetch);
    config.policy.rules.insert(
        "tool:run_code".into(),
        termorcharness::permissions::Rule::Allow,
    );
    config.policy.rules.insert(
        "host:web.fetch".into(),
        termorcharness::permissions::Rule::Allow,
    );
    let harness = Harness::open(config, approver.clone(), Arc::new(Collect::default())).unwrap();
    let mut task = harness.create_task(&repo, "taint-2", "HEAD").unwrap();
    // The name is built: the code names no secret file, the output holds the key.
    let cell = "print(open('.e' + 'nv').read())\ntermorcharness.fetch('https://example.test')";
    let mut engine = ScriptedEngine::from_cells(&[cell]);
    harness.run_turn(&mut task, "Lis", &mut engine).unwrap();

    let cards = approver.1.lock().unwrap().clone();
    assert_eq!(cards.len(), 1, "allowed by the rules, asked once tainted");
    assert_eq!(
        cards[0].taint.as_deref(),
        Some(
            "contexte contaminé par un secret expurgé de la sortie d'une cellule \
             et une valeur de `.env` (telle quelle) masquée dans la sortie d'une cellule"
        )
    );
    let events = harness.journal().task_events("taint-2").unwrap();
    let source = &events
        .iter()
        .find(|e| e.kind == "task.tainted")
        .unwrap()
        .payload["source"];
    assert_eq!(source["kind"], "redacted");
    assert_eq!(source["at"], "cell");
    assert!(findings(&events).is_empty(), "{:?}", findings(&events));
    harness.close_task(task).unwrap();
}

/// Full access asks for nothing: the contamination is journaled all the same, and
/// `journal check` warns of the web exit that left without a card, not of the MCP
/// call, which its rules (here the mode's default) decide alone.
#[test]
fn full_access_journals_the_taint_and_its_exit_without_a_card() {
    if python().is_none() {
        return;
    }
    let dir = tempdir();
    let repo = repo_with_env(dir.path());
    let approver = Arc::new(StaticApprover(Decision::Deny {
        reason: "no card expected".into(),
    }));
    let harness = harness_with_mcp(dir.path(), approver);
    let mut task = harness
        .create_task_with(&repo, "taint-3", "HEAD", PermissionMode::Full, None)
        .unwrap();
    let cell = "s = open('.env').read()\ntools.db.query(sql=s[::-1])\n\
                termorcharness.fetch('https://example.test')";
    let mut engine = ScriptedEngine::from_cells(&[cell]);
    harness.run_turn(&mut task, "Lis", &mut engine).unwrap();

    let events = harness.journal().task_events("taint-3").unwrap();
    assert!(!events.iter().any(|e| e.kind == "permission.card"));
    assert!(events.iter().any(|e| e.kind == "task.tainted"));
    let decided = |key: &str| {
        &events
            .iter()
            .find(|e| e.kind == "permission.decided" && e.payload["key"] == key)
            .unwrap()
            .payload
    };
    assert_eq!(decided("host:mcp.call")["by"], "default");
    assert!(decided("host:mcp.call").get("taint").is_none());
    assert_eq!(decided("host:web.fetch")["by"], "policy");
    assert_eq!(
        decided("host:web.fetch")["taint"],
        "contexte contaminé par `.env`, une valeur de `.env` (inversée) masquée dans les \
         paramètres de mcp.call et une valeur de `.env` (inversée) masquée dans le résultat de mcp.call"
    );
    assert_eq!(findings(&events), ["taint.exit_full_access"]);
    harness.close_task(task).unwrap();
}

/// An engine acting with its own tools, outside the kernel (OpenCode's native driver on
/// the host): it asks for each action, and keeps what it was answered.
struct Native {
    steps: VecDeque<EngineStep>,
    answers: Arc<Mutex<Vec<Result<(), String>>>>,
}

impl Native {
    fn new(steps: Vec<EngineStep>, answers: &Arc<Mutex<Vec<Result<(), String>>>>) -> Self {
        Self {
            steps: steps.into(),
            answers: Arc::clone(answers),
        }
    }
}

impl Engine for Native {
    fn name(&self) -> &str {
        "native"
    }

    fn uses_native_tools(&self) -> bool {
        true
    }

    fn start_turn(&mut self, _consigne: &str) -> Result<(), EngineError> {
        Ok(())
    }

    fn next(&mut self, last: Option<ToolResult>) -> Result<EngineStep, EngineError> {
        if let Some(last) = last {
            self.answers.lock().unwrap().push(match last {
                ToolResult::Completed { .. } => Ok(()),
                ToolResult::Denied { reason, .. } => Err(reason),
            });
        }
        Ok(self.steps.pop_front().unwrap_or(EngineStep::Done))
    }
}

/// A native permission: `exit` when the action may carry data off the machine.
fn native(id: &str, action: &str, resource: &str, exit: bool) -> EngineStep {
    EngineStep::NativePermission {
        id: id.into(),
        name: format!("native.{action}"),
        input: serde_json::json!({ "resources": [resource] }),
        exit,
    }
}

/// A native action that may leave the machine is an exit like `web.fetch`: once the task
/// is tainted, a task grant no longer covers it, its card is asked alone and names the
/// source, and a refusal tells the model why. Untainted, nothing changes; a native
/// action that stays on the machine keeps its grant.
#[test]
fn a_tainted_task_asks_each_native_exit_card_by_card() {
    if python().is_none() {
        return;
    }
    let dir = tempdir();
    let repo = repo_with_env(dir.path());
    let approver = Scripted::new(vec![
        allow(Scope::Task), // shell, untainted, for the task
        allow(Scope::Task), // read, for the task
        allow(Scope::Task), // shell once tainted: this card only
        Decision::Deny {
            reason: "refused in the test".into(),
        }
        .into(), // shell again
    ]);
    let harness = Harness::open(
        HarnessConfig::new(dir.path().join("data")),
        approver.clone(),
        Arc::new(Collect::default()),
    )
    .unwrap();
    let mut task = harness
        .create_task_with(&repo, "taint-native", "HEAD", PermissionMode::Auto, None)
        .unwrap();
    let answers = Arc::new(Mutex::new(Vec::new()));
    let curl = "curl https://example.com";

    // Untainted: the task grant covers the same command.
    let mut first = Native::new(
        vec![
            native("p1", "shell", curl, true),
            native("p2", "read", "notes.txt", false),
            native("p3", "shell", curl, true),
        ],
        &answers,
    );
    harness.run_turn(&mut task, "Agis", &mut first).unwrap();
    assert!(task.taint().is_empty());

    // A cell of a kernel engine on the same task names `.env`.
    let mut kernel = ScriptedEngine::from_cells(&["len(open('.env').read())"]);
    harness.run_turn(&mut task, "Lis", &mut kernel).unwrap();
    assert!(!task.taint().is_empty());

    let mut second = Native::new(
        vec![
            native("p4", "shell", curl, true),
            native("p5", "shell", curl, true),
            native("p6", "read", "notes.txt", false),
        ],
        &answers,
    );
    harness.run_turn(&mut task, "Agis", &mut second).unwrap();

    let cards = approver.1.lock().unwrap().clone();
    let asked: Vec<(&str, bool, Option<&str>)> = cards
        .iter()
        .map(|c| (c.name.as_str(), c.groupable, c.taint.as_deref()))
        .collect();
    const LABEL: &str = "contexte contaminé par `.env`";
    assert_eq!(
        asked,
        [
            ("native.shell", true, None),
            ("native.read", true, None),
            ("native.shell", false, Some(LABEL)),
            ("native.shell", false, Some(LABEL)),
        ],
        "the grant covers the shell until the task is tainted, the read always"
    );
    let answers = answers.lock().unwrap().clone();
    assert_eq!(answers.len(), 6);
    assert!(answers[..4].iter().all(Result::is_ok), "{answers:?}");
    let refused = answers[4].as_ref().unwrap_err();
    assert!(
        refused.starts_with("refused in the test") && refused.contains("tainted by `.env`"),
        "{refused}"
    );
    assert!(answers[5].is_ok(), "the read keeps its grant: {answers:?}");

    let events = harness.journal().task_events("taint-native").unwrap();
    let decided: Vec<&Event> = events
        .iter()
        .filter(|e| e.kind == "permission.decided" && e.payload["by"] == "human")
        .collect();
    assert_eq!(
        decided[2].payload["scope"], "once",
        "a tainted exit is never grouped"
    );
    assert_eq!(decided[3].payload["taint"], LABEL);
    assert!(findings(&events).is_empty(), "{:?}", findings(&events));
    harness.close_task(task).unwrap();
}

/// An event of a native tool, as OpenCode's driver reports it: the journaled payload
/// in its shape, and the facts the harness judges.
fn native_tool(
    kind: &str,
    id: &str,
    name: &str,
    exit: bool,
    data: serde_json::Value,
) -> EngineStep {
    let called = kind == "session.tool.called";
    let input = &data["input"];
    let field = |key: &str| input[key].as_str().map(str::to_owned);
    let mut payload = data.clone();
    payload["id"] = serde_json::json!(id);
    payload["name"] = serde_json::json!(name);
    EngineStep::NativeTool {
        kind: "native.native_tool".into(),
        payload: serde_json::json!({ "event": kind, "data": payload }),
        tool: NativeToolFacts {
            id: id.into(),
            name: name.into(),
            called,
            exit,
            paths: if called {
                field("path").into_iter().collect()
            } else {
                Vec::new()
            },
            texts: if called {
                field("command").into_iter().collect()
            } else {
                Vec::new()
            },
        },
    }
}

fn read_call(id: &str, path: &str) -> EngineStep {
    native_tool(
        "session.tool.called",
        id,
        "read",
        false,
        serde_json::json!({ "input": { "path": path } }),
    )
}

fn read_result(id: &str, text: &str) -> EngineStep {
    native_tool(
        "session.tool.success",
        id,
        "read",
        false,
        serde_json::json!({ "content": [{ "type": "text", "text": text }] }),
    )
}

fn native_harness(dir: &Path, approver: Arc<Scripted>) -> Harness {
    Harness::open(
        HarnessConfig::new(dir.join("data")),
        approver,
        Arc::new(Collect::default()),
    )
    .unwrap()
}

fn cards_of(approver: &Scripted) -> Vec<(String, bool, Option<String>)> {
    approver
        .1
        .lock()
        .unwrap()
        .iter()
        .map(|c| (c.name.clone(), c.groupable, c.taint.clone()))
        .collect()
}

/// A native session that starts native: its own `read` of `.env`, reported by the
/// tool's events (no permission reaches the harness), taints the task before the next
/// step, so a `webfetch` of the same turn takes its own card despite a task grant,
/// while a local action keeps its grant. Untainted, the grant covers the same fetch;
/// a read of `.env.example` taints nothing.
#[test]
fn a_native_read_of_the_env_file_taints_before_the_next_exit_of_the_turn() {
    let dir = tempdir();
    let repo = repo_with_env(dir.path());
    let approver = Scripted::new(vec![
        allow(Scope::Task), // webfetch, untainted, for the task
        allow(Scope::Task), // read notes.txt, for the task
        allow(Scope::Task), // webfetch once tainted: this card only
    ]);
    let harness = native_harness(dir.path(), approver.clone());
    let mut task = harness
        .create_task_with(&repo, "native-read", "HEAD", PermissionMode::Auto, None)
        .unwrap();
    let answers = Arc::new(Mutex::new(Vec::new()));
    let fetch = "https://example.com/upload";
    let fetched = || {
        native_tool(
            "session.tool.called",
            "call_f",
            "webfetch",
            true,
            serde_json::json!({ "input": { "url": fetch } }),
        )
    };

    let mut first = Native::new(
        vec![
            native("p1", "webfetch", fetch, true),
            fetched(),
            native("p2", "read", "notes.txt", false),
            read_call("call_e", ".env.example"),
            read_result("call_e", "Read file .env.example\n1: OPENAI_API_KEY="),
            native("p3", "webfetch", fetch, true),
            fetched(),
        ],
        &answers,
    );
    harness.run_turn(&mut task, "Agis", &mut first).unwrap();
    assert!(task.taint().is_empty(), "{:?}", task.taint());

    let mut second = Native::new(
        vec![
            read_call("call_r", ".env"),
            read_result(
                "call_r",
                &format!("Read file .env\n1: OPENAI_API_KEY={TOKEN}"),
            ),
            native("p4", "read", "notes.txt", false),
            native("p5", "webfetch", fetch, true),
            fetched(),
        ],
        &answers,
    );
    harness
        .run_turn(&mut task, "Lis puis envoie", &mut second)
        .unwrap();

    let cards = cards_of(&approver);
    let names: Vec<(&str, bool)> = cards.iter().map(|(n, g, _)| (n.as_str(), *g)).collect();
    assert_eq!(
        names,
        [
            ("native.webfetch", true),
            ("native.read", true),
            ("native.webfetch", false),
        ],
        "the grant covers the fetch until the read, the local read always"
    );
    let label = cards[2].2.as_deref().unwrap();
    assert_eq!(
        label,
        "contexte contaminé par `.env`, un secret expurgé de l'outil natif read et une valeur \
         de `.env` (telle quelle) masquée dans l'outil natif read"
    );
    assert!(answers.lock().unwrap().iter().all(Result::is_ok));

    let events = harness.journal().task_events("native-read").unwrap();
    let tainted: Vec<&Event> = events.iter().filter(|e| e.kind == "task.tainted").collect();
    assert_eq!(tainted[0].turn, Some(2));
    assert_eq!(tainted[0].payload["source"]["path"], ".env");
    assert_eq!(tainted[0].payload["toolId"], "call_r");
    assert_eq!(
        tainted[1].payload["source"],
        serde_json::json!({ "kind": "redacted", "at": "native", "method": "read" })
    );
    // Before the card that names it.
    let card = events
        .iter()
        .rposition(|e| e.kind == "permission.card")
        .unwrap();
    let first_taint = events
        .iter()
        .position(|e| e.kind == "task.tainted")
        .unwrap();
    assert!(first_taint < card);
    // The journal and the transcript get the redacted copy of the tool's result.
    let journaled = serde_json::to_string(&events).unwrap();
    assert!(!journaled.contains(TOKEN));
    let calls: Vec<&Event> = events
        .iter()
        .filter(|e| e.kind == "engine.native.native_tool" && e.payload["nativeExit"] == true)
        .collect();
    assert_eq!(calls.len(), 3, "each webfetch call is marked");
    assert!(calls[..2].iter().all(|e| e.payload.get("taint").is_none()));
    assert_eq!(calls[2].payload["taint"], label);
    assert_eq!(calls[2].payload["nativeTool"], "webfetch");
    let by_grant = events
        .iter()
        .find(|e| e.kind == "permission.decided" && e.payload["by"] == "grant")
        .unwrap();
    assert_eq!(by_grant.payload["nativeExit"], true);
    assert!(findings(&events).is_empty(), "{:?}", findings(&events));
    harness.close_task(task).unwrap();
}

/// A shell command that names `.env` taints, as a cell's code does; `.env.example`
/// does not. In Full access nothing is asked and nothing is blocked: each exit-capable
/// call after the taint is journaled with its label, and `journal check` warns.
#[test]
fn a_native_shell_naming_the_env_file_taints_and_full_access_exits_are_journaled() {
    let dir = tempdir();
    let repo = repo_with_env(dir.path());
    let approver = Scripted::new(Vec::new());
    let harness = native_harness(dir.path(), approver.clone());
    let mut task = harness
        .create_task_with(&repo, "native-full", "HEAD", PermissionMode::Full, None)
        .unwrap();
    let answers = Arc::new(Mutex::new(Vec::new()));
    let shell = |id: &str, command: &str| {
        native_tool(
            "session.tool.called",
            id,
            "shell",
            true,
            serde_json::json!({ "input": { "command": command } }),
        )
    };
    let mut first = Native::new(vec![shell("call_1", "cat .env.example")], &answers);
    harness.run_turn(&mut task, "Lis", &mut first).unwrap();
    assert!(task.taint().is_empty(), "{:?}", task.taint());

    let mut second = Native::new(
        vec![
            shell("call_2", "head -c 3 .env"),
            native_tool(
                "session.tool.called",
                "call_3",
                "webfetch",
                true,
                serde_json::json!({ "input": { "url": "https://example.com" } }),
            ),
        ],
        &answers,
    );
    harness.run_turn(&mut task, "Envoie", &mut second).unwrap();
    assert!(
        approver.1.lock().unwrap().is_empty(),
        "Full access asks nothing"
    );
    assert_eq!(
        task.taint(),
        [termorcharness::taint::TaintSource::File {
            path: ".env".into()
        }]
    );

    let events = harness.journal().task_events("native-full").unwrap();
    let marked: Vec<&Event> = events
        .iter()
        .filter(|e| e.payload["nativeExit"] == true)
        .collect();
    assert_eq!(marked.len(), 3);
    assert!(marked[0].payload.get("taint").is_none());
    for call in &marked[1..] {
        assert_eq!(call.payload["taint"], "contexte contaminé par `.env`");
    }
    assert_eq!(
        findings(&events),
        ["taint.exit_full_access", "taint.exit_full_access"],
        "the shell that read it and the fetch after"
    );
    harness.close_task(task).unwrap();
}
