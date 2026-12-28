//! Contract tests of the default backend (PRD 05) against `tests/fake_claude.py`, a
//! fake `claude -p` that replays stream-json: no model, no real Claude Code, no
//! credential. Each test copies the fake into its own directory with its scenario.

use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

const FAKE_TOKEN: &str = "sk-ant-oat01-FAKE-token-0123456789";
const FAKE_KEY: &str = "sk-ant-api03-FAKE-key-0123456789";
const CREDENTIALS: &str = "CREDENTIALS-FILE-MARKER-4242";

struct Trial {
    root: PathBuf,
    work: PathBuf,
    fake: PathBuf,
}

fn drain(mut pipe: impl std::io::Read + Send + 'static) -> std::thread::JoinHandle<Vec<u8>> {
    std::thread::spawn(move || {
        let mut bytes = Vec::new();
        pipe.read_to_end(&mut bytes).unwrap();
        bytes
    })
}

impl Trial {
    fn new(name: &str, script: Value) -> Trial {
        let root = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("lh-claude-{name}"));
        let _ = std::fs::remove_dir_all(&root);
        let (work, fake, home) = (root.join("work"), root.join("fake"), root.join("home"));
        for dir in [&work.join("skills/deploy"), &fake, &home.join(".claude")] {
            std::fs::create_dir_all(dir).unwrap();
        }
        std::fs::write(work.join("AGENTS.md"), "Always write tests.\n").unwrap();
        std::fs::write(
            work.join("skills/deploy/SKILL.md"),
            "---\nname: deploy\ndescription: How to deploy.\n---\nSKILL BODY MARKER\n",
        )
        .unwrap();
        // The host login, as Claude Code keeps it: never read by orcharness-bash, never seen by bash.
        std::fs::write(home.join(".claude/.credentials.json"), CREDENTIALS).unwrap();
        std::fs::copy(
            Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fake_claude.py"),
            fake.join("claude"),
        )
        .unwrap();
        std::fs::write(fake.join("script.json"), script.to_string()).unwrap();
        Trial { root, work, fake }
    }

    /// Run the harness; a run longer than a minute is killed and fails the test.
    fn run(&self, extra: &[&str], env: &[(&str, &str)]) -> Output {
        let mut child = Command::new(env!("CARGO_BIN_EXE_orcharness-bash"))
            .args(["run", "--task", "Create out.txt", "--workdir"])
            .arg(&self.work)
            .arg("--journal")
            .arg(self.root.join("journal.jsonl"))
            .args(extra)
            .current_dir(&self.root)
            .env("ORCHARNESS_BASH_CLAUDE", self.fake.join("claude"))
            .env("HOME", self.root.join("home"))
            .env_remove("CLAUDE_CODE_OAUTH_TOKEN")
            .env_remove("ANTHROPIC_API_KEY")
            .envs(env.iter().copied())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        // Even a usage error can fill a small pipe before the child can exit.
        let stdout = drain(child.stdout.take().unwrap());
        let diagnostics = drain(child.stderr.take().unwrap());
        let deadline = Instant::now() + Duration::from_secs(60);
        let (status, timed_out) = loop {
            if let Some(status) = child.try_wait().unwrap() {
                break (status, false);
            }
            if Instant::now() > deadline {
                child.kill().unwrap();
                break (child.wait().unwrap(), true);
            }
            std::thread::sleep(Duration::from_millis(50));
        };
        let out = Output {
            status,
            stdout: stdout.join().unwrap(),
            stderr: diagnostics.join().unwrap(),
        };
        assert!(
            !timed_out,
            "harness still running after 60 s: {}",
            stderr(&out)
        );
        out
    }

    fn journal(&self) -> Vec<Value> {
        read_jsonl(&self.root.join("journal.jsonl"))
    }

    /// Every message the fake received or logged.
    fn log(&self) -> Vec<Value> {
        read_jsonl(&self.fake.join("log.jsonl"))
    }

    fn find(&self, key: &str) -> Vec<Value> {
        self.log()
            .into_iter()
            .filter_map(|l| l.get(key).cloned())
            .collect()
    }

    /// Text of each `bash` result the model got.
    fn results(&self) -> Vec<String> {
        self.find("tool_answer")
            .iter()
            .map(|a| {
                a["result"]["content"][0]["text"]
                    .as_str()
                    .unwrap()
                    .to_string()
            })
            .collect()
    }
}

impl Drop for Trial {
    /// Kept when the test fails, to read its journal and the fake's log.
    fn drop(&mut self) {
        if !std::thread::panicking() {
            let _ = std::fs::remove_dir_all(&self.root);
        }
    }
}

fn read_jsonl(path: &Path) -> Vec<Value> {
    std::fs::read_to_string(path)
        .unwrap_or_default()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect()
}

/// The first user message of a new session: Freehand's environment lines (the
/// workdir, this system, the shell, the date), then the task.
fn assert_first_message(t: &Trial, text: &Value) {
    let text = text.as_str().unwrap();
    let head = format!("<environment>\ncwd: {}\nos: ", t.work.display());
    let system = if cfg!(target_os = "macos") {
        "macOS "
    } else {
        "Linux "
    };
    assert!(text.starts_with(&format!("{head}{system}")), "{text}");
    assert!(text.contains("\nshell: bash (each command runs in a fresh bash -c)\ndate: "));
    assert!(text.ends_with("</environment>\n\nCreate out.txt"), "{text}");
    if cfg!(target_os = "macos") {
        assert!(!text.contains("Linux"), "{text}");
    }
}

fn stderr(out: &Output) -> String {
    String::from_utf8_lossy(&out.stderr).into_owned()
}

/// A run that no daemon started, the bench's, says to Claude Code what it said before a client
/// could speak to a running turn: no field of those messages, in the prompt nor in the Stop.
#[test]
fn a_run_without_a_client_speaks_to_claude_code_as_before() {
    let t = Trial::new(
        "no-control",
        json!({"steps": [{"command": "true"}, {"wait_interrupt": true}, {"text": "never"}]}),
    );
    let stop = t.root.join("stop");
    let asked = stop.clone();
    let log = t.fake.join("log.jsonl");
    // Once Claude Code runs the command, its prompt is read: the Stop then has a turn to end.
    let user = std::thread::spawn(move || {
        let until = Instant::now() + Duration::from_secs(40);
        while !std::fs::read_to_string(&log).is_ok_and(|log| log.contains("\"tool_answer\""))
            && Instant::now() < until
        {
            std::thread::sleep(Duration::from_millis(20));
        }
        std::fs::write(asked, "").unwrap();
    });
    t.run(&["--stop-file", stop.to_str().unwrap()], &[]);
    user.join().unwrap();
    let received = t.find("received");
    let prompts: Vec<_> = received.iter().filter(|m| m["type"] == "user").collect();
    let [prompt] = prompts[..] else {
        panic!("{prompts:?}")
    };
    let mut fields: Vec<_> = prompt.as_object().unwrap().keys().collect();
    fields.sort();
    assert_eq!(
        fields,
        ["message", "parent_tool_use_id", "session_id", "type"]
    );
    let stops = received.iter().map(|m| &m["request"]);
    let stops: Vec<_> = stops.filter(|r| r["subtype"] == "interrupt").collect();
    assert_eq!(stops, [&json!({"subtype": "interrupt"})]);
    assert!(t.journal().iter().all(|row| row["role"] != "steer"));
}

