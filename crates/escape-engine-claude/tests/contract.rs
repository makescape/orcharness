//! Contract with the installed Claude Code (`ESCAPE_CLAUDE`, else the expected
//! version kept by the native installer, else the machine's current one): validated version, the session escape
//! mode really opens (its `system/init` lists `mcp__kernel__run_code` and nothing else), and
//! every control request escape sends.
//!
//! No quota: the session runs in an empty CLAUDE_CONFIG_DIR, so Claude Code
//! is signed out and stops at "Not logged in" before calling a model. The
//! test checks `tokenSource: none` before sending anything.
//!
//! Without Claude Code the tests are skipped, unless `ESCAPE_CONTRACT_REQUIRED=1`.
#![cfg(unix)]
use escape_engine_claude::engine::{mcp_reply, TOOL_ID};
use escape_engine_claude::stream::ClaudeProcess;
use escape_engine_claude::{ClaudeConfig, CLAUDE_VERSION, MCP_SERVER};
use serde_json::{json, Value};
use std::path::Path;
use std::process::Command;
use std::time::{Duration, Instant};

fn expected_version() -> String {
    std::env::var("ESCAPE_CLAUDE_CONTRACT_VERSION").unwrap_or_else(|_| CLAUDE_VERSION.into())
}

/// The isolated config on the program under contract: `ESCAPE_CLAUDE`, else the
/// expected version kept by the native installer, else the one escape would run.
fn contract_config(dir: &Path) -> ClaudeConfig {
    let mut config = ClaudeConfig::isolated(dir);
    if std::env::var_os("ESCAPE_CLAUDE").is_none() {
        if let Some(kept) = escape_engine_claude::native_installer_version(&expected_version()) {
            config.program = vec![kept.into_os_string()];
        }
    }
    config
}

#[track_caller]
fn claude(dir: &Path) -> Option<ClaudeConfig> {
    let config = contract_config(dir);
    let program = config.program.first()?.clone();
    let found = Command::new(&program)
        .arg("--version")
        .output()
        .is_ok_and(|o| o.status.success());
    if !found {
        escape_sandbox::testing::skip(format_args!(
            "Claude Code introuvable ({program:?}) ; le donner par ESCAPE_CLAUDE"
        ));
        return None;
    }
    Some(config)
}

#[test]
fn the_installed_claude_code_is_the_pinned_version() {
    let dir = tempfile::tempdir().unwrap();
    let Some(config) = claude(dir.path()) else {
        return;
    };
    let output = config
        .base_command()
        .unwrap()
        .arg("--version")
        .output()
        .unwrap();
    let version = String::from_utf8_lossy(&output.stdout);
    assert_eq!(
        version.split_whitespace().next(),
        Some(expected_version().as_str()),
        "{version}"
    );
}

/// Answers the MCP handshake of escape's `sdk` server, like the engine does.
fn answer(
    process: &mut ClaudeProcess,
    message: &Value,
) -> Result<bool, escape_engine_claude::stream::StreamError> {
    let request = &message["request"];
    if request["subtype"] == "mcp_message" && request["message"]["method"] != "tools/call" {
        process.respond(
            &message["request_id"],
            json!({ "mcp_response": mcp_reply(&request["message"], Default::default()) }),
        )?;
        return Ok(true);
    }
    Ok(false)
}

#[test]
fn an_escape_session_exposes_run_code_only() {
    let dir = tempfile::tempdir().unwrap();
    let Some(config) = claude(dir.path()) else {
        return;
    };
    escape_session(config, dir.path());
}

#[test]
fn an_escape_session_starts_under_the_engine_sandbox() {
    if escape_sandbox::testing::backend_or_skip().is_none() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let Some(mut config) = claude(dir.path()) else {
        return;
    };
    config.sandbox = Some(escape_engine_claude::EngineSandbox {
        writable: Vec::new(),
        readable: vec![dir.path().join("worktree")],
    });
    escape_session(config, dir.path());
}

fn escape_session(config: ClaudeConfig, dir: &Path) {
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
    assert_eq!(init["claude_code_version"], expected_version());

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
    assert_eq!(system["claude_code_version"], expected_version());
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

/// The control requests escape sends, as the engine words them (`engine/mod.rs`,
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
            .unwrap_or_else(|e| panic!("{request} : {e}"))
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
        json!({ "subtype": "escape_contract_unknown" }),
        Duration::from_secs(30),
        &mut answer,
    );
    assert!(unknown.is_err(), "{unknown:?}");
}
