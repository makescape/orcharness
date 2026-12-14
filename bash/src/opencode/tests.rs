//! The backend against `tests/fake_opencode.py` (no network, no account), the MCP
//! server alone, and, when `ORCHARNESS_BASH_OPENCODE_REAL` names an OpenCode, the real
//! program against a local fake model provider.

use super::*;
use crate::agent::{BackendKind, Config, RunDir};
use crate::sandbox;
use std::collections::HashSet;

/// `agent::run` names its private folder by process and clock: runs in parallel threads
/// of one process could pick the same name (macOS's clock counts microseconds).
static RUNS: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn run(cfg: &Config, backend: &mut OpenCode) -> Result<(String, Value), String> {
    let _one = RUNS.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    agent::run(cfg, backend, "")
}

struct Trial {
    dir: RunDir,
    fake: PathBuf,
    project: PathBuf,
    data: PathBuf,
}

fn trial(name: &str) -> Trial {
    let dir = std::env::temp_dir().join(format!(
        "orcharness-opencode-{name}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    crate::os::private_dir(&mut DirBuilder::new())
        .create(&dir)
        .unwrap();
    // Canonical: macOS's temporary folder is reached through a link.
    let dir = dir.canonicalize().unwrap();
    let fake = dir.join("opencode");
    std::fs::copy(
        concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fake_opencode.py"),
        &fake,
    )
    .unwrap();
    // Owner-only and executable.
    crate::os::set_private_dir(&fake).unwrap();
    let (project, data) = (dir.join("project"), dir.join("data"));
    for path in [&project, &data, &dir.join("runs")] {
        std::fs::create_dir(path).unwrap();
    }
    Trial {
        dir: RunDir(dir),
        fake,
        project,
        data,
    }
}

impl Trial {
    fn cfg(&self, task: &str) -> Config {
        Config {
            task: task.into(),
            workdir: self.project.clone(),
            skills_dir: self.project.join("skills"),
            journal: self.dir.0.join("runs/1.jsonl"),
            backend: BackendKind::OpenCode,
            model: String::new(),
            max_turns: 10,
            max_tokens: None,
            background: false,
            view_media: false,
            sandbox: sandbox::Backend::None,
            ..agent::tests::cfg(false)
        }
    }

    fn run(&self, cfg: &Config) -> (Result<(String, Value), String>, Vec<Value>) {
        let mut backend = OpenCode {
            program: Some(self.fake.clone()),
            data: Some(self.data.clone()),
        };
        let result = run(cfg, &mut backend);
        (result, journal(&cfg.journal))
    }

    fn observed(&self) -> Value {
        let text = std::fs::read_to_string(self.dir.0.join("observed.json")).unwrap();
        serde_json::from_str(&text).unwrap()
    }
}

fn journal(path: &Path) -> Vec<Value> {
    std::fs::read_to_string(path)
        .unwrap_or_default()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

fn role<'a>(lines: &'a [Value], role: &str) -> Vec<&'a Value> {
    lines.iter().filter(|line| line["role"] == role).collect()
}

#[test]
fn a_turn_runs_bash_through_the_mcp_server_and_journals_each_request() {
    let t = trial("turn");
    let (result, lines) = t.run(&t.cfg("bash: write the witness"));
    let (stop, summary) = result.unwrap();
    assert_eq!(stop, "end_turn");
    assert_eq!(
        std::fs::read_to_string(t.project.join("witness.txt")).unwrap(),
        "hi"
    );
    let start = role(&lines, "start")[0];
    assert_eq!(
        (&start["backend"], &start["version"]),
        (&json!("opencode"), &json!("2.4.5"))
    );
    let tools = role(&lines, "tool");
    assert_eq!(tools.len(), 1);
    assert_eq!(
        (&tools[0]["exit_code"], &tools[0]["is_error"]),
        (&json!(0), &json!(false))
    );
    let requests = role(&lines, "assistant");
    let tokens = |line: &Value| {
        [
            "input_tokens",
            "output_tokens",
            "cache_read_tokens",
            "cache_write_tokens",
            "request_tokens",
        ]
        .map(|field| line[field].as_u64().unwrap())
    };
    // Reasoning is billed output: OpenCode reports it apart.
    assert_eq!(tokens(requests[0]), [100, 8, 20, 7, 135]);
    assert_eq!(tokens(requests[1]), [200, 4, 120, 0, 324]);
    assert_eq!(
        (&requests[0]["turn"], &requests[1]["turn"]),
        (&json!(1), &json!(2))
    );
    assert_eq!(requests[0]["reasoning_tokens"], 5);
    let result = role(&lines, "result")[0];
    assert_eq!(result["text"], "done: hi");
    assert_eq!(result["total_cost_usd"], 0.75);
    let totals = [
        "input_tokens",
        "output_tokens",
        "cache_read_tokens",
        "cache_write_tokens",
    ]
    .map(|field| summary[field].as_u64().unwrap());
    assert_eq!(totals, [300, 12, 140, 7]);
    assert_eq!(
        (&summary["turns"], &summary["tool_calls"]),
        (&json!(2), &json!(1))
    );
    // OpenCode wrote nothing in the project: only bash did.
    let entries: Vec<_> = std::fs::read_dir(&t.project)
        .unwrap()
        .flatten()
        .map(|e| e.file_name())
        .collect();
    assert_eq!(entries, ["witness.txt"]);
}

#[test]
fn a_bash_call_ahead_of_its_steps_output_belongs_to_that_request() {
    let t = trial("late");
    let (result, lines) = t.run(&t.cfg("late"));
    assert_eq!(result.unwrap().0, "end_turn");
    let turns = |role_name: &str| {
        role(&lines, role_name)
            .iter()
            .map(|l| l["turn"].clone())
            .collect::<Vec<_>>()
    };
    assert_eq!(turns("tool"), [json!(1)]);
    assert_eq!(turns("assistant"), [json!(1), json!(2)]);
}

#[test]
fn opencode_gets_only_bash_and_none_of_the_users_or_projects_configuration() {
    let t = trial("isolation");
    let mut cfg = t.cfg("bash");
    cfg.session = Some("0123ABCD-0000-4000-8000-00000000000F".into());
    cfg.model = "fake/test-model".into();
    cfg.effort = Some("high".into());
    let (result, _) = t.run(&cfg);
    assert_eq!(result.unwrap().0, "end_turn");
    let seen = t.observed();
    // A new session: the environment lines, then the task.
    let task = seen["task"].as_str().unwrap();
    assert!(
        task.starts_with("<environment>\ncwd: ") && task.ends_with("</environment>\n\nbash"),
        "{task}"
    );
    let args = |seen: &Value| -> Vec<String> {
        seen["args"]
            .as_array()
            .unwrap()
            .iter()
            .map(|a| a.as_str().unwrap().to_owned())
            .collect()
    };
    // The first turn lets OpenCode name its session; the next one continues it.
    let first = [
        "run",
        "--standalone",
        "--format",
        "json",
        "--archived",
        "--model",
        "fake/test-model#high",
    ];
    assert_eq!(args(&seen), first);
    assert_eq!(
        std::fs::read_to_string(t.dir.0.join("runs/opencode/session")).unwrap(),
        "ses_fake"
    );
    let mut next = t.cfg("bash");
    next.session = cfg.session.clone();
    next.journal = t.dir.0.join("runs/2.jsonl");
    next.model = "fake/test-model".into();
    next.effort = Some("high".into());
    assert_eq!(t.run(&next).0.unwrap().0, "end_turn");
    assert_eq!(
        args(&t.observed()),
        [&first[..], &["--session", "ses_fake"]].concat()
    );
    // A continued session: the task alone.
    assert_eq!(t.observed()["task"], "bash");
    // Every tool refused but the harness's bash, OpenCode's own agents removed.
    let config = &seen["config"];
    let expected = json!([{"action": "*", "resource": "*", "effect": "deny"},
        {"action": "lean_bash", "resource": "*", "effect": "allow"}]);
    assert_eq!(config["permissions"], expected);
    assert_eq!(config["default_agent"], AGENT);
    assert_eq!(config["agents"][AGENT]["permissions"], expected);
    for id in ["summary", "compaction"] {
        assert_eq!(config["agents"][id]["permissions"], expected, "{id}");
    }
    for id in ["build", "plan", "general", "explore", "title"] {
        assert_eq!(config["agents"][id], json!({"disabled": true}), "{id}");
    }
    assert_eq!(config["plugins"], json!(["-opencode.browser"]));
    assert_eq!(
        (&config["lsp"], &config["formatter"], &config["snapshots"]),
        (&json!(false), &json!(false), &json!(false))
    );
    let system = config["agents"][AGENT]["system"].as_str().unwrap();
    assert!(
        system.contains("lean_bash") && system.contains(t.project.to_str().unwrap()),
        "{system}"
    );
    let server = &config["mcp"]["servers"]["lean"];
    assert_eq!(server["type"], "remote");
    assert!(
        server["url"]
            .as_str()
            .unwrap()
            .starts_with("http://127.0.0.1:")
    );
    assert!(server["headers"]["Authorization"].as_str().unwrap().len() > 30);
    // Private folders in the session's directory, the login's data home alone shared.
    let root = t.dir.0.join("runs/opencode");
    let env = &seen["environ"];
    for (key, folder) in [
        ("HOME", "home"),
        ("TMPDIR", "tmp"),
        ("XDG_CONFIG_HOME", "config"),
        ("XDG_STATE_HOME", "state"),
        ("XDG_CACHE_HOME", "cache"),
    ] {
        assert_eq!(env[key], json!(root.join(folder)), "{key}");
    }
    assert_eq!(env["XDG_DATA_HOME"], json!(t.data));
    // Even `--version` runs in the private profile, never on the login's data home.
    let version: Value =
        serde_json::from_str(&std::fs::read_to_string(t.dir.0.join("version-env.json")).unwrap())
            .unwrap();
    for key in ["HOME", "XDG_DATA_HOME", "XDG_CONFIG_HOME"] {
        assert!(
            version[key]
                .as_str()
                .unwrap()
                .starts_with(root.to_str().unwrap()),
            "{key}"
        );
    }
    assert_eq!(seen["cwd"], json!(root.join("workspace")));
    assert_eq!(env["OPENCODE_CONFIG_PROJECT_DISABLE"], "1");
    assert_eq!(env["OPENCODE_DISABLE_CLAUDE_CODE"], "1");
    let allowed: HashSet<&str> = [
        "HOME",
        "LANG",
        "TERM",
        "TMPDIR",
        "XDG_RUNTIME_DIR",
        "PATH",
        "XDG_CONFIG_HOME",
        "XDG_STATE_HOME",
        "XDG_CACHE_HOME",
        "XDG_DATA_HOME",
        "OPENCODE_CONFIG_PROJECT_DISABLE",
        "OPENCODE_DISABLE_CLAUDE_CODE",
        "OPENCODE_DISABLE_FILEWATCHER",
        "__CF_USER_TEXT_ENCODING",
        "LC_CTYPE",
        // macOS: the engine CLIs get the account name (`native::ENGINE_ENV`).
        "USER",
    ]
    .into();
    for key in env.as_object().unwrap().keys() {
        assert!(allowed.contains(key.as_str()), "inherited {key}");
    }
}

#[test]
fn a_tool_of_opencodes_own_stops_the_run() {
    let t = trial("native");
    let (result, lines) = t.run(&t.cfg("native"));
    assert_eq!(result.unwrap().0, "tool_check");
    let errors = role(&lines, "error");
    assert_eq!(errors[0]["phase"], "tool_check");
    assert!(role(&lines, "tool").is_empty());
}

#[test]
fn opencode_zen_gets_read_defined_but_refused_and_other_providers_do_not() {
    let t = trial("zen");
    let mut cfg = t.cfg("bash");
    cfg.model = "opencode/x-free".into();
    let (result, lines) = t.run(&cfg);
    assert_eq!(result.unwrap().0, "end_turn");
    let expected = json!([{"action": "*", "resource": "*", "effect": "deny"},
        {"action": "read", "resource": ZEN_READ_ONLY_ON, "effect": "allow"},
        {"action": "lean_bash", "resource": "*", "effect": "allow"}]);
    let config = &t.observed()["config"];
    assert_eq!(config["permissions"], expected);
    assert_eq!(config["agents"][AGENT]["permissions"], expected);
    for id in ["summary", "compaction"] {
        assert_eq!(config["agents"][id]["permissions"], expected, "{id}");
    }
    assert_eq!(
        role(&lines, "start")[0]["defined_tools"],
        json!(["lean_bash", "read"])
    );
    assert_eq!(role(&lines, "tool").len(), 1);
    // The model calls the defined `read`: refused by OpenCode, and the run stops.
    let t = trial("zen-read");
    let mut cfg = t.cfg("denied-read");
    cfg.model = "opencode/x-free".into();
    let (result, lines) = t.run(&cfg);
    assert_eq!(result.unwrap().0, "tool_check");
    assert_eq!(role(&lines, "error")[0]["phase"], "tool_check");
    // Another provider: bash alone, as before.
    let t = trial("paid");
    let mut cfg = t.cfg("bash");
    cfg.model = "fake/test-model".into();
    let (result, lines) = t.run(&cfg);
    assert_eq!(result.unwrap().0, "end_turn");
    assert_eq!(
        role(&lines, "start")[0]["defined_tools"],
        json!(["lean_bash"])
    );
    assert_eq!(
        t.observed()["config"]["permissions"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    assert!(!zen("openrouter/opencode/x") && zen("opencode/big-pickle"));
}

#[test]
fn a_provider_refusal_or_a_model_without_tools_fails_the_turn_with_its_reason() {
    let t = trial("refuse");
    let (result, lines) = t.run(&t.cfg("refuse"));
    let error = result.unwrap_err();
    assert!(
        error.starts_with("OpenCode provider.free-limit: Free usage limit reached."),
        "{error}"
    );
    assert!(error.contains("opencode auth login"), "{error}");
    assert_eq!(role(&lines, "error")[0]["type"], "provider.free-limit");
    let t = trial("notools");
    let (result, lines) = t.run(&t.cfg("notools"));
    let error = result.unwrap_err();
    assert!(error.contains("does not support tool use"), "{error}");
    assert!(role(&lines, "tool").is_empty());
}

#[test]
fn a_crashed_or_silent_opencode_fails_the_turn() {
    let t = trial("crash");
    let (result, lines) = t.run(&t.cfg("crash"));
    let error = result.unwrap_err();
    assert!(
        error.starts_with("OpenCode exited") && error.ends_with("panic: fake crash"),
        "{error}"
    );
    assert_eq!(role(&lines, "error")[0]["stderr"], "panic: fake crash");
    let t = trial("silent");
    let error = t.run(&t.cfg("silent")).0.unwrap_err();
    assert_eq!(error, "OpenCode ended without a model request");
}

fn alive(pid: i32) -> bool {
    unsafe extern "C" {
        fn kill(pid: i32, signal: i32) -> i32;
    }
    // SAFETY: signal 0 only checks that the process exists.
    unsafe { kill(pid, 0) == 0 }
}

#[test]
fn stop_ends_the_turn_and_leaves_no_opencode_process() {
    let t = trial("stop");
    let mut cfg = t.cfg("hang");
    let stop_file = t.dir.0.join("stop");
    cfg.stop_file = Some(stop_file.clone());
    let started = std::thread::scope(|scope| {
        let run = scope.spawn(|| t.run(&cfg));
        let deadline = Instant::now() + Duration::from_secs(20);
        let pids = loop {
            let lines = journal(&cfg.journal);
            if let Some(text) = role(&lines, "text_delta")
                .first()
                .and_then(|l| l["text"].as_str())
            {
                break text
                    .split_whitespace()
                    .skip(1)
                    .map(|p| p.parse::<i32>().unwrap())
                    .collect::<Vec<_>>();
            }
            assert!(Instant::now() < deadline, "the fake never started");
            std::thread::sleep(Duration::from_millis(20));
        };
        std::fs::write(&stop_file, "").unwrap();
        let asked = Instant::now();
        let (result, lines) = run.join().unwrap();
        assert_eq!(result.unwrap().0, "stopped");
        assert!(asked.elapsed() < Duration::from_secs(5));
        assert_eq!(role(&lines, "stop").len(), 1);
        pids
    });
    assert!(!stop_file.exists());
    let deadline = Instant::now() + Duration::from_secs(5);
    while started.iter().any(|pid| alive(*pid)) {
        assert!(
            Instant::now() < deadline,
            "an OpenCode process outlived the Stop: {started:?}"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn turn_and_tool_call_limits_end_the_run() {
    let t = trial("steps");
    let mut cfg = t.cfg("steps");
    cfg.max_turns = 2;
    let (result, lines) = t.run(&cfg);
    assert_eq!(result.unwrap().0, "max_turns");
    assert_eq!(role(&lines, "assistant").len(), 2);
    let t = trial("limit");
    let mut cfg = t.cfg("limit");
    cfg.max_tool_calls = Some(1);
    let (result, lines) = t.run(&cfg);
    assert_eq!(result.unwrap().0, "max_tool_calls");
    assert_eq!(role(&lines, "tool").len(), 1);
}

#[test]
fn a_missing_or_old_opencode_is_refused() {
    let t = trial("old");
    let mut backend = OpenCode {
        program: Some(t.dir.0.join("absent")),
        data: Some(t.data.clone()),
    };
    let cfg = t.cfg("bash");
    let error = run(&cfg, &mut backend).unwrap_err();
    assert!(error.starts_with("OpenCode CLI could not start"), "{error}");
    std::fs::write(t.dir.0.join("version.txt"), "opencode v2.3.9").unwrap();
    let mut cfg = t.cfg("bash");
    cfg.journal = t.dir.0.join("runs/2.jsonl");
    let error = t.run(&cfg).0.unwrap_err();
    assert!(
        error.starts_with("OpenCode 2.4.5 or newer is required"),
        "{error}"
    );
    assert!(!t.dir.0.join("observed.json").exists());
    for (text, version) in [
        ("opencode v2.4.5\n", Some((2, 4, 5))),
        ("2.10.0-beta.1", Some((2, 10, 0))),
        ("opencode", None),
        ("", None),
    ] {
        assert_eq!(parse_version(text), version, "{text}");
    }
}

#[test]
fn account_and_models_come_from_opencodes_connections() {
    let t = trial("account");
    assert!(!account_with(&t.fake, &t.data).unwrap());
    let ids = |models: Vec<Value>| {
        models
            .iter()
            .map(|m| m["id"].as_str().unwrap().to_owned())
            .collect::<Vec<_>>()
    };
    // Without a connection, OpenCode Zen's free models: listed (the turn defines `read`).
    std::fs::write(
        t.dir.0.join("models.txt"),
        "opencode/big-pickle\nopencode/x-free\n",
    )
    .unwrap();
    assert_eq!(
        ids(models_with(&t.fake, &t.data).unwrap()),
        ["opencode/big-pickle", "opencode/x-free"]
    );
    // Nothing listed: the sign-in hint.
    std::fs::write(t.dir.0.join("models.txt"), "").unwrap();
    let error = models_with(&t.fake, &t.data).unwrap_err();
    assert!(error.contains("opencode auth login"), "{error}");
    std::fs::remove_file(t.dir.0.join("models.txt")).unwrap();
    let auth = |provider: &str| {
        json!([{"id": provider, "name": provider, "connections": [{"type": "credential", "id": "c1"}]},
            {"id": "openai", "name": "OpenAI"}]).to_string()
    };
    std::fs::write(t.dir.0.join("auth.json"), auth("fake")).unwrap();
    assert!(account_with(&t.fake, &t.data).unwrap());
    // What OpenCode lists, Zen's models included, whatever the connections.
    assert_eq!(
        ids(models_with(&t.fake, &t.data).unwrap()),
        ["opencode/big-pickle", "fake/test-model", "fake/other"]
    );
    std::fs::write(t.dir.0.join("auth.json"), auth("opencode")).unwrap();
    assert_eq!(
        ids(models_with(&t.fake, &t.data).unwrap()),
        ["opencode/big-pickle", "fake/test-model", "fake/other"]
    );
}

#[test]
fn models_efforts_and_sessions_map_to_opencode_arguments() {
    assert_eq!(model_arg("", None).unwrap(), None);
    assert!(model_arg("", Some("high")).is_err());
    assert_eq!(model_arg("a/b", None).unwrap().as_deref(), Some("a/b"));
    assert_eq!(
        model_arg("a/b/c", Some("low")).unwrap().as_deref(),
        Some("a/b/c#low")
    );
    for bad in ["sonnet", "/b", "a/", "-a/b", "a/b#high", "a b/c"] {
        assert!(model_arg(bad, None).is_err(), "{bad}");
    }
    assert_eq!(
        session_id("ses_d8bc0dbf1ffe0kF7uWtFySygHL"),
        Some("ses_d8bc0dbf1ffe0kF7uWtFySygHL")
    );
    for bad in ["../x", "ses_", "ses_a/b", "ses_-x", "x_abc"] {
        assert_eq!(session_id(bad), None, "{bad}");
    }
}

fn http(port: u16, request: &str) -> String {
    let mut stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
    stream.write_all(request.as_bytes()).unwrap();
    let mut answer = String::new();
    stream.read_to_string(&mut answer).unwrap();
    answer
}

#[test]
fn the_mcp_server_requires_the_runs_token() {
    let (sender, messages) = mpsc::channel();
    let server = Server::start(sender).unwrap();
    let body = r#"{"jsonrpc":"2.0","id":1,"method":"ping"}"#;
    let post = |auth: &str, path: &str, body: &str| {
        format!(
            "POST {path} HTTP/1.1\r\nhost: x\r\n{auth}content-length: {}\r\nconnection: close\r\n\r\n{body}",
            body.len()
        )
    };
    let token = format!("authorization: Bearer {}\r\n", server.token);
    assert!(http(server.port, &post("", "/mcp", body)).starts_with("HTTP/1.1 401"));
    assert!(
        http(
            server.port,
            &post("authorization: Bearer wrong\r\n", "/mcp", body)
        )
        .starts_with("HTTP/1.1 401")
    );
    assert!(http(server.port, &post(&token, "/other", body)).starts_with("HTTP/1.1 404"));
    let get = format!("GET /mcp HTTP/1.1\r\n{token}connection: close\r\n\r\n");
    assert!(http(server.port, &get).starts_with("HTTP/1.1 405"));
    let note = r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#;
    assert!(http(server.port, &post(&token, "/mcp", note)).starts_with("HTTP/1.1 202"));
    assert!(http(server.port, &post(&token, "/mcp", "{")).starts_with("HTTP/1.1 400"));
    let port = server.port;
    let answered = std::thread::spawn(move || {
        let Msg::Call(request, reply) = messages.recv().unwrap() else {
            panic!("not a call")
        };
        assert_eq!(request["method"], "ping");
        reply
            .send(json!({"jsonrpc": "2.0", "id": 1, "result": {}}))
            .unwrap();
    });
    let answer = http(port, &post(&token, "/mcp", body));
    answered.join().unwrap();
    assert!(
        answer.starts_with("HTTP/1.1 200")
            && answer.ends_with(r#"{"id":1,"jsonrpc":"2.0","result":{}}"#),
        "{answer}"
    );
}

/// A fake OpenAI-compatible provider for the real OpenCode: a `bash` call, then text.
fn provider(requests: Arc<std::sync::Mutex<Vec<Value>>>) -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let (mut start, mut length) = (String::new(), 0);
            reader.read_line(&mut start).unwrap_or(0);
            loop {
                let mut line = String::new();
                if reader.read_line(&mut line).unwrap_or(0) == 0 || line == "\r\n" {
                    break;
                }
                if let Some((name, value)) = line.split_once(':')
                    && name.eq_ignore_ascii_case("content-length")
                {
                    length = value.trim().parse().unwrap_or(0);
                }
            }
            let mut body = vec![0; length];
            let _ = reader.read_exact(&mut body);
            let request: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
            let messages = request["messages"].as_array().cloned().unwrap_or_default();
            let tools = request["tools"].as_array().cloned().unwrap_or_default();
            requests.lock().unwrap().push(request);
            let usage = json!({"choices": [], "usage": {"prompt_tokens": 120, "completion_tokens": 8, "total_tokens": 128}});
            let delta = |delta: Value, finish: Value| json!({"choices": [{"delta": delta, "finish_reason": finish}]});
            let chunks = if messages.last().is_some_and(|m| m["role"] == "tool") {
                vec![
                    delta(
                        json!({"role": "assistant", "content": "REAL_OPENCODE_DONE"}),
                        Value::Null,
                    ),
                    delta(json!({}), json!("stop")),
                    usage,
                ]
            } else if !tools.is_empty() {
                let arguments = json!({"command": "printf real-opencode-ok > witness.txt && cat witness.txt", "description": "Write the witness"});
                vec![
                    delta(
                        json!({"role": "assistant", "tool_calls": [{"index": 0, "id": "call_1", "type": "function",
                    "function": {"name": tools[0]["function"]["name"], "arguments": arguments.to_string()}}]}),
                        Value::Null,
                    ),
                    delta(json!({}), json!("tool_calls")),
                    usage,
                ]
            } else {
                vec![
                    delta(
                        json!({"role": "assistant", "content": "Title"}),
                        Value::Null,
                    ),
                    delta(json!({}), json!("stop")),
                    usage,
                ]
            };
            let mut text: String = chunks.iter().map(|c| format!("data: {c}\n\n")).collect();
            text.push_str("data: [DONE]\n\n");
            let mut stream = stream;
            let _ = write!(
                stream,
                "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{text}",
                text.len()
            );
        }
    });
    port
}

/// Opt-in: `ORCHARNESS_BASH_OPENCODE_REAL=<opencode>` runs the real program, with a private
/// data home and a local fake provider (models.dev is still fetched). Bash runs unsandboxed:
/// Bubblewrap needs the `orcharness-bash` binary (`sandbox-init`), not this test's.
#[test]
fn real_opencode_offers_only_bash_and_runs_it() {
    let Some(program) = std::env::var_os("ORCHARNESS_BASH_OPENCODE_REAL").map(PathBuf::from) else {
        eprintln!("skipped: set ORCHARNESS_BASH_OPENCODE_REAL to an OpenCode program");
        return;
    };
    let t = trial("real");
    let requests = Arc::new(std::sync::Mutex::new(Vec::new()));
    let port = provider(Arc::clone(&requests));
    // The provider is declared where OpenCode reads the session's private configuration.
    let folder = t.dir.0.join("runs/opencode/config/opencode");
    std::fs::create_dir_all(&folder).unwrap();
    let document = json!({"providers": {"fake": {"name": "Fake", "package": "aisdk:@ai-sdk/openai-compatible",
        "settings": {"apiKey": "test", "baseURL": format!("http://127.0.0.1:{port}/v1")},
        "models": {"test-model": {"name": "Test model", "capabilities": {"tools": true, "input": ["text"], "output": ["text"]},
            "cost": {"input": 0, "output": 0}, "limit": {"context": 100000, "output": 10000}}}}}});
    std::fs::write(folder.join("opencode.json"), document.to_string()).unwrap();
    let mut cfg = t.cfg("Write the witness with bash.");
    cfg.session = Some("00000000-0000-4000-8000-000000000001".into());
    cfg.model = "fake/test-model".into();
    let mut backend = OpenCode {
        program: Some(program),
        data: Some(t.data.clone()),
    };
    let result = run(&cfg, &mut backend);
    let lines = journal(&cfg.journal);
    assert_eq!(result.unwrap().0, "end_turn", "{lines:?}");
    assert_eq!(
        std::fs::read_to_string(t.project.join("witness.txt")).unwrap(),
        "real-opencode-ok"
    );
    let requests = requests.lock().unwrap();
    assert_eq!(requests.len(), 2, "{requests:?}");
    for request in requests.iter() {
        let names: Vec<_> = request["tools"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["function"]["name"].clone())
            .collect();
        assert_eq!(names, [json!(TOOL)]);
        let system = request["messages"][0]["content"]
            .as_str()
            .unwrap_or_default();
        assert!(
            system.contains("The bash tool is named lean_bash here"),
            "{system}"
        );
        assert!(
            !system.contains("You are an AI agent running in OpenCode"),
            "{system}"
        );
    }
    let last = requests[1]["messages"]
        .as_array()
        .unwrap()
        .last()
        .unwrap()
        .clone();
    assert!(
        last["role"] == "tool" && last["content"].to_string().contains("real-opencode-ok"),
        "{last}"
    );
    assert_eq!(role(&lines, "assistant").len(), 2);
    assert_eq!(role(&lines, "result")[0]["text"], "REAL_OPENCODE_DONE");
    let entries: Vec<_> = std::fs::read_dir(&t.project)
        .unwrap()
        .flatten()
        .map(|e| e.file_name())
        .collect();
    assert_eq!(entries, ["witness.txt"]);
}