#[test]
fn drives_claude_with_one_bash_tool_and_journals_each_request() {
    let t = Trial::new(
        "ok",
        json!({"steps": [
            {"permission": "Bash"},
            {"command": "echo hello > out.txt && echo done"},
            {"call": "other"},
            {"command": "cat out.txt"},
            {"text": "Done."}
        ],
        // The result counts more output than the frames seen: it wins.
        "result_usage": {"input_tokens": 9, "output_tokens": 99,
                         "cache_read_input_tokens": 600, "cache_creation_input_tokens": 150}}),
    );
    let out = t.run(&["--max-tokens", "4000", "--no-cache"], &[]);
    assert!(out.status.success(), "{}", stderr(&out));
    assert_eq!(
        std::fs::read_to_string(t.work.join("out.txt")).unwrap(),
        "hello\n"
    );
    assert!(!t.work.join("other-tool-ran").exists());

    // Flags: one MCP tool over stdio, nothing of Claude Code's own config, never --bare.
    let start = &t.find("argv")[0];
    let argv: Vec<&str> = start
        .as_array()
        .unwrap()
        .iter()
        .map(|a| a.as_str().unwrap())
        .collect();
    let system_file = argv[argv
        .iter()
        .position(|a| *a == "--system-prompt-file")
        .unwrap()
        + 1];
    let expected = [
        "-p",
        "--output-format",
        "stream-json",
        "--verbose",
        "--include-partial-messages",
        "--input-format",
        "stream-json",
        "--no-session-persistence",
        "--disable-slash-commands",
        "--tools",
        "",
        "--strict-mcp-config",
        "--mcp-config",
        r#"{"mcpServers":{"lean":{"name":"lean","type":"sdk"}}}"#,
        "--allowedTools",
        "mcp__lean__bash,mcp__lean__view_media",
        "--setting-sources=",
        "--safe-mode",
        "--no-chrome",
        "--permission-mode",
        "default",
        "--permission-prompt-tool",
        "stdio",
        "--system-prompt-file",
        system_file,
        "--model",
        "claude-opus-5-5",
    ];
    assert_eq!(argv, expected);
    // The context: AGENTS.md and the skills index, no skill body, no task; its
    // file is gone with the run's private directory.
    assert!(!Path::new(system_file).exists());
    let system = t.find("system")[0].as_str().unwrap().to_string();
    assert!(system.contains("Always write tests.") && system.contains("- deploy: How to deploy."));
    assert!(!system.contains("SKILL BODY MARKER") && !system.contains("Create out.txt"));
    // Stable prefix (PRD 06): the workdir path comes with the task, not in the system prompt.
    assert!(!system.contains(t.work.to_str().unwrap()), "{system}");
    let prompts = t.find("prompt");
    assert_eq!(prompts.len(), 1);
    assert_first_message(&t, &prompts[0]);
    let env = &t.find("env")[0];
    assert_eq!(env["CLAUDE_CODE_PROMPT_CACHE_TTL"], "5m");
    assert_eq!(env["CLAUDE_CODE_MAX_OUTPUT_TOKENS"], "4000");
    assert_eq!(env["DISABLE_PROMPT_CACHING"], "1");
    assert_eq!(env["DISABLE_AUTOUPDATER"], "1");
    // Same model policy as orcharness-kernel by default: no switch to another model after a refusal.
    assert_eq!(env["CLAUDE_CODE_DISABLE_REFUSAL_FALLBACK"], "1");
    assert_eq!(t.find("cwd")[0], json!(t.work.to_str().unwrap()));

    // The MCP server: declared at initialize, one tool `bash` with its schema.
    assert_eq!(t.find("initialize")[0]["sdkMcpServers"], json!(["lean"]));
    let init = &t.find("mcp_initialize")[0]["response"]["mcp_response"]["result"];
    assert_eq!(init["serverInfo"]["name"], "lean");
    let tools = &t.find("tools_list")[0]["response"]["mcp_response"]["result"]["tools"];
    assert_eq!(tools.as_array().unwrap().len(), 2);
    assert_eq!(tools[0]["name"], "bash");
    assert_eq!(tools[1]["name"], "view_media");
    assert_eq!(
        tools[0]["inputSchema"]["required"],
        json!(["command", "description"])
    );

    // Permissions: Claude Code's Bash refused, ours allowed; the other tool never runs.
    let permissions = t.find("permission_answer");
    assert_eq!(permissions[0]["behavior"], "deny");
    assert_eq!(permissions[1]["behavior"], "allow");
    let answers = t.find("tool_answer");
    let results = t.results();
    // The meter is on by default: one line on the request's first result.
    assert!(
        results[0].contains("done\n\n[exit code: 0]\n[harness] turn 1 | context "),
        "{}",
        results[0]
    );
    assert!(!results[1].contains("[harness]"), "{}", results[1]);
    assert_eq!(answers[1]["result"]["isError"], true);
    assert!(results[1].contains("unknown tool other"), "{}", results[1]);
    assert!(results[2].starts_with("hello"));

    // Journal: the start line, one line per request frame that changes its usage
    // (frames merged), the result.
    let journal = t.journal();
    let roles: Vec<&str> = journal
        .iter()
        .map(|l| l["role"].as_str().unwrap())
        .collect();
    assert_eq!(
        roles,
        [
            "start",
            "denied",
            "assistant",
            "assistant",
            "tool",
            "meter",
            "tool",
            "assistant",
            "assistant",
            "tool",
            "meter",
            "assistant",
            "assistant",
            "result",
            "reconcile",
            "summary"
        ]
    );
    assert_eq!(journal[0]["claude_code_version"], "9.9.9");
    assert_eq!(journal[0]["api_key_source"], "none");
    assert_eq!(
        journal[0]["tools"],
        json!(["mcp__lean__bash", "mcp__lean__view_media"])
    );
    // FR-010: the sizes of the system prompt and of the tool definitions served.
    assert_eq!(journal[0]["system_bytes"], system.len());
    assert_eq!(journal[0]["tools_bytes"], tools.to_string().len());
    // A request's line comes before its first tool call runs, which carries its turn.
    assert_eq!(
        (&journal[4]["turn"], &journal[9]["turn"]),
        (&json!(1), &json!(2))
    );
    // Its first frame is journaled as soon as it comes, then its revision.
    assert_eq!(
        (
            journal[2]["message_id"].as_str(),
            journal[2]["output_tokens"].as_u64()
        ),
        (Some("msg1"), Some(1))
    );
    let first = &journal[3];
    assert_eq!(
        (
            first["message_id"].as_str(),
            first["output_tokens"].as_u64()
        ),
        (Some("msg1"), Some(20))
    );
    assert_eq!(first["cache_write_tokens"], 50);
    assert_eq!(first["cache_write_5m_tokens"], 50);
    assert_eq!(journal[8]["cache_read_tokens"], 200);
    assert_eq!(journal[12]["text"], "Done.");
    assert_eq!(
        journal[14]["gaps"]["output_tokens"],
        json!({"requests": 45, "result": 99})
    );
    let summary = journal.last().unwrap();
    assert_eq!(summary["stop"], "end_turn");
    assert_eq!(summary["turns"], 3);
    assert_eq!(summary["output_tokens"], 99);
    assert_eq!(summary["cache_read_tokens"], 600);
    assert_eq!(summary["tool_calls"], 3);
    assert_eq!(summary["tool_errors"], 1);
    // Claude Code was told to stop: stdin closed.
    assert!(!t.find("stdin_closed").is_empty());
}

#[test]
fn meter_and_trace_report_only_the_sdk_boundary_and_observed_usage() {
    let t = Trial::new(
        "meter-trace",
        json!({
            "steps": [{"command": "cat secret.txt"}, {"text": "Done."}],
            "model_usage": {"claude-opus-5-5": {"contextWindow": 200000}},
        }),
    );
    std::fs::write(t.work.join("secret.txt"), FAKE_TOKEN).unwrap();
    let out = t.run(
        &["--meter", "--trace", "--no-python-rule"],
        &[("CLAUDE_CODE_OAUTH_TOKEN", FAKE_TOKEN)],
    );
    assert!(out.status.success(), "{}", stderr(&out));
    let journal = t.journal();
    let record = journal
        .iter()
        .find(|line| line["role"] == "sdk_tool_result")
        .unwrap();
    let outputs = t.results();
    assert_eq!(record["content"], outputs[0]);
    assert!(outputs[0].contains("[REDACTED]") && !outputs[0].contains(FAKE_TOKEN));
    // Freehand's meter line: no window yet (Claude Code says it at the end), a priced cost.
    assert!(
        outputs[0].contains("\n[harness] turn 1 | context 153 tokens | total in 153 (cached "),
        "{}",
        outputs[0]
    );
    assert!(outputs[0].contains(" | $0.") && outputs[0].ends_with(" min elapsed"));
    assert!(!journal.iter().any(|line| line["role"] == "request_trace"));
    let meter = &journal.last().unwrap()["meter"];
    assert_eq!(meter["context_window_tokens"], 200000);
    assert_eq!(meter["sdk_reported_cost_usd"], 0.01);
    assert_eq!(meter["measured_input_tokens"], 253);
}

#[test]
fn a_frame_after_the_tool_call_still_counts_in_its_request() {
    let t = Trial::new(
        "late",
        json!({"steps": [{"command": "true", "late": "Checked."}, {"text": "Done."}]}),
    );
    let out = t.run(&[], &[]);
    assert!(out.status.success(), "{}", stderr(&out));
    let journal = t.journal();
    // Journaled at each frame (before its command ran), then again with the late frame.
    let lines: Vec<&Value> = journal
        .iter()
        .filter(|l| l["message_id"] == "msg1")
        .collect();
    let out_tokens: Vec<_> = lines.iter().map(|l| l["output_tokens"].as_u64()).collect();
    assert_eq!(out_tokens, [Some(1), Some(20), Some(70)]);
    assert!(lines.iter().all(|l| l["turn"] == 1));
    assert_eq!(lines[2]["text"], "Checked.");
    // Counted once: msg1's 70 plus msg2's 5. No gap left for the result to fill.
    let summary = journal.last().unwrap();
    assert_eq!(
        (&summary["output_tokens"], &summary["turns"]),
        (&json!(75), &json!(2))
    );
    assert!(journal.iter().all(|l| l["role"] != "reconcile"));
}

