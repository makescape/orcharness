//! Times each stage of starting Claude Code for a session, as `ClaudeEngine::connect` and
//! `ensure_process` run them: the sign-in check, building the command (sandbox grants),
//! the spawn, and the `initialize` exchange frame by frame. No prompt is ever sent, so no
//! model is asked and nothing is charged; it works signed out.
//!
//! ```text
//! cargo run -p orcharness-kernel-engine-claude --example start_timing -- <data dir> [options]
//!   --no-sandbox     without the engine sandbox (the comparison point)
//!   --no-bridge      `claude -p` instead of the Agent SDK bridge
//!   --bridge <path>  the bridge to use (default: kernel/claude-sdk/dist of this checkout)
//!   --runs <n>       repetitions (default 3)
//!   --skip-status    leave `claude auth status` out
//!   --env K=V        one more variable for Claude Code (repeatable), to try a setting
//!   --prepared       only time `ClaudeEngine::connect_started`, what a prepared session runs:
//!                    the process, its `initialize`, and `claude auth status` only when
//!                    that answer names no account (signed out, the refusal also counts
//!                    the time to stop the process started)
//!   --exec <program> [arguments…]  last: any program under the engine profile, timed
//!   --graceful       `claude -p` only: after `initialize`, close its input and let it end by
//!                    itself (it then writes what it writes at exit, a profile for instance)
//!   --arg <argument> one more argument for Claude Code (repeatable; `claude -p` only)
//! ```
//!
//! `<data dir>` is a harness data directory: the default account's `claude-home` in it is
//! used as it is, so a signed-in folder gives the signed-in timings. Never point it at a
//! folder a running daemon holds unless that is what is being measured.
use orcharness_kernel_engine_claude::engine::mcp_reply;
use orcharness_kernel_engine_claude::stream::ClaudeProcess;
use orcharness_kernel_engine_claude::{auth, ClaudeConfig, Mode, MCP_SERVER};
use serde_json::json;
use std::path::PathBuf;
use std::time::{Duration, Instant};

