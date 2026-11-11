//! Claude engine and sign-in check against a fake Claude Code CLI
//! (`tests/fake_claude.py`): no network, no subscription used.
#![cfg(unix)]
use escape_core::engine::Engine;
use escape_core::permissions::{Decision, StaticApprover};
use escape_core::{Harness, HarnessConfig, NullSink};
use escape_engine_claude::engine::ClaudeEngine;
use escape_engine_claude::{ClaudeConfig, Mode};
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::Duration;

struct Fake {
    dir: tempfile::TempDir,
    config: ClaudeConfig,
}

impl Fake {
    #[track_caller]
    fn new(env: &[(&str, &str)]) -> Option<Self> {
        let Some(python) = escape_kernel::find_python() else {
            escape_sandbox::testing::skip("le faux CLI est un script Python 3, introuvable ici");
            return None;
        };
        let dir = tempfile::tempdir().unwrap();
        let mut config = ClaudeConfig::isolated(dir.path());
        config.program = vec![
            python.into(),
            concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fake_claude.py").into(),
        ];
        config.request_timeout = Duration::from_secs(10);
        std::env::set_var("FAKE_LOG", dir.path().join("fake.log"));
        std::env::remove_var("FAKE_TOOLS");
        std::env::remove_var("FAKE_CODE");
        std::env::set_var("FAKE_CLAUDE_VERSION", escape_engine_claude::CLAUDE_VERSION);
        for (key, value) in env {
            std::env::set_var(key, value);
        }
        Some(Self { dir, config })
    }

    fn log(&self) -> Vec<Value> {
        std::fs::read_to_string(self.dir.path().join("fake.log"))
            .unwrap_or_default()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect()
    }

    fn entry(&self, key: &str) -> Value {
        self.log()
            .into_iter()
            .find_map(|e| e.get(key).cloned())
            .unwrap_or_else(|| panic!("{key} missing from the fake log"))
    }

    /// argv of the `-p` process (the first launch is `auth status`).
    fn agent_argv(&self) -> Vec<String> {
        self.log()
            .into_iter()
            .filter_map(|e| e.get("argv").cloned())
            .map(|a| {
                a.as_array()
                    .unwrap()
                    .iter()
                    .map(|s| s.as_str().unwrap().to_owned())
                    .collect::<Vec<_>>()
            })
            .find(|a| a.first().map(String::as_str) == Some("-p"))
            .expect("claude -p never launched")
    }

    fn received(&self, subtype: &str) -> bool {
        self.log()
            .iter()
            .any(|e| e["received"]["request"]["subtype"] == subtype)
    }
}

// The fake is configured through process env vars: run these tests one at a time.
static SERIAL: std::sync::Mutex<()> = std::sync::Mutex::new(());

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

fn harness(fake: &Fake) -> Harness {
    Harness::open(
        HarnessConfig::new(fake.dir.path().join("data")),
        Arc::new(StaticApprover(Decision::Allow)),
        Arc::new(NullSink),
    )
    .unwrap()
}

fn kinds(harness: &Harness, task: &str) -> Vec<String> {
    harness
        .journal()
        .events(task, 0, 1000)
        .unwrap()
        .into_iter()
        .map(|e| e.kind)
        .collect()
}

#[test]
fn engine_refuses_to_start_without_a_login_and_isolates_the_child_environment() {
    let _guard = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    if escape_sandbox::testing::backend_or_skip().is_none() {
        return;
    }
    let Some(fake) = Fake::new(&[
        ("FAKE_SIGNED_IN", "0"),
        // Must not reach Claude Code: billing and the parent session stay outside.
        ("ANTHROPIC_API_KEY", "sk-ant-fake-not-a-key"),
        ("CLAUDE_CODE_SESSION_ID", "parent"),
    ]) else {
        return;
    };
    let error = ClaudeEngine::connect(fake.config.clone(), Duration::from_secs(5))
        .err()
        .unwrap();
    std::env::remove_var("ANTHROPIC_API_KEY");
    std::env::remove_var("CLAUDE_CODE_SESSION_ID");
    assert!(
        error.to_string().contains("login --engine claude"),
        "{error}"
    );
    let start = &fake.log()[0];
    assert_eq!(
        start["argv"],
        serde_json::json!(["auth", "status", "--json"])
    );
    assert_eq!(
        start["config_dir"],
        fake.dir
            .path()
            .join("claude-home")
            .to_string_lossy()
            .as_ref()
    );
    assert_eq!(
        start["inherited"],
        serde_json::json!(["CLAUDE_CONFIG_DIR"]),
        "only the isolated config dir is passed"
    );
}

