//! Contract with the installed Claude Code (`ORCHARNESS_KERNEL_CLAUDE`, else the validated
//! version kept by the native installer, else the machine's current one): the version
//! under contract, the session orcharness mode really opens (its `system/init` lists
//! `mcp__kernel__run_code` and nothing else), and every control request orcharness sends.
//!
//! The version under contract is the one the program reports itself: Claude Code
//! updates itself and orcharness runs the machine's current one, so a version newer than
//! `CLAUDE_VERSION` is checked as it is, not failed for its number. No version is
//! required: `ORCHARNESS_KERNEL_CLAUDE_CONTRACT_VERSION` names an exact one only for a caller
//! that sets it (the nightly drift and `validate-engine`, on the program they chose).
//!
//! Except for the ignored live web search, the session runs in an empty CLAUDE_CONFIG_DIR, so Claude Code
//! is signed out and stops at "Not logged in" before calling a model. The
//! test checks `tokenSource: none` before sending anything.
//!
//! Without Claude Code the tests are skipped, unless `ORCHARNESS_KERNEL_CONTRACT_REQUIRED=1`.
#![cfg(unix)]
use orcharness_kernel_engine_claude::engine::{mcp_reply, TOOL_ID};
use orcharness_kernel_engine_claude::stream::ClaudeProcess;
use orcharness_kernel_engine_claude::{ClaudeConfig, CLAUDE_VERSION, MCP_SERVER};
use serde_json::{json, Value};
use std::io::Write;
use std::path::Path;
use std::process::Command;
use std::time::{Duration, Instant};

/// The exact version a caller named with `ORCHARNESS_KERNEL_CLAUDE_CONTRACT_VERSION`, if any.
fn asked_version() -> Option<String> {
    std::env::var("ORCHARNESS_KERNEL_CLAUDE_CONTRACT_VERSION")
        .ok()
        .filter(|version| !version.is_empty())
}

/// `2.1.327 (Claude Code)` -> `2.1.327`.
fn version_of(output: &[u8]) -> Option<String> {
    String::from_utf8_lossy(output)
        .split_whitespace()
        .next()
        .filter(|version| version.starts_with(|c: char| c.is_ascii_digit()))
        .map(str::to_owned)
}

/// The isolated config on the program under contract: `ORCHARNESS_KERNEL_CLAUDE`, else the
/// asked or validated version kept by the native installer, else the one orcharness
/// would run.
fn contract_config(dir: &Path) -> ClaudeConfig {
    let mut config = ClaudeConfig::isolated(dir);
    if std::env::var_os("ORCHARNESS_KERNEL_CLAUDE").is_none() {
        let preferred = asked_version().unwrap_or_else(|| CLAUDE_VERSION.into());
        if let Some(kept) = orcharness_kernel_engine_claude::native_installer_version(&preferred) {
            config.program = vec![kept.into_os_string()];
        }
    }
    config
}

/// The program under contract and its version: the asked one, else the one it
/// reports. `None` once the calling test is skipped: no Claude Code here.
#[track_caller]
fn claude(dir: &Path) -> Option<(ClaudeConfig, String)> {
    let config = contract_config(dir);
    let program = config.program.first().expect("Claude Code program");
    let output = Command::new(program).arg("--version").output();
    let Some(output) = output.ok().filter(|o| o.status.success()) else {
        orcharness_kernel_sandbox::testing::skip(format_args!(
            "Claude Code not found ({program:?}); give it with ORCHARNESS_KERNEL_CLAUDE"
        ));
        return None;
    };
    let reported = version_of(&output.stdout).unwrap_or_else(|| {
        panic!(
            "Claude Code version unreadable ({program:?}): {:?}",
            String::from_utf8_lossy(&output.stdout)
        )
    });
    Some((config, asked_version().unwrap_or(reported)))
}

#[test]
fn the_installed_claude_code_reports_the_version_under_contract() {
    let dir = tempfile::tempdir().unwrap();
    let Some((config, expected)) = claude(dir.path()) else {
        return;
    };
    // As orcharness starts it: isolated config dir, cleaned environment.
    let output = config
        .base_command()
        .unwrap()
        .arg("--version")
        .output()
        .unwrap();
    assert_eq!(
        version_of(&output.stdout).as_deref(),
        Some(expected.as_str()),
        "{}",
        String::from_utf8_lossy(&output.stdout)
    );
    if expected != CLAUDE_VERSION {
        // Passing here says nothing about the pin: name the version that was checked.
        // One write past libtest's capture, as `orcharness_kernel_sandbox::testing::skip` does.
        let line = format!(
            "CONTRACT Claude Code {expected} checked, not the validated version {CLAUDE_VERSION}\n"
        );
        let _ = std::io::stderr().lock().write_all(line.as_bytes());
    }
}