fn main() {
    orcharness_kernel_sandbox::run_launcher_if_asked();
    let mut arguments = std::env::args().skip(1);
    let Some(data) = arguments.next().map(PathBuf::from) else {
        eprintln!(
            "usage : start_timing <data dir> [options], see the head of examples/start_timing.rs"
        );
        std::process::exit(2);
    };
    let (mut sandbox, mut bridge, mut runs, mut status) = (true, true, 3, true);
    let mut bridge_path = PathBuf::from(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../claude-sdk/dist/orcharness-kernel-claude-sdk"
    ))
    .with_extension(std::env::consts::EXE_EXTENSION);
    let mut extra: Vec<(String, String)> = Vec::new();
    let mut extra_args: Vec<String> = Vec::new();
    let (mut graceful, mut prepared) = (false, false);
    while let Some(argument) = arguments.next() {
        match argument.as_str() {
            "--no-sandbox" => sandbox = false,
            "--no-bridge" => bridge = false,
            "--skip-status" => status = false,
            "--bridge" => bridge_path = arguments.next().expect("--bridge <path>").into(),
            "--runs" => {
                runs = arguments
                    .next()
                    .and_then(|n| n.parse().ok())
                    .expect("--runs <n>")
            }
            "--graceful" => graceful = true,
            "--prepared" => prepared = true,
            "--exec" => {
                // Any program under the engine profile of this data directory, timed.
                let words: Vec<String> = arguments.by_ref().collect();
                std::fs::create_dir_all(data.join("claude-home")).unwrap();
                let home =
                    orcharness_kernel_platform::canonicalize(data.join("claude-home")).unwrap();
                let program = PathBuf::from(&words[0]);
                let profile = orcharness_kernel_sandbox::EngineSandbox::default()
                    .profile(&program, std::slice::from_ref(&home));
                let mut command =
                    orcharness_kernel_sandbox::command(&program, &words[1..], &profile).unwrap();
                command.current_dir(&home);
                orcharness_kernel_sandbox::set_home(&mut command, &home, &home);
                let start = Instant::now();
                let status = command.status();
                println!();
                println!("{status:?} in {} ms", start.elapsed().as_millis());
                return;
            }
            "--arg" => extra_args.push(arguments.next().expect("--arg <argument>")),
            "--env" => {
                let pair = arguments.next().expect("--env K=V");
                let (key, value) = pair.split_once('=').expect("--env K=V");
                extra.push((key.to_owned(), value.to_owned()));
            }
            other => panic!("option inconnue : {other}"),
        }
    }
    std::fs::create_dir_all(&data).unwrap();
    let data = orcharness_kernel_platform::canonicalize(&data).unwrap();
    let worktree = data.join("worktrees").join("start-timing");
    std::fs::create_dir_all(&worktree).unwrap();

    let mut config = ClaudeConfig::isolated(&data);
    config.mode = Mode::Orcharness;
    if sandbox {
        config.sandbox = Some(orcharness_kernel_sandbox::EngineSandbox {
            writable: Vec::new(),
            readable: vec![data.join("worktrees")],
            denied: Vec::new(),
        });
    }
    if bridge {
        config.sdk_bridge = Some(orcharness_kernel_platform::canonicalize(&bridge_path).unwrap());
    }
    println!(
        "sandbox={sandbox} bridge={bridge} program={:?} data={}",
        config.program,
        data.display()
    );
    for run in 1..=runs {
        println!("-- run {run}");
        if prepared {
            let start = Instant::now();
            let engine = orcharness_kernel_engine_claude::engine::ClaudeEngine::connect_started(
                config.clone(),
                Duration::from_secs(60),
                worktree.clone(),
            );
            println!(
                "connect_started: {:>5} ms -> {}",
                start.elapsed().as_millis(),
                match &engine {
                    Ok(_) => "signed in, Claude Code started".to_owned(),
                    Err(error) => format!("refused: {error}"),
                }
            );
            continue;
        }
        if status {
            let start = Instant::now();
            let built = config.base_command().map(drop);
            let build = start.elapsed();
            let answer = auth::status(&config);
            println!(
                "auth status: {:>5} ms (of which command built in {} ms, {:?}) -> {}",
                start.elapsed().as_millis(),
                build.as_millis(),
                built.err().map(|e| e.to_string()),
                match &answer {
                    Ok(status) => format!("loggedIn={}", status.logged_in),
                    Err(error) => format!("error: {error}"),
                }
            );
        }
        let start = Instant::now();
        let mut command = config
            .agent_command(&worktree, Duration::from_secs(60))
            .unwrap();
        for (key, value) in &extra {
            command.env(key, value);
        }
        command.args(&extra_args);
        let built = start.elapsed();
        if graceful {
            end_gracefully(command, start);
            continue;
        }
        let mut process = ClaudeProcess::spawn(command).unwrap();
        let spawned = start.elapsed();
        println!(
            "command built: {:>5} ms; spawned: {:>5} ms",
            built.as_millis(),
            spawned.as_millis()
        );
        let mut frames = Vec::new();
        let answer = process.control(
            json!({ "subtype": "initialize", "sdkMcpServers": [MCP_SERVER] }),
            Duration::from_secs(60),
            &mut |process, message| {
                let request = &message["request"];
                frames.push((
                    start.elapsed(),
                    format!(
                        "{} {}",
                        request["subtype"].as_str().unwrap_or("?"),
                        request["message"]["method"].as_str().unwrap_or("")
                    ),
                ));
                if request["subtype"] == "mcp_message" {
                    process.respond(
                        &message["request_id"],
                        json!({ "mcp_response": mcp_reply(&request["message"], &Default::default()) }),
                    )?;
                    return Ok(true);
                }
                Ok(false)
            },
        );
        let done = start.elapsed();
        for (at, what) in frames {
            println!(
                "  {:>5} ms  request from Claude Code: {what}",
                at.as_millis()
            );
        }
        match answer {
            Ok(answer) => println!(
                "initialize answered: {:>5} ms (models: {}, account keys: {:?}, tokenSource: {})",
                done.as_millis(),
                answer["models"].as_array().map_or(0, Vec::len),
                answer["account"]
                    .as_object()
                    .map(|account| account.keys().cloned().collect::<Vec<_>>())
                    .unwrap_or_default(),
                answer["account"]["tokenSource"]
            ),
            Err(error) => println!(
                "initialize failed at {} ms: {error}\n{}",
                done.as_millis(),
                process.stderr_tail()
            ),
        }
        while let Some(frame) = process.next_queued() {
            println!("  queued frame: {} {}", frame["type"], frame["subtype"]);
        }
        drop(process);
    }
}

/// `initialize`, then the end of input: Claude Code ends by itself, as after a session.
fn end_gracefully(mut command: std::process::Command, start: Instant) {
    use std::io::{BufRead, Write};
    use std::process::Stdio;
    let mut child = command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let request = json!({ "type": "control_request", "request_id": "probe-1",
        "request": { "subtype": "initialize", "sdkMcpServers": [MCP_SERVER] } });
    writeln!(stdin, "{request}").unwrap();
    let lines = std::io::BufReader::new(child.stdout.take().unwrap()).lines();
    for line in lines.map_while(Result::ok) {
        let Ok(frame) = serde_json::from_str::<serde_json::Value>(&line) else {
            continue;
        };
        if frame["type"] == "control_request" && frame["request"]["subtype"] == "mcp_message" {
            let reply = json!({ "type": "control_response", "response": {
                "subtype": "success", "request_id": frame["request_id"],
                "response": { "mcp_response": mcp_reply(&frame["request"]["message"], &Default::default()) },
            } });
            writeln!(stdin, "{reply}").unwrap();
        }
        if frame["type"] == "control_response" {
            println!("initialize answered: {:>5} ms", start.elapsed().as_millis());
            break;
        }
    }
    drop(stdin);
    let status = child.wait();
    println!(
        "ended by itself: {:>5} ms ({status:?})",
        start.elapsed().as_millis()
    );
}