#[test]
fn a_claude_turn_runs_the_tool_in_the_kernel_and_declines_claude_permissions() {
    let _guard = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    if escape_sandbox::testing::backend_or_skip().is_none() {
        return;
    }
    let Some(fake) = Fake::new(&[("FAKE_SIGNED_IN", "1"), ("FAKE_TURN", "tool")]) else {
        return;
    };
    let repo = repo(fake.dir.path());
    let harness = harness(&fake);
    let mut task = harness.create_task(&repo, "claude-1", "HEAD").unwrap();
    let mut engine = ClaudeEngine::connect(fake.config.clone(), Duration::from_secs(20)).unwrap();
    assert_eq!(engine.account.subscription.as_deref(), Some("max"));
    engine.set_cwd(task.worktree.path.clone());
    let summary = harness
        .run_turn(&mut task, "Additionne", &mut engine)
        .unwrap();

    assert_eq!((summary.executed, summary.denied), (1, 0));
    let reply = &summary.messages[0];
    assert!(
        reply.contains("total 8") && reply.contains("--- value ---\n8"),
        "{reply}"
    );
    assert_eq!(engine.session_id(), Some("S1"));

    let tools = fake.entry("tools_list");
    let listed = tools["response"]["mcp_response"]["result"]["tools"]
        .as_array()
        .unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0]["name"], "run_code");
    let permission = fake.entry("permission_answer");
    assert_eq!(permission["response"]["behavior"], "deny");
    let tool = fake.entry("tool_answer");
    assert_eq!(tool["response"]["mcp_response"]["id"], 7);
    assert_eq!(tool["response"]["mcp_response"]["result"]["isError"], false);

    let argv = fake.agent_argv();
    let has = |pair: [&str; 2]| argv.windows(2).any(|w| w == pair);
    assert!(has(["--tools", ""]), "no Claude Code tool: {argv:?}");
    assert!(has(["--permission-prompt-tool", "stdio"]));
    // Pre-approved: the tools of escape's server this session offers, `run_code` alone here;
    // `delegate` and the worker tools join it when the task has them (`allowed_tools`).
    assert!(has(["--allowedTools", "mcp__kernel__run_code"]));
    assert!(argv.iter().any(|a| a == "--strict-mcp-config"));
    assert!(argv.iter().any(|a| a == "--setting-sources="));
    assert!(argv.iter().any(|a| a == "--safe-mode"));
    assert!(argv.iter().any(|a| a == "--no-session-persistence"));
    let cwd = fake
        .log()
        .into_iter()
        .rev()
        .find_map(|e| e.get("cwd").and_then(Value::as_str).map(str::to_owned))
        .unwrap();
    assert_eq!(
        std::fs::canonicalize(cwd).unwrap(),
        std::fs::canonicalize(&task.worktree.path).unwrap()
    );

    // Claude Code reports the session's running total; each turn journals its share.
    harness.run_turn(&mut task, "Encore", &mut engine).unwrap();
    let costs: Vec<(f64, f64)> = harness
        .journal()
        .events("claude-1", 0, 1000)
        .unwrap()
        .into_iter()
        .filter(|e| e.kind == "engine.claude.usage")
        .map(|e| {
            let cost = |k: &str| (e.payload[k].as_f64().unwrap() * 100.0).round() / 100.0;
            (cost("costUsd"), cost("sessionCostUsd"))
        })
        .collect();
    assert_eq!(costs, [(0.01, 0.01), (0.01, 0.02)]);

    // One event per API request, though Claude Code repeats it on each block.
    let requests: Vec<(u64, u64)> = harness
        .journal()
        .events("claude-1", 0, 1000)
        .unwrap()
        .into_iter()
        .filter(|e| e.kind == "engine.claude.request")
        .map(|e| {
            let n = |k: &str| e.payload[k].as_u64().unwrap();
            (n("inputTokens"), n("cachedInputTokens"))
        })
        .collect();
    assert_eq!(requests, [(502, 0), (542, 500), (502, 0), (542, 500)]);

    let kinds = kinds(&harness, "claude-1");
    for expected in [
        "engine.claude.init",
        "engine.claude.declined",
        "tool.requested",
        "permission.card",
        "kernel.result",
        "engine.claude.reasoning",
        "engine.message",
        "engine.claude.usage",
        "turn.finished",
    ] {
        assert!(
            kinds.iter().any(|k| k == expected),
            "{expected} missing from {kinds:?}"
        );
    }
}