#[test]
#[ignore = "uses the Claude CLI account and a real web search"]
fn live_web_search_through_claude() {
    use orcharness_kernel_core::engine::{Engine, EngineError, ScriptedEngine};
    use orcharness_kernel_core::harness::AgentDeadline;
    use orcharness_kernel_core::permissions::{Decision, PermissionMode, StaticApprover};
    use orcharness_kernel_core::{Harness, HarnessConfig, NullSink};
    use orcharness_kernel_engine_claude::{accounts::AccountId, engine::ClaudeEngine};
    use std::sync::Arc;

    fn connect(
        data: &Path,
        worktree: &Path,
        deadline: &AgentDeadline,
        _: &orcharness_kernel_core::harness::Borrowable<'_>,
    ) -> Result<Box<dyn Engine>, EngineError> {
        let config = ClaudeConfig::for_account(data, &AccountId::cli());
        Ok(Box::new(ClaudeEngine::connect_web_search(
            config, worktree, data, deadline,
        )?))
    }

    let dir = tempfile::tempdir().unwrap();
    let folder = dir.path().join("project");
    std::fs::create_dir(&folder).unwrap();
    let mut config = HarnessConfig::new(dir.path().join("data"));
    config.web_search_fallback = Some(connect);
    let harness = Harness::open(
        config,
        Arc::new(StaticApprover(Decision::Allow)),
        Arc::new(NullSink),
    )
    .unwrap();
    let mut task = harness
        .create_task_in_folder_with(&folder, "claude-search", PermissionMode::Full, None)
        .unwrap();
    let mut parent = ScriptedEngine::from_cells(&[
        "any(row['url'].startswith(('http://', 'https://')) for row in orcharness.web_search('Python tomllib official documentation'))",
    ]);
    harness.run_turn(&mut task, "Search", &mut parent).unwrap();
    let events = harness.journal().task_events(&task.id).unwrap();
    let outcome = &events
        .iter()
        .find(|event| event.kind == "kernel.result")
        .unwrap()
        .payload["outcome"];
    assert_eq!(outcome["value"], "True", "{outcome}");
    let started = &events
        .iter()
        .find(|event| event.kind == "runtime.auxiliary_started")
        .unwrap()
        .payload;
    assert_eq!(started["role"], "web_search");
    assert_eq!(started["engine"], "claude");
    assert!(
        started["version"].as_str().is_some_and(|v| !v.is_empty()),
        "{started}"
    );
}

/// Answers the MCP handshake of orcharness's `sdk` server, like the engine does.
fn answer(
    process: &mut ClaudeProcess,
    message: &Value,
) -> Result<bool, orcharness_kernel_engine_claude::stream::StreamError> {
    let request = &message["request"];
    if request["subtype"] == "mcp_message" && request["message"]["method"] != "tools/call" {
        process.respond(
            &message["request_id"],
            json!({ "mcp_response": mcp_reply(&request["message"], &Default::default()) }),
        )?;
        return Ok(true);
    }
    Ok(false)
}

#[test]
fn a_orcharness_kernel_session_exposes_run_code_only() {
    let dir = tempfile::tempdir().unwrap();
    let Some((config, expected)) = claude(dir.path()) else {
        return;
    };
    orcharness_kernel_session(config, &expected, dir.path());
}

#[test]
fn a_orcharness_kernel_session_starts_under_the_engine_sandbox() {
    if orcharness_kernel_sandbox::testing::backend_or_skip().is_none() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let Some((mut config, expected)) = claude(dir.path()) else {
        return;
    };
    config.sandbox = Some(orcharness_kernel_engine_claude::EngineSandbox {
        writable: Vec::new(),
        readable: vec![dir.path().join("worktree")],
        denied: Vec::new(),
    });
    orcharness_kernel_session(config, &expected, dir.path());
}

fn orcharness_kernel_session(config: ClaudeConfig, expected: &str, dir: &Path) {
    let cwd = dir.join("worktree");
    std::fs::create_dir_all(&cwd).unwrap();
    let command = config.agent_command(&cwd, Duration::from_secs(30)).unwrap();
    let mut process = ClaudeProcess::spawn(command).unwrap();
    let init = process
        .control(
            json!({ "subtype": "initialize", "sdkMcpServers": [MCP_SERVER] }),
            Duration::from_secs(60),
            &mut answer,
        )
        .unwrap();
    assert_eq!(
        init["account"]["tokenSource"], "none",
        "the contract session must be signed out, otherwise it would use quota: {}",
        init["account"]
    );
    assert_eq!(init["claude_code_version"], expected);

    process
        .send(&json!({ "type": "user", "message": { "role": "user", "content": "ok" } }))
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(60);
    let (mut system, mut result) = (None, None);
    while result.is_none() && Instant::now() < deadline {
        let Some(message) = process.next(Duration::from_secs(5)).unwrap() else {
            continue;
        };
        if message["type"] == "control_request" {
            if !answer(&mut process, &message).unwrap() {
                process
                    .respond_error(&message["request_id"], "refused by the contract test")
                    .unwrap();
            }
        } else if message["type"] == "system" && message["subtype"] == "init" {
            system = Some(message);
        } else if message["type"] == "result" {
            result = Some(message);
        }
    }
    let system = system.expect("system/init");
    // The name Claude Code itself gives our tool: the one `check_init` and
    // `can_use_tool` expect, after the neutral server name (DEV-ESC-60).
    assert_eq!(
        system["tools"],
        json!(["mcp__kernel__run_code"]),
        "{}",
        system["tools"]
    );
    assert_eq!(system["tools"], json!([TOOL_ID]));
    assert_eq!(system["claude_code_version"], expected);
    assert_eq!(system["apiKeySource"], "none");
    let servers: Vec<&str> = system["mcp_servers"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|s| s["name"].as_str())
        .collect();
    assert_eq!(servers, [MCP_SERVER]);
    assert_eq!(servers, ["kernel"]);
    // Signed out: the turn ends before any model call.
    let result = result.expect("result");
    assert_eq!(result["is_error"], true, "{result}");
    control_verbs(&mut process, &init);
}

