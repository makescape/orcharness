//! DEV-ESC-97: the validated Claude Code installed by npm, pnpm and Bun (in a
//! temporary folder, never the user's installs) starts under the engine sandbox,
//! with and without a `NODE_OPTIONS` that preloads a file outside the readable
//! roots (as cmux hands its terminals). Starting is `initialize` answered, signed
//! out: no model call.
//!
//! Needs the network and the three installers: ignored by default. Run with
//! `ORCHARNESS_KERNEL_CONTRACT_REQUIRED=1 cargo test -p orcharness-kernel-engine-claude --test installers -- --ignored`
//! (a missing installer then fails instead of skipping).
#![cfg(unix)]
use orcharness_kernel_engine_claude::engine::mcp_reply;
use orcharness_kernel_engine_claude::stream::ClaudeProcess;
use orcharness_kernel_engine_claude::{ClaudeConfig, EngineSandbox, CLAUDE_VERSION, MCP_SERVER};
use orcharness_kernel_sandbox::testing::{backend_or_skip, install_global, INSTALLERS};
use serde_json::json;
use std::time::Duration;

#[test]
#[ignore = "installs Claude Code with npm, pnpm and bun (network)"]
fn claude_code_installed_by_each_package_manager_starts_under_the_engine_sandbox() {
    if backend_or_skip().is_none() {
        return;
    }
    let root = tempfile::tempdir().unwrap();
    // Under the temporary folder: a denied root of the engine profile.
    let preload = root.path().join("preload.cjs");
    std::fs::write(&preload, "process.env.ORCHARNESS_KERNEL_PRELOADED = '1';\n").unwrap();
    let package = format!("@anthropic-ai/claude-code@{CLAUDE_VERSION}");
    for installer in INSTALLERS {
        let Some(program) = install_global(installer, &package, "claude", root.path()) else {
            continue;
        };
        for options in [None, Some(format!("--require {}", preload.display()))] {
            // The only test of this binary: nothing else reads the environment meanwhile.
            match &options {
                Some(value) => std::env::set_var("NODE_OPTIONS", value),
                None => std::env::remove_var("NODE_OPTIONS"),
            }
            let data = tempfile::tempdir().unwrap();
            let cwd = data.path().join("worktree");
            std::fs::create_dir_all(&cwd).unwrap();
            let mut config = ClaudeConfig::isolated(data.path());
            config.program = vec![program.clone().into()];
            config.sandbox = Some(EngineSandbox {
                writable: Vec::new(),
                readable: vec![cwd.clone()],
                denied: Vec::new(),
            });
            let what = format!("{installer}, NODE_OPTIONS {options:?}");
            let command = config.agent_command(&cwd, Duration::from_secs(30)).unwrap();
            let mut process = ClaudeProcess::spawn(command).unwrap();
            let init = process
                .control(
                    json!({ "subtype": "initialize", "sdkMcpServers": [MCP_SERVER] }),
                    Duration::from_secs(60),
                    &mut |process: &mut ClaudeProcess, message: &serde_json::Value| {
                        let request = &message["request"];
                        if request["subtype"] != "mcp_message" {
                            return Ok(false);
                        }
                        let reply = mcp_reply(&request["message"], &Default::default());
                        process
                            .respond(&message["request_id"], json!({ "mcp_response": reply }))?;
                        Ok(true)
                    },
                )
                .unwrap_or_else(|e| panic!("{what}: {e}"));
            assert_eq!(init["claude_code_version"], CLAUDE_VERSION, "{what}");
            assert_eq!(init["account"]["tokenSource"], "none", "{what}");
        }
    }
}
