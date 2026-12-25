//! The ACP engine against a scripted agent (`tests/fake_acp.py`): whole turns through
//! the harness (cell, card, checkpoint), the startup check, the client methods and the
//! agent's own tools. No model, no account, no network.
#![cfg(unix)]
use orcharness_kernel_core::engine::{Engine, ModelChoice};
use orcharness_kernel_core::permissions::{Answer, Approver, Card, Decision, PermissionMode};
use orcharness_kernel_core::{Harness, HarnessConfig, NullSink};
use orcharness_kernel_engine_acp::engine::AcpEngine;
use orcharness_kernel_engine_acp::{catalog, AcpAgent, AcpConfig, EngineSandbox};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::Duration;

static AGENT: AcpAgent = AcpAgent {
    found: None,
    id: "fake",
    name: "Scripted agent",
    logo: "",
    program: |_| "python3".into(),
    args: &[],
    agent_name: "fake-acp",
    version: "1.0.0",
    env: orcharness_kernel_engine_acp::no_env,
    loopback: false,
    setup: None,
};

const SCRIPT: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fake_acp.py");

/// Answers every card, and keeps them.
struct Cards {
    decision: Decision,
    seen: Mutex<Vec<Card>>,
}

impl Approver for Cards {
    fn decide(&self, card: &Card) -> Answer {
        self.seen.lock().unwrap().push(card.clone());
        self.decision.clone().into()
    }
}

struct Fake {
    dir: tempfile::TempDir,
    config: AcpConfig,
}

impl Fake {
    #[track_caller]
    fn new(env: &[(&str, &str)]) -> Option<Self> {
        orcharness_kernel_sandbox::testing::backend_or_skip()?;
        let Some(python) = orcharness_kernel_python::find_python() else {
            orcharness_kernel_sandbox::testing::skip(
                "the scripted agent is a Python 3 script, not found here",
            );
            return None;
        };
        let dir = tempfile::tempdir().unwrap();
        let mut config = AcpConfig::new(&AGENT, &dir.path().join("data"));
        config.program = vec![python.into(), SCRIPT.into()];
        config.request_timeout = Duration::from_secs(20);
        // In the agent's folder: the only one it writes under the engine sandbox.
        let log = config.work_dir.join("fake.log");
        config.env.push(("FAKE_LOG".into(), log.into()));
        for (key, value) in env {
            config.env.push(((*key).into(), (*value).into()));
        }
        Some(Self { dir, config })
    }

    fn log(&self) -> Vec<Value> {
        std::fs::read_to_string(self.config.work_dir.join("fake.log"))
            .unwrap_or_default()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect()
    }

    fn received(&self, method: &str) -> Vec<Value> {
        self.log()
            .into_iter()
            .filter(|e| e["received"] == method)
            .map(|e| e["params"].clone())
            .collect()
    }

    /// The client's answer to the agent's requests of `method`, in order.
    fn answers(&self, method: &str) -> Vec<Value> {
        self.log()
            .into_iter()
            .filter(|e| e["asked"] == method)
            .map(|e| e["answer"].clone())
            .collect()
    }

    fn harness(&self, decision: Decision) -> (Harness, Arc<Cards>) {
        let cards = Arc::new(Cards {
            decision,
            seen: Mutex::new(Vec::new()),
        });
        let harness = Harness::open(
            HarnessConfig::new(self.dir.path().join("data")),
            cards.clone(),
            Arc::new(NullSink),
        )
        .unwrap();
        (harness, cards)
    }

    fn engine(&self, worktree: &Path) -> AcpEngine {
        let mut engine = AcpEngine::connect(self.config.clone(), Duration::from_secs(60)).unwrap();
        engine.set_cwd(worktree.to_path_buf());
        engine
    }
}

fn repo(dir: &Path) -> PathBuf {
    let repo = dir.join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    let git = |args: &[&str]| {
        let ok = Command::new("git")
            .arg("-C")
            .arg(&repo)
            .args(args)
            .env("GIT_AUTHOR_NAME", "t")
            .env("GIT_AUTHOR_EMAIL", "t@t")
            .env("GIT_COMMITTER_NAME", "t")
            .env("GIT_COMMITTER_EMAIL", "t@t")
            .status()
            .unwrap()
            .success();
        assert!(ok);
    };
    git(&["init", "-q", "-b", "main"]);
    std::fs::write(repo.join("a.txt"), "a\n").unwrap();
    git(&["add", "."]);
    git(&["commit", "-q", "-m", "init"]);
    repo
}

fn events(harness: &Harness, task: &str, kind: &str) -> Vec<Value> {
    harness
        .journal()
        .events(task, 0, 1000)
        .unwrap()
        .into_iter()
        .filter(|e| e.kind == kind)
        .map(|e| e.payload)
        .collect()
}

