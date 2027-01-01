//! The four engines' runs against scripted CLIs (`fake_claude.py`, `fake_codex.py`,
//! `fake_grok.py`, `fake_opencode.py`) in the platform's sandbox (bwrap or Seatbelt):
//! the same first message everywhere, the meter on each engine (and off with
//! `--no-meter`), and Codex's accounting, stall timeout and native-tool check.

use serde_json::{Value, json};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

struct Trial(PathBuf);

impl Drop for Trial {
    fn drop(&mut self) {
        if !std::thread::panicking() {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
}

impl Trial {
    /// A project, a home signed in to Codex and Grok, and the four fake CLIs in `bin`.
    fn new(name: &str) -> Self {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = Path::new("/tmp").join(format!(
            "orch-bash-engines-{}-{name}-{nonce}",
            std::process::id()
        ));
        for dir in ["work", "bin", "home/.codex", "home/.grok"] {
            fs::create_dir_all(root.join(dir)).unwrap();
        }
        let trial = Trial(root.canonicalize().unwrap());
        fs::write(trial.0.join("home/.codex/auth.json"), "{}").unwrap();
        fs::write(trial.0.join("home/.grok/auth.json"), "{}").unwrap();
        for (name, source) in [
            ("claude", "fake_claude.py"),
            ("codex", "fake_codex.py"),
            ("grok", "fake_grok.py"),
            ("opencode", "fake_opencode.py"),
            ("mine", "fake_acp.py"),
        ] {
            let path = trial.bin().join(name);
            fs::copy(
                Path::new(env!("CARGO_MANIFEST_DIR"))
                    .join("tests")
                    .join(source),
                &path,
            )
            .unwrap();
            assert!(
                Command::new("chmod")
                    .arg("700")
                    .arg(&path)
                    .status()
                    .unwrap()
                    .success()
            );
        }
        let claude = json!({"steps": [{"command": "echo engine-witness"}, {"text": "Done."}]});
        fs::write(trial.bin().join("script.json"), claude.to_string()).unwrap();
        trial
    }

    fn bin(&self) -> PathBuf {
        self.0.join("bin")
    }

    fn work(&self) -> PathBuf {
        self.0.join("work")
    }

    fn codex_scenario(&self, steps: Value) {
        fs::write(self.bin().join("scenario.json"), steps.to_string()).unwrap();
    }

    /// Declares `mine`, a scripted ACP agent, as a user does; `prompts`: its steps for each.
    fn acp(&self, prompts: Value, options: Value) {
        let config = self.0.join("home/.config/orcharness");
        fs::create_dir_all(&config).unwrap();
        let agents = json!({"agents": {"mine": {"name": "Mine", "command": "mine",
            "env": {"FROM_ITS_LINE": "1"}, "login": [".mine/key"]}}});
        fs::write(config.join("acp-agents.json"), agents.to_string()).unwrap();
        fs::write(self.bin().join("acp-steps.json"), prompts.to_string()).unwrap();
        fs::write(self.bin().join("acp-options.json"), options.to_string()).unwrap();
    }

    /// What the ACP agent wrote in its own home, wherever the run put it.
    fn acp_log(&self, home: &Path) -> Vec<Value> {
        let text = fs::read_to_string(home.join("acp.log")).unwrap_or_default();
        text.lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect()
    }

    /// One `run` on `backend` with the task "witness", at most a minute.
    fn run(&self, backend: &str, extra: &[&str], env: &[(&str, &str)]) -> (Output, Vec<Value>) {
        let journal = self.0.join(format!("{backend}.jsonl"));
        let inherited = std::env::var_os("PATH").unwrap_or_default();
        let path = std::env::join_paths(
            std::iter::once(self.bin()).chain(std::env::split_paths(&inherited)),
        )
        .unwrap();
        let mut child = Command::new(env!("CARGO_BIN_EXE_orcharness-bash"))
            .args([
                "run",
                "--backend",
                backend,
                "--task",
                "witness",
                "--workdir",
            ])
            .arg(self.work())
            .arg("--journal")
            .arg(&journal)
            .args(extra)
            .current_dir(&self.0)
            .env("PATH", path)
            .env("HOME", self.0.join("home"))
            .env("ORCHARNESS_BASH_CLAUDE", self.bin().join("claude"))
            .env("ORCHARNESS_BASH_OPENCODE", self.bin().join("opencode"))
            .env_remove("CLAUDE_CODE_OAUTH_TOKEN")
            .env_remove("ANTHROPIC_API_KEY")
            .env_remove("XDG_DATA_HOME")
            .env_remove("XDG_CONFIG_HOME")
            .envs(env.iter().copied())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let deadline = Instant::now() + std::time::Duration::from_secs(60);
        while child.try_wait().unwrap().is_none() {
            assert!(
                Instant::now() < deadline,
                "{backend} run longer than a minute"
            );
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        let out = child.wait_with_output().unwrap();
        let journal = fs::read_to_string(&journal)
            .unwrap_or_default()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        (out, journal)
    }

    /// The JSON lines a fake wrote next to itself (`name`).
    fn log(&self, name: &str) -> Vec<Value> {
        fs::read_to_string(self.bin().join(name))
            .unwrap_or_default()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect()
    }

    /// The text of each bash result the model got, per engine.
    fn results(&self, backend: &str) -> Vec<String> {
        let texts: Vec<Value> = match backend {
            "claude" => self
                .log("log.jsonl")
                .iter()
                .filter_map(|l| l.get("tool_answer").cloned())
                .map(|a| a["result"]["content"][0]["text"].clone())
                .collect(),
            "codex" => self
                .log("codex.log")
                .iter()
                .filter_map(|l| l.get("tool_result").cloned())
                .map(|r| r["contentItems"][0]["text"].clone())
                .collect(),
            // The second request's history holds the first one's bash result.
            "grok" => self.log("grok-prompts.jsonl")[1..]
                .iter()
                .map(|prompt| {
                    let history = prompt.as_str().unwrap().split_once('\n').unwrap().1;
                    let history: Value = serde_json::from_str(history).unwrap();
                    history[1]["output"].clone()
                })
                .collect(),
            _ => self.log("bash-replies.jsonl"),
        };
        texts
            .iter()
            .map(|t| t.as_str().unwrap().to_owned())
            .collect()
    }

    /// The user's text each engine got first.
    fn first_message(&self, backend: &str) -> String {
        let text = match backend {
            "claude" => self
                .log("log.jsonl")
                .iter()
                .find_map(|l| l.get("prompt").cloned())
                .unwrap(),
            "codex" => self
                .log("codex.log")
                .iter()
                .find_map(|l| l.get("input").cloned())
                .unwrap()[0]["text"]
                .clone(),
            "grok" => {
                let prompt = self.log("grok-prompts.jsonl")[0].clone();
                let history = prompt.as_str().unwrap().split_once('\n').unwrap().1;
                serde_json::from_str::<Value>(history).unwrap()[0]["text"].clone()
            }
            _ => {
                let seen = fs::read_to_string(self.bin().join("observed.json")).unwrap();
                serde_json::from_str::<Value>(&seen).unwrap()["task"].clone()
            }
        };
        text.as_str().unwrap().to_owned()
    }
}

const ENGINES: [&str; 4] = ["claude", "codex", "grok", "opencode"];

/// One bash call, its usage, the answer.
fn codex_one_call() -> Value {
    json!([
        {"bash": "echo engine-witness"},
        {"usage": {"inputTokens": 120, "cachedInputTokens": 20, "outputTokens": 5, "totalTokens": 125}},
        {"answer": "Done."}
    ])
}

fn stderr(out: &Output) -> String {
    String::from_utf8_lossy(&out.stderr).into_owned()
}

#[test]
fn every_engine_gets_the_same_environment_block_then_the_task() {
    let trial = Trial::new("first");
    trial.codex_scenario(codex_one_call());
    let mut blocks = Vec::new();
    for backend in ENGINES {
        let (out, journal) = trial.run(backend, &[], &[]);
        assert!(out.status.success(), "{backend}: {}", stderr(&out));
        let text = trial.first_message(backend);
        let (block, task) = text.split_once("\n\n").unwrap();
        assert_eq!(task, "witness", "{backend}");
        assert!(
            block.starts_with(&format!(
                "<environment>\ncwd: {}\nos: ",
                trial.work().display()
            )) && block.ends_with("</environment>"),
            "{backend}: {block}"
        );
        if cfg!(target_os = "macos") {
            assert!(
                block.contains("\nos: macOS ") && !text.contains("Linux"),
                "{block}"
            );
        } else {
            assert!(block.contains("\nos: Linux "), "{block}");
        }
        // The start line says the session is new and carries the comparison profile.
        let start = journal.iter().find(|l| l["role"] == "start").unwrap();
        assert_eq!(start["new_session"], true, "{backend}");
        assert_eq!(start["environment"], block, "{backend}");
        assert!(start["profile"]["prompt_fnv1a64"].is_string(), "{backend}");
        assert!(start["engine_compaction"].is_string(), "{backend}");
        blocks.push(block.to_owned());
    }
    // Byte for byte the same block on the four engines (one date: the same minute).
    assert!(blocks.windows(2).all(|w| w[0] == w[1]), "{blocks:?}");
}

#[test]
fn the_meter_line_reaches_every_engine_and_no_meter_removes_it() {
    for no_meter in [false, true] {
        let trial = Trial::new(if no_meter { "no-meter" } else { "meter" });
        trial.codex_scenario(codex_one_call());
        let extra: &[&str] = if no_meter { &["--no-meter"] } else { &[] };
        for backend in ENGINES {
            let (out, journal) = trial.run(backend, extra, &[]);
            assert!(out.status.success(), "{backend}: {}", stderr(&out));
            let results = trial.results(backend);
            assert!(!results.is_empty(), "{backend}");
            let first = &results[0];
            assert!(first.contains("[exit code: 0]"), "{backend}: {first}");
            assert_eq!(
                first.contains("\n[harness] turn 1 | context "),
                !no_meter,
                "{backend}: {first}"
            );
            // Each meter line is journaled too.
            let meters: Vec<&Value> = journal.iter().filter(|l| l["role"] == "meter").collect();
            assert_eq!(meters.is_empty(), no_meter, "{backend}");
            if let Some(meter) = meters.first() {
                assert!(
                    first.ends_with(meter["text"].as_str().unwrap()),
                    "{backend}"
                );
            }
            let summary = journal.last().unwrap();
            assert_eq!(summary["role"], "summary");
            assert_eq!(summary["meter"].is_object(), !no_meter, "{backend}");
            assert_eq!(
                journal.iter().find(|l| l["role"] == "start").unwrap()["profile"]["flags"]["meter"],
                !no_meter
            );
        }
    }
}

#[test]
fn codex_counts_each_request_from_the_threads_running_total() {
    let trial = Trial::new("codex-usage");
    // Three requests (running totals 10, 30, 60), one repeated notification, two bash calls.
    trial.codex_scenario(json!([
        {"bash": "echo one"},
        {"usage": {"inputTokens": 8, "cachedInputTokens": 2, "outputTokens": 2, "totalTokens": 10}},
        {"usage": {"inputTokens": 8, "cachedInputTokens": 2, "outputTokens": 2, "totalTokens": 10}},
        {"bash": "echo two"},
        {"usage": {"inputTokens": 24, "cachedInputTokens": 10, "outputTokens": 6, "totalTokens": 30}},
        {"usage": {"inputTokens": 50, "cachedInputTokens": 25, "outputTokens": 10, "totalTokens": 60}},
        {"answer": "Done."}
    ]));
    let (out, journal) = trial.run("codex", &[], &[]);
    assert!(out.status.success(), "{}", stderr(&out));
    let requests: Vec<&Value> = journal
        .iter()
        .filter(|l| l["role"] == "assistant")
        .collect();
    assert_eq!(requests.len(), 3, "{journal:?}");
    let tokens = |r: &Value| {
        r["input_tokens"].as_u64().unwrap()
            + r["cache_read_tokens"].as_u64().unwrap()
            + r["output_tokens"].as_u64().unwrap()
    };
    assert_eq!(
        requests.iter().map(|r| tokens(r)).collect::<Vec<_>>(),
        [10, 20, 30]
    );
    assert_eq!(
        requests
            .iter()
            .map(|r| r["turn"].clone())
            .collect::<Vec<_>>(),
        [1, 2, 3]
    );
    // One journal line per request: distinct ids, as the daemon and the bench count them.
    let ids: std::collections::HashSet<_> = requests
        .iter()
        .map(|r| r["message_id"].to_string())
        .collect();
    assert_eq!(ids.len(), 3);
    let summary = journal.last().unwrap();
    assert_eq!(summary["turns"], 3);
    let total = ["input_tokens", "cache_read_tokens", "output_tokens"]
        .iter()
        .map(|k| summary[k].as_u64().unwrap())
        .sum::<u64>();
    assert_eq!(total, 60);
    assert_eq!(
        (&summary["input_tokens"], &summary["cache_read_tokens"]),
        (&json!(25), &json!(25))
    );
    // Turn 0: the first request's prompt (input with its cached part).
    assert_eq!(summary["first_request_input_tokens"], 8);
    let start = journal.iter().find(|l| l["role"] == "start").unwrap();
    assert_eq!(start["engine_instructions_bytes"], 1234);
    // Codex's own compaction is off; view_media is offered (its transport carries images).
    let thread = trial
        .log("codex.log")
        .into_iter()
        .find(|l| l.get("thread").is_some())
        .unwrap();
    assert_eq!(thread["config"]["model_auto_compact_token_limit"], i64::MAX);
    assert_eq!(thread["tools"], json!(["bash", "view_media"]));
    // The meter of the second call: the first request measured, the window Codex gave.
    let results = trial.results("codex");
    assert!(
        results[1].contains("[harness] turn 2 | context 8 / 272000 tokens"),
        "{}",
        results[1]
    );
}

#[test]
fn codex_records_disjoint_cache_writes_and_the_requested_and_reported_tiers() {
    let trial = Trial::new("codex-cache");
    let first = json!({
        "inputTokens": 100, "cachedInputTokens": 20, "cacheWriteInputTokens": 10,
        "outputTokens": 5, "reasoningOutputTokens": 3, "totalTokens": 105
    });
    trial.codex_scenario(json!([
        {"usage": first},
        {"usage": first},
        {"usage": {"inputTokens": 120, "cachedInputTokens": 24, "cacheWriteInputTokens": 15,
            "outputTokens": 7, "totalTokens": 127}, "last": {"serviceTier": "fast"}},
        {"usage": {"inputTokens": 123, "cachedInputTokens": 24, "cacheWriteInputTokens": 15,
            "outputTokens": 7, "totalTokens": 130, "serviceTier": 12}},
        {"answer": "Done."}
    ]));
    let (out, journal) = trial.run("codex", &["--fast", "priority"], &[]);
    assert!(out.status.success(), "{}", stderr(&out));
    let start = journal.iter().find(|l| l["role"] == "start").unwrap();
    assert_eq!(start["service_tier"], "priority");
    let requests: Vec<_> = journal
        .iter()
        .filter(|l| l["role"] == "assistant")
        .collect();
    assert_eq!(requests.len(), 3);
    let counts = |row: &Value| {
        [
            "input_tokens",
            "cache_read_tokens",
            "cache_write_tokens",
            "output_tokens",
        ]
        .map(|field| row[field].as_u64().unwrap())
    };
    assert_eq!(counts(requests[0]), [70, 20, 10, 5]);
    assert_eq!(counts(requests[1]), [11, 4, 5, 2]);
    assert_eq!(counts(requests[2]), [3, 0, 0, 0]);
    assert_eq!(requests[1]["service_tier"], "fast");
    assert_eq!(requests[2]["service_tier"], "unknown");
    let summary = journal.last().unwrap();
    assert_eq!(counts(summary), [84, 24, 15, 7]);
    assert_eq!(summary["first_request_input_tokens"], 100);
}

#[test]
fn codex_max_turns_interrupts_the_turn() {
    let trial = Trial::new("codex-max");
    trial.codex_scenario(json!([
        {"bash": "echo one"},
        {"usage": {"inputTokens": 8, "cachedInputTokens": 0, "outputTokens": 2, "totalTokens": 10}},
        {"bash": "echo two"},
        {"usage": {"inputTokens": 20, "cachedInputTokens": 0, "outputTokens": 10, "totalTokens": 30}},
        {"answer": "Done."}
    ]));
    let (out, journal) = trial.run("codex", &["--max-turns", "1"], &[]);
    assert_eq!(out.status.code(), Some(3), "{}", stderr(&out));
    assert_eq!(journal.last().unwrap()["stop"], "max_turns");
    assert_eq!(journal.last().unwrap()["turns"], 2);
    // The second command never ran.
    assert_eq!(trial.results("codex").len(), 1);
}

#[test]
fn a_codex_turn_longer_than_the_stall_timeout_that_progresses_completes() {
    let trial = Trial::new("codex-long");
    // Stall timeout 2 s: a 4 s stream of deltas, then a 3 s bash call (its time is not
    // Codex's silence). The old code killed a whole turn at a fixed deadline.
    trial.codex_scenario(json!([
        {"ticks": 8, "every": 0.5},
        {"bash": "sleep 3; echo slow-witness"},
        {"usage": {"inputTokens": 8, "cachedInputTokens": 0, "outputTokens": 2, "totalTokens": 10}},
        {"answer": "Done."}
    ]));
    let started = Instant::now();
    let (out, journal) = trial.run("codex", &[], &[("ORCHARNESS_BASH_ENGINE_STALL_S", "2")]);
    assert!(out.status.success(), "{}", stderr(&out));
    assert!(started.elapsed().as_secs() >= 7);
    assert_eq!(journal.last().unwrap()["stop"], "end_turn");
    assert!(trial.results("codex")[0].contains("slow-witness"));
}

#[test]
fn a_silent_codex_ends_the_turn_at_the_stall_timeout() {
    let trial = Trial::new("codex-silent");
    trial.codex_scenario(json!([{"sleep": 20}]));
    let started = Instant::now();
    let (out, journal) = trial.run("codex", &[], &[("ORCHARNESS_BASH_ENGINE_STALL_S", "2")]);
    assert!(!out.status.success());
    assert!(started.elapsed().as_secs() < 15);
    assert!(
        stderr(&out).contains("Codex sent nothing for 2 s"),
        "{}",
        stderr(&out)
    );
    assert!(
        journal
            .iter()
            .any(|l| l["error"] == "Codex sent nothing for 2 s")
    );
}

#[test]
fn a_native_codex_tool_stops_the_run() {
    for item in ["commandExecution", "fileChange"] {
        let trial = Trial::new("codex-native");
        trial.codex_scenario(json!([
            {"native": item},
            {"bash": "echo never > never.txt"},
            {"answer": "Done."}
        ]));
        let (out, journal) = trial.run("codex", &[], &[]);
        assert!(!out.status.success());
        assert_eq!(journal.last().unwrap()["stop"], "tool_check", "{item}");
        let error = journal.iter().find(|l| l["phase"] == "tool_check").unwrap();
        assert!(error["error"].as_str().unwrap().contains(item));
        // Stopped at once: the next call never ran (Codex is interrupted, then its group killed).
        assert!(!trial.work().join("never.txt").exists());
    }
}

#[test]
fn codex_gets_view_media_images_as_input_images() {
    const PNG: [u8; 69] = [
        137, 80, 78, 71, 13, 10, 26, 10, 0, 0, 0, 13, 73, 72, 68, 82, 0, 0, 0, 1, 0, 0, 0, 1, 8, 2,
        0, 0, 0, 144, 119, 83, 222, 0, 0, 0, 12, 73, 68, 65, 84, 120, 156, 99, 248, 207, 192, 0, 0,
        3, 1, 1, 0, 201, 254, 146, 239, 0, 0, 0, 0, 73, 69, 78, 68, 174, 66, 96, 130,
    ];
    let trial = Trial::new("codex-media");
    fs::write(trial.work().join("pixel.png"), PNG).unwrap();
    trial.codex_scenario(json!([
        {"view_media": "pixel.png"},
        {"view_media": "missing.png"},
        {"usage": {"inputTokens": 8, "cachedInputTokens": 0, "outputTokens": 2, "totalTokens": 10}},
        {"answer": "Done."}
    ]));
    let (out, journal) = trial.run("codex", &[], &[]);
    assert!(out.status.success(), "{}", stderr(&out));
    let results: Vec<Value> = trial
        .log("codex.log")
        .into_iter()
        .filter_map(|l| l.get("tool_result").cloned())
        .collect();
    let image = &results[0]["contentItems"][0];
    assert_eq!(image["type"], "inputImage");
    assert!(
        image["imageUrl"]
            .as_str()
            .unwrap()
            .starts_with("data:image/png;base64,iVBORw0KGgo")
    );
    // The meter follows the image as text; a missing file is an error text.
    assert!(
        results[0]["contentItems"][1]["text"]
            .as_str()
            .unwrap()
            .contains("[harness] turn 1")
    );
    assert_eq!(results[1]["success"], false);
    assert!(
        results[1]["contentItems"][0]["text"]
            .as_str()
            .unwrap()
            .starts_with("error: ")
    );
    let tools: Vec<&Value> = journal
        .iter()
        .filter(|l| l["tool"] == "view_media")
        .collect();
    assert_eq!(
        (tools[0]["width"].clone(), tools[1]["is_error"].clone()),
        (json!(1), json!(true))
    );
}

#[test]
fn a_resumed_codex_thread_counts_only_its_new_requests_and_gets_the_task_alone() {
    let trial = Trial::new("codex-resume");
    let session = "00000000-0000-4000-8000-0000000000c1";
    let usage = |total: u64, writes: u64| {
        json!([{"usage": {"inputTokens": total, "cachedInputTokens": 0, "cacheWriteInputTokens": writes,
        "outputTokens": 0, "totalTokens": total}}, {"answer": "Done."}])
    };
    trial.codex_scenario(usage(12, 2));
    let (out, first) = trial.run(
        "codex",
        &["--session-id", session, "--fast", "priority"],
        &[],
    );
    assert!(out.status.success(), "{}", stderr(&out));
    // Of the 20 new input tokens on resume, only the 5 new writes go to cache.
    trial.codex_scenario(usage(32, 7));
    let journal = trial.0.join("codex.jsonl");
    fs::rename(&journal, trial.0.join("codex-1.jsonl")).unwrap();
    let (out, second) = trial.run("codex", &["--resume", session], &[]);
    assert!(out.status.success(), "{}", stderr(&out));
    assert_eq!(first.last().unwrap()["input_tokens"], 10);
    assert_eq!(first.last().unwrap()["cache_write_tokens"], 2);
    assert_eq!(second.last().unwrap()["input_tokens"], 15);
    assert_eq!(second.last().unwrap()["cache_write_tokens"], 5);
    let original = first.iter().find(|l| l["role"] == "start").unwrap();
    assert_eq!(original["service_tier"], "priority");
    let start = second.iter().find(|l| l["role"] == "start").unwrap();
    assert_eq!(start.get("service_tier"), Some(&Value::Null));
    assert_eq!(
        (&start["new_session"], &start["environment"]),
        (&json!(false), &Value::Null)
    );
    let inputs: Vec<Value> = trial
        .log("codex.log")
        .into_iter()
        .filter_map(|l| l.get("input").cloned())
        .collect();
    assert!(
        inputs[0][0]["text"]
            .as_str()
            .unwrap()
            .starts_with("<environment>\n")
    );
    assert_eq!(inputs[1][0]["text"], "witness");
}

/// D3': in Auto, Claude Code's own auto mode judges the command that runs Docker, as T3 Code has
/// it judge its Bash: no card of ours. Codex has no such classifier: Docker keeps its card.
#[test]
fn in_auto_claude_code_s_classifier_decides_on_docker_and_other_engines_ask_the_user() {
    use std::io::{BufRead, BufReader, Write};
    let trial = Trial::new("docker");
    let docker = trial.bin().join("docker");
    let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fake_docker.sh");
    fs::copy(source, &docker).unwrap();
    assert!(
        Command::new("chmod")
            .arg("700")
            .arg(&docker)
            .status()
            .unwrap()
            .success()
    );
    let socket = trial.0.join("cards.sock");
    let cards = std::os::unix::net::UnixListener::bind(&socket).unwrap();
    let (asked, questions) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        for card in cards.incoming() {
            let mut card = card.unwrap();
            let mut question = String::new();
            BufReader::new(&card).read_line(&mut question).unwrap();
            let _ = asked.send(question);
            let _ = card.write_all(b"1");
        }
    });
    let auto = ["--approval-socket", socket.to_str().unwrap()];
    // A client that says a person answers its cards (`--attended`, from `attended: true`).
    let attended = ["--approval-socket", socket.to_str().unwrap(), "--attended"];
    let claude = json!({"steps": [{"command": "docker ps; echo rc=$?"}, {"text": "Done."}]});
    fs::write(trial.bin().join("script.json"), claude.to_string()).unwrap();
    let (out, journal) = trial.run("claude", &attended, &[]);
    assert!(out.status.success(), "{}", stderr(&out));
    assert_eq!(questions.try_iter().count(), 0, "{journal:?}");
    let ran = || fs::read_to_string(trial.bin().join("docker.log")).unwrap_or_default();
    assert_eq!(ran().matches("args <ps>").count(), 1, "{journal:?}");
    assert!(trial.results("claude")[0].contains("rc=0"));
    // When its classifier asks, the user gets the question; when it blocks, the journal says so.
    let steps = json!({"steps": [{"command": "echo asked", "classifier": "ask"},
        {"command": "echo blocked", "classifier": "block"}, {"text": "Done."}]});
    fs::write(trial.bin().join("script.json"), steps.to_string()).unwrap();
    fs::remove_file(trial.0.join("claude.jsonl")).unwrap();
    fs::remove_file(trial.bin().join("log.jsonl")).unwrap();
    let (out, journal) = trial.run("claude", &attended, &[]);
    assert!(out.status.success(), "{}", stderr(&out));
    let asked: Vec<String> = questions.try_iter().collect();
    assert_eq!(asked.len(), 1, "{asked:?}");
    let question: Value = serde_json::from_str(&asked[0]).unwrap();
    assert_eq!(question["command"], "echo asked");
    assert_eq!(question["reason"], "It changes files outside the project.");
    let denied = journal
        .iter()
        .find(|line| line["role"] == "denied")
        .unwrap();
    assert_eq!(denied["source"], "engine", "{denied}");
    let results = trial.results("claude");
    assert_eq!(results.len(), 1, "{results:?}");
    assert!(results[0].starts_with("asked\n"), "{results:?}");

    // A client that does not say a person is there (an older one): Docker keeps its card.
    fs::write(trial.bin().join("script.json"), claude.to_string()).unwrap();
    fs::remove_file(trial.0.join("claude.jsonl")).unwrap();
    let (out, _) = trial.run("claude", &auto, &[]);
    assert!(out.status.success(), "{}", stderr(&out));
    let asked: Vec<String> = questions.try_iter().collect();
    assert_eq!(asked.len(), 1, "{asked:?}");
    assert!(asked[0].contains("\"docker\":\"docker ps\""), "{asked:?}");
    assert_eq!(ran().matches("args <ps>").count(), 2);
    // A person there, but an account whose Claude Code falls back to `default`: the card too.
    let mut fallback = claude.clone();
    fallback["auto_unavailable"] = json!(true);
    fs::write(trial.bin().join("script.json"), fallback.to_string()).unwrap();
    fs::remove_file(trial.0.join("claude.jsonl")).unwrap();
    let (out, journal) = trial.run("claude", &attended, &[]);
    assert!(out.status.success(), "{}", stderr(&out));
    let asked: Vec<String> = questions.try_iter().collect();
    assert_eq!(asked.len(), 1, "{asked:?}");
    let mode = journal
        .iter()
        .find(|line| line["role"] == "permission_mode")
        .unwrap();
    assert_eq!(
        (&mode["requested"], &mode["effective"]),
        (&json!("auto"), &json!("default"))
    );
    assert_eq!(ran().matches("args <ps>").count(), 3);

    trial.codex_scenario(json!([{"bash": "docker ps; echo rc=$?"}, {"answer": "Done."}]));
    let (out, _) = trial.run("codex", &auto, &[]);
    assert!(out.status.success(), "{}", stderr(&out));
    let asked: Vec<String> = questions.try_iter().collect();
    assert_eq!(asked.len(), 1, "{asked:?}");
    assert!(asked[0].contains("\"docker\":\"docker ps\""), "{asked:?}");
    assert_eq!(ran().matches("args <ps>").count(), 4);

    // Handed to Codex by a Claude Code whose classifier judges, the command keeps the card: that
    // classifier never saw it. The run's own commands are judged again afterwards.
    let delegate =
        json!({"agents": [{"engine": "codex", "title": "Containers", "prompt": "List them"}]});
    let claude = json!({"steps": [{"call": "delegate", "input": delegate},
        {"command": "docker ps; echo rc=$?"}, {"text": "Done."}]});
    fs::write(trial.bin().join("script.json"), claude.to_string()).unwrap();
    fs::remove_file(trial.0.join("claude.jsonl")).unwrap();
    let with: Vec<&str> = attended.iter().copied().chain(["--delegate"]).collect();
    let (out, journal) = trial.run("claude", &with, &[]);
    assert!(out.status.success(), "{}", stderr(&out));
    assert_eq!(questions.try_iter().count(), 1, "{journal:?}");
    assert_eq!(ran().matches("args <ps>").count(), 6);
}

/// The rows of the sub-agent `n` of the batch `batch`.
fn rows_of(journal: &[Value], batch: u32, n: u32) -> Vec<&Value> {
    let agent = json!({"batch": batch, "n": n});
    journal.iter().filter(|row| row["agent"] == agent).collect()
}

/// Claude Code hands work to Codex: each sub-agent is an engine of its own with our `bash`, all at
/// the same time, and the run gets their reports, their rows and their cost.
#[test]
fn claude_code_hands_work_to_codex_sub_agents_that_run_side_by_side() {
    let trial = Trial::new("delegate-codex");
    let agent = |title: &str| json!({"engine": "codex", "title": title, "prompt": format!("Look at {title}")});
    let claude = json!({"steps": [
        {"call": "delegate", "input": {"agents": [agent("alpha"), agent("beta")]}},
        {"call": "delegate", "input": {"agents": [{"title": "no prompt"}]}},
        {"text": "Both reports are in."}]});
    fs::write(trial.bin().join("script.json"), claude.to_string()).unwrap();
    trial.codex_scenario(json!([
        {"ticks": 2, "every": 0.01},
        {"bash": "sleep 2; echo from-codex; mktemp made-XXXXXX"},
        {"usage": {"inputTokens": 30, "cachedInputTokens": 10, "outputTokens": 5, "totalTokens": 35}},
        {"answer": "Report: all good."}
    ]));
    // A Stop file, as the daemon gives one: previews of an engine's words are then journaled.
    let stop = trial.0.join("stop");
    let extra = ["--delegate", "--stop-file", stop.to_str().unwrap()];
    let (out, journal) = trial.run("claude", &extra, &[]);
    assert!(out.status.success(), "{}", stderr(&out));
    let answers = trial.results("claude");
    for part in [
        "## 1. alpha (Codex, gpt-fake)",
        "## 2. beta",
        "Report: all good.",
    ] {
        assert!(answers[0].contains(part), "{part}: {}", answers[0]);
    }
    assert!(answers[1].starts_with("error: sub-agent 1 has no `prompt`"));
    let (one, two) = (rows_of(&journal, 1, 1), rows_of(&journal, 1, 2));
    assert_eq!(
        (&one[0]["title"], &one[0]["opens"]),
        (&json!("alpha"), &json!(true))
    );
    assert_eq!(
        (&two[0]["engine"], &two[0]["opens"]),
        (&json!("codex"), &json!(false))
    );
    let ran = |rows: &[&Value]| {
        let tool = rows.iter().find(|row| row["role"] == "tool").unwrap();
        assert!(tool["preview"].as_str().unwrap().contains("from-codex"));
        tool["ts_ms"].as_u64().unwrap()
    };
    assert!(ran(&one).abs_diff(ran(&two)) < 1500, "one after the other");
    for rows in [&one, &two] {
        let last = rows.last().unwrap();
        assert_eq!(
            (&last["step"], &last["ok"]),
            (&json!("finished"), &json!(true))
        );
        assert_eq!(last["text"], "Report: all good.");
        assert!(rows.iter().all(|row| row["role"] != "text_delta"));
    }
    let closed = journal.iter().filter(|row| row["step"] == "closed");
    assert_eq!(
        closed.map(|row| &row["agent"]).collect::<Vec<_>>(),
        [&json!({"batch": 1})]
    );
    // Both work in the project of the run, and neither may delegate in turn.
    assert_eq!(fs::read_dir(trial.work()).unwrap().count(), 2);
    for thread in trial
        .log("codex.log")
        .iter()
        .filter(|line| line["tools"].is_array())
    {
        assert_eq!(thread["tools"], json!(["bash", "view_media"]));
    }
    let summary = journal.last().unwrap();
    assert_eq!(summary["models"]["gpt-fake"]["input_tokens"], 40);
    assert_eq!(summary["models"]["gpt-fake"]["output_tokens"], 10);
    assert_eq!(summary["tool_calls"], 2);
    let mine = summary["models"].as_object().unwrap().iter();
    let mine = mine.filter(|(model, _)| *model != "gpt-fake");
    let mine: u64 = mine.map(|(_, n)| n["input_tokens"].as_u64().unwrap()).sum();
    assert_eq!(summary["input_tokens"].as_u64().unwrap(), mine + 40);
}

/// The other way round; what Codex's own sub-agents ask for stays theirs to do.
#[test]
fn codex_hands_work_to_claude_code_and_its_own_sub_agents_cannot() {
    let trial = Trial::new("delegate-claude");
    let agents = json!({"agents": [{"engine": "claude", "title": "Read", "prompt": "Read it", "model": "haiku",
        "effort": "low"}]});
    let mut call = child(
        1,
        "item/tool/call",
        json!({"tool": "delegate", "callId": "c", "arguments": agents}),
    );
    call["id"] = json!("child-delegates");
    trial.codex_scenario(json!([
        {"frames": [starts(1, "alpha"), call]},
        {"await": 1},
        {"delegate": agents},
        {"answer": "Done."}
    ]));
    let (out, journal) = trial.run("codex", &["--delegate", "--subagents"], &[]);
    assert!(out.status.success(), "{}", stderr(&out));
    let answers = trial.results("codex");
    assert!(
        answers[0].starts_with("## 1. Read (Claude Code"),
        "{answers:?}"
    );
    assert!(answers[0].contains("Done."), "{answers:?}");
    let log = trial.log("codex.log");
    let refused = log
        .iter()
        .find(|line| line["child_result"] == "child-delegates");
    let refused = refused.unwrap()["result"].to_string();
    assert!(refused.contains("a sub-agent cannot delegate"), "{refused}");
    // Codex's own came first: the batches of both kinds share their numbers.
    assert_eq!(rows_of(&journal, 1, 1)[0]["engine"], "codex");
    let handed = rows_of(&journal, 2, 1);
    assert_eq!(handed[0]["engine"], "claude");
    assert!(
        handed
            .iter()
            .any(|row| row["role"] == "tool" && row["exit_code"] == 0)
    );
    let mut closed: Vec<_> = journal
        .iter()
        .filter(|row| row["step"] == "closed")
        .map(|row| row["agent"]["batch"].as_u64().unwrap())
        .collect();
    closed.sort_unstable();
    assert_eq!(closed, [1, 2]);
    let claude = trial.log("log.jsonl");
    let argv = claude
        .iter()
        .find_map(|line| line.get("argv"))
        .unwrap()
        .to_string();
    assert!(
        argv.contains("\"haiku\"") && !argv.contains("mcp__lean__delegate"),
        "{argv}"
    );
    let system = claude
        .iter()
        .find_map(|line| line["system"].as_str())
        .unwrap();
    assert!(system.contains("# Your role"));
}

const SESSION: &str = "0b9c6f0e-6a3c-4a52-9d0e-3c1f8f6f2a11";

/// Any ACP agent the user declares works, with our `bash` alone: the system hides the project
/// and the home from its process, which writes in its own home only.
#[test]
fn an_acp_agent_of_the_user_s_works_through_our_bash_and_sees_nothing_itself() {
    let trial = Trial::new("acp");
    let secret = trial.0.join("home/secret.txt");
    fs::write(&secret, "the user's").unwrap();
    fs::create_dir_all(trial.0.join("home/.mine")).unwrap();
    fs::write(trial.0.join("home/.mine/key"), "k").unwrap();
    fs::write(trial.work().join("app.py"), "print(1)\n").unwrap();
    let outside = trial.0.join("outside.txt");
    trial.acp(
        json!([[
            {"read": trial.work().join("app.py")}, {"read": secret},
            {"write": trial.work().join("own.txt")}, {"write": outside},
            {"text": "I look."},
            {"bash": "cat app.py > copy.txt; echo from-mine"},
            {"text": "All "}, {"text": "done."}
        ]]),
        json!({}),
    );
    let extra = [
        "--agent",
        "mine",
        "--session-id",
        SESSION,
        "--model",
        "large",
    ];
    let (out, journal) = trial.run("acp", &extra, &[]);
    assert!(out.status.success(), "{}", stderr(&out));
    let log = trial.acp_log(&trial.0.join("acp-mine/home"));
    for what in ["read", "write"] {
        let tried: Vec<_> = log.iter().filter(|line| line.get(what).is_some()).collect();
        assert_eq!(tried.len(), 2, "{log:?}");
        assert!(tried.iter().all(|line| line[what].is_null()), "{tried:?}");
    }
    assert!(!outside.exists() && !trial.work().join("own.txt").exists());
    let find = |key: &str| {
        log.iter()
            .find(|line| line.get(key).is_some())
            .unwrap()
            .clone()
    };
    assert_eq!(find("tools")["tools"], json!(["bash"]));
    assert_eq!(find("model")["model"], "large");
    assert!(find("opened")["home"].to_string().contains(".mine"));
    assert!(find("result")["result"].to_string().contains("from-mine"));
    assert_eq!(
        fs::read_to_string(trial.work().join("copy.txt")).unwrap(),
        "print(1)\n"
    );
    let prompt = find("prompt")["prompt"].as_str().unwrap().to_owned();
    assert!(
        prompt.contains("<environment>") && prompt.ends_with("witness"),
        "{prompt}"
    );
    let said = journal.iter().find(|row| row["role"] == "said").unwrap();
    assert_eq!(said["text"], "I look.");
    let result = journal.iter().find(|row| row["role"] == "result").unwrap();
    assert_eq!(result["text"], "All done.");
    let summary = journal.last().unwrap();
    assert_eq!(
        (&summary["stop"], &summary["input_tokens"]),
        (&json!("end_turn"), &json!(10))
    );
}

/// It is told to go on with ours when it uses its own tools, and stops when it insists.
#[test]
fn an_acp_agent_that_strays_is_told_to_go_on_and_stops_when_it_insists() {
    let trial = Trial::new("acp-strays");
    let made = trial.work().join("made");
    let own = json!({"own": format!("touch {}", made.display())});
    trial.acp(
        json!([[own, {"text": "I did it."}], [{"ask": "execute"}, {"text": "never"}],
            [{"bash": "echo ours"}, {"text": "Done with yours."}]]),
        json!({}),
    );
    let started = Instant::now();
    let (out, journal) = trial.run("acp", &["--agent", "mine", "--session-id", SESSION], &[]);
    assert!(out.status.success(), "{}", stderr(&out));
    assert!(started.elapsed().as_secs() < 20);
    let denied = journal.iter().filter(|row| row["role"] == "denied").count();
    assert_eq!(denied, 2, "{journal:?}");
    let result = journal.iter().find(|row| row["role"] == "result").unwrap();
    assert_eq!(result["text"], "Done with yours.");
    let log = trial.acp_log(&trial.0.join("acp-mine/home"));
    let prompts: Vec<_> = log
        .iter()
        .filter_map(|line| line["prompt"].as_str())
        .collect();
    assert_eq!(prompts.len(), 3);
    assert!(prompts[1].contains("Your own tools are refused here"));
    assert!(!made.exists(), "the system refused it, not a word of ours");
    // Each prompt counts.
    assert_eq!(journal.last().unwrap()["input_tokens"], 30);

    trial.acp(json!([[own]]), json!({}));
    fs::remove_file(trial.0.join("acp.jsonl")).unwrap();
    let (out, journal) = trial.run("acp", &["--agent", "mine"], &[]);
    assert!(!out.status.success());
    assert_eq!(journal.last().unwrap()["stop"], "tool_check");
}

/// The next message goes on with the conversation, whether the agent keeps its sessions or not.
#[test]
fn an_acp_session_goes_on_whether_the_agent_keeps_it_or_not() {
    for keeps in [true, false] {
        let trial = Trial::new(&format!("acp-resumes-{keeps}"));
        trial.acp(
            json!([[{"text": "The first answer."}]]),
            json!({"load": keeps}),
        );
        let run = |flag: &str| {
            let _ = fs::remove_file(trial.0.join("acp.jsonl"));
            let (out, journal) = trial.run("acp", &["--agent", "mine", flag, SESSION], &[]);
            assert!(out.status.success(), "{}", stderr(&out));
            let result = journal.iter().find(|row| row["role"] == "result").unwrap();
            assert_eq!(
                result["text"], "The first answer.",
                "an old answer is not told again"
            );
        };
        run("--session-id");
        run("--resume");
        let log = trial.acp_log(&trial.0.join("acp-mine/home"));
        let last = log
            .iter()
            .rfind(|line| line.get("prompt").is_some())
            .unwrap();
        let last = last["prompt"].as_str().unwrap();
        let opened: Vec<_> = log
            .iter()
            .filter_map(|line| line["opened"].as_str())
            .collect();
        match keeps {
            true => {
                assert_eq!(opened, ["session/new", "session/load"]);
                assert_eq!(last, "witness");
            }
            false => {
                assert_eq!(opened, ["session/new", "session/new"]);
                assert!(last.contains("You:\nThe first answer."), "{last}");
            }
        }
    }
}

/// What the user must do is said: an agent that is not there, or not signed in.
#[test]
fn an_acp_agent_that_cannot_work_says_why() {
    let trial = Trial::new("acp-refused");
    trial.acp(json!([[]]), json!({"signed_out": true}));
    let (out, _) = trial.run("acp", &["--agent", "mine"], &[]);
    let said = stderr(&out);
    assert!(
        said.contains("Mine: Authentication required. Sign in with"),
        "{said}"
    );
    let (out, _) = trial.run("acp", &["--agent", "nobody"], &[]);
    assert!(stderr(&out).contains("no such ACP agent on this machine"));
}

/// `delegate` has every engine of the machine, the user's own agents too, whichever leads; one
/// call mixes them.
#[test]
fn any_engine_hands_work_to_any_other_and_a_call_mixes_them() {
    let trial = Trial::new("delegate-any");
    let on = |engine: &str| json!({"engine": engine, "title": engine, "prompt": "Look"});
    let all =
        json!({"agents": [on("claude"), on("codex"), on("grok"), on("opencode"), on("mine")]});
    trial.acp(
        json!([[{"delegate": all}, {"text": "All are in."}]]),
        json!({}),
    );
    let work = json!([[{"bash": "echo by-mine"}, {"text": "Mine is done."}]]);
    trial.codex_scenario(json!([{"bash": "echo by-codex"}, {"answer": "Codex is done."}]));
    // The agent leads, and one of its sub-agents is itself: its steps change once it has begun.
    let steps = trial.bin().join("acp-steps.json");
    let watch = std::thread::spawn({
        let journal = trial.0.join("acp.jsonl");
        move || {
            let until = Instant::now() + std::time::Duration::from_secs(20);
            while !fs::read_to_string(&journal).is_ok_and(|rows| rows.contains("\"start\""))
                && Instant::now() < until
            {
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            fs::write(steps, work.to_string()).unwrap();
        }
    });
    let extra = ["--agent", "mine", "--session-id", SESSION, "--delegate"];
    let (out, journal) = trial.run("acp", &extra, &[]);
    watch.join().unwrap();
    assert!(out.status.success(), "{}", stderr(&out));
    let engines = ["claude", "codex", "grok", "opencode", "mine"];
    let call = rows_of(&journal, 1, 1)[0]["agents"].clone();
    let asked = engines.map(|id| json!({"engine": id, "title": id, "model": null}));
    assert_eq!(call, json!(asked), "the first row holds the whole call");
    for (n, engine) in (1..).zip(engines) {
        let rows = rows_of(&journal, 1, n);
        assert_eq!(rows[0]["engine"], engine);
        let last = rows.last().unwrap();
        assert_eq!(last["ok"], true, "{engine}: {last}");
        assert!(
            rows.iter().any(|row| row["role"] == "tool"),
            "{engine} ran no bash"
        );
    }
    let log = trial.acp_log(&trial.0.join("acp-mine/home"));
    let reports = log
        .iter()
        .find(|line| line.get("result").is_some())
        .unwrap()["result"]
        .to_string();
    for part in [
        "(Codex, gpt-fake)",
        "Codex is done.",
        "(Mine, small)",
        "Mine is done.",
    ] {
        assert!(reports.contains(part), "{part}: {reports}");
    }
    let result = journal
        .iter()
        .rfind(|row| row["role"] == "result" && row["agent"].is_null());
    assert_eq!(result.unwrap()["text"], "All are in.");
}

/// Whatever its engine, a sub-agent asked for a copy of the repository writes there alone, and
/// knows that folder for its own.
#[test]
fn a_sub_agent_of_any_engine_works_in_its_copy() {
    let trial = Trial::new("delegate-copies");
    let work = trial.work();
    let git = |args: &[&str]| {
        let mut git = Command::new("git");
        git.env("GIT_CONFIG_GLOBAL", "/dev/null");
        git.args(["-c", "user.name=t", "-c", "user.email=t@example.invalid"]);
        let out = git.current_dir(&work).args(args).output().unwrap();
        assert!(out.status.success(), "{args:?}: {}", stderr(&out));
    };
    fs::write(work.join("app.py"), "print(1)\n").unwrap();
    git(&["init", "-q"]);
    git(&["add", "."]);
    git(&["commit", "-qm", "Initial"]);
    let engines = ["claude", "grok", "opencode", "mine"];
    let on =
        |engine| json!({"engine": engine, "title": engine, "prompt": "Write", "worktree": true});
    let claude = json!({"steps": [{"command": "echo x > by-claude"}, {"text": "Done."}]});
    fs::write(trial.bin().join("script.json"), claude.to_string()).unwrap();
    trial.acp(
        json!([[{"read": work.join("app.py")}, {"bash": "echo x > by-mine"}, {"text": "Done."}]]),
        json!({}),
    );
    trial.codex_scenario(json!([{"delegate": {"agents": engines.map(on)}}, {"answer": "All in."}]));
    let copies = trial.0.join("session/copies");
    fs::create_dir_all(&copies).unwrap();
    let extra = ["--delegate", "--copies", copies.to_str().unwrap()];
    let (out, _) = trial.run("codex", &extra, &[]);
    assert!(out.status.success(), "{}", stderr(&out));
    let report = &trial.results("codex")[0];
    let root = |n: usize| trial.0.join(format!("work.worktrees/bash-session-{n}"));
    for (n, file) in (1..).zip(["by-claude", "grok.txt", "witness.txt", "by-mine"]) {
        assert!(
            report.contains(&format!("Changed there: A {file}\n")),
            "{file}: {report}"
        );
        assert!(
            root(n).join(file).exists() && !work.join(file).exists(),
            "{file}"
        );
        assert!(copies.join(format!("{n}.patch")).exists());
    }
    let first = trial.first_message("claude");
    assert!(
        first.contains(&format!("cwd: {}\n", root(1).display())),
        "{first}"
    );
    let system = trial.log("log.jsonl");
    let system = system
        .iter()
        .find_map(|line| line["system"].as_str())
        .unwrap();
    assert!(system.contains("Your working directory is your own copy of its repository"));
}

/// What a start under a key rests on: every engine's journal says that the message goes before it
/// does, and says it once.
#[test]
fn every_engine_journals_that_the_message_goes_before_it_does() {
    for engine in ["claude", "codex", "grok", "opencode", "acp"] {
        let trial = Trial::new(&format!("sent-{engine}"));
        trial.codex_scenario(codex_one_call());
        trial.acp(json!([[{"text": "Done."}]]), json!({}));
        let control = trial.0.join("c.ctl");
        let mut extra = vec!["--control-socket", control.to_str().unwrap(), "--admitted"];
        extra.extend(
            (engine == "acp")
                .then_some(["--agent", "mine"])
                .into_iter()
                .flatten(),
        );
        let (out, journal) = trial.run(engine, &extra, &[]);
        assert!(out.status.success(), "{engine}: {}", stderr(&out));
        let roles: Vec<_> = journal
            .iter()
            .map(|row| row["role"].as_str().unwrap())
            .collect();
        let sent = roles.iter().position(|role| *role == "sent").unwrap();
        let first = roles.iter().position(|role| *role == "assistant").unwrap();
        assert!(sent < first, "{engine}: {roles:?}");
        assert_eq!(
            roles.iter().filter(|role| **role == "sent").count(),
            1,
            "{engine}"
        );
    }
}

/// Writes the Stop once `started` is there, from the user's side.
fn stop_once(started: PathBuf, stop: PathBuf) -> std::thread::JoinHandle<Instant> {
    std::thread::spawn(move || {
        let until = Instant::now() + std::time::Duration::from_secs(30);
        while !started.exists() && Instant::now() < until {
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        fs::write(stop, "").unwrap();
        Instant::now()
    })
}

/// A command cut by the Stop has no result for the engine, which would ask its model again on it:
/// a request that is paid, for a turn that is over. The main agent's command, and that of an
/// agent of Codex's own.
fn no_result_of_a_cut_command(engine: &str, agent: bool) {
    const CUT: &str = "[stopped by the user]";
    const SLOW: &str = "touch started; sleep 40";
    let trial = Trial::new(&format!("stop-order-{engine}-{agent}"));
    let (stop, bin) = (trial.0.join("stop"), trial.bin());
    match engine {
        "codex" => {
            fs::rename(bin.join("codex"), bin.join("codex.real")).unwrap();
            let recorder = include_str!("recorder.py");
            fs::write(bin.join("codex"), recorder).unwrap();
            let mode = std::os::unix::fs::PermissionsExt::from_mode(0o700);
            fs::set_permissions(bin.join("codex"), mode).unwrap();
            let mut call = child(
                1,
                "item/tool/call",
                json!({"tool": "bash", "callId": "c",
                        "arguments": {"command": SLOW, "description": "Wait"}}),
            );
            call["id"] = json!("call-1");
            trial.codex_scenario(match agent {
                true => {
                    json!([{"frames": [starts(1, "alpha"), call]}, {"await": 1}, {"sleep": 30}])
                }
                false => json!([{"bash": SLOW}, {"answer": "never"}]),
            });
        }
        "grok" => fs::write(bin.join("grok-command"), SLOW).unwrap(),
        _ => fs::write(bin.join("command.txt"), SLOW).unwrap(),
    }
    let user = stop_once(trial.work().join("started"), stop.clone());
    let mut extra = vec!["--stop-file", stop.to_str().unwrap()];
    extra.extend(agent.then_some("--subagents"));
    let (_, journal) = trial.run(engine, &extra, &[]);
    let took = user.join().unwrap().elapsed().as_secs();
    assert!(took < 15, "{engine}: {took} s after the Stop");
    let summary = journal.last().unwrap();
    assert_eq!(summary["stop"], "stopped", "{engine}");
    assert!(
        journal.iter().any(|row| row.to_string().contains(CUT)),
        "{engine}: the command was not cut"
    );
    match engine {
        "codex" => {
            let until = Instant::now() + std::time::Duration::from_secs(10);
            while !bin.join("wire.done").exists() {
                assert!(Instant::now() < until, "Codex's input stays open");
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            let written = fs::read_to_string(bin.join("wire.log")).unwrap();
            assert!(
                written.contains("turn/start") && !written.contains(CUT),
                "{written}"
            );
        }
        // One process a request: the next one would be given the result.
        "grok" => assert_eq!(summary["turns"], 1, "{summary}"),
        _ => {
            std::thread::sleep(std::time::Duration::from_millis(500));
            let read = trial.log("bash-replies.jsonl");
            assert!(read.is_empty(), "{read:?}");
        }
    }
}

#[test]
fn codex_reads_no_result_of_a_command_that_the_stop_cut() {
    no_result_of_a_cut_command("codex", false);
}

#[test]
fn an_agent_of_codex_reads_no_result_of_a_command_that_the_stop_cut() {
    no_result_of_a_cut_command("codex", true);
}

/// Grok announces its command beside it, or replies with nothing: the turn goes on, and it is told.
/// Only replies that stay empty end it.
#[test]
fn a_reply_of_grok_with_both_or_nothing_does_not_lose_the_turn() {
    let trial = Trial::new("grok-replies");
    let script = trial.bin().join("grok-replies.json");
    let both = json!({"answer": "I will write it.", "command": "echo both > both.txt", "description": "Write both"});
    fs::write(&script, json!([{}, both]).to_string()).unwrap();
    let (out, journal) = trial.run("grok", &[], &[]);
    assert!(out.status.success(), "{}", stderr(&out));
    assert_eq!(journal.last().unwrap()["stop"], "end_turn");
    let both = fs::read_to_string(trial.work().join("both.txt"));
    assert_eq!(both.unwrap(), "both\n");
    let position = |role: &str| journal.iter().position(|row| row["role"] == role).unwrap();
    assert!(position("said") < position("tool"));
    assert_eq!(journal[position("said")]["text"], "I will write it.");
    let prompts = trial.log("grok-prompts.jsonl");
    let said = |at: usize, words: &str| prompts[at].as_str().unwrap().contains(words);
    assert_eq!(prompts.len(), 3);
    assert!(said(
        1,
        "neither an answer nor a command: set answer or command."
    ));
    assert!(said(2, "I will write it."));

    let trial = Trial::new("grok-empty");
    let script = trial.bin().join("grok-replies.json");
    fs::write(&script, json!([{}, {}, {}, {}]).to_string()).unwrap();
    let (out, _) = trial.run("grok", &[], &[]);
    assert!(!out.status.success());
    let words = "Grok must return either an answer or one Bash command";
    assert!(stderr(&out).contains(words), "{}", stderr(&out));
    assert_eq!(trial.log("grok-prompts.jsonl").len(), 3);
}

#[test]
fn grok_can_reply_with_nothing_again_after_delegating() {
    let trial = Trial::new("grok-delegate");
    trial.codex_scenario(json!([{"answer": "Report ready."}]));
    let delegate = json!({"agents": [{"engine":"codex","title":"Read","prompt":"Read it"}]});
    let replies = json!([{}, {}, delegate, {}, {"answer": "Done."}]);
    fs::write(trial.bin().join("grok-replies.json"), replies.to_string()).unwrap();
    let (out, journal) = trial.run("grok", &["--delegate"], &[]);
    assert!(out.status.success(), "{}", stderr(&out));
    assert_eq!(journal.last().unwrap()["stop"], "end_turn");
    let prompts = trial.log("grok-prompts.jsonl");
    assert_eq!(prompts.len(), 5);
    assert!(prompts[4].as_str().unwrap().contains("Report ready."));
}

#[test]
fn stop_while_grok_exits_prevents_its_announced_command() {
    let trial = Trial::new("grok-exit-stop");
    let replies = json!([{"answer":"Writing.","command":"touch late","description":"Write"}]);
    fs::write(trial.bin().join("grok-replies.json"), replies.to_string()).unwrap();
    fs::write(trial.bin().join("stop-after-result"), "").unwrap();
    let stop = trial.bin().join("stop");
    let (out, journal) = trial.run("grok", &["--stop-file", stop.to_str().unwrap()], &[]);
    assert!(!journal.is_empty(), "{}", stderr(&out));
    assert_eq!(journal.last().unwrap()["stop"], "stopped");
    assert!(journal.iter().any(|row| row["role"] == "said"));
    assert!(!journal.iter().any(|row| row["role"] == "tool_start"));
    assert!(!trial.work().join("late").exists());
}

#[test]
fn grok_is_not_asked_again_after_a_command_that_the_stop_cut() {
    no_result_of_a_cut_command("grok", false);
}

#[test]
fn opencode_reads_no_result_of_a_command_that_the_stop_cut() {
    no_result_of_a_cut_command("opencode", false);
}

/// An agent of the protocol is asked to cancel, then ends its turn by itself: the result of its
/// call comes after, for one that waits for it.
#[test]
fn an_acp_agent_reads_the_stop_well_before_the_result_it_cut() {
    let trial = Trial::new("stop-order-acp");
    let stop = trial.0.join("stop");
    trial.acp(
        json!([[{"bash": "touch started; sleep 40"}, {"text": "never"}]]),
        json!({}),
    );
    let user = stop_once(trial.work().join("started"), stop.clone());
    let session = "00000000-0000-4000-8000-000000000001";
    let extra = [
        "--agent",
        "mine",
        "--session-id",
        session,
        "--stop-file",
        stop.to_str().unwrap(),
    ];
    let (_, journal) = trial.run("acp", &extra, &[]);
    assert!(user.join().unwrap().elapsed().as_secs() < 15);
    assert_eq!(journal.last().unwrap()["stop"], "stopped");
    let log = trial.acp_log(&trial.0.join("acp-mine/home"));
    let at = |key: &str| {
        let line = log.iter().find(|line| !line[key].is_null());
        line.map(|line| line["at"].as_f64().unwrap())
    };
    let cancelled = at("cancelled").expect("not cancelled");
    let apart = at("result").map(|result| result - cancelled);
    assert!(
        apart.is_none_or(|apart| apart > 0.5),
        "{apart:?} s after: {log:?}"
    );
}

/// The user's Stop ends the sub-agents with their commands, then the turn.
#[test]
fn a_stop_ends_the_sub_agents_of_the_other_engine_and_the_turn() {
    for (parent, sub) in [("claude", "codex"), ("codex", "claude"), ("codex", "mine")] {
        let trial = Trial::new(&format!("delegate-stop-{parent}-{sub}"));
        let stop = trial.0.join("stop");
        let agents = json!({"agents": [{"engine": sub, "title": "Slow", "prompt": "Wait"}]});
        let slow = "touch started; sleep 40";
        let steps = match sub {
            "codex" => {
                trial.codex_scenario(json!([{"bash": slow}, {"answer": "never"}]));
                json!([{"call": "delegate", "input": agents}, {"wait_interrupt": true}, {"text": "never"}])
            }
            _ => {
                trial.acp(json!([[{"bash": slow}, {"text": "never"}]]), json!({}));
                trial.codex_scenario(
                    json!([{"delegate": agents}, {"sleep": 20}, {"answer": "never"}]),
                );
                json!([{"command": slow}, {"wait_interrupt": true}, {"text": "never"}])
            }
        };
        fs::write(
            trial.bin().join("script.json"),
            json!({"steps": steps}).to_string(),
        )
        .unwrap();
        let (started, asked) = (trial.work().join("started"), stop.clone());
        let user = std::thread::spawn(move || {
            let until = Instant::now() + std::time::Duration::from_secs(30);
            while !started.exists() && Instant::now() < until {
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            fs::write(asked, "").unwrap();
            Instant::now()
        });
        let extra = ["--delegate", "--stop-file", stop.to_str().unwrap()];
        let (_, journal) = trial.run(parent, &extra, &[]);
        let took = user.join().unwrap().elapsed().as_secs();
        assert!(took < 15, "{parent}: {took} s after the Stop");
        assert_eq!(journal.last().unwrap()["stop"], "stopped", "{parent}");
        let ended = rows_of(&journal, 1, 1);
        let ended = ended.last().unwrap();
        assert_eq!(
            (&ended["step"], &ended["ok"]),
            (&json!("finished"), &json!(false))
        );
        assert!(
            ended["text"].as_str().unwrap().starts_with("Stopped"),
            "{ended}"
        );
    }
}

/// A sub-agent whose engine fails says why, and the run goes on; without the other engine, no tool.
#[test]
fn a_sub_agent_that_fails_says_why_and_the_tool_needs_the_other_engine() {
    let trial = Trial::new("delegate-fails");
    let agents = json!({"agents": [{"engine": "claude", "title": "Limited", "prompt": "Try"}]});
    let limit = "You've hit your weekly limit";
    let fail =
        json!({"steps": [{"fail": {"text": limit, "rejected": {"rateLimitType": "seven_day"}}}]});
    fs::write(trial.bin().join("script.json"), fail.to_string()).unwrap();
    trial.codex_scenario(json!([{"delegate": agents}, {"answer": "I go on alone."}]));
    let (out, journal) = trial.run("codex", &["--delegate"], &[]);
    assert!(out.status.success(), "{}", stderr(&out));
    let answers = trial.results("codex");
    assert!(
        answers[0].contains(": no report") && answers[0].contains(limit),
        "{answers:?}"
    );
    let result = journal
        .iter()
        .find(|row| row["role"] == "result" && row["agent"].is_null());
    assert_eq!(result.unwrap()["text"], "I go on alone.");

    fs::remove_file(trial.0.join("home/.codex/auth.json")).unwrap();
    let codex = json!({"agents": [{"engine": "codex", "title": "t", "prompt": "p"}]});
    let claude = json!({"steps": [{"call": "delegate", "input": codex}, {"text": "Alone."}]});
    fs::write(trial.bin().join("script.json"), claude.to_string()).unwrap();
    // Not signed in, Codex is not offered; its own engine is not when it has sub-agents.
    let (out, _) = trial.run("claude", &["--delegate", "--subagents"], &[]);
    assert!(out.status.success(), "{}", stderr(&out));
    let answer = &trial.results("claude")[0];
    assert!(
        answer.contains("`engine` is one of grok, opencode"),
        "{answer}"
    );
}

/// What the cards did reaches the model with its next result, never inside the bytes of a
/// command the harness reads itself: `view_media` reads its image while a card's line waits.
#[test]
fn a_card_s_lines_never_reach_the_bytes_view_media_reads() {
    use std::io::{BufRead, BufReader, Write};
    const PNG: [u8; 69] = [
        137, 80, 78, 71, 13, 10, 26, 10, 0, 0, 0, 13, 73, 72, 68, 82, 0, 0, 0, 1, 0, 0, 0, 1, 8, 2,
        0, 0, 0, 144, 119, 83, 222, 0, 0, 0, 12, 73, 68, 65, 84, 120, 156, 99, 248, 207, 192, 0, 0,
        3, 1, 1, 0, 201, 254, 146, 239, 0, 0, 0, 0, 73, 69, 78, 68, 174, 66, 96, 130,
    ];
    let trial = Trial::new("told");
    fs::write(trial.work().join("pixel.png"), PNG).unwrap();
    let socket = trial.0.join("cards.sock");
    let cards = std::os::unix::net::UnixListener::bind(&socket).unwrap();
    std::thread::spawn(move || {
        for card in cards.incoming() {
            let mut card = card.unwrap();
            let mut question = String::new();
            BufReader::new(&card).read_line(&mut question).unwrap();
            std::thread::sleep(std::time::Duration::from_secs(2));
            let _ = card.write_all(b"0");
        }
    });
    trial.codex_scenario(json!([
        {"bash": "(curl -sS -m 9 https://late.invalid/ >/dev/null 2>&1 &); echo started"},
        {"sleep": 1},
        {"view_media": "pixel.png"},
        {"bash": "sleep 2; echo after"},
        {"answer": "Done."}
    ]));
    let auto = ["--approval-socket", socket.to_str().unwrap()];
    let (out, _) = trial.run("codex", &auto, &[]);
    assert!(out.status.success(), "{}", stderr(&out));
    let results: Vec<Value> = trial
        .log("codex.log")
        .into_iter()
        .filter_map(|l| l.get("tool_result").cloned())
        .collect();
    assert_eq!(
        results[1]["contentItems"][0]["type"], "inputImage",
        "{results:?}"
    );
    // Each line once, with a result of the model's own commands.
    let said: String = [&results[0], &results[2]]
        .map(|result| {
            result["contentItems"][0]["text"]
                .as_str()
                .unwrap()
                .to_owned()
        })
        .concat();
    for line in [
        "[waiting for the user's approval of: https://late.invalid]",
        "[https://late.invalid: refused by the user for this turn]",
    ] {
        assert_eq!(said.matches(line).count(), 1, "{line}: {said}");
    }
}

/// A card of Claude Code's classifier goes with Claude Code: the run does not wait for the user.
#[test]
fn a_classifier_card_goes_with_claude_code() {
    use std::io::{BufRead, BufReader};
    let trial = Trial::new("asked");
    let socket = trial.0.join("cards.sock");
    let cards = std::os::unix::net::UnixListener::bind(&socket).unwrap();
    let (asked, questions) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        for card in cards.incoming() {
            // Never answered: the connection stays open until the runner leaves.
            let card = card.unwrap();
            let mut question = String::new();
            BufReader::new(&card).read_line(&mut question).unwrap();
            let _ = asked.send(question);
            std::thread::sleep(std::time::Duration::from_secs(120));
            drop(card);
        }
    });
    let steps =
        json!({"steps": [{"command": "echo x", "classifier": "ask", "die_while_asked": true}]});
    fs::write(trial.bin().join("script.json"), steps.to_string()).unwrap();
    let started = Instant::now();
    let (_, journal) = trial.run(
        "claude",
        &["--approval-socket", socket.to_str().unwrap(), "--attended"],
        &[],
    );
    assert!(
        started.elapsed() < std::time::Duration::from_secs(20),
        "{journal:?}"
    );
    assert_eq!(questions.try_iter().count(), 1);
}

/// A question Claude Code withdraws while another one's card waits never gets a card.
#[test]
fn a_classifier_question_withdrawn_meanwhile_gets_no_card() {
    use std::io::{BufRead, BufReader, Write};
    let trial = Trial::new("withdrawn");
    let socket = trial.0.join("cards.sock");
    let cards = std::os::unix::net::UnixListener::bind(&socket).unwrap();
    let (asked, questions) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        for card in cards.incoming() {
            let mut card = card.unwrap();
            let mut question = String::new();
            BufReader::new(&card).read_line(&mut question).unwrap();
            let _ = asked.send(question);
            std::thread::sleep(std::time::Duration::from_secs(1));
            let _ = card.write_all(b"0");
        }
    });
    let steps = json!({"steps": [{"overlap": true}, {"text": "Done."}]});
    fs::write(trial.bin().join("script.json"), steps.to_string()).unwrap();
    let attended = ["--approval-socket", socket.to_str().unwrap(), "--attended"];
    let started = Instant::now();
    let (out, _) = trial.run("claude", &attended, &[]);
    assert!(out.status.success(), "{}", stderr(&out));
    assert!(started.elapsed() < std::time::Duration::from_secs(20));
    let asked: Vec<String> = questions.try_iter().collect();
    assert_eq!(asked.len(), 1, "{asked:?}");
    assert!(asked[0].contains("Asked qa"), "{asked:?}");
    let answers: Vec<Value> = trial
        .log("log.jsonl")
        .into_iter()
        .filter(|line| line.get("overlap_answer").is_some())
        .collect();
    assert_eq!(answers.len(), 2, "{answers:?}");
    for answer in &answers {
        assert_eq!(
            answer["response"]["response"]["behavior"], "deny",
            "{answer}"
        );
    }
}

/// What Codex says of the sub-agent `n`, whose thread is `child-<n>`.
fn child(n: u32, method: &str, mut params: Value) -> Value {
    params["threadId"] = json!(format!("child-{n}"));
    params["turnId"] = json!(format!("child-turn-{n}"));
    json!({"method": method, "params": params})
}

fn starts(n: u32, name: &str) -> Value {
    json!({"method": "item/started", "params": {"threadId": "thr_fake", "turnId": "turn_fake",
        "item": {"type": "subAgentActivity", "id": format!("spawn-{n}"), "kind": "started",
            "agentThreadId": format!("child-{n}"), "agentPath": format!("/root/{name}"),
            "model": "gpt-fake", "reasoningEffort": "low"}}})
}

/// Codex's own sub-agents work at the same time, each through our `bash`; what they do and
/// what they cost is in the run's journal, and one still at work ends with the turn.
#[test]
fn codex_sub_agents_run_bash_side_by_side_and_end_with_the_turn() {
    let trial = Trial::new("codex-agents");
    let bash = |n: u32| {
        let mut call = child(
            n,
            "item/tool/call",
            json!({"tool": "bash", "callId": "c",
            "arguments": {"command": format!("sleep 2; echo from-{n}"), "description": "Wait"}}),
        );
        call["id"] = json!(format!("call-{n}"));
        call
    };
    trial.codex_scenario(json!([
        {"frames": [
            {"method": "item/completed", "params": {"threadId": "thr_fake", "turnId": "turn_fake",
                "item": {"type": "agentMessage", "id": "m1", "phase": "commentary", "text": "I start two."}}},
            starts(1, "alpha"), starts(2, "beta"), bash(1), bash(2)]},
        {"await": 2},
        {"frames": [
            child(1, "item/completed", json!({"item": {"type": "webSearch", "id": "ws", "query": "AI news"}})),
            child(1, "thread/tokenUsage/updated", json!({"tokenUsage": {"total": {"inputTokens": 30,
                "cachedInputTokens": 10, "outputTokens": 5, "totalTokens": 35}}})),
            child(1, "item/completed", json!({"item": {"type": "agentMessage", "id": "m2",
                "phase": "final_answer", "text": "Report of alpha"}})),
            child(1, "turn/completed", json!({"turn": {"id": "child-turn-1", "status": "completed"}}))]},
        {"usage": {"inputTokens": 100, "cachedInputTokens": 0, "outputTokens": 10, "totalTokens": 110}},
        {"answer": "Both are done."}
    ]));
    let started = Instant::now();
    let (out, journal) = trial.run("codex", &["--subagents"], &[]);
    let took = started.elapsed().as_secs_f64();
    assert!(out.status.success(), "{out:?}");
    let of = |n: u32| -> Vec<&Value> {
        let agent = json!({"batch": 1, "n": n});
        journal.iter().filter(|row| row["agent"] == agent).collect()
    };
    let (one, two) = (of(1), of(2));
    assert_eq!(
        (&one[0]["title"], &one[0]["opens"]),
        (&json!("alpha"), &json!(true))
    );
    assert_eq!(
        (&two[0]["title"], &two[0]["opens"]),
        (&json!("beta"), &json!(false))
    );
    let ended = |rows: &[&Value]| {
        let tool = rows.iter().find(|row| row["role"] == "tool").unwrap();
        assert_eq!(tool["exit_code"], 0, "{tool}");
        tool["ts_ms"].as_u64().unwrap()
    };
    let apart = ended(&one).abs_diff(ended(&two));
    assert!(
        apart < 1500,
        "one after the other: {apart} ms apart, {took} s in all"
    );
    let last = |rows: &[&Value]| {
        let row = rows.last().unwrap();
        (row["step"].clone(), row["ok"].clone(), row["text"].clone())
    };
    assert_eq!(
        last(&one),
        (json!("finished"), json!(true), json!("Report of alpha"))
    );
    assert_eq!(last(&two).1, false);
    assert!(last(&two).2.as_str().unwrap().contains("the turn ended"));
    assert!(
        one.iter()
            .any(|row| row["role"] == "search" && row["query"] == "AI news")
    );
    // The parent's words are told once, and its answer is the last ones only.
    let said: Vec<_> = journal.iter().filter(|row| row["role"] == "said").collect();
    assert_eq!((said.len(), &said[0]["text"]), (1, &json!("I start two.")));
    let result = journal.iter().find(|row| row["role"] == "result").unwrap();
    assert_eq!(result["text"], "Both are done.");
    let summary = journal.last().unwrap();
    assert_eq!(summary["input_tokens"], 100 + 20);
    assert_eq!(summary["output_tokens"], 10 + 5);
    // Both commands are the sub-agents'; one request each of the parent and of alpha.
    assert_eq!(
        (&summary["tool_calls"], &summary["turns"]),
        (&json!(2), &json!(2))
    );
    let closed: Vec<_> = journal
        .iter()
        .filter(|row| row["step"] == "closed")
        .collect();
    assert_eq!(
        (closed.len(), &closed[0]["agent"]),
        (1, &json!({"batch": 1}))
    );
    let log = trial.log("codex.log");
    let argv = log[0]["argv"].to_string();
    assert!(
        argv.contains("multi_agent_v2_dynamic_tools") && argv.contains("web_search=\\\"disabled"),
        "{argv}"
    );
}

/// One that its parent interrupts ends with its command, and its waiting calls never run; the
/// turn and the other sub-agents go on.
#[test]
fn a_codex_sub_agent_interrupted_by_its_parent_ends_its_command() {
    let trial = Trial::new("codex-agent-interrupted");
    let bash = |n: u32, id: &str, command: &str| {
        let arguments = json!({"command": command, "description": "Work"});
        let params = json!({"tool": "bash", "callId": id, "arguments": arguments});
        let mut call = child(n, "item/tool/call", params);
        call["id"] = json!(id);
        call
    };
    let mut interrupted = starts(1, "alpha");
    interrupted["params"]["item"]["kind"] = json!("interrupted");
    trial.codex_scenario(json!([
        {"frames": [starts(1, "alpha"), starts(2, "beta"),
            bash(1, "a", "touch on; sleep 5; touch late"), bash(1, "b", "touch queued"),
            bash(2, "c", "sleep 3; touch other")]},
        {"sleep": 1.5},
        {"frames": [interrupted]},
        {"sleep": 6},
        {"answer": "Done."}
    ]));
    let (out, journal) = trial.run("codex", &["--subagents"], &[]);
    assert!(out.status.success(), "{out:?}");
    let made = |name: &str| trial.work().join(name).exists();
    assert!(made("on") && made("other"));
    assert!(!made("late") && !made("queued"));
    let ended = journal
        .iter()
        .find(|row| row["step"] == "finished" && row["agent"]["n"] == 1)
        .unwrap();
    assert_eq!(ended["text"], "Stopped by its parent.");
}

/// A sub-agent has no more tools than its parent: one of Codex's own stops the run.
#[test]
fn a_native_tool_of_a_codex_sub_agent_stops_the_run() {
    let trial = Trial::new("codex-agent-native");
    trial.codex_scenario(json!([
        {"frames": [starts(1, "alpha"),
            child(1, "item/started", json!({"item": {"type": "commandExecution", "id": "x"}}))]},
        {"sleep": 5},
        {"answer": "never"}
    ]));
    let (_, journal) = trial.run("codex", &["--subagents"], &[]);
    assert_eq!(journal.last().unwrap()["stop"], "tool_check");
}

/// Without the option, which the bench never gives, Codex has neither.
#[test]
fn codex_has_no_sub_agent_nor_web_search_unless_asked() {
    let trial = Trial::new("codex-alone");
    trial
        .codex_scenario(json!([{"native": "subAgentActivity"}, {"sleep": 5}, {"answer": "never"}]));
    let (_, journal) = trial.run("codex", &[], &[]);
    assert_eq!(journal.last().unwrap()["stop"], "tool_check");
    let argv = trial.log("codex.log")[0]["argv"].to_string();
    assert!(
        !argv.contains("dynamic_tools") && argv.contains("\"multi_agent\""),
        "{argv}"
    );
}
