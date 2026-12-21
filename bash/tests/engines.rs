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