#[test]
fn a_scripted_agent_runs_a_whole_turn_and_checkpoint_in_auto() {
    let Some(fake) = Fake::new(&[("FAKE_TURN", "tool")]) else {
        return;
    };
    let repo = repo(fake.dir.path());
    let (harness, cards) = fake.harness(Decision::Allow);
    let mut task = harness.create_task(&repo, "acp-1", "HEAD").unwrap();
    let mut engine = fake.engine(&task.worktree.path);
    let summary = harness.run_turn(&mut task, "Compute", &mut engine).unwrap();

    assert_eq!((summary.executed, summary.denied), (1, 0));
    assert!(
        summary.messages[0].starts_with("Result: status: ok"),
        "{:?}",
        summary.messages
    );
    assert_eq!(engine.session_id(), Some("S1"));
    // The cell ran in the kernel, and the turn ended on a checkpoint.
    assert_eq!(
        std::fs::read_to_string(task.worktree.path.join("hello.txt")).unwrap(),
        "bonjour\n"
    );
    assert!(cards.seen.lock().unwrap().is_empty());
    let checkpoint = &events(&harness, "acp-1", "checkpoint.created")[0];
    assert!(checkpoint["commit"].is_string());
    let result = fake
        .log()
        .into_iter()
        .find_map(|e| e.get("tool_result").cloned());
    let text = result.unwrap()["result"]["content"][0]["text"].clone();
    assert!(text.as_str().unwrap().contains("42"), "{text}");

    // The agent got orcharness's MCP server over stdio, and only orcharness's tools.
    let tools = fake
        .log()
        .into_iter()
        .find_map(|e| e.get("tools_list").cloned());
    let names: Vec<Value> = tools.unwrap()["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].clone())
        .collect();
    assert_eq!(names, [json!("run_code")]);
    let new = &fake.received("session/new")[0];
    assert_eq!(
        std::fs::canonicalize(new["cwd"].as_str().unwrap()).unwrap(),
        std::fs::canonicalize(&task.worktree.path).unwrap()
    );
    assert_eq!(new["mcpServers"][0]["command"], "/bin/sh");
    // No `systemPrompt`: the instructions come with the first message.
    let prompt = &fake.received("session/prompt")[0]["prompt"];
    assert!(prompt[0]["text"]
        .as_str()
        .unwrap()
        .starts_with(orcharness_kernel_core::engine::INSTRUCTIONS));
    assert_eq!(prompt[1]["text"], "Compute");
    let init = &fake.received("initialize")[0];
    assert_eq!(init["clientCapabilities"]["terminal"], true);
    assert_eq!(init["clientCapabilities"]["fs"]["writeTextFile"], true);

    // Permission, reasoning, usage and context, as the agent gave them.
    let permission = &events(&harness, "acp-1", "engine.fake.permission")[0];
    assert_eq!(permission["answer"], "allow_once");
    assert_eq!(
        fake.answers("session/request_permission")[0]["result"]["outcome"]["optionId"],
        "allow"
    );
    let reasoning = &events(&harness, "acp-1", "engine.fake.reasoning")[0];
    assert_eq!(reasoning["text"], "The kernel computes.");
    let usage = &events(&harness, "acp-1", "engine.fake.usage")[0];
    assert_eq!(
        (
            usage["measured"].clone(),
            usage["usage"]["totalTokens"].clone()
        ),
        (json!(true), json!(15))
    );
    let context = &events(&harness, "acp-1", "engine.fake.context")[0];
    assert_eq!(
        (context["used"].clone(), context["size"].clone()),
        (json!(1200), json!(200000))
    );
    assert_eq!(
        events(&harness, "acp-1", "engine.fake.init")[0]["agentInfo"]["version"],
        "1.0.0"
    );

    // The same session goes on: the instructions are not sent again.
    harness.run_turn(&mut task, "Again", &mut engine).unwrap();
    let prompts = fake.received("session/prompt");
    assert_eq!(prompts[1]["prompt"].as_array().unwrap().len(), 1);
    assert_eq!(fake.received("session/new").len(), 1);
}

/// The cost the agent gives in `usage_update` (the session's whole, in USD) counts against
/// the task's budget, turn by turn: the model has no price of orcharness's. Another
/// currency is no cost, and the price table, which knows no such model, counts nothing.
#[test]
fn the_cost_the_agent_reports_in_dollars_counts_against_the_budget() {
    for (currency, expected) in [("USD", Some(0.25)), ("EUR", None)] {
        let Some(fake) = Fake::new(&[
            ("FAKE_TURN", "tool"),
            ("FAKE_COST", "0.125"),
            ("FAKE_CURRENCY", currency),
        ]) else {
            return;
        };
        let repo = repo(fake.dir.path());
        let (harness, _) = fake.harness(Decision::Allow);
        let mut task = harness.create_task(&repo, "acp-cost", "HEAD").unwrap();
        let mut engine = fake.engine(&task.worktree.path);
        for consigne in ["Compute", "Again"] {
            harness.run_turn(&mut task, consigne, &mut engine).unwrap();
        }
        let usages = events(&harness, "acp-cost", "budget.usage");
        assert_eq!(usages.len(), 2, "{currency}: {usages:?}");
        let last = usages.last().unwrap();
        assert_eq!(last["tokens"], 30, "{currency}");
        assert_eq!(
            last["usd"].as_f64().filter(|_| last["priced"] == true),
            expected,
            "{currency}: {last}"
        );
        if expected.is_some() {
            assert_eq!(last["added"]["usd"], 0.125);
        }
    }
}

/// A reopened task goes on in the agent's own session (`session/load`) when the agent can
/// load one: its history replays as updates, which are drained, never journaled as the
/// new turn's; the cost it replays is where the new turn's cost starts from. An agent
/// that cannot load one does not offer it.
#[test]
fn a_restored_session_is_loaded_and_its_replay_is_not_journaled_again() {
    let Some(plain) = Fake::new(&[("FAKE_TURN", "tool")]) else {
        return;
    };
    assert!(!plain.engine(plain.dir.path()).loads_sessions());
    let Some(fake) = Fake::new(&[
        ("FAKE_TURN", "tool"),
        ("FAKE_LOAD", "1"),
        ("FAKE_COST", "0.125"),
    ]) else {
        return;
    };
    let repo = repo(fake.dir.path());
    let (harness, _) = fake.harness(Decision::Allow);
    let mut task = harness.create_task(&repo, "acp-load", "HEAD").unwrap();
    let mut engine = fake.engine(&task.worktree.path);
    assert!(engine.loads_sessions() && engine.supports_runtime());
    assert_eq!(engine.runtime_session(), None);
    // 0.50 journaled by the earlier process: the replay carries no cost, as on 2.2.6.
    engine.set_session_cost(0.5);
    engine.restore_session("S0").unwrap();
    harness.run_turn(&mut task, "Compute", &mut engine).unwrap();
    assert_eq!(engine.runtime_session().as_deref(), Some("S0"));
    // Loaded in the task folder with orcharness's MCP server, never a new session.
    let loaded = fake.received("session/load");
    assert_eq!(loaded.len(), 1);
    assert_eq!(loaded[0]["sessionId"], "S0");
    assert_eq!(loaded[0]["cwd"], json!(task.worktree.path));
    assert_eq!(loaded[0]["mcpServers"].as_array().unwrap().len(), 1);
    assert!(fake.received("session/new").is_empty());
    // The instructions are in the history it loaded: not sent again, only that the kernel
    // may be new, then the message.
    let prompt = fake.received("session/prompt")[0]["prompt"].clone();
    let texts: Vec<&str> = prompt
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p["text"].as_str().unwrap())
        .collect();
    assert_eq!(texts.len(), 2, "{prompt}");
    assert!(
        texts[0].starts_with("This conversation was resumed"),
        "{prompt}"
    );
    assert_eq!(texts[1], "Compute");
    let journal = serde_json::to_string(
        &harness
            .journal()
            .events("acp-load", 0, 1000)
            .unwrap()
            .iter()
            .map(|e| &e.payload)
            .collect::<Vec<_>>(),
    )
    .unwrap();
    assert!(!journal.contains("Earlier answer"), "{journal}");
    assert!(!journal.contains("Earlier question"), "{journal}");
    // 0.50 journaled, 0.625 reported after the turn: the turn cost 0.125, and the session's
    // cost is journaled for the next load.
    let usage = events(&harness, "acp-load", "budget.usage");
    assert_eq!(usage.last().unwrap()["added"]["usd"], 0.125, "{usage:?}");
    assert_eq!(
        events(&harness, "acp-load", "engine.fake.usage")[0]["sessionUsd"],
        0.625
    );
    // A context rebuilt from the recap opens a new session at the next turn.
    engine.reset_context().unwrap();
    assert_eq!(engine.runtime_session(), None);
    harness.run_turn(&mut task, "Again", &mut engine).unwrap();
    assert_eq!(fake.received("session/new").len(), 1);
    assert!(engine.restore_session("S0").is_err(), "already open");
}