#[test]
fn a_request_is_journaled_before_its_command_runs() {
    // The journal read while the command runs: what a kill at that moment would leave.
    let t = Trial::new(
        "early",
        json!({"steps": [{"command": "sleep 2", "snapshot": 0.5}, {"text": "Done."}]}),
    );
    let out = t.run(&[], &[]);
    assert!(out.status.success(), "{}", stderr(&out));
    let snapshot = t.find("snapshot")[0].as_str().unwrap().to_string();
    let seen: Vec<Value> = snapshot
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert!(seen.iter().all(|l| l["role"] != "tool"), "{snapshot}");
    let request = seen.iter().rfind(|l| l["role"] == "assistant").unwrap();
    assert_eq!(
        (
            request["message_id"].as_str(),
            request["output_tokens"].as_u64()
        ),
        (Some("msg1"), Some(20))
    );
}

#[test]
fn a_silent_claude_ends_the_run_as_claude_error() {
    for (name, script) in [
        ("hang-init", json!({"hang_init": true, "steps": []})),
        (
            "hang-turn",
            json!({"steps": [{"command": "true"}, {"hang": true}]}),
        ),
        // Pings say Claude Code is alive, not that the turn progresses.
        (
            "ping-turn",
            json!({"steps": [{"command": "true"}, {"hang": true, "ping": 0.2}]}),
        ),
    ] {
        let phase = if name == "hang-init" {
            "(initialize)"
        } else {
            "(turn)"
        };
        // On a busy machine the fake CLI may take longer than that to start, which is silence too:
        // the turn was not reached then, and nothing of it was tried.
        let mut tries = [2, 4, 8, 16].into_iter();
        let journal = loop {
            let stall = tries.next().expect("claude never got to its turn");
            let t = Trial::new(name, script.clone());
            let started = Instant::now();
            let stall_s = stall.to_string();
            let out = t.run(&[], &[("ORCHARNESS_BASH_CLAUDE_STALL_S", &stall_s)]);
            assert_eq!(out.status.code(), Some(1), "{}", stderr(&out));
            assert!(started.elapsed() < Duration::from_secs(28 + stall));
            let journal = t.journal();
            let error = journal.iter().find(|l| l["role"] == "error").unwrap();
            let error = error["error"].as_str().unwrap();
            assert!(
                error.contains(&format!("sent nothing for {stall} s")),
                "{error}"
            );
            if error.ends_with(phase) {
                break journal;
            }
            assert!(error.ends_with("(initialize)"), "{error}");
        };
        assert_eq!(journal.last().unwrap()["stop"], "claude_error");
    }
}

#[test]
fn a_claude_that_cannot_start_leaves_a_claude_error_summary() {
    let t = Trial::new("spawn", json!({"steps": []}));
    let missing = t.root.join("no-such-claude");
    let out = t.run(
        &[],
        &[("ORCHARNESS_BASH_CLAUDE", missing.to_str().unwrap())],
    );
    assert_eq!(out.status.code(), Some(1), "{}", stderr(&out));
    let journal = t.journal();
    assert!(
        journal[0]["error"]
            .as_str()
            .unwrap()
            .starts_with("cannot start claude")
    );
    assert_eq!(journal.last().unwrap()["stop"], "claude_error");
}

#[test]
fn another_tool_in_system_init_stops_before_any_call() {
    let t = Trial::new(
        "init",
        json!({"tools": ["Bash", "mcp__lean__bash"], "steps": [{"command": "touch ran"}]}),
    );
    let out = t.run(&[], &[]);
    assert_eq!(out.status.code(), Some(1), "{}", stderr(&out));
    assert!(!t.work.join("ran").exists());
    assert!(t.find("tool_answer").is_empty());
    let journal = t.journal();
    assert!(
        journal[1]["error"]
            .as_str()
            .unwrap()
            .contains("system/init lists")
    );
    assert_eq!(journal.last().unwrap()["stop"], "tool_check");
    assert_eq!(journal.last().unwrap()["tool_calls"], 0);
}

#[test]
fn the_tool_call_past_the_limit_is_not_run_and_the_turn_is_interrupted() {
    let steps: Vec<Value> = (1..=3)
        .map(|i| json!({"command": format!("echo c{i} >> calls.txt")}))
        // The extra command can be answered before the fake's control
        // thread handles the interrupt. Do not send a natural result first.
        .chain([json!({"wait_interrupt": true})])
        .collect();
    let t = Trial::new("calls", json!({"steps": steps}));
    let out = t.run(&["--max-tool-calls", "1"], &[]);
    assert_eq!(out.status.code(), Some(3), "{}", stderr(&out));
    assert_eq!(
        std::fs::read_to_string(t.work.join("calls.txt")).unwrap(),
        "c1\n"
    );
    // A call that comes before Claude Code sees the interrupt is answered as aborted.
    let answers = t.find("tool_answer");
    assert!(answers[1..].iter().all(|a| a["result"]["isError"] == true));
    assert!(t.results()[1].contains("tool-call limit"));
    assert_eq!(t.find("interrupt").len(), 1);
    let summary = t.journal().pop().unwrap();
    assert_eq!(
        (summary["stop"].as_str(), summary["tool_calls"].as_u64()),
        (Some("max_tool_calls"), Some(1))
    );
}

#[test]
fn max_turns_is_passed_to_claude_which_stops_before_the_next_request() {
    let steps: Vec<Value> = (1..=3)
        .map(|i| json!({"command": format!("echo t{i} >> turns.txt")}))
        .collect();
    let t = Trial::new("turns-cli", json!({"steps": steps}));
    let out = t.run(&["--max-turns", "1"], &[]);
    assert_eq!(out.status.code(), Some(3), "{}", stderr(&out));
    let argv = t.find("argv")[0].clone();
    let at = argv
        .as_array()
        .unwrap()
        .iter()
        .position(|a| a == "--max-turns")
        .unwrap();
    assert_eq!(argv[at + 1], "1");
    assert!(t.find("interrupt").is_empty());
    let journal = t.journal();
    let mut ids: Vec<&Value> = journal
        .iter()
        .filter(|l| l["role"] == "assistant")
        .map(|l| &l["message_id"])
        .collect();
    ids.dedup();
    let requests = ids.len();
    let summary = journal.last().unwrap();
    assert_eq!(
        (
            requests,
            summary["stop"].as_str(),
            summary["turns"].as_u64()
        ),
        (1, Some("max_turns"), Some(1))
    );

    // Zero: the model is never called.
    let t = Trial::new("turns-zero", json!({"steps": [{"command": "touch ran"}]}));
    let out = t.run(&["--max-turns", "0"], &[]);
    assert_eq!(out.status.code(), Some(3), "{}", stderr(&out));
    assert!(t.log().is_empty(), "claude was started");
    assert_eq!(t.journal().last().unwrap()["stop"], "max_turns");
}

#[test]
fn a_request_past_max_turns_interrupts_the_turn() {
    let steps: Vec<Value> = (1..=3)
        .map(|i| json!({"command": format!("echo t{i} >> turns.txt")}))
        .chain([json!({"wait_interrupt": true})])
        .collect();
    // A Claude Code that would not honour --max-turns: orcharness-bash stops it.
    let t = Trial::new("turns", json!({"steps": steps, "ignore_max_turns": true}));
    let out = t.run(&["--max-turns", "1"], &[]);
    assert_eq!(out.status.code(), Some(3), "{}", stderr(&out));
    assert_eq!(t.find("interrupt").len(), 1);
    // The second request is seen, then interrupted: its call is answered as aborted.
    assert_eq!(
        std::fs::read_to_string(t.work.join("turns.txt")).unwrap(),
        "t1\n"
    );
    assert!(t.results()[1].contains("Operation aborted"));
    let summary = t.journal().pop().unwrap();
    assert_eq!(summary["stop"], "max_turns");
}