/// A real PNG of 40 x 30, built in the cell without Pillow, shown to the model.
const SHOW_PNG: &str = r#"import struct, zlib
def chunk(kind, body):
    return struct.pack('>I', len(body)) + kind + body + struct.pack('>I', zlib.crc32(kind + body) & 0xffffffff)
rows = (b'\x00' + b'\xff\x00\x00' * 40) * 30
data = (b'\x89PNG\r\n\x1a\n' + chunk(b'IHDR', struct.pack('>IIBBBBB', 40, 30, 8, 2, 0, 0, 0))
        + chunk(b'IDAT', zlib.compress(rows)) + chunk(b'IEND', b''))
escape.show(data, label='plot')"#;

#[test]
fn an_image_shown_by_the_cell_reaches_claude_as_an_mcp_image() {
    let _guard = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    if escape_sandbox::testing::backend_or_skip().is_none() {
        return;
    }
    let Some(fake) = Fake::new(&[
        ("FAKE_SIGNED_IN", "1"),
        ("FAKE_TURN", "tool"),
        ("FAKE_CODE", SHOW_PNG),
    ]) else {
        return;
    };
    let repo = repo(fake.dir.path());
    let harness = harness(&fake);
    let mut task = harness.create_task(&repo, "claude-img", "HEAD").unwrap();
    let mut engine = ClaudeEngine::connect(fake.config.clone(), Duration::from_secs(20)).unwrap();
    engine.set_cwd(task.worktree.path.clone());
    harness.run_turn(&mut task, "Trace", &mut engine).unwrap();

    let tool = fake.entry("tool_answer");
    let result = &tool["response"]["mcp_response"]["result"];
    assert_eq!(result["isError"], false);
    let content = result["content"].as_array().unwrap();
    assert_eq!(content.len(), 2, "{result}");
    assert_eq!(content[0]["type"], "text");
    let text = content[0]["text"].as_str().unwrap();
    assert!(
        text.contains("--- images attached (1) ---\nplot (40x30 PNG"),
        "{text}"
    );
    // MCP `ImageContent`: base64 `data` and `mimeType`.
    assert_eq!(content[1]["type"], "image");
    assert_eq!(content[1]["mimeType"], "image/png");
    let data = content[1]["data"].as_str().unwrap();
    let png = escape_core::image::decode_base64(data).unwrap();
    assert_eq!(
        escape_core::image::sniff(&png),
        Some((escape_core::image::ImageFormat::Png, 40, 30))
    );
    let events = harness.journal().events("claude-img", 0, 1000).unwrap();
    assert!(events.iter().any(|e| e.kind == "kernel.image"));
    assert!(events.iter().all(|e| !e.payload.to_string().contains(data)));
}

#[test]
fn a_session_that_exposes_another_tool_is_stopped() {
    let _guard = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    if escape_sandbox::testing::backend_or_skip().is_none() {
        return;
    }
    let Some(fake) = Fake::new(&[
        ("FAKE_SIGNED_IN", "1"),
        ("FAKE_TURN", "tool"),
        ("FAKE_TOOLS", "mcp__kernel__run_code,Bash"),
    ]) else {
        return;
    };
    let repo = repo(fake.dir.path());
    let harness = harness(&fake);
    let mut task = harness.create_task(&repo, "claude-2", "HEAD").unwrap();
    let mut engine = ClaudeEngine::connect(fake.config.clone(), Duration::from_secs(20)).unwrap();
    engine.set_cwd(task.worktree.path.clone());
    let error = harness.run_turn(&mut task, "x", &mut engine).err().unwrap();
    assert!(error.to_string().contains("Bash"), "{error}");
    assert!(fake.received("interrupt"));
    let kinds = kinds(&harness, "claude-2");
    assert!(!kinds.contains(&"tool.requested".to_string()), "{kinds:?}");
    assert!(engine.start_turn("encore").is_err());
}