/// A session the agent no longer has is not loaded: the turn runs in a new session with
/// the instructions (and the recap they hold), the journal says why, and the cost counts
/// from nothing.
#[test]
fn a_session_the_agent_no_longer_has_starts_a_new_one_with_the_instructions() {
    let Some(fake) = Fake::new(&[
        ("FAKE_TURN", "tool"),
        ("FAKE_LOAD", "1"),
        ("FAKE_COST", "0.25"),
    ]) else {
        return;
    };
    let repo = repo(fake.dir.path());
    let (harness, _) = fake.harness(Decision::Allow);
    let mut task = harness.create_task(&repo, "acp-gone", "HEAD").unwrap();
    let mut engine = fake.engine(&task.worktree.path);
    engine.set_session_cost(5.0);
    // Refused now, so that the caller keeps or rebuilds what the session would have held.
    let refused = engine.restore_session("gone").unwrap_err().0;
    assert!(refused.contains("Session not found"), "{refused}");
    harness.run_turn(&mut task, "Compute", &mut engine).unwrap();
    assert_eq!(fake.received("session/new").len(), 1);
    assert_eq!(engine.runtime_session().as_deref(), Some("S1"));
    let resume = &events(&harness, "acp-gone", "engine.fake.resume")[0];
    assert_eq!(
        (&resume["sessionId"], &resume["loaded"]),
        (&json!("gone"), &json!(false))
    );
    let prompt = fake.received("session/prompt")[0]["prompt"].to_string();
    assert!(
        prompt.contains("orcharness") && !prompt.contains("This conversation was resumed"),
        "{prompt}"
    );
    let usage = events(&harness, "acp-gone", "budget.usage");
    assert_eq!(usage.last().unwrap()["added"]["usd"], 0.25);
}

/// A session total that goes down (10, then 8) charges nothing and never lowers what the
/// next turn counts from: 10, 8, 11 charges 10, 0, then 1.
#[test]
fn a_session_cost_that_goes_down_never_lowers_its_baseline() {
    let Some(fake) = Fake::new(&[("FAKE_TURN", "tool"), ("FAKE_TOTALS", "10,8,11")]) else {
        return;
    };
    let repo = repo(fake.dir.path());
    let (harness, _) = fake.harness(Decision::Allow);
    let mut task = harness.create_task(&repo, "acp-down", "HEAD").unwrap();
    let mut engine = fake.engine(&task.worktree.path);
    for consigne in ["One", "Two", "Three"] {
        harness.run_turn(&mut task, consigne, &mut engine).unwrap();
    }
    let added: Vec<Value> = events(&harness, "acp-down", "budget.usage")
        .iter()
        .map(|u| u["added"]["usd"].clone())
        .collect();
    assert_eq!(added, [json!(10.0), json!(0.0), json!(1.0)]);
    let journaled: Vec<Value> = events(&harness, "acp-down", "engine.fake.usage")
        .iter()
        .map(|u| u["sessionUsd"].clone())
        .collect();
    assert_eq!(journaled, [json!(10.0), json!(10.0), json!(11.0)]);
}

/// A session opened ahead of the first message ([`Engine::warm`], `harness_prepare`) is
/// journaled once with its id, so that a reopened task finds it.
#[test]
fn a_session_opened_ahead_is_journaled_once_with_its_id() {
    let Some(fake) = Fake::new(&[("FAKE_TURN", "tool")]) else {
        return;
    };
    let repo = repo(fake.dir.path());
    let (harness, _) = fake.harness(Decision::Allow);
    let mut task = harness.create_task(&repo, "acp-warm", "HEAD").unwrap();
    let mut engine = fake.engine(&task.worktree.path);
    engine.warm().unwrap();
    for consigne in ["One", "Two"] {
        harness.run_turn(&mut task, consigne, &mut engine).unwrap();
    }
    let inits = events(&harness, "acp-warm", "engine.fake.init");
    assert_eq!(inits.len(), 1, "{inits:?}");
    assert_eq!(inits[0]["sessionId"], "S1");
}

