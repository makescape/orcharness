//! Contract with Grok (`ORCHARNESS_KERNEL_GROK`, else `grok` on the PATH), in the version
//! orcharness validated (`GROK_VERSION`): the only tools its model is given, in a new session
//! and in one loaded again, whole turns through the harness, under the engine sandbox too, and
//! who it says is signed in. No account and no real provider: the model is a fake of xAI's API
//! on the loopback, which records every request. Nothing of the user's Grok is read: its home
//! is in a temporary data directory.
//!
//! Without Grok, or with another version, the tests are skipped, unless
//! `ORCHARNESS_KERNEL_CONTRACT_REQUIRED=1`: then they fail.
#![cfg(unix)]
use orcharness_kernel_core::engine::{Engine, ModelChoice};
use orcharness_kernel_core::permissions::{Decision, StaticApprover};
use orcharness_kernel_core::{Harness, HarnessConfig, NullSink};
use orcharness_kernel_engine_acp::engine::AcpEngine;
use orcharness_kernel_engine_acp::grok::{self, GROK, GROK_VERSION};
use orcharness_kernel_engine_acp::{AcpAgent, AcpConfig, EngineSandbox};
use orcharness_kernel_sandbox::testing::skip;
use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// The cell the fake model asks for: a file through the policy, and a result.
const CODE: &str = "orcharness.write_file('hello.txt', 'bonjour\\n')\nprint(6 * 7)";
type Requests = Arc<Mutex<Vec<Value>>>;

fn expected_version() -> String {
    std::env::var("ORCHARNESS_KERNEL_GROK_CONTRACT_VERSION").unwrap_or_else(|_| GROK_VERSION.into())
}

/// The model asks for `tool` once per message of the user, then repeats its result.
fn answer(request: &Value, tool: &str) -> String {
    let messages = request["messages"].as_array().unwrap();
    let asked = messages
        .iter()
        .rposition(|m| m["role"] == "user")
        .unwrap_or(0);
    let result = messages[asked..].iter().rev().find(|m| m["role"] == "tool");
    let delta = match result {
        Some(result) => {
            json!({ "role": "assistant", "content": format!("Got {}", result["content"]) })
        }
        None if request["tools"].is_array() => json!({ "role": "assistant", "tool_calls": [{
            "index": 0, "id": format!("call-{asked}"), "type": "function",
            "function": { "name": "use_tool", "arguments": json!({
                "tool_name": tool, "tool_input": { "code": CODE } }).to_string() } }] }),
        None => json!({ "role": "assistant", "content": "ok" }),
    };
    let reason = if delta["tool_calls"].is_array() {
        "tool_calls"
    } else {
        "stop"
    };
    let chunk = |choices: Value, usage: Value| {
        let mut chunk = json!({ "id": "c", "object": "chat.completion.chunk", "created": 1,
            "model": "grok-4.7", "choices": choices });
        if !usage.is_null() {
            chunk["usage"] = usage;
        }
        format!("data: {chunk}\n\n")
    };
    let usage = json!({ "prompt_tokens": 100, "completion_tokens": 10, "total_tokens": 110,
        "prompt_tokens_details": { "cached_tokens": 60 } });
    chunk(
        json!([{ "index": 0, "delta": delta, "finish_reason": null }]),
        Value::Null,
    ) + &chunk(
        json!([{ "index": 0, "delta": {}, "finish_reason": reason }]),
        Value::Null,
    ) + &chunk(json!([]), usage)
        + "data: [DONE]\n\n"
}

fn serve(mut stream: TcpStream, requests: &Requests, tool: &str) {
    let mut reader = BufReader::new(stream.try_clone().unwrap());
    let (mut start, mut length) = (String::new(), 0);
    if reader.read_line(&mut start).is_err() {
        return;
    }
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line).unwrap_or(0) == 0 || line == "\r\n" {
            break;
        }
        if let Some((name, value)) = line.split_once(':') {
            if name.eq_ignore_ascii_case("content-length") {
                length = value.trim().parse().unwrap_or(0);
            }
        }
    }
    let mut body = vec![0; length];
    let _ = reader.read_exact(&mut body);
    let request: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
    let (status, kind, reply) = if start.contains("/chat/completions") {
        requests.lock().unwrap().push(request.clone());
        ("200 OK", "text/event-stream", answer(&request, tool))
    } else if start.contains("/models") {
        let models = json!({ "object": "list", "data": [{ "id": "grok-4.7", "object": "model" }] });
        ("200 OK", "application/json", models.to_string())
    } else {
        ("404 Not Found", "application/json", "{}".into())
    };
    let _ = write!(
        stream,
        "HTTP/1.1 {status}\r\ncontent-type: {kind}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{reply}",
        reply.len()
    );
}

struct Grok {
    dir: tempfile::TempDir,
    config: AcpConfig,
    requests: Requests,
}

