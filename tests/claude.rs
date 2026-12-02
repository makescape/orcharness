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
        // The host login, as Claude Code keeps it: never read by leanharness, never seen by bash.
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
        let mut child = Command::new(env!("CARGO_BIN_EXE_leanharness"))
            .args(["run", "--task", "Create out.txt", "--workdir"])
            .arg(&self.work)
            .arg("--journal")
            .arg(self.root.join("journal.jsonl"))
            .args(extra)
            .env("LEANHARNESS_CLAUDE", self.fake.join("claude"))
            .env("HOME", self.root.join("home"))
            .env_remove("CLAUDE_CODE_OAUTH_TOKEN")
            .env_remove("ANTHROPIC_API_KEY")
            .envs(env.iter().copied())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(60);
        while child.try_wait().unwrap().is_none() {
            if Instant::now() > deadline {
                child.kill().unwrap();
                let out = child.wait_with_output().unwrap();
                panic!("harness still running after 60 s: {}", stderr(&out));
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        child.wait_with_output().unwrap()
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

fn stderr(out: &Output) -> String {
    String::from_utf8_lossy(&out.stderr).into_owned()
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
    let system = argv[argv.iter().position(|a| *a == "--system-prompt").unwrap() + 1];
    let expected = [
        "-p",
        "--output-format",
        "stream-json",
        "--verbose",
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
        "mcp__lean__bash",
        "--setting-sources=",
        "--safe-mode",
        "--no-chrome",
        "--permission-mode",
        "default",
        "--permission-prompt-tool",
        "stdio",
        "--system-prompt",
        system,
        "--model",
        "claude-opus-5-5",
    ];
    assert_eq!(argv, expected);
    // The context: AGENTS.md and the skills index, no skill body, no task.
    assert!(system.contains("Always write tests.") && system.contains("- deploy: How to deploy."));
    assert!(!system.contains("SKILL BODY MARKER") && !system.contains("Create out.txt"));
    assert_eq!(t.find("prompt"), [json!("Create out.txt")]);
    let env = &t.find("env")[0];
    assert_eq!(env["CLAUDE_CODE_MAX_OUTPUT_TOKENS"], "4000");
    assert_eq!(env["DISABLE_PROMPT_CACHING"], "1");
    assert_eq!(env["DISABLE_AUTOUPDATER"], "1");
    assert_eq!(t.find("cwd")[0], json!(t.work.to_str().unwrap()));

    // The MCP server: declared at initialize, one tool `bash` with its schema.
    assert_eq!(t.find("initialize")[0]["sdkMcpServers"], json!(["lean"]));
    let init = &t.find("mcp_initialize")[0]["response"]["mcp_response"]["result"];
    assert_eq!(init["serverInfo"]["name"], "lean");
    let tools = &t.find("tools_list")[0]["response"]["mcp_response"]["result"]["tools"];
    assert_eq!(tools.as_array().unwrap().len(), 1);
    assert_eq!(tools[0]["name"], "bash");
    assert_eq!(tools[0]["inputSchema"]["required"], json!(["command"]));

    // Permissions: Claude Code's Bash refused, ours allowed; the other tool never runs.
    let permissions = t.find("permission_answer");
    assert_eq!(permissions[0]["behavior"], "deny");
    assert_eq!(permissions[1]["behavior"], "allow");
    let answers = t.find("tool_answer");
    let results = t.results();
    assert!(results[0].contains("done") && results[0].ends_with("[exit code: 0]"));
    assert_eq!(answers[1]["result"]["isError"], true);
    assert!(results[1].contains("unknown tool other"), "{}", results[1]);
    assert!(results[2].starts_with("hello"));

    // Journal: the start line, one line per request (frames merged), the result.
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
            "tool",
            "tool",
            "assistant",
            "tool",
            "assistant",
            "assistant",
            "result",
            "reconcile",
            "summary"
        ]
    );
    assert_eq!(journal[0]["claude_code_version"], "9.9.9");
    assert_eq!(journal[0]["api_key_source"], "none");
    assert_eq!(journal[0]["tools"], json!(["mcp__lean__bash"]));
    // A request's line comes once its message is over, after its tool calls,
    // which carry its turn.
    assert_eq!(
        (&journal[2]["turn"], &journal[5]["turn"]),
        (&json!(1), &json!(2))
    );
    let first = &journal[4];
    assert_eq!(
        (
            first["message_id"].as_str(),
            first["output_tokens"].as_u64()
        ),
        (Some("msg1"), Some(20))
    );
    assert_eq!(first["cache_write_tokens"], 50);
    assert_eq!(first["cache_write_5m_tokens"], 50);
    assert_eq!(journal[6]["cache_read_tokens"], 200);
    assert_eq!(journal[7]["text"], "Done.");
    assert_eq!(
        journal[9]["gaps"]["output_tokens"],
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
fn a_frame_after_the_tool_call_still_counts_in_its_request() {
    let t = Trial::new(
        "late",
        json!({"steps": [{"command": "true", "late": "Checked."}, {"text": "Done."}]}),
    );
    let out = t.run(&[], &[]);
    assert!(out.status.success(), "{}", stderr(&out));
    let journal = t.journal();
    let first = journal.iter().find(|l| l["message_id"] == "msg1").unwrap();
    assert_eq!(
        (first["turn"].as_u64(), first["output_tokens"].as_u64()),
        (Some(1), Some(70))
    );
    assert_eq!(first["text"], "Checked.");
    // No gap left for the result to fill: the request line has the final count.
    assert!(journal.iter().all(|l| l["role"] != "reconcile"));
}

#[test]
fn a_silent_claude_ends_the_run_as_claude_error() {
    for (name, script) in [
        ("hang-init", json!({"hang_init": true, "steps": []})),
        (
            "hang-turn",
            json!({"steps": [{"command": "true"}, {"hang": true}]}),
        ),
    ] {
        let t = Trial::new(name, script);
        let started = Instant::now();
        let out = t.run(&[], &[("LEANHARNESS_CLAUDE_STALL_S", "2")]);
        assert_eq!(out.status.code(), Some(1), "{}", stderr(&out));
        assert!(started.elapsed() < Duration::from_secs(30));
        let journal = t.journal();
        let phase = if name == "hang-init" {
            "(initialize)"
        } else {
            "(turn)"
        };
        let error = journal.iter().find(|l| l["role"] == "error").unwrap();
        assert!(error["error"].as_str().unwrap().ends_with(phase), "{error}");
        assert_eq!(journal.last().unwrap()["stop"], "claude_error");
    }
}

#[test]
fn a_claude_that_cannot_start_leaves_a_claude_error_summary() {
    let t = Trial::new("spawn", json!({"steps": []}));
    let missing = t.root.join("no-such-claude");
    let out = t.run(&[], &[("LEANHARNESS_CLAUDE", missing.to_str().unwrap())]);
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
fn a_request_past_max_turns_interrupts_the_turn() {
    let steps: Vec<Value> = (1..=3)
        .map(|i| json!({"command": format!("echo t{i} >> turns.txt")}))
        .collect();
    let t = Trial::new("turns", json!({"steps": steps}));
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
    let dump = "{ env; for f in /proc/[0-9]*/environ /proc/[0-9]*/cmdline; do tr '\\0' '\\n' < $f; echo; done; \
                cat ~/.claude/.credentials.json; find \"$PWD\" /tmp \"$HOME\" /run -type f ! -name leanharness \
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
    names.sort();
    // Python adds LC_CTYPE on its own when LANG is unset.
    names.retain(|n| *n != "LC_CTYPE");
    assert_eq!(names, ["CLAUDE_CODE_OAUTH_TOKEN", "DISABLE_AUTOUPDATER"]);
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
             [ \"$1 $2 $3 $4 $5 $6 $7\" = \"exec -i -e LEANHARNESS_EXEC=1 -u 1000:1000 -w\" ] || exit 99\n\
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
    // The sandbox check, AGENTS.md, the skills listing and SKILL.md, then the command.
    assert!(
        calls
            .lines()
            .all(|l| l.contains(" trial-1 timeout -s KILL ")),
        "{calls}"
    );
    assert!(
        calls.contains("AGENTS.md") && calls.contains("SKILL.md"),
        "{calls}"
    );
    let argv = t.find("argv")[0].to_string();
    assert!(argv.contains("Always write tests.") && argv.contains("- deploy: How to deploy."));
    // claude starts outside the container path.
    assert_ne!(t.find("cwd")[0], json!(t.work.to_str().unwrap()));
}