/// Several reports in one turn: the turn costs what the session's cost rose by, from the
/// most it reported, not from its last report (10, then 11 and 10 in one turn: 1).
#[test]
fn a_turn_costs_what_its_reports_raised_the_session_cost_by() {
    let Some(fake) = Fake::new(&[("FAKE_TURN", "tool"), ("FAKE_TOTALS", "10,11/10")]) else {
        return;
    };
    let repo = repo(fake.dir.path());
    let (harness, _) = fake.harness(Decision::Allow);
    let mut task = harness.create_task(&repo, "acp-within", "HEAD").unwrap();
    let mut engine = fake.engine(&task.worktree.path);
    for consigne in ["One", "Two"] {
        harness.run_turn(&mut task, consigne, &mut engine).unwrap();
    }
    let added: Vec<Value> = events(&harness, "acp-within", "budget.usage")
        .iter()
        .map(|u| u["added"]["usd"].clone())
        .collect();
    assert_eq!(added, [json!(10.0), json!(1.0)]);
    assert_eq!(
        events(&harness, "acp-within", "engine.fake.usage")[1]["sessionUsd"],
        11.0
    );
}

#[test]
fn an_agent_that_is_not_the_validated_version_is_stopped_at_startup() {
    let Some(fake) = Fake::new(&[("FAKE_VERSION", "1.0.1")]) else {
        return;
    };
    let error = AcpEngine::connect(fake.config.clone(), Duration::from_secs(5))
        .err()
        .unwrap();
    assert!(
        error.0.contains("fake-acp 1.0.1 refused") && error.0.contains("1.0.0"),
        "{error}"
    );
    assert!(fake.received("session/new").is_empty(), "no session opened");
}

#[test]
fn files_and_commands_of_the_agent_go_through_the_kernel_and_its_policy() {
    let Some(fake) = Fake::new(&[("FAKE_TURN", "client")]) else {
        return;
    };
    let repo = repo(fake.dir.path());
    let (harness, cards) = fake.harness(Decision::Allow);
    let mut task = harness.create_task(&repo, "acp-2", "HEAD").unwrap();
    let mut engine = fake.engine(&task.worktree.path);
    let summary = harness.run_turn(&mut task, "Note", &mut engine).unwrap();

    // A write, a read and a command: three sandboxed cells in Auto.
    assert_eq!(summary.executed, 3);
    assert!(cards.seen.lock().unwrap().is_empty());
    assert_eq!(
        std::fs::read_to_string(task.worktree.path.join("notes/n.txt")).unwrap(),
        "été\n"
    );
    let reads = fake.answers("fs/read_text_file");
    assert_eq!(reads[0]["result"]["content"], "été\n");
    assert!(reads[1]["error"]["message"]
        .as_str()
        .unwrap()
        .contains(".git"));
    assert!(reads[2]["error"]["message"]
        .as_str()
        .unwrap()
        .contains("outside"));
    let output = &fake.answers("terminal/output")[0]["result"];
    assert_eq!(output["output"], "outside\nerror\n");
    assert_eq!(output["exitStatus"]["exitCode"], 3);
    assert_eq!(
        fake.answers("terminal/wait_for_exit")[0]["result"]["exitCode"],
        3
    );
    let journal = harness.journal().task_events("acp-2").unwrap();
    let codes: Vec<String> = journal
        .iter()
        .filter(|event| event.kind == "kernel.exec")
        .map(|event| {
            event.payload["code"]
                .as_str()
                .or_else(|| {
                    let seq = event.payload["requestSeq"].as_i64()?;
                    let request = journal.iter().find(|row| row.seq == seq)?;
                    assert_eq!(request.kind, "tool.requested");
                    assert_eq!(request.payload["toolId"], event.payload["toolId"]);
                    request.payload.pointer("/input/code")?.as_str()
                })
                .unwrap()
                .lines()
                .next()
                .unwrap()
                .to_owned()
        })
        .collect();
    assert_eq!(
        codes,
        [
            "# fs/write_text_file notes/n.txt",
            "# fs/read_text_file notes/n.txt",
            "# terminal/create: sh -c echo outside; echo error >&2; exit 3",
        ]
    );
}

#[test]
fn a_refused_protected_write_is_an_error_for_the_agent() {
    let Some(fake) = Fake::new(&[("FAKE_TURN", "client"), ("FAKE_WRITE_PATH", ".env")]) else {
        return;
    };
    // Protected because the project has it.
    std::fs::create_dir_all(fake.dir.path().join("repo")).unwrap();
    std::fs::write(fake.dir.path().join("repo/.env"), "A=1").unwrap();
    let repo = repo(fake.dir.path());
    let reason = "non".to_owned();
    let (harness, cards) = fake.harness(Decision::Deny { reason });
    let mut task = harness.create_task(&repo, "acp-3", "HEAD").unwrap();
    let mut engine = fake.engine(&task.worktree.path);
    harness.run_turn(&mut task, "Note", &mut engine).unwrap();
    let env = std::fs::read_to_string(task.worktree.path.join(".env"));
    assert_eq!(env.unwrap(), "A=1");
    assert_eq!(cards.seen.lock().unwrap()[0].name, "fs.write");
    let write = &fake.answers("fs/write_text_file")[0];
    assert!(
        write["error"]["message"].as_str().unwrap().contains("non"),
        "{write}"
    );
}

#[test]
fn an_agent_that_edits_with_its_own_tool_is_stopped() {
    let Some(fake) = Fake::new(&[("FAKE_TURN", "own")]) else {
        return;
    };
    let repo = repo(fake.dir.path());
    let (harness, _) = fake.harness(Decision::Allow);
    let mut task = harness.create_task(&repo, "acp-4", "HEAD").unwrap();
    let mut engine = fake.engine(&task.worktree.path);
    let error = harness.run_turn(&mut task, "x", &mut engine).err().unwrap();
    assert!(
        error
            .to_string()
            .contains("its own tool \"Edit a.txt\" (edit)"),
        "{error}"
    );
    let again = harness.run_turn(&mut task, "x", &mut engine).err().unwrap();
    assert!(again.to_string().contains("stopped"), "{again}");
}