#[test]
fn credentials_stay_out_of_bash_the_journal_and_the_model() {
    // Everything bash can read, reversed so redaction cannot hide a leak.
    // `ps -E` (macOS): the environment of every process the sandbox may inspect.
    let dump = "{ env; ps -ax -E -ww -o command; for f in /proc/[0-9]*/environ /proc/[0-9]*/cmdline; do tr '\\0' '\\n' < $f; echo; done; \
                cat ~/.claude/.credentials.json; find \"$PWD\" /tmp \"$HOME\" /run -type f ! -name orcharness-bash \
                -exec cat {} + ; } 2>/dev/null | rev";
    let t = Trial::new(
        "secrets",
        json!({"steps": [{"command": dump}, {"text": "Done."}]}),
    );
    let out = t.run(
        &["--max-output-bytes", "2097152"],
        &[
            ("CLAUDE_CODE_OAUTH_TOKEN", FAKE_TOKEN),
            ("ANTHROPIC_API_KEY", FAKE_KEY),
            ("CLAUDE_CONFIG_DIR", "/elsewhere"),
            ("ANTHROPIC_BASE_URL", "http://127.0.0.1:9"),
        ],
    );
    assert!(out.status.success(), "{}", stderr(&out));

    // Claude Code alone gets the token, and one identity: no inherited CLAUDE* or ANTHROPIC*.
    let env = &t.find("env")[0];
    assert_eq!(env["CLAUDE_CODE_OAUTH_TOKEN"], FAKE_TOKEN);
    let mut names: Vec<&str> = env
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    names.retain(|n| !["PATH", "HOME", "LANG", "TERM", "TMPDIR"].contains(n));
    // macOS: Claude Code finds its keychain login under `USER`.
    names.retain(|n| !(cfg!(target_os = "macos") && *n == "USER"));
    names.sort();
    // Python adds LC_CTYPE on its own when LANG is unset, and on macOS the
    // system's text encoding.
    names.retain(|n| !["LC_CTYPE", "__CF_USER_TEXT_ENCODING"].contains(n));
    assert_eq!(
        names,
        [
            "CLAUDE_CODE_DISABLE_REFUSAL_FALLBACK",
            "CLAUDE_CODE_OAUTH_TOKEN",
            "CLAUDE_CODE_PROMPT_CACHE_TTL",
            "CLAUDE_CODE_SDK_MCP_TOOL_IDLE_TIMEOUT",
            "DISABLE_AUTOUPDATER",
            "DISABLE_AUTO_COMPACT"
        ]
    );
    let argv = t.find("argv")[0].to_string();
    assert!(!argv.contains(FAKE_TOKEN) && !argv.contains(CREDENTIALS));

    // What the model got back: the dump ran, without any credential.
    let results = t.results();
    assert!(
        results[0].contains("rev") || results[0].contains("=HTAP"),
        "{}",
        results[0]
    );
    assert!(!results[0].contains("bytes omitted"), "dump truncated");
    let journal = std::fs::read_to_string(t.root.join("journal.jsonl")).unwrap();
    let received = t.find("received");
    let to_model = serde_json::to_string(&received).unwrap();
    for secret in [FAKE_TOKEN, FAKE_KEY, CREDENTIALS] {
        let reversed: String = secret.chars().rev().collect();
        for needle in [secret, reversed.as_str()] {
            assert!(!to_model.contains(needle), "{needle} reached the model");
            assert!(!journal.contains(needle), "{needle} in the journal");
            assert!(
                !results.concat().contains(needle),
                "{needle} in a bash result"
            );
        }
    }
    // Nothing written in the workdir holds a credential.
    for secret in [FAKE_TOKEN, CREDENTIALS] {
        let grep = Command::new("grep")
            .args(["-rqF", secret])
            .arg(&t.work)
            .status()
            .unwrap();
        assert_eq!(grep.code(), Some(1));
    }
}

#[test]
fn bash_on_the_host_is_refused() {
    let t = Trial::new("none", json!({"steps": []}));
    let out = t.run(&["--sandbox", "none"], &[]);
    assert_eq!(out.status.code(), Some(2));
    assert!(stderr(&out).contains("~/.claude"));
    assert!(t.log().is_empty(), "claude was started");
}

// The stand-in `docker` runs GNU `timeout`, as a Linux container does.
#[cfg(target_os = "linux")]
#[test]
fn the_docker_executor_runs_commands_and_reads_the_context_in_the_container() {
    let t = Trial::new(
        "docker",
        json!({"steps": [{"command": "echo hi > in-container.txt; pwd"}, {"text": "Done."}]}),
    );
    // A stand-in `docker`: runs `exec ... <container> <command...>` locally, in -w.
    let bin = t.root.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let calls = t.root.join("docker-calls");
    std::fs::write(
        bin.join("docker"),
        format!(
            "#!/bin/bash\nprintf '%s\\n' \"$*\" >> {}\n\
             [ \"$1 $2 $3 $4 $5 $6 $7\" = \"exec -i -e ORCHARNESS_BASH_EXEC=1 -u 1000:1000 -w\" ] || exit 99\n\
             cd \"$8\" && shift 9 && exec \"$@\"\n",
            calls.display()
        ),
    )
    .unwrap();
    std::os::unix::fs::PermissionsExt::set_mode(
        &mut std::fs::metadata(bin.join("docker")).unwrap().permissions(),
        0o755,
    );
    Command::new("chmod")
        .arg("755")
        .arg(bin.join("docker"))
        .status()
        .unwrap();
    let path = format!("{}:{}", bin.display(), std::env::var("PATH").unwrap());
    let sandbox = "docker:1000:1000@trial-1";
    let out = t.run(&["--sandbox", sandbox], &[("PATH", &path)]);
    assert!(out.status.success(), "{}", stderr(&out));
    assert!(t.work.join("in-container.txt").exists());
    assert!(t.results()[0].starts_with(t.work.to_str().unwrap()));
    let calls = std::fs::read_to_string(calls).unwrap();
    // The sandbox check, AGENTS.md, the skills listing and SKILL.md, the environment
    // lines (the container's system and repository, one command), the command through
    // the background wrapper (a multi-line script), then the kill of its process group at
    // the end of the task, each under `timeout`.
    let execs: Vec<_> = calls.lines().filter(|l| l.starts_with("exec ")).collect();
    assert_eq!(execs.len(), 7, "{calls}");
    assert!(execs[4].contains(" bash -c uname -sr; d="), "{calls}");
    assert!(
        execs
            .iter()
            .all(|l| l.contains(" trial-1 timeout -s KILL ")),
        "{calls}"
    );
    assert!(execs[5].ends_with("bash -c exec bash -c 'd=${TMPDIR:-/tmp}/lh-bg-$(id -u)"));
    assert!(execs[6].contains(" bash -c kill -KILL -- -"), "{calls}");
    assert!(
        calls.contains("AGENTS.md") && calls.contains("SKILL.md"),
        "{calls}"
    );
    let system = t.find("system")[0].to_string();
    assert!(system.contains("Always write tests.") && system.contains("- deploy: How to deploy."));
    // claude starts outside the container path.
    assert_ne!(t.find("cwd")[0], json!(t.work.to_str().unwrap()));
}

#[test]
fn a_long_command_goes_on_in_the_background_of_the_sandbox_session() {
    let t = Trial::new(
        "background",
        json!({"steps": [
            {"command": "echo up; sleep 2; echo fin", "input": {"async_after": 1}},
            // The log of the command that went to the background: the one with a status.
            {"command": "sleep 3; for s in $TMPDIR/lh-bg-*/*.log.status; do cat \"$s\" \"${s%.status}\"; done"},
            {"text": "Done."}
        ]}),
    );
    let out = t.run(&[], &[]);
    assert!(out.status.success(), "{}", stderr(&out));
    let results = t.results();
    assert!(results[0].starts_with("up\n\n[still running after 1s, in the background: pid "));
    // bwrap: the session's own /tmp; Seatbelt: the run's private folder.
    let logs = if cfg!(target_os = "macos") {
        "/tmp/lh-bg-"
    } else {
        ", log /tmp/lh-bg-"
    };
    assert!(results[0].contains(logs), "{results:?}");
    assert!(
        results[1].starts_with("[exit code: 0]\nup\nfin\n"),
        "{results:?}"
    );
    let tool = t
        .journal()
        .into_iter()
        .find(|l| l["role"] == "tool")
        .unwrap();
    assert_eq!(
        (&tool["backgrounded"], &tool["description"]),
        (&json!(true), &json!("step"))
    );
    let log = tool["log"].as_str().unwrap();
    assert!(tool["pid"].as_u64().is_some() && log.ends_with(".log"));
    assert!(
        log.starts_with("/tmp/lh-bg-") || cfg!(target_os = "macos"),
        "{log}"
    );
}