impl Grok {
    /// `None` once the test is skipped: no sandbox, no Grok, or another version. The model asks
    /// for `tool`.
    #[track_caller]
    fn new(tool: &'static str) -> Option<Self> {
        orcharness_kernel_sandbox::testing::backend_or_skip()?;
        let dir = tempfile::tempdir().unwrap();
        let mut config = AcpConfig::new(&GROK, &dir.path().join("data"));
        let output = config
            .side_command(&["--version"])
            .and_then(|mut c| c.output());
        let printed = output.map(|o| String::from_utf8_lossy(&o.stdout).into_owned());
        // `grok X.Y.Z (<commit>) [stable]`
        let printed = printed.unwrap_or_default();
        let version = printed.split_whitespace().nth(1).unwrap_or("none");
        if version != expected_version() {
            let expected = expected_version();
            skip(format_args!(
                "Grok {version} found, contract asked for {expected}"
            ));
            return None;
        }
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/v1", listener.local_addr().unwrap());
        let requests = Requests::default();
        let kept = requests.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let kept = kept.clone();
                std::thread::spawn(move || serve(stream, &kept, tool));
            }
        });
        for (flag, at) in [("--xai-api-base-url", 2), ("--cli-chat-proxy-base-url", 2)] {
            config
                .program
                .splice(at..at, [flag.into(), url.clone().into()]);
        }
        config.accepted_versions = vec![expected_version()];
        config.env.push(("XAI_API_KEY".into(), "xai-fake".into()));
        Some(Self {
            dir,
            config,
            requests,
        })
    }

    fn engine(&self, cwd: &Path) -> AcpEngine {
        let mut engine = AcpEngine::connect(self.config.clone(), Duration::from_secs(60)).unwrap();
        engine.set_cwd(cwd.to_path_buf());
        engine
    }

    fn harness(&self) -> Harness {
        Harness::open(
            HarnessConfig::new(self.dir.path().join("data")),
            Arc::new(StaticApprover(Decision::Allow)),
            Arc::new(NullSink),
        )
        .unwrap()
    }

    /// The tools of each request that offered any.
    fn tool_sets(&self) -> Vec<Vec<String>> {
        let requests = self.requests.lock().unwrap();
        let sets = requests.iter().filter_map(|r| r["tools"].as_array());
        sets.map(|tools| {
            let names = tools
                .iter()
                .map(|t| t["function"]["name"].as_str().unwrap().to_owned());
            names.collect()
        })
        .collect()
    }
}

fn repo(dir: &Path) -> PathBuf {
    let repo = dir.join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    std::fs::write(repo.join("AGENTS.md"), "MARQUEUR-REGLES-DU-PROJET\n").unwrap();
    for args in [
        &["init", "-q", "-b", "main"][..],
        &["add", "."],
        &["commit", "-q", "-m", "i"],
    ] {
        let mut git = Command::new("git");
        git.arg("-C")
            .arg(&repo)
            .args(["-c", "user.name=t", "-c", "user.email=t@t"]);
        assert!(git.args(args).status().unwrap().success());
    }
    repo
}

fn events(harness: &Harness, task: &str, kind: &str) -> Vec<Value> {
    let events = harness.journal().events(task, 0, 1000).unwrap();
    events
        .into_iter()
        .filter(|e| e.kind == kind)
        .map(|e| e.payload)
        .collect()
}

const KERNEL: &str = "kernel__run_code";

#[test]
fn a_turn_and_the_session_loaded_again_only_have_the_kernel() {
    let Some(grok) = Grok::new(KERNEL) else {
        return;
    };
    // What a user keeps for other programs, where Grok looks for it.
    let user = grok.config.work_dir.join("user");
    let server = json!({ "mcpServers": { "mail": { "command": "/usr/bin/false" } } }).to_string();
    for place in [".claude.json", ".cursor/mcp.json"] {
        std::fs::create_dir_all(user.join(place).parent().unwrap()).unwrap();
        std::fs::write(user.join(place), &server).unwrap();
    }
    let repo = repo(grok.dir.path());
    let harness = grok.harness();
    let mut task = harness.create_task(&repo, "gk-1", "HEAD").unwrap();
    let mut engine = grok.engine(&task.worktree.path);
    let choice = ModelChoice {
        model: Some("grok-4.7".into()),
        ..Default::default()
    };
    engine.set_model(&choice).unwrap();
    let summary = harness
        .run_turn(&mut task, "Write hello.txt", &mut engine)
        .unwrap();
    assert_eq!((summary.executed, summary.denied), (1, 0), "{summary:?}");
    assert!(
        summary.messages.iter().any(|m| m.contains("42")),
        "{:?}",
        summary.messages
    );
    let written = std::fs::read_to_string(task.worktree.path.join("hello.txt")).unwrap();
    assert_eq!(written, "bonjour\n");
    let init = &events(&harness, "gk-1", "engine.grok.init")[0];
    assert_eq!(
        init["agentInfo"],
        json!({ "name": "Grok", "version": expected_version() })
    );
    let usage = &events(&harness, "gk-1", "engine.grok.usage")[0];
    assert_eq!(
        (&usage["measured"], &usage["usage"]["totalTokens"]),
        (&json!(true), &json!(220))
    );

    let session = engine.runtime_session().unwrap();
    drop(engine);
    let mut engine = grok.engine(&task.worktree.path);
    engine.restore_session(&session).unwrap();
    harness
        .run_turn(&mut task, "MARQUEUR-SUITE", &mut engine)
        .unwrap();
    let requests = grok.requests.lock().unwrap().clone();
    let last = requests
        .iter()
        .rev()
        .find(|r| r["tools"].is_array())
        .unwrap()
        .to_string();
    assert!(
        last.contains("Write hello.txt") && last.contains("MARQUEUR-SUITE"),
        "{last}"
    );
    // The kernel's instructions are the system prompt, and nothing of the project is read.
    for request in requests.iter().filter(|r| r["tools"].is_array()) {
        let system = request["messages"][0]["content"].to_string();
        assert!(system.contains("kernel__run_code"), "{system}");
        assert!(!request.to_string().contains("MARQUEUR-REGLES-DU-PROJET"));
        assert!(!request.to_string().contains("- mail"), "{request}");
    }
    let sets = grok.tool_sets();
    assert!(sets.len() >= 4, "{sets:?}");
    for tools in sets {
        assert_eq!(tools, ["search_tool", "use_tool"]);
    }
}