/// One that no contract test validated has tools of its own: it runs under the engine sandbox
/// alone, is told to go on through the kernel, and stops when it insists.
#[test]
fn an_agent_of_the_machine_is_confined_reminded_then_stopped() {
    let Some(mut fake) = Fake::new(&[("FAKE_TURN", "own")]) else {
        return;
    };
    let agent = orcharness_kernel_engine_acp::machine::Agent {
        id: "mine".into(),
        name: "Mine".into(),
        command: "python3".into(),
        args: vec![SCRIPT.into()],
        env: Default::default(),
        inherit: Vec::new(),
        login: vec![".orcharness-test-absent".into()],
    };
    let program = PathBuf::from(&fake.config.program[0]);
    let found = orcharness_kernel_engine_acp::machine::Found { agent, program };
    fake.config.agent = Box::leak(Box::new(orcharness_kernel_engine_acp::of_machine(found)));
    let refused = fake.config.command().err().unwrap().to_string();
    assert!(refused.contains("engine sandbox only"), "{refused}");
    if !matches!(
        orcharness_kernel_sandbox::testing::backend_or_skip(),
        Some("seatbelt" | orcharness_kernel_sandbox::LANDLOCK)
    ) {
        return;
    }
    let repo = repo(fake.dir.path());
    let (harness, _) = fake.harness(Decision::Allow);
    let mut task = harness.create_task(&repo, "acp-mine", "HEAD").unwrap();
    let python = std::fs::canonicalize(&fake.config.program[0]).unwrap();
    fake.config.sandbox = Some(EngineSandbox {
        writable: Vec::new(),
        readable: vec![
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests"),
            python.ancestors().nth(2).unwrap().to_path_buf(),
        ],
        denied: Vec::new(),
    });
    let mut engine = fake.engine(&task.worktree.path);
    let error = harness.run_turn(&mut task, "x", &mut engine).err().unwrap();
    assert!(error.to_string().contains("its own tool"), "{error}");
    assert_eq!(
        events(&harness, "acp-mine", "engine.mine.own_tool").len(),
        3
    );
    let told = events(&harness, "acp-mine", "engine.mine.own_tool")[0].to_string();
    assert!(!told.contains("session stopped"), "{told}");
    let prompts = fake.received("session/prompt");
    assert_eq!(prompts.len(), 4, "{prompts:?}");
    let reminder = prompts[1].to_string();
    assert!(reminder.contains("only `run_code`"), "{reminder}");
    let opened = &fake.received("session/new")[0];
    assert!(opened.to_string().contains("workspace"), "{opened}");
    // Each cut prompt counts, once.
    let usages = events(&harness, "acp-mine", "budget.usage");
    assert_eq!(usages.last().unwrap()["tokens"], 45, "{usages:?}");
}

#[test]
fn a_fetch_is_refused_and_the_instructions_go_to_the_system_prompt() {
    let Some(fake) = Fake::new(&[("FAKE_TURN", "fetch"), ("FAKE_SYSTEM_PROMPT", "1")]) else {
        return;
    };
    let repo = repo(fake.dir.path());
    let (harness, _) = fake.harness(Decision::Allow);
    let mut task = harness.create_task(&repo, "acp-5", "HEAD").unwrap();
    let mut engine = fake.engine(&task.worktree.path);
    harness.run_turn(&mut task, "Read", &mut engine).unwrap();
    let answer = &fake.answers("session/request_permission")[0]["result"]["outcome"];
    assert_eq!(answer["optionId"], "no");
    let system = &fake.received("session/new")[0]["systemPrompt"];
    assert_eq!(system["mode"], "append");
    assert!(system["content"][0]["text"]
        .as_str()
        .unwrap()
        .starts_with(orcharness_kernel_core::engine::INSTRUCTIONS));
    let prompt = &fake.received("session/prompt")[0]["prompt"];
    assert_eq!(prompt.as_array().unwrap().len(), 1);
    // Nothing given: not measured.
    assert_eq!(
        events(&harness, "acp-5", "engine.fake.usage")[0]["measured"],
        false
    );
    assert_eq!(
        events(&harness, "acp-5", "engine.fake.context")[0]["measured"],
        false
    );
}

#[test]
fn the_model_and_plan_mode_go_to_the_session() {
    let Some(fake) = Fake::new(&[("FAKE_MODELS", "1")]) else {
        return;
    };
    let models = catalog::models(&fake.config).unwrap();
    let ids: Vec<&str> = models.iter().map(|m| m.id.as_str()).collect();
    assert_eq!(ids, ["m1", "m2"]);
    let repo = repo(fake.dir.path());
    let (harness, _) = fake.harness(Decision::Allow);
    let mut task = harness.create_task(&repo, "acp-6", "HEAD").unwrap();
    let mut engine = fake.engine(&task.worktree.path);
    engine
        .set_model(&ModelChoice {
            model: Some("m2".into()),
            ..ModelChoice::default()
        })
        .unwrap();
    harness.set_mode(&mut task, PermissionMode::Plan).unwrap();
    let planned = harness
        .run_turn(&mut task, "Plan ahead", &mut engine)
        .unwrap();
    let events = harness.journal().task_events(&task.id).unwrap();
    let proposal = events
        .iter()
        .find(|event| event.kind == "plan.proposed")
        .unwrap();
    assert_eq!(proposal.turn, Some(planned.turn));
    assert_eq!(proposal.payload["engine"], engine.id());
    assert_eq!(proposal.payload["text"], "Bonjour.");
    let approved = harness
        .plan_decision_prompt(
            &task.id,
            proposal.payload["planId"].as_str().unwrap(),
            PermissionMode::Auto,
            None,
        )
        .unwrap();
    harness.set_mode(&mut task, PermissionMode::Auto).unwrap();
    harness.run_turn(&mut task, &approved, &mut engine).unwrap();
    assert!(fake.received("session/prompt")[1]["prompt"][0]["text"]
        .as_str()
        .unwrap()
        .contains("Bonjour."));
    let option = &fake.received("session/set_config_option")[0];
    assert_eq!(
        (option["configId"].clone(), option["value"].clone()),
        (json!("model"), json!("m2"))
    );
    let modes: Vec<Value> = fake
        .received("session/set_mode")
        .iter()
        .map(|p| p["modeId"].clone())
        .collect();
    assert_eq!(modes, [json!("plan"), json!("build")]);
}