#[test]
fn a_refusal_ends_the_run_as_a_refusal_by_default() {
    let t = Trial::new(
        "refusal-off",
        json!({"steps": [{"command": "true"}, {"refuse": "claude-other"}, {"text": "Done."}]}),
    );
    let out = t.run(&["--model", "claude-first"], &[]);
    assert_eq!(out.status.code(), Some(1), "{}", stderr(&out));
    let journal = t.journal();
    // The refused request and Claude Code's own retry; the no-fallback notice repeats the second.
    let refusal: Vec<_> = journal.iter().filter(|l| l["role"] == "refusal").collect();
    let seen: Vec<_> = refusal
        .iter()
        .map(|l| (&l["turn"], &l["model"], &l["category"]))
        .collect();
    let first = (json!("claude-first"), json!("reasoning_extraction"));
    assert_eq!(
        seen,
        [
            (&json!(2), &first.0, &first.1),
            (&json!(3), &first.0, &first.1)
        ],
        "{journal:?}"
    );
    assert!(!journal.iter().any(|l| l["role"] == "model_switch"));
    assert_eq!(journal.last().unwrap()["stop"], "refusal");
}

#[test]
fn with_refusal_fallback_another_model_answers_and_the_run_names_both() {
    let t = Trial::new(
        "refusal-on",
        json!({"steps": [{"command": "true"}, {"refuse": "claude-other"},
                         {"command": "echo ok > out.txt"}, {"text": "Done."}]}),
    );
    let out = t.run(&["--model", "claude-first", "--refusal-fallback"], &[]);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    let env = &t.find("env")[0];
    assert!(env.get("CLAUDE_CODE_DISABLE_REFUSAL_FALLBACK").is_none());
    assert_eq!(env["CLAUDE_CODE_REFUSAL_FALLBACK_CATCH_ALL"], "1");
    let journal = t.journal();
    // The notice comes inside the retried request: the next request is no second switch.
    let switch: Vec<_> = journal
        .iter()
        .filter(|l| l["role"] == "model_switch")
        .collect();
    assert_eq!(switch.len(), 1, "{journal:?}");
    assert_eq!(
        (&switch[0]["from"], &switch[0]["to"], &switch[0]["turn"]),
        (&json!("claude-first"), &json!("claude-other"), &json!(3))
    );
    assert_eq!(
        (&switch[0]["trigger"], &switch[0]["category"]),
        (&json!("refusal"), &json!("reasoning_extraction"))
    );
    assert_eq!(journal.iter().filter(|l| l["role"] == "refusal").count(), 2);
    let summary: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(summary["stop"], "end_turn");
    let models = summary["models"].as_object().unwrap();
    assert_eq!(
        models.keys().collect::<Vec<_>>(),
        ["claude-first", "claude-other"]
    );
    // msg1 and the refused msg2 and msg3 on the first model, msg4 and msg5 on the other.
    assert_eq!(models["claude-first"]["cache_read_tokens"], 600);
    assert_eq!(models["claude-other"]["cache_read_tokens"], 900);
    assert_eq!(summary["cache_read_tokens"], 1500);
}

/// The fallback model refusing too ends that session (harness v2, run 42); with
/// `--refusal-fallback` a new session, told so, finishes the task. Never past two.
#[test]
fn with_refusal_fallback_a_session_both_models_refuse_is_started_again() {
    let refused = json!([{"command": "true"}, {"refuse": "claude-other", "final": true}]);
    let t = Trial::new(
        "refusal-restart",
        json!({"steps": refused, "steps_next": [{"command": "echo ok > out.txt"}, {"text": "Done."}]}),
    );
    let out = t.run(&["--model", "claude-first", "--refusal-fallback"], &[]);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    let journal = t.journal();
    let restarts: Vec<_> = journal.iter().filter(|l| l["role"] == "restart").collect();
    assert_eq!(restarts.len(), 1, "{journal:?}");
    assert_eq!(restarts[0]["reason"], "refusal");
    let prompts = t.find("prompt");
    assert_eq!(prompts.len(), 2, "{prompts:?}");
    assert!(!prompts[0].to_string().contains("ended on a model refusal"));
    assert!(prompts[1].to_string().contains("ended on a model refusal"));
    assert_eq!(
        std::fs::read_to_string(t.work.join("out.txt")).unwrap(),
        "ok\n"
    );
    let summary: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(summary["stop"], "end_turn");

    // Every session refusing: two new ones at most, then the run ends as a refusal.
    let t = Trial::new(
        "refusal-restart-cap",
        json!({"steps": refused, "steps_next": refused}),
    );
    let out = t.run(&["--model", "claude-first", "--refusal-fallback"], &[]);
    assert_eq!(out.status.code(), Some(1), "{}", stderr(&out));
    let journal = t.journal();
    assert_eq!(journal.iter().filter(|l| l["role"] == "restart").count(), 2);
    assert_eq!(journal.last().unwrap()["stop"], "refusal");

    // Without the flag, a refusal still ends the run at once.
    let t = Trial::new(
        "refusal-restart-off",
        json!({"steps": refused, "steps_next": refused}),
    );
    let out = t.run(&["--model", "claude-first"], &[]);
    assert_eq!(out.status.code(), Some(1), "{}", stderr(&out));
    assert!(!t.journal().iter().any(|l| l["role"] == "restart"));
}

#[test]
fn a_success_without_system_init_is_a_tool_check() {
    let t = Trial::new(
        "no-init",
        json!({"no_init": true, "steps": [{"text": "Done."}]}),
    );
    let out = t.run(&[], &[]);
    assert_eq!(out.status.code(), Some(1), "{}", stderr(&out));
    let journal = t.journal();
    assert!(
        journal
            .iter()
            .any(|l| l["role"] == "error" && l["error"].as_str().unwrap().contains("system/init"))
    );
    assert_eq!(journal.last().unwrap()["stop"], "tool_check");
}

#[test]
fn a_failure_of_the_model_stays_apart_from_one_of_the_service() {
    for (name, fail, stop) in [
        (
            "fail-output",
            json!({"text": "API Error: Claude's response exceeded the 32000 output token maximum."}),
            "model_error",
        ),
        (
            "fail-login",
            json!({"text": "Invalid API key", "error": "authentication_failed"}),
            "claude_error",
        ),
        (
            "fail-overloaded",
            json!({"text": "API Error: Repeated 529 Overloaded errors", "status": 529}),
            "claude_error",
        ),
    ] {
        let t = Trial::new(
            name,
            json!({"steps": [{"command": "true"}, {"fail": fail}]}),
        );
        let out = t.run(&[], &[]);
        assert_eq!(out.status.code(), Some(1), "{name}: {}", stderr(&out));
        let journal = t.journal();
        assert_eq!(journal.last().unwrap()["stop"], stop, "{name}");
        // The synthetic message is no request.
        assert_eq!(journal.last().unwrap()["turns"], 1, "{name}");
    }
}

#[test]
fn a_diagnostic_larger_than_a_pipe_reaches_the_trial_before_exit() {
    let t = Trial::new("big-diagnostic", json!({"steps": []}));
    let flag = format!("--{}", "x".repeat(96 * 1024));
    let out = t.run(&[&flag], &[]);
    assert_eq!(out.status.code(), Some(2));
    assert!(stderr(&out).starts_with(&format!("error: missing value for {flag}\n\nusage:")));
    assert!(t.log().is_empty(), "claude was started");
}

#[test]
fn a_mount_holding_a_claude_login_linked_outside_home_is_refused() {
    let t = Trial::new("login-link", json!({"steps": []}));
    // ~/.claude is a link to <root>/outside/login: mounting <root>/outside would expose it.
    let outside = t.root.join("outside");
    std::fs::create_dir_all(outside.join("login")).unwrap();
    let login = t.root.join("home/.claude");
    std::fs::rename(&login, outside.join("login/moved")).unwrap();
    std::os::unix::fs::symlink(outside.join("login"), &login).unwrap();
    for extra in [
        ["--skills-dir", outside.to_str().unwrap()],
        ["--workdir", outside.to_str().unwrap()],
    ] {
        let out = t.run(&extra, &[]);
        assert_eq!(out.status.code(), Some(2), "{extra:?}: {}", stderr(&out));
        assert!(stderr(&out).contains("~/.claude"), "{}", stderr(&out));
    }
    assert!(t.log().is_empty(), "claude was started");
}