/// The control requests orcharness sends, as the engine words them (`engine/mod.rs`,
/// `account.rs`, `catalog.rs`): none calls a model. `can_use_tool` comes from Claude
/// Code once the model calls a tool, so only a live turn checks it.
fn control_verbs(process: &mut ClaudeProcess, init: &Value) {
    let models = init["models"].as_array().expect("models of initialize");
    assert!(
        models
            .iter()
            .all(|m| m["value"].is_string() && m["displayName"].is_string()),
        "{models:?}"
    );
    assert!(
        models.iter().any(|m| m["supportsFastMode"] == true),
        "no model declares the fast mode: {models:?}"
    );
    let mut control = |request: Value| {
        process
            .control(request.clone(), Duration::from_secs(30), &mut answer)
            .unwrap_or_else(|e| panic!("{request}: {e}"))
    };
    let context = control(json!({ "subtype": "get_context_usage" }));
    assert!(
        context["categories"]
            .as_array()
            .is_some_and(|c| !c.is_empty()),
        "{context}"
    );
    assert!(context["maxTokens"].is_u64(), "{context}");
    let usage = control(json!({ "subtype": "get_usage" }));
    assert_eq!(usage["rate_limits_available"], false, "{usage}");
    control(json!({ "subtype": "set_model", "model": "haiku" }));
    control(json!({ "subtype": "set_model", "model": "default" }));
    control(json!({ "subtype": "apply_flag_settings", "settings": { "effortLevel": "low" } }));
    control(json!({ "subtype": "apply_flag_settings", "settings": { "fastMode": true } }));
    control(json!({ "subtype": "apply_flag_settings", "settings": { "fastMode": null } }));
    control(json!({ "subtype": "set_permission_mode", "mode": "plan" }));
    control(json!({ "subtype": "set_permission_mode", "mode": "default" }));
    // A verb Claude Code no longer knows is an error, not a silent success.
    let unknown = process.control(
        json!({ "subtype": "orcharness_kernel_contract_unknown" }),
        Duration::from_secs(30),
        &mut answer,
    );
    assert!(unknown.is_err(), "{unknown:?}");
}

/// Native Claude Code on the CLI's login, for a task under the home folder, reads the
/// task's CLAUDE.md and not the user's global one. `--setting-sources=project,local` alone
/// let Claude Code's walk up the task's parents reach `~/.claude/CLAUDE.md` and load it
/// as project memory (4 474 tokens a request in a bench run). Offline: a home of the
/// test's own, signed out, and no prompt is sent.
#[test]
fn native_claude_on_the_cli_login_leaves_the_global_claude_md_out() {
    let dir = tempfile::tempdir().unwrap();
    let Some((mut config, _)) = claude(dir.path()) else {
        return;
    };
    let home = orcharness_kernel_platform::canonicalize(dir.path())
        .unwrap()
        .join("home");
    let task = home.join("runs/task/worktree");
    std::fs::create_dir_all(home.join(".claude/rules")).unwrap();
    std::fs::create_dir_all(&task).unwrap();
    std::fs::write(home.join(".claude/CLAUDE.md"), "# The user's rules\n").unwrap();
    std::fs::write(home.join(".claude/rules/style.md"), "# A user rule\n").unwrap();
    std::fs::write(task.join("CLAUDE.md"), "# The task's rules\n").unwrap();
    config.account = orcharness_kernel_engine_claude::accounts::AccountId::cli();
    config.config_dir = home.join(".claude");
    config.mode = orcharness_kernel_engine_claude::Mode::Native;
    let mut command = config
        .agent_command(&task, Duration::from_secs(30))
        .unwrap();
    command.env("HOME", &home);
    let mut process = ClaudeProcess::spawn(command).unwrap();
    let init = process
        .control(
            json!({ "subtype": "initialize" }),
            Duration::from_secs(60),
            &mut answer,
        )
        .unwrap();
    assert_eq!(
        init["account"]["tokenSource"], "none",
        "{}",
        init["account"]
    );
    let context = process
        .control(
            json!({ "subtype": "get_context_usage" }),
            Duration::from_secs(30),
            &mut answer,
        )
        .unwrap();
    let memory: Vec<&str> = context["memoryFiles"]
        .as_array()
        .unwrap_or_else(|| panic!("{context}"))
        .iter()
        .filter_map(|file| file["path"].as_str())
        .collect();
    let task_rules = task.join("CLAUDE.md");
    assert_eq!(memory, [task_rules.to_str().unwrap()]);
}