#[test]
fn a_turn_that_never_ends_is_interrupted_and_a_signed_out_turn_says_how_to_log_in() {
    let _guard = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    if escape_sandbox::testing::backend_or_skip().is_none() {
        return;
    }
    let Some(fake) = Fake::new(&[("FAKE_SIGNED_IN", "1"), ("FAKE_TURN", "hang")]) else {
        return;
    };
    let mut engine = ClaudeEngine::connect(fake.config.clone(), Duration::from_secs(1)).unwrap();
    engine.set_cwd(fake.dir.path().to_path_buf());
    engine.start_turn("Attends").unwrap();
    let error = loop {
        match engine.next(None) {
            Ok(_) => continue,
            Err(error) => break error,
        }
    };
    assert!(error.to_string().contains("interrompu"), "{error}");
    assert!(fake.received("interrupt"));
    // Answered as Claude Code does: the receipt, then the running turn ended.
    assert_eq!(fake.entry("interrupt"), "stopped");
    let again = engine.start_turn("encore").err().unwrap();
    assert!(again.to_string().contains("arrêtée"), "{again}");
    // Stopped for the time limit, a cap: a restart of it is not a crash (DEV-ESC-100).
    let exit = engine.exited().unwrap();
    assert!(exit.cap && exit.code.is_none(), "{exit:?}");

    std::env::set_var("FAKE_TURN", "auth");
    let mut engine = ClaudeEngine::connect(fake.config.clone(), Duration::from_secs(5)).unwrap();
    engine.set_cwd(fake.dir.path().to_path_buf());
    engine.start_turn("x").unwrap();
    let error = loop {
        match engine.next(None) {
            Ok(_) => continue,
            Err(error) => break error,
        }
    };
    assert!(
        error.to_string().contains("login --engine claude"),
        "{error}"
    );
}

/// DEV-ESC-100: Claude Code dies during a turn; the engine says how, stderr redacted.
#[test]
fn a_claude_process_that_dies_during_a_turn_reports_its_exit() {
    let _guard = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    if escape_sandbox::testing::backend_or_skip().is_none() {
        return;
    }
    let Some(fake) = Fake::new(&[("FAKE_SIGNED_IN", "1"), ("FAKE_TURN", "crash")]) else {
        return;
    };
    let mut engine = ClaudeEngine::connect(fake.config.clone(), Duration::from_secs(30)).unwrap();
    engine.set_cwd(fake.dir.path().to_path_buf());
    assert_eq!(engine.exited(), None);
    engine.start_turn("Plante").unwrap();
    let error = loop {
        match engine.next(None) {
            Ok(_) => continue,
            Err(error) => break error,
        }
    };
    assert!(error.to_string().contains("fin de flux"), "{error}");
    let exit = engine.exited().unwrap();
    assert_eq!((exit.code, exit.cap), (Some(3), false));
    assert!(
        exit.stderr
            .ends_with("out of memory, token [secret expurgé]"),
        "{exit:?}"
    );
}

#[test]
fn a_failed_turn_still_journals_its_usage_before_the_error() {
    let _guard = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    if escape_sandbox::testing::backend_or_skip().is_none() {
        return;
    }
    let Some(fake) = Fake::new(&[("FAKE_SIGNED_IN", "1"), ("FAKE_TURN", "auth")]) else {
        return;
    };
    let mut engine = ClaudeEngine::connect(fake.config.clone(), Duration::from_secs(5)).unwrap();
    engine.set_cwd(fake.dir.path().to_path_buf());
    engine.start_turn("x").unwrap();
    let mut kinds = Vec::new();
    let error = loop {
        match engine.next(None) {
            Ok(escape_core::engine::EngineStep::Event { kind, .. }) => kinds.push(kind),
            Ok(_) => {}
            Err(error) => break error,
        }
    };
    assert!(kinds.contains(&"claude.usage".to_string()), "{kinds:?}");
    assert!(kinds.contains(&"claude.context".to_string()), "{kinds:?}");
    assert!(error.to_string().contains("login --engine claude"));
}