#[test]
fn without_home_the_accounts_home_is_still_never_mounted() {
    let t = Trial::new("no-home", json!({"steps": []}));
    // The account's home, as `getent` gives it: the test runs with the real $HOME.
    let home = std::env::var("HOME").unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_orcharness-bash"))
        .args(["run", "--task", "t", "--workdir"])
        .arg(&t.work)
        .arg("--journal")
        .arg(t.root.join("journal.jsonl"))
        .args(["--skills-dir", &home])
        .env("ORCHARNESS_BASH_CLAUDE", t.fake.join("claude"))
        .env_remove("HOME")
        .env_remove("CLAUDE_CODE_OAUTH_TOKEN")
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2), "{}", stderr(&out));
    assert!(stderr(&out).contains("$HOME"), "{}", stderr(&out));
    assert!(t.log().is_empty(), "claude was started");
}

#[test]
fn a_system_prompt_larger_than_one_argument_reaches_claude() {
    let t = Trial::new("big-context", json!({"steps": [{"text": "Done."}]}));
    // Linux refuses one argument of 128 KiB or more (E2BIG).
    let rules = "Always write tests.\n".repeat(10_000);
    std::fs::write(t.work.join("AGENTS.md"), &rules).unwrap();
    let out = t.run(&[], &[]);
    assert!(out.status.success(), "{}", stderr(&out));
    assert!(t.find("system")[0].as_str().unwrap().contains(&rules));
}

#[test]
fn a_mount_holding_the_credentials_file_alone_is_refused() {
    let t = Trial::new("creds-link", json!({"steps": []}));
    // ~/.claude stays in $HOME; its credentials file links into <root>/outside.
    let outside = t.root.join("outside");
    std::fs::create_dir_all(&outside).unwrap();
    let file = t.root.join("home/.claude/.credentials.json");
    std::fs::rename(&file, outside.join("creds.json")).unwrap();
    std::os::unix::fs::symlink(outside.join("creds.json"), &file).unwrap();
    let out = t.run(&["--skills-dir", outside.to_str().unwrap()], &[]);
    assert_eq!(out.status.code(), Some(2), "{}", stderr(&out));
    assert!(stderr(&out).contains("~/.claude"), "{}", stderr(&out));
    assert!(t.log().is_empty(), "claude was started");
}

#[test]
fn a_relative_claude_path_names_the_callers_program_not_the_workdirs() {
    let t = Trial::new("relative", json!({"steps": [{"text": "Done."}]}));
    // The same relative path under the workdir, where `claude` starts: never run.
    let decoy = t.work.join("fake");
    std::fs::create_dir_all(&decoy).unwrap();
    std::fs::write(
        decoy.join("claude"),
        "#!/bin/sh\ntouch \"$(dirname \"$0\")/decoy-ran\"\n",
    )
    .unwrap();
    Command::new("chmod")
        .arg("755")
        .arg(decoy.join("claude"))
        .status()
        .unwrap();
    // The harness runs from <root>, which holds fake/claude.
    let out = t.run(&[], &[("ORCHARNESS_BASH_CLAUDE", "fake/claude")]);
    assert!(out.status.success(), "{}", stderr(&out));
    assert!(!decoy.join("decoy-ran").exists());
    let prompts = t.find("prompt");
    assert_eq!(prompts.len(), 1);
    assert_first_message(&t, &prompts[0]);
}

#[test]
fn a_claude_that_stops_reading_cannot_block_the_harness() {
    let t = Trial::new("deaf", json!({"deaf": true, "steps": []}));
    // Larger than a pipe: writing the task blocks until Claude Code reads it.
    let task = t.root.join("task.md");
    std::fs::write(&task, "x".repeat(1 << 20)).unwrap();
    let started = Instant::now();
    let out = t.run(
        &["--task-file", task.to_str().unwrap()],
        &[("ORCHARNESS_BASH_CLAUDE_STALL_S", "2")],
    );
    assert_eq!(out.status.code(), Some(1), "{}", stderr(&out));
    assert!(started.elapsed() < Duration::from_secs(30));
    assert!(!t.find("deaf").is_empty());
    let journal = t.journal();
    let error = journal.iter().find(|l| l["role"] == "error").unwrap();
    assert!(
        error["error"].as_str().unwrap().ends_with("(initialize)"),
        "{error}"
    );
    assert_eq!(journal.last().unwrap()["stop"], "claude_error");
}

#[test]
fn a_command_longer_than_the_silence_limit_keeps_the_session() {
    let t = Trial::new(
        "long-command",
        json!({"steps": [{"command": "sleep 3"}, {"text": "Done."}]}),
    );
    let out = t.run(&[], &[("ORCHARNESS_BASH_CLAUDE_STALL_S", "2")]);
    assert!(out.status.success(), "{}", stderr(&out));
    assert_eq!(t.journal().last().unwrap()["stop"], "end_turn");
}

#[test]
fn a_request_is_journaled_from_its_first_frame() {
    // A request without a tool call, then silence: what a kill then would leave.
    let t = Trial::new(
        "frame",
        json!({"steps": [{"text": "Thinking aloud."}, {"hang": true, "snapshot": 0.5}]}),
    );
    let out = t.run(&[], &[("ORCHARNESS_BASH_CLAUDE_STALL_S", "3")]);
    assert_eq!(out.status.code(), Some(1), "{}", stderr(&out));
    let snapshot = t.find("snapshot")[0].as_str().unwrap().to_string();
    let request = snapshot
        .lines()
        .map(|l| serde_json::from_str::<Value>(l).unwrap())
        .rfind(|l| l["role"] == "assistant")
        .unwrap_or_else(|| panic!("no request journaled: {snapshot}"));
    assert_eq!(
        (
            request["message_id"].as_str(),
            request["output_tokens"].as_u64()
        ),
        (Some("msg1"), Some(5))
    );
}

#[test]
fn the_journal_dates_each_line_and_times_each_request_to_its_last_frame() {
    // The reply's first frame comes at once, its last one 0.6 s later.
    let t = Trial::new(
        "timing",
        json!({"steps": [{"text": "Done.", "slow": 0.6}], "result_extra": {"safety_stops": 2}}),
    );
    let out = t.run(&[], &[]);
    assert!(out.status.success(), "{}", stderr(&out));
    let journal = t.journal();
    assert!(
        journal
            .iter()
            .all(|l| l["ts_ms"].as_u64() > Some(1_700_000_000_000))
    );
    let request = journal.iter().rfind(|l| l["role"] == "assistant").unwrap();
    let (first, last) = (&request["duration_ms"], &request["wall_ms"]);
    assert!(
        first.as_u64() < Some(500) && last.as_u64() >= Some(600),
        "{first} {last}"
    );
    let result = journal.iter().find(|l| l["role"] == "result").unwrap();
    assert_eq!(result["safety_stops"], 2);
}

#[test]
fn a_request_cut_before_its_first_block_keeps_its_input_and_cache_tokens() {
    // msg2 reaches the model (`message_start`), then the run is killed: no frame, no result.
    let t = Trial::new(
        "started",
        json!({"steps": [{"text": "Thinking aloud."}, {"hang": true, "started": true, "snapshot": 0.5}]}),
    );
    let out = t.run(&[], &[("ORCHARNESS_BASH_CLAUDE_STALL_S", "3")]);
    assert_eq!(out.status.code(), Some(1), "{}", stderr(&out));
    let snapshot = t.find("snapshot")[0].as_str().unwrap().to_string();
    let request = snapshot
        .lines()
        .map(|l| serde_json::from_str::<Value>(l).unwrap())
        .rfind(|l| l["role"] == "assistant")
        .unwrap_or_else(|| panic!("no request journaled: {snapshot}"));
    assert_eq!(
        (
            request["message_id"].as_str(),
            request["turn"].as_u64(),
            request["input_tokens"].as_u64(),
            request["cache_read_tokens"].as_u64(),
            request["cache_write_tokens"].as_u64()
        ),
        (Some("msg2"), Some(2), Some(3), Some(200), Some(50))
    );
    // msg1's `message_start`, frames and `message_delta` count once: 3 + 3 input, 5 + 1 output.
    let summary = t.journal().last().unwrap().clone();
    assert_eq!(
        (
            &summary["turns"],
            &summary["input_tokens"],
            &summary["output_tokens"]
        ),
        (&json!(2), &json!(6), &json!(6))
    );
}

#[test]
fn the_summary_counts_what_model_usage_counts_beyond_the_requests() {
    // Claude Code counts 30 input tokens for the model, the request frames 3.
    let t = Trial::new(
        "model-usage",
        json!({"steps": [{"text": "Done."}],
               "model_usage": {"claude-opus-5-5": {"inputTokens": 30, "outputTokens": 5}}}),
    );
    let out = t.run(&[], &[]);
    assert!(out.status.success(), "{}", stderr(&out));
    let journal = t.journal();
    let summary = journal.last().unwrap();
    assert_eq!(
        (&summary["input_tokens"], &summary["output_tokens"]),
        (&json!(30), &json!(5))
    );
    let reconcile = journal.iter().find(|l| l["role"] == "reconcile").unwrap();
    assert_eq!(
        reconcile["gaps"]["input_tokens"],
        json!({"requests": 3, "result": 30})
    );
}