#[test]
fn a_late_model_acknowledgement_is_not_a_refusal() {
    let Some(mut fake) = Fake::new(&[("FAKE_MODELS", "1"), ("FAKE_HOLD_MODEL", "m2")]) else {
        return;
    };
    fake.config.request_timeout = Duration::from_secs(2);
    let mut engine = fake.engine(fake.dir.path());
    engine.warm().unwrap();
    engine
        .set_model(&ModelChoice {
            model: Some("m2".into()),
            ..ModelChoice::default()
        })
        .unwrap();
    let error = engine.start_turn("Do not send this").unwrap_err();
    assert!(error.0.contains("timed out"), "{error}");
    assert!(
        !engine.model_refused(),
        "a late reply was treated as a refusal"
    );
    assert!(fake.received("session/prompt").is_empty());
    std::fs::write(fake.config.work_dir.join("fake.log.model-release"), "").unwrap();

    engine.set_model(&ModelChoice::default()).unwrap();
    engine.start_turn("On the default").unwrap();
    while !matches!(
        engine.next(None).unwrap(),
        orcharness_kernel_core::engine::EngineStep::Done
    ) {}
    let log = fake.log();
    let used: Vec<_> = log
        .iter()
        .filter_map(|line| line["prompt_model"].as_str())
        .collect();
    assert_eq!(used, ["m1"], "{log:?}");
}

#[test]
fn the_default_is_restored_on_the_open_session_after_a_refusal() {
    let Some(fake) = Fake::new(&[("FAKE_MODELS", "1"), ("FAKE_REFUSE_MODEL", "m3")]) else {
        return;
    };
    let repo = repo(fake.dir.path());
    let (harness, _) = fake.harness(Decision::Allow);
    let mut task = harness
        .create_task(&repo, "acp-model-default", "HEAD")
        .unwrap();
    let mut engine = fake.engine(&task.worktree.path);
    let choice = |model: &str| ModelChoice {
        model: Some(model.into()),
        ..ModelChoice::default()
    };
    engine.set_model(&choice("m2")).unwrap();
    harness.run_turn(&mut task, "On m2", &mut engine).unwrap();
    engine.set_model(&choice("m3")).unwrap();
    let error = harness
        .run_turn(&mut task, "No m3", &mut engine)
        .unwrap_err();
    assert!(error.to_string().contains("model not available"), "{error}");
    assert!(engine.model_refused());

    engine.set_model(&ModelChoice::default()).unwrap();
    harness
        .run_turn(&mut task, "On the default", &mut engine)
        .unwrap();
    let log = fake.log();
    let used: Vec<_> = log
        .iter()
        .filter_map(|line| line["prompt_model"].as_str())
        .collect();
    assert_eq!(used, ["m2", "m1"], "{log:?}");
    assert_eq!(fake.received("session/new").len(), 1);
}

/// Under the engine sandbox the agent reaches no local port, but the bridge's pipes in
/// its own folder: the turn runs the same.
#[test]
fn the_agent_runs_under_the_engine_sandbox_and_reaches_orcharness_kernel_through_its_folder() {
    // The bridge's named pipes: Seatbelt and Landlock, not an AppContainer.
    match orcharness_kernel_sandbox::testing::backend_or_skip() {
        Some("seatbelt" | orcharness_kernel_sandbox::LANDLOCK) => {}
        Some(other) => {
            orcharness_kernel_sandbox::testing::skip(format_args!(
                "the bridge's named pipes need Seatbelt or Landlock, backend here: {other}"
            ));
            return;
        }
        None => return,
    }
    let Some(mut fake) = Fake::new(&[("FAKE_TURN", "tool")]) else {
        return;
    };
    let repo = repo(fake.dir.path());
    let (harness, _) = fake.harness(Decision::Allow);
    let mut task = harness.create_task(&repo, "acp-7", "HEAD").unwrap();
    // The scripted agent lives in this crate, Python where it is installed.
    let python = PathBuf::from(&fake.config.program[0]);
    let prefix = std::fs::canonicalize(&python)
        .unwrap()
        .ancestors()
        .nth(2)
        .unwrap()
        .to_path_buf();
    fake.config.sandbox = Some(EngineSandbox {
        writable: Vec::new(),
        readable: vec![
            task.worktree.path.clone(),
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests"),
            prefix,
        ],
        denied: Vec::new(),
    });
    let mut engine = fake.engine(&task.worktree.path);
    let home = fake
        .log()
        .into_iter()
        .find_map(|e| e.get("home_readable").cloned());
    assert_eq!(home, Some(json!(false)), "the agent runs confined");
    let summary = harness.run_turn(&mut task, "Compute", &mut engine).unwrap();
    assert_eq!(summary.executed, 1);
    assert!(task.worktree.path.join("hello.txt").exists());
}

/// Stops the turn of `control` after `after`, from another thread, as the host's close does.
fn stop_after(control: orcharness_kernel_core::harness::TurnControl, after: Duration) {
    std::thread::spawn(move || {
        std::thread::sleep(after);
        control.stop("the session was closed");
    });
}