#[test]
fn native_mode_keeps_claude_code_tools_and_sandbox_as_the_benchmark_baseline() {
    let _guard = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    if escape_sandbox::testing::backend_or_skip().is_none() {
        return;
    }
    let Some(mut fake) = Fake::new(&[
        ("FAKE_SIGNED_IN", "1"),
        ("FAKE_TURN", "native"),
        ("FAKE_TOOLS", "Bash,Read,Edit,Agent"),
    ]) else {
        return;
    };
    fake.config.mode = Mode::Native;
    let repo = repo(fake.dir.path());
    let harness = harness(&fake);
    let mut task = harness.create_task(&repo, "claude-3", "HEAD").unwrap();
    let mut engine = ClaudeEngine::connect(fake.config.clone(), Duration::from_secs(20)).unwrap();
    engine.set_cwd(task.worktree.path.clone());
    let summary = harness.run_turn(&mut task, "Liste", &mut engine).unwrap();
    assert_eq!(summary.executed, 0);
    assert!(summary.messages[0].contains("a.txt"));

    let argv = fake.agent_argv();
    let has = |pair: [&str; 2]| argv.windows(2).any(|w| w == pair);
    assert!(!argv.iter().any(|a| a == "--tools" || a == "--mcp-config"));
    assert!(has(["--permission-mode", "acceptEdits"]));
    assert!(has(["--permission-prompts", "none"]));
    assert!(has(["--disallowedTools", "WebSearch,WebFetch"]));
    let settings = argv
        .windows(2)
        .find(|w| w[0] == "--settings")
        .map(|w| w[1].clone())
        .unwrap();
    let settings: Value = serde_json::from_str(&settings).unwrap();
    assert_eq!(settings["sandbox"]["enabled"], true);
    let kinds = kinds(&harness, "claude-3");
    assert!(
        kinds.contains(&"engine.claude.tool".to_string()),
        "{kinds:?}"
    );
    assert!(kinds.contains(&"engine.claude.tool_result".to_string()));
    assert!(
        kinds.contains(&"engine.claude.refusal".to_string()),
        "{kinds:?}"
    );
    let agent = fake
        .log()
        .into_iter()
        .find(|e| e["argv"][0] == "-p")
        .unwrap();
    assert_eq!(
        agent["refusal_fallback_disabled"], "1",
        "the model under test stays the same"
    );
}

#[test]
fn bypass_mode_drops_every_prompt_but_keeps_claude_code_sandbox() {
    let _guard = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    if escape_sandbox::testing::backend_or_skip().is_none() {
        return;
    }
    let Some(mut fake) = Fake::new(&[("FAKE_SIGNED_IN", "1"), ("FAKE_TURN", "native")]) else {
        return;
    };
    fake.config.mode = Mode::Bypass;
    let mut engine = ClaudeEngine::connect(fake.config.clone(), Duration::from_secs(20)).unwrap();
    assert_eq!(engine.name(), "claude-bypass");
    engine.set_cwd(fake.dir.path().to_path_buf());
    engine.start_turn("Liste").unwrap();
    while !matches!(
        engine.next(None).unwrap(),
        escape_core::engine::EngineStep::Done
    ) {}
    let argv = fake.agent_argv();
    let has = |pair: [&str; 2]| argv.windows(2).any(|w| w == pair);
    assert!(has(["--permission-mode", "bypassPermissions"]), "{argv:?}");
    assert!(argv
        .iter()
        .any(|a| a == "--allow-dangerously-skip-permissions"));
    assert!(argv.iter().any(|a| a == "--settings"));
    assert!(!argv.iter().any(|a| a == "acceptEdits"));
}

#[test]
fn a_claude_code_of_another_version_still_runs() {
    let _guard = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    if escape_sandbox::testing::backend_or_skip().is_none() {
        return;
    }
    let Some(fake) = Fake::new(&[
        ("FAKE_SIGNED_IN", "1"),
        ("FAKE_TURN", "tool"),
        ("FAKE_CLAUDE_VERSION", "9.9.9"),
    ]) else {
        return;
    };
    let repo = repo(fake.dir.path());
    let harness = harness(&fake);
    let mut task = harness
        .create_task(&repo, "claude-version", "HEAD")
        .unwrap();
    let mut engine = ClaudeEngine::connect(fake.config.clone(), Duration::from_secs(20)).unwrap();
    engine.set_cwd(task.worktree.path.clone());
    let _ = harness.run_turn(&mut task, "x", &mut engine);
    let kinds = kinds(&harness, "claude-version");
    assert!(kinds.contains(&"tool.requested".to_string()), "{kinds:?}");
}