#[test]
fn cache_ttl_and_effort_reach_claude_and_the_start_line() {
    let t = Trial::new("ttl", json!({"steps": [{"text": "Done."}]}));
    let out = t.run(&["--cache-ttl", "1h", "--effort", "low"], &[]);
    assert!(out.status.success(), "{}", stderr(&out));
    let argv = t.find("argv")[0].clone();
    let argv: Vec<&str> = argv
        .as_array()
        .unwrap()
        .iter()
        .map(|a| a.as_str().unwrap())
        .collect();
    let at = argv.iter().position(|a| *a == "--effort").unwrap();
    assert_eq!(argv[at + 1], "low");
    assert_eq!(t.find("env")[0]["CLAUDE_CODE_PROMPT_CACHE_TTL"], "1h");
    // Without it, Claude Code gives up on a long call of ours (`delegate`, a card).
    let idle = &t.find("env")[0]["CLAUDE_CODE_SDK_MCP_TOOL_IDLE_TIMEOUT"];
    assert_eq!(idle, "86400000");
    let start = t
        .journal()
        .into_iter()
        .find(|l| l["role"] == "start")
        .unwrap();
    assert_eq!(
        (&start["cache_ttl"], &start["effort"]),
        (&json!("1h"), &json!("low"))
    );

    // Without --effort, no flag and a null in the journal.
    let t = Trial::new("ttl-default", json!({"steps": [{"text": "Done."}]}));
    assert!(t.run(&[], &[]).status.success());
    assert!(
        !t.find("argv")[0]
            .as_array()
            .unwrap()
            .contains(&json!("--effort"))
    );
    let start = t
        .journal()
        .into_iter()
        .find(|l| l["role"] == "start")
        .unwrap();
    assert_eq!(
        (&start["cache_ttl"], &start["effort"]),
        (&json!("5m"), &Value::Null)
    );
}

/// Claude Code takes a second or two to start: a Stop meanwhile has no turn to end, and no result
/// to wait for.
#[test]
fn a_stop_before_the_first_message_ends_the_run_at_once() {
    let t = Trial::new(
        "stop-early",
        json!({"hang_init": true, "steps": [{"text": "never"}]}),
    );
    let stop = t.root.join("stop");
    let asked = stop.clone();
    let log = t.fake.join("log.jsonl");
    let user = std::thread::spawn(move || {
        while !std::fs::read_to_string(&log).is_ok_and(|log| log.contains("initialize")) {
            std::thread::sleep(Duration::from_millis(20));
        }
        std::fs::write(&asked, "").unwrap();
        Instant::now()
    });
    t.run(&["--stop-file", stop.to_str().unwrap()], &[]);
    let lag = user.join().unwrap().elapsed();
    assert!(lag < Duration::from_secs(15), "{lag:?}");
    assert!(!stop.exists() && t.find("prompt").is_empty());
    assert_eq!(t.journal().last().unwrap()["stop"], "stopped");
}

/// The other order makes Claude Code ask the model again, on the stopped command's result, a request
/// that is paid and whose first words end the thread after the Stop.
#[test]
fn claude_code_reads_the_stop_before_the_result_of_the_command_it_cut() {
    let t = Trial::new("stop-first", json!({}));
    let stop = t.work.join("stop");
    let command = format!("touch {} && sleep 30", stop.display());
    let script = json!({"steps": [{"command": command}, {"text": "Said after the Stop."}]});
    std::fs::write(t.fake.join("script.json"), script.to_string()).unwrap();
    t.run(&["--stop-file", stop.to_str().unwrap()], &[]);
    let received = t.find("received");
    let place = |what: &dyn Fn(&Value) -> bool| received.iter().position(what);
    let interrupt = place(&|m| m["request"]["subtype"] == "interrupt").expect("no interrupt");
    let result = place(&|m| m.to_string().contains("[stopped by the user]")).expect("no result");
    let journal = t.journal();
    let said = journal
        .iter()
        .any(|row| row.to_string().contains("Said after"));
    assert!(
        interrupt < result && !said,
        "interrupt read at {interrupt}, result at {result}, said after the Stop: {said}"
    );
    let end = journal.last().unwrap();
    assert_eq!(
        (&end["stop"], &end["turns"]),
        (&json!("stopped"), &json!(1))
    );
}

#[test]
fn a_stop_file_cuts_the_command_interrupts_the_turn_and_then_continues_in_the_same_process() {
    let t = Trial::new("stop-then", json!({}));
    // In the workdir, so the command itself can play the runner that creates it.
    let stop = t.work.join("stop");
    let script = json!({
        "steps": [
            {"command": format!("echo first > first.txt && touch {} && sleep 30 && touch never", stop.display())},
            {"wait_interrupt": true},
            {"text": "not reached"}
        ],
        "steps2": [{"command": "echo resumed > resumed.txt"}, {"text": "Done."}]
    });
    std::fs::write(t.fake.join("script.json"), script.to_string()).unwrap();
    let started = Instant::now();
    let out = t.run(
        &["--stop-file", stop.to_str().unwrap(), "--then", "continue"],
        &[],
    );
    assert!(out.status.success(), "{}", stderr(&out));
    // The running command was killed at the Stop, well before its 30 s.
    assert!(started.elapsed() < Duration::from_secs(20));
    assert!(
        t.results()[0].contains("[stopped by the user]"),
        "{:?}",
        t.results()
    );
    assert!(!t.work.join("never").exists() && !stop.exists());
    assert_eq!(t.find("interrupt").len(), 1);
    // The second message reached the same process, which ran its turn.
    let prompts = t.find("prompt");
    assert_eq!(prompts.len(), 2);
    assert_first_message(&t, &prompts[0]);
    assert_eq!(prompts[1], "continue");
    assert_eq!(t.find("argv").len(), 1);
    assert!(t.work.join("resumed.txt").exists());
    let journal = t.journal();
    let roles: Vec<&str> = journal
        .iter()
        .map(|l| l["role"].as_str().unwrap())
        .collect();
    let at = |role: &str| roles.iter().position(|r| *r == role).unwrap();
    assert!(
        at("tool_start") < at("tool") && at("tool") < at("stop"),
        "{roles:?}"
    );
    assert!(journal[at("stop")]["lag_ms"].as_u64().is_some());
    assert_eq!(roles.iter().filter(|r| **r == "result").count(), 2);
    assert_eq!(journal.last().unwrap()["stop"], "end_turn");
}

/// The Stop reaches a sub-agent's command at once, though the run itself reads the stop file
/// first; the next message may start others. A run that ends without Claude Code's own total
/// still counts what they used.
#[test]
fn a_stop_ends_the_command_of_a_sub_agent_and_the_next_message_starts_others() {
    let t = Trial::new("stop-child", json!({}));
    let stop = t.work.join("stop");
    let script = json!({
        "steps": [
            {"child": "touch kid-on; sleep 6; touch kid-late"},
            {"touch": stop},
            {"wait_interrupt": true}
        ],
        "steps2": [
            {"child": "sleep 1; touch kid-next"},
            {"command": "sleep 7"},
            {"text": "Done."}
        ]
    });
    std::fs::write(t.fake.join("script.json"), script.to_string()).unwrap();
    let out = t.run(
        &[
            "--subagents",
            "--stop-file",
            stop.to_str().unwrap(),
            "--then",
            "continue",
        ],
        &[],
    );
    assert!(out.status.success(), "{}", stderr(&out));
    let made = |name: &str| t.work.join(name).exists();
    assert!(made("kid-on") && !made("kid-late") && made("kid-next"));
    let journal = t.journal();
    let cut = journal
        .iter()
        .find(|row| row["agent"]["n"] == 1 && row["role"] == "tool")
        .unwrap();
    assert!(cut.to_string().contains("[stopped by the user]"), "{cut}");
    let received = t.find("received");
    let place = |what: &dyn Fn(&Value) -> bool| received.iter().position(what).unwrap();
    let result = place(&|m| m.to_string().contains("[stopped by the user]"));
    assert!(place(&|m| m["request"]["subtype"] == "interrupt") < result);
    let counted = |row: &&Value| row["role"] == "assistant" && row["model"] == "claude-kid";
    let used: Vec<_> = journal.iter().filter(counted).collect();
    assert_eq!(used.len(), 2, "{used:?}");
    assert_eq!(used[0]["output_tokens"], 7);
    // The commands of both sub-agents, beside its own.
    assert_eq!(journal.last().unwrap()["tool_calls"], 3);
}