/// A stop while the agent sends nothing is seen within a second, not at the turn timeout.
/// The agent is stopped as a cap; the task reopened runs the next message on a new agent,
/// as the host's restart does.
#[test]
fn a_stop_reaches_a_silent_agent_and_the_next_message_runs_on_a_new_one() {
    // Never released, and its own lifetime: a stop not seen fails the test at 30 s.
    let release = std::env::temp_dir().join("orcharness-acp-never-released");
    let Some(mut fake) = Fake::new(&[
        ("FAKE_TURN", "wait"),
        ("FAKE_LIFETIME", "30"),
        ("FAKE_RELEASE", release.to_str().unwrap()),
    ]) else {
        return;
    };
    let repo = repo(fake.dir.path());
    let (harness, _cards) = fake.harness(Decision::Allow);
    let mut task = harness.create_task(&repo, "acp-stop", "HEAD").unwrap();
    let mut engine = fake.engine(&task.worktree.path);
    stop_after(task.turn_control(), Duration::from_millis(300));
    let started = std::time::Instant::now();
    let error = harness
        .run_turn(&mut task, "Wait", &mut engine)
        .unwrap_err();
    assert!(
        // The stop at 300 ms, seen within `STOP_POLL`, then a cleanup the fake answers.
        started.elapsed() < Duration::from_millis(300 + 1000 + 1500),
        "stop seen after {:?}",
        started.elapsed()
    );
    assert!(
        matches!(error, orcharness_kernel_core::HarnessError::Stopped(_)),
        "{error}"
    );
    // `session/cancel`, then the kill: the agent is not waited for.
    let exit = engine.exited().unwrap();
    assert!(exit.cap, "{exit:?}");
    harness.close_task(task).unwrap();

    for (key, value) in &mut fake.config.env {
        if key == "FAKE_TURN" {
            *value = "text".into();
        }
    }
    let mut task = harness.reopen_task("acp-stop").unwrap().task;
    let mut engine = fake.engine(&task.worktree.path);
    let summary = harness.run_turn(&mut task, "Answer", &mut engine).unwrap();
    assert!(!summary.messages.is_empty());
}

/// Runs the turn already started until it ends: the step that ended it, the messages said,
/// and how long after `started` it ended.
fn until_the_end(
    engine: &mut AcpEngine,
    started: std::time::Instant,
) -> (Result<(), String>, Vec<String>, Duration) {
    use orcharness_kernel_core::engine::EngineStep;
    let mut said = Vec::new();
    let end = loop {
        match engine.next(None) {
            Ok(EngineStep::Done) => break Ok(()),
            Ok(EngineStep::Say { text }) => said.push(text),
            Ok(_) => {}
            Err(error) => break Err(error.0),
        }
    };
    (end, said, started.elapsed())
}

/// An agent playing `mode` for `active` seconds, with a 1 s turn timeout and, when `window`,
/// a 1 s activity window; the agent ends by itself at 30 s, so a turn the engine never cuts
/// fails the test instead of hanging it.
fn short_clocks(mode: &str, active: &str, window: bool) -> Option<(Fake, AcpEngine)> {
    short_clocks_at(mode, active, 1, if window { 1 } else { 0 })
}

/// As `short_clocks`, with a turn timeout of `timeout` seconds and, unless 0, an activity
/// window of `window` seconds.
fn short_clocks_at(
    mode: &str,
    active: &str,
    timeout: u64,
    window: u64,
) -> Option<(Fake, AcpEngine)> {
    let fake = Fake::new(&[
        ("FAKE_TURN", mode),
        ("FAKE_FOR", active),
        ("FAKE_LIFETIME", "30"),
    ])?;
    let mut engine = AcpEngine::connect(fake.config.clone(), Duration::from_secs(timeout)).unwrap();
    if window > 0 {
        engine.set_activity_window(Duration::from_secs(window));
    }
    engine.set_cwd(fake.dir.path().to_path_buf());
    Some((fake, engine))
}

const TIMED_OUT: &str = "Scripted agent turn longer than 1 s: interrupted";

/// An agent whose model keeps writing past the turn timeout is not cut: its answer arrives.
#[test]
fn an_agent_turn_that_keeps_producing_past_the_turn_timeout_is_not_cut() {
    let Some((fake, mut engine)) = short_clocks("stream", "2.5", false) else {
        return;
    };
    let started = std::time::Instant::now();
    engine.start_turn("Write for a long time").unwrap();
    let (end, said, elapsed) = until_the_end(&mut engine, started);
    assert_eq!(
        end,
        Ok(()),
        "after {elapsed:?}; agent log: {:?}",
        fake.log()
    );
    assert_eq!(
        said.last().map(String::as_str),
        Some("Answer after a long stream.")
    );
    assert!(elapsed >= Duration::from_millis(2400), "{elapsed:?}");
    assert!(fake.received("session/cancel").is_empty());
}

/// An agent that sends nothing is cut at the turn timeout, as before the activity window
/// existed: the same error, and the agent stopped as a cap.
#[test]
fn a_silent_agent_turn_is_cut_at_the_turn_timeout_as_before() {
    let release = std::env::temp_dir().join("orcharness-acp-never-released");
    let Some(fake) = Fake::new(&[
        ("FAKE_TURN", "wait"),
        ("FAKE_LIFETIME", "30"),
        ("FAKE_RELEASE", release.to_str().unwrap()),
    ]) else {
        return;
    };
    let mut engine = AcpEngine::connect(fake.config.clone(), Duration::from_secs(1)).unwrap();
    engine.set_activity_window(Duration::from_secs(1));
    engine.set_cwd(fake.dir.path().to_path_buf());
    // `wait` sends one thought, then nothing: start the clock after it.
    let started = std::time::Instant::now();
    engine.start_turn("Wait").unwrap();
    let (end, _, elapsed) = until_the_end(&mut engine, started);
    assert_eq!(end, Err(TIMED_OUT.to_owned()));
    // The thought at once, then its 1 s window ends with the 1 s turn timeout.
    assert!(elapsed >= Duration::from_secs(1), "{elapsed:?}");
    assert!(elapsed < Duration::from_millis(2500), "{elapsed:?}");
    assert!(engine.exited().unwrap().cap);
}

/// Updates that are not this session's model producing (usage, mode, commands, plan, a tool
/// call's progress, another session's text, an unknown notification) do not keep a turn
/// alive: it is cut at the turn timeout while they still come.
#[test]
fn agent_updates_that_are_not_the_model_producing_do_not_extend_the_turn() {
    let Some((_fake, mut engine)) = short_clocks("noise", "4", true) else {
        return;
    };
    let started = std::time::Instant::now();
    engine.start_turn("Wait").unwrap();
    let (end, _, elapsed) = until_the_end(&mut engine, started);
    assert_eq!(end, Err(TIMED_OUT.to_owned()));
    // Counted, the noise would have kept it until 4 s + 1 s.
    assert!(elapsed < Duration::from_millis(2500), "{elapsed:?}");
    assert!(engine.exited().unwrap().cap);
}