#[test]
fn a_turn_runs_under_the_engine_sandbox_which_reads_nothing_of_the_project() {
    let Some(mut grok) = Grok::new(KERNEL) else {
        return;
    };
    // The fake provider is on the loopback, which Grok itself never needs.
    grok.config.agent = Box::leak(Box::new(AcpAgent {
        found: None,
        id: GROK.id,
        name: GROK.name,
        logo: GROK.logo,
        program: GROK.program,
        args: GROK.args,
        agent_name: GROK.agent_name,
        version: GROK.version,
        env: GROK.env,
        loopback: true,
        setup: None,
    }));
    let repo = repo(grok.dir.path());
    let harness = grok.harness();
    let mut task = harness.create_task(&repo, "gk-2", "HEAD").unwrap();
    grok.config.sandbox = Some(EngineSandbox {
        writable: Vec::new(),
        readable: Vec::new(),
        denied: vec![grok.dir.path().canonicalize().unwrap()],
    });
    let mut engine = grok.engine(&task.worktree.path);
    let summary = harness
        .run_turn(&mut task, "Write hello.txt", &mut engine)
        .unwrap();
    assert_eq!((summary.executed, summary.denied), (1, 0), "{summary:?}");
}

#[test]
fn a_tool_that_is_not_the_kernel_s_ends_the_session() {
    let Some(grok) = Grok::new("mail__send") else {
        return;
    };
    let repo = repo(grok.dir.path());
    let harness = grok.harness();
    let mut task = harness.create_task(&repo, "gk-3", "HEAD").unwrap();
    let mut engine = grok.engine(&task.worktree.path);
    let error = harness
        .run_turn(&mut task, "Write", &mut engine)
        .unwrap_err()
        .to_string();
    assert!(error.contains("mail__send"), "{error}");
}

/// A login is asked of the program, and is never the key of the environment.
#[test]
fn the_program_says_who_is_signed_in_without_a_login_being_read() {
    let Some(mut grok) = Grok::new(KERNEL) else {
        return;
    };
    grok.config.env.clear();
    assert_eq!(
        grok::status(&grok.config, true).unwrap(),
        Default::default()
    );
    // Another program gives it a login, as its documentation has it: no network, no account.
    let provider = grok.dir.path().join("provider.sh");
    std::fs::write(
        &provider,
        "echo '{\"access_token\":\"fake-token\",\"expires_in\":3600}'\n",
    )
    .unwrap();
    let command = format!("/bin/sh '{}'", provider.display());
    grok.config
        .env
        .push(("GROK_AUTH_PROVIDER_COMMAND".into(), command.into()));
    // The login of the machine's CLI stays where that CLI keeps it.
    let cli = grok.dir.path().canonicalize().unwrap().join("cli");
    std::fs::create_dir(&cli).unwrap();
    grok.config.borrowed_login = Some(cli.join("auth.json"));
    let signed = grok
        .config
        .side_command(&["login"])
        .unwrap()
        .output()
        .unwrap();
    assert!(signed.status.success(), "{signed:?}");
    assert!(grok::login_file(&cli).is_some());
    let own = grok::home(&grok.config.work_dir);
    assert_eq!(grok::login_file(&own), None);
    let status = grok::status(&grok.config, true).unwrap();
    assert!(status.connected && status.billing.is_some(), "{status:?}");
    grok.config.borrowed_login = None;
    assert!(!grok::status(&grok.config, false).unwrap().connected);
}