#[test]
fn a_stop_between_two_calls_kills_the_background_jobs() {
    let t = Trial::new("stop-background", json!({}));
    let stop = t.work.join("stop");
    let script = json!({
        "steps": [
            // The job itself plays the runner: the Stop comes while no call runs.
            {"command": format!("sleep 2; touch {}; sleep 2; touch late", stop.display()),
             "input": {"async_after": 1}},
            {"wait_interrupt": true},
            {"text": "not reached"}
        ],
        "steps2": [{"command": "sleep 5"}, {"text": "Done."}]
    });
    std::fs::write(t.fake.join("script.json"), script.to_string()).unwrap();
    let out = t.run(
        &["--stop-file", stop.to_str().unwrap(), "--then", "continue"],
        &[],
    );
    assert!(out.status.success(), "{}", stderr(&out));
    assert!(
        t.results()[0].contains("in the background"),
        "{:?}",
        t.results()
    );
    assert_eq!(t.find("interrupt").len(), 1);
    // The job would have written `late` 2 s after the Stop; the second turn waited 5 s.
    assert!(!t.work.join("late").exists());
}

struct TestDocker(String);

impl Drop for TestDocker {
    fn drop(&mut self) {
        let _ = Command::new("docker").args(["rm", "-f", &self.0]).output();
    }
}

fn test_docker(t: &Trial) -> Option<TestDocker> {
    let image = std::env::var("ORCHARNESS_BASH_TEST_DOCKER_IMAGE").ok()?;
    let mount = format!("{}:{}", t.work.display(), t.work.display());
    let start = Command::new("docker")
        .args([
            "run",
            "--pull=never",
            "--rm",
            "-d",
            "--network",
            "none",
            "-v",
            &mount,
            &image,
            "sleep",
            "60",
        ])
        .output()
        .unwrap();
    assert!(start.status.success(), "{}", stderr(&start));
    Some(TestDocker(
        String::from_utf8(start.stdout).unwrap().trim().into(),
    ))
}

#[test]
fn a_docker_background_command_has_its_log_in_the_container_and_dies_with_the_task() {
    let t = Trial::new(
        "docker-background",
        json!({"steps": [
            {"command": "echo up; sleep 2; echo fin; sleep 300", "input": {"async_after": 1}},
            {"command": "sleep 3; cat /tmp/lh-bg-*/*.log"},
            {"text": "Done."}
        ]}),
    );
    let Some(container) = test_docker(&t) else {
        eprintln!("skipped Docker background: set ORCHARNESS_BASH_TEST_DOCKER_IMAGE");
        return;
    };
    let out = t.run(&["--sandbox", &format!("docker:{}", container.0)], &[]);
    assert!(out.status.success(), "{}", stderr(&out));
    let results = t.results();
    assert!(
        results[0].contains("in the background: pid "),
        "{results:?}"
    );
    assert!(results[1].starts_with("up\nfin\n"), "{results:?}");
    // At the end of the task: no live `sleep 300` (the container's init reaps no zombie), no log
    // once what held each log saw its group gone.
    let probe = "for p in /proc/[0-9]*; do [ \"$(cut -d' ' -f3 $p/stat)\" = Z ] || \
                 { tr '\\0' ' ' < $p/cmdline; echo; }; done | grep -x 'sleep 300 '; \
                 for _ in 1 2 3 4 5 6 7 8 9 10; do [ -z \"$(ls /tmp/lh-bg-*/)\" ] && break; sleep 0.2; done; \
                 ls /tmp/lh-bg-*/; true";
    let left = Command::new("docker")
        .args(["exec", &container.0, "bash", "-c", probe])
        .output()
        .unwrap();
    assert_eq!(
        String::from_utf8_lossy(&left.stdout),
        "",
        "left in the container"
    );
}

#[test]
fn docker_stop_reaches_the_command_group_and_preserves_claude_session() {
    let t = Trial::new(
        "docker-stop",
        json!({
            "steps": [{"command": "touch stop; (sleep 3; touch orphan) & sleep 30; touch never"},
                      {"wait_interrupt": true}],
            "steps2": [{"command":"touch resumed"}, {"text":"Done."}]
        }),
    );
    let Some(container) = test_docker(&t) else {
        eprintln!("skipped Docker Stop: set ORCHARNESS_BASH_TEST_DOCKER_IMAGE");
        return;
    };
    let sandbox = format!("docker:{}", container.0);
    let stop = t.work.join("stop");
    let out = t.run(
        &[
            "--sandbox",
            &sandbox,
            "--stop-file",
            stop.to_str().unwrap(),
            "--then",
            "continue",
        ],
        &[],
    );
    std::thread::sleep(Duration::from_secs(3));
    let orphan = t.work.join("orphan").exists();
    assert!(out.status.success(), "{}", stderr(&out));
    assert!(!orphan && !t.work.join("never").exists());
    assert!(t.work.join("resumed").exists());
    assert_eq!(t.find("argv").len(), 1);
}

#[test]
fn docker_retains_sanitized_output_for_the_next_command_and_cleans_only_its_copies() {
    let t = Trial::new(
        "docker-output",
        json!({"steps": [
            {"command": "echo once >> count; seq 500; echo MIDDLE-NEEDLE; cat fake-secret.txt; echo; seq 501 1000"},
            {"command": r#"set -e
set -- /tmp/orcharness-bash-outputs.*/output.*
test "$#" -eq 1
grep -Fx 'MIDDLE-NEEDLE' "$1"
grep -Fx '[REDACTED]' "$1"
printf 'MODIFIED\n' >> "$1"
tail -n1 "$1"
printf 'untouched' > "${1%/*}/unrelated"
"#},
            {"text":"Done."}
        ]}),
    );
    let Some(container) = test_docker(&t) else {
        eprintln!("skipped Docker retention: set ORCHARNESS_BASH_TEST_DOCKER_IMAGE");
        return;
    };
    std::fs::write(t.work.join("fake-secret.txt"), FAKE_TOKEN).unwrap();
    let sandbox = format!("docker:{}", container.0);
    let out = t.run(
        &["--sandbox", &sandbox, "--max-output-bytes", "256"],
        &[("CLAUDE_CODE_OAUTH_TOKEN", FAKE_TOKEN)],
    );
    assert!(out.status.success(), "{}", stderr(&out));
    let outputs = t.results();
    assert!(!outputs[0].contains("MIDDLE-NEEDLE"));
    assert!(outputs[0].contains("modifiable copy"));
    assert!(outputs[1].contains("MIDDLE-NEEDLE\n[REDACTED]\nMODIFIED"));
    assert!(outputs.iter().all(|text| !text.contains(FAKE_TOKEN)));
    assert_eq!(
        std::fs::read_to_string(t.work.join("count")).unwrap(),
        "once\n"
    );
    let journal = t.journal();
    let file = journal
        .iter()
        .find_map(|line| line["retained_output"].as_str())
        .unwrap();
    let after = Command::new("docker")
        .args([
            "exec",
            &container.0,
            "bash",
            "-c",
            r#"test ! -e "$1" && test "$(cat "${1%/*}/unrelated")" = untouched"#,
            "bash",
            file,
        ])
        .output()
        .unwrap();
    assert!(after.status.success(), "{}", stderr(&after));
}

#[test]
fn a_kept_session_is_resumed_by_a_new_process_with_the_same_id() {
    const ID: &str = "0b5e2c1a-7f3d-4e8b-9a6c-2d1f0e9b8c7a";
    let t = Trial::new("resume", json!({"steps": [{"text": "Done."}]}));
    let out = t.run(&["--session-id", ID], &[]);
    assert!(out.status.success(), "{}", stderr(&out));
    let second = t.root.join("journal-2.jsonl");
    let out = t.run(
        &["--resume", ID, "--journal", second.to_str().unwrap()],
        &[],
    );
    assert!(out.status.success(), "{}", stderr(&out));
    let argv: Vec<Vec<String>> = t
        .find("argv")
        .iter()
        .map(|a| serde_json::from_value(a.clone()).unwrap())
        .collect();
    let has = |a: &[String], pair: [&str; 2]| a.windows(2).any(|w| w == pair);
    assert!(has(&argv[0], ["--session-id", ID]) && has(&argv[1], ["--resume", ID]));
    assert!(
        argv.iter()
            .all(|a| !a.contains(&"--no-session-persistence".to_string()))
    );
    for journal in [t.journal(), read_jsonl(&second)] {
        assert_eq!(journal[0]["session_id"], ID);
    }
}