/// An agent that wrote past the turn timeout, then fell silent, is cut the activity window
/// after its last chunk, with the turn timeout's error.
#[test]
fn an_agent_turn_that_falls_silent_is_cut_the_activity_window_after_its_last_chunk() {
    let Some((_fake, mut engine)) = short_clocks("stream_then_silent", "2", true) else {
        return;
    };
    let started = std::time::Instant::now();
    engine.start_turn("Write, then go quiet").unwrap();
    let (end, _, elapsed) = until_the_end(&mut engine, started);
    assert_eq!(end, Err(TIMED_OUT.to_owned()));
    // The last chunk near 2 s, then the 1 s window.
    assert!(elapsed >= Duration::from_millis(2800), "{elapsed:?}");
    assert!(elapsed < Duration::from_millis(4500), "{elapsed:?}");
    assert!(engine.exited().unwrap().cap);
}

/// Stops `control` one second after the fake logged `marker` (the end of its stream), and
/// returns when it did; a fake that never logs it fails the test at 20 s.
fn stop_after_marker(
    log: std::path::PathBuf,
    marker: &'static str,
    control: orcharness_kernel_core::harness::TurnControl,
) -> std::thread::JoinHandle<std::time::Instant> {
    std::thread::spawn(move || {
        let waited = std::time::Instant::now();
        while !std::fs::read_to_string(&log)
            .unwrap_or_default()
            .contains(marker)
        {
            assert!(waited.elapsed() < Duration::from_secs(20), "no {marker}");
            std::thread::sleep(Duration::from_millis(20));
        }
        std::thread::sleep(Duration::from_secs(1));
        control.stop("the session was closed");
        std::time::Instant::now()
    })
}

/// A stop is still seen within `STOP_POLL` in a turn its activity extended: the model writes
/// past the 2 s turn timeout, falls silent with seconds left on the extended deadline, and the
/// stop comes a second later, while the engine waits with no frame to wake the harness.
#[test]
fn a_stop_is_seen_within_a_second_in_an_agent_turn_its_activity_extends() {
    let Some((fake, mut engine)) = short_clocks_at("stream_then_silent", "2.5", 2, 5) else {
        return;
    };
    let repo = repo(fake.dir.path());
    let (harness, _cards) = fake.harness(Decision::Allow);
    let mut task = harness
        .create_task(&repo, "acp-active-stop", "HEAD")
        .unwrap();
    engine.set_cwd(task.worktree.path.clone());
    let stopper = stop_after_marker(
        fake.config.work_dir.join("fake.log"),
        "activity_ended",
        task.turn_control(),
    );
    let error = harness
        .run_turn(&mut task, "Write, then go quiet", &mut engine)
        .unwrap_err();
    let after = stopper.join().unwrap().elapsed();
    assert!(
        matches!(error, orcharness_kernel_core::HarnessError::Stopped(_)),
        "{error}"
    );
    // `STOP_POLL`, then the cleanup; the extended deadline was 4 s after the stop.
    assert!(after < Duration::from_millis(2500), "{after:?}");
    harness.close_task(task).unwrap();
}

/// However long the model writes, the turn is cut four turn timeouts after the prompt.
#[test]
fn an_agent_turn_that_never_stops_producing_is_cut_at_four_turn_timeouts() {
    let Some((_fake, mut engine)) = short_clocks("stream", "10", true) else {
        return;
    };
    let started = std::time::Instant::now();
    engine.start_turn("Write without end").unwrap();
    let (end, _, elapsed) = until_the_end(&mut engine, started);
    assert_eq!(end, Err(TIMED_OUT.to_owned()));
    assert!(elapsed >= Duration::from_millis(3900), "{elapsed:?}");
    assert!(elapsed < Duration::from_millis(5500), "{elapsed:?}");
}

/// The user's Stop (`harness_stop`, a stop of the admitted turn alone) on a silent agent that
/// took the prompt: cancelled then stopped as a cap, as for any stop, and the same task, never
/// closed, runs the next message on a new agent, as the host's restart of an engine stopped
/// as a cap does (`LiveEngine::ready`).
#[test]
fn after_a_user_stop_the_same_task_runs_the_next_message_on_a_new_agent() {
    let release = std::env::temp_dir().join("orcharness-acp-never-released");
    let Some(mut fake) = Fake::new(&[
        ("FAKE_TURN", "wait"),
        ("FAKE_LIFETIME", "30"),
        ("FAKE_RELEASE", release.to_str().unwrap()),
    ]) else {
        return;
    };
    let repo = repo(fake.dir.path());
    let (harness, _cards) = fake.harness(Decision::Allow);
    let mut task = harness.create_task(&repo, "acp-user-stop", "HEAD").unwrap();
    let mut engine = fake.engine(&task.worktree.path);
    let control = task.turn_control();
    let admitted = control.admit();
    let stopper = {
        let control = control.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(300));
            assert!(control.stop_admitted("stopped by the user"));
        })
    };
    let started = std::time::Instant::now();
    let error = harness
        .run_turn(&mut task, "Wait", &mut engine)
        .unwrap_err();
    stopper.join().unwrap();
    assert!(
        started.elapsed() < Duration::from_millis(300 + 1000 + 1500),
        "stop seen after {:?}",
        started.elapsed()
    );
    assert!(
        matches!(&error, orcharness_kernel_core::HarnessError::Stopped(r) if r == "stopped by the user"),
        "{error}"
    );
    drop(admitted);
    let exit = engine.exited().unwrap();
    assert!(exit.cap, "{exit:?}");

    for (key, value) in &mut fake.config.env {
        if key == "FAKE_TURN" {
            *value = "text".into();
        }
    }
    let mut engine = fake.engine(&task.worktree.path);
    let _admitted = control.admit();
    let summary = harness.run_turn(&mut task, "Answer", &mut engine).unwrap();
    assert!(!summary.messages.is_empty());
    harness.close_task(task).unwrap();
}
