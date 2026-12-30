//! What a client asks of a turn that runs (`harness_steer`, `harness_interrupt_agent`), and the
//! sub-agents that write each in a copy of the repository (`delegate`, `worktree`), from the
//! outside, over `--stdio`: the daemon, its runner and the platform's sandbox (bwrap or Seatbelt)
//! are real, the engines are scripted (`fake_claude.py`, `fake_codex.py`, `fake_grok.py`).

use serde_json::{Value, json};
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

struct Trial(PathBuf);

impl Drop for Trial {
    fn drop(&mut self) {
        if !std::thread::panicking() {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
}

impl Trial {
    /// A project, a home signed in to Codex and Grok, and the fake CLIs in `bin`: Claude Code
    /// plays `claude`, Codex `codex`.
    fn new(name: &str, claude: Value, codex: Value) -> Self {
        let clock = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
        let name = format!(
            "ob-agents-{}-{name}-{}",
            std::process::id(),
            clock.as_nanos()
        );
        let root = Path::new("/tmp").join(name);
        for dir in ["project", "bin", "home/.codex", "home/.grok"] {
            fs::create_dir_all(root.join(dir)).unwrap();
        }
        let trial = Trial(root.canonicalize().unwrap());
        for cli in ["codex", "grok"] {
            fs::write(trial.0.join(format!("home/.{cli}/auth.json")), "{}").unwrap();
        }
        for cli in ["claude", "codex", "grok"] {
            let source = Path::new(env!("CARGO_MANIFEST_DIR"));
            let source = source.join(format!("tests/fake_{cli}.py"));
            let to = trial.bin().join(cli);
            fs::copy(source, &to).unwrap();
            let mut chmod = Command::new("chmod");
            assert!(chmod.arg("700").arg(&to).status().unwrap().success());
        }
        fs::write(trial.bin().join("script.json"), claude.to_string()).unwrap();
        fs::write(trial.bin().join("scenario.json"), codex.to_string()).unwrap();
        trial
    }

    fn bin(&self) -> PathBuf {
        self.0.join("bin")
    }

    fn project(&self) -> PathBuf {
        self.0.join("project")
    }

    /// The lines a fake engine logged.
    fn log(&self, name: &str) -> Vec<Value> {
        let text = fs::read_to_string(self.bin().join(name)).unwrap_or_default();
        let lines = text.lines().map(serde_json::from_str);
        lines.filter_map(Result::ok).collect()
    }

    fn daemon(&self) -> Daemon {
        self.daemon_with(&[])
    }

    fn daemon_with(&self, env: &[(&str, &str)]) -> Daemon {
        let inherited = std::env::var_os("PATH").unwrap_or_default();
        let path = std::iter::once(self.bin()).chain(std::env::split_paths(&inherited));
        let mut child = Command::new(env!("CARGO_BIN_EXE_orcharness-bash"))
            .arg("--data")
            .arg(self.0.join("data"))
            .arg("--stdio")
            .env("PATH", std::env::join_paths(path).unwrap())
            .env("HOME", self.0.join("home"))
            .env("ORCHARNESS_BASH_CLAUDE", self.bin().join("claude"))
            .env_remove("CLAUDE_CODE_OAUTH_TOKEN")
            .env_remove("XDG_CONFIG_HOME")
            .envs(env.iter().copied())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let lines = BufReader::new(child.stdout.take().unwrap()).lines();
        let told = Arc::new(Mutex::new(Vec::new()));
        let keep = Arc::clone(&told);
        std::thread::spawn(move || {
            for line in lines.map_while(Result::ok) {
                keep.lock()
                    .unwrap()
                    .push(serde_json::from_str(&line).unwrap());
            }
        });
        let mut daemon = Daemon {
            input: child.stdin.take(),
            child,
            told,
            id: 0,
        };
        daemon.call("subscribe", Value::Null);
        daemon
    }
}

struct Daemon {
    child: Child,
    input: Option<ChildStdin>,
    /// Every line it sent: answers and events.
    told: Arc<Mutex<Vec<Value>>>,
    id: u64,
}

impl Drop for Daemon {
    fn drop(&mut self) {
        // Its turns end with it.
        drop(self.input.take());
        let until = Instant::now() + Duration::from_secs(20);
        while Instant::now() < until && matches!(self.child.try_wait(), Ok(None)) {
            std::thread::sleep(Duration::from_millis(20));
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Daemon {
    /// What `find` finds in the lines so far, or within 30 s.
    fn wait<T>(&self, what: &str, find: impl Fn(&[Value]) -> Option<T>) -> T {
        let until = Instant::now() + Duration::from_secs(30);
        loop {
            if let Some(found) = find(&self.told.lock().unwrap()) {
                return found;
            }
            assert!(
                Instant::now() < until,
                "no {what}: {:#?}",
                self.told.lock().unwrap()
            );
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    fn send(&mut self, method: &str, params: Value) -> u64 {
        self.id += 1;
        let request = json!({"id": self.id, "method": method, "params": params});
        writeln!(self.input.as_mut().unwrap(), "{request}").unwrap();
        self.id
    }

    fn answer(&self, id: u64) -> Value {
        self.wait("answer", |lines| {
            lines.iter().find(|line| line["id"] == id).cloned()
        })
    }

    fn reply(&mut self, method: &str, params: Value) -> Value {
        let id = self.send(method, params);
        self.answer(id)
    }

    fn call(&mut self, method: &str, params: Value) -> Value {
        let reply = self.reply(method, params);
        assert!(reply.get("error").is_none(), "{method}: {reply}");
        reply["result"].clone()
    }

    fn start(&mut self, trial: &Trial, engine: &str) {
        self.open(trial, json!({"engine": engine}));
    }

    /// The first turn of the session `t`, in YOLO unless `with` says otherwise.
    fn open(&mut self, trial: &Trial, with: Value) {
        let mut task = json!({"taskId": "t", "repo": trial.project(), "engine": "claude-bash",
            "placement": "folder", "permissionMode": "full", "consigne": "Go"});
        let with = with.as_object().unwrap().clone();
        task.as_object_mut().unwrap().extend(with);
        self.call("harness_start", task);
    }

    /// The next turn of `t`, to its end.
    fn go_on(&mut self, text: &str) {
        self.told.lock().unwrap().clear();
        let task = json!({"taskId": "t", "permissionMode": "full", "consigne": text});
        self.call("harness_send", task);
        let error = self.idle();
        assert!(error.is_null(), "{error}");
    }

    /// The turn's end: its error, if any.
    fn idle(&self) -> Value {
        self.wait("end of the turn", |lines| {
            let idle = |line: &&Value| line["event"]["state"] == "idle";
            lines
                .iter()
                .find(idle)
                .map(|line| line["event"]["error"].clone())
        })
    }

    /// The blocks the thread was told live, with the role of their entry.
    fn blocks(&self) -> Vec<(String, Value)> {
        let lines = self.told.lock().unwrap();
        let entries = lines
            .iter()
            .filter_map(|line| line["event"]["entries"].as_array());
        let block = |entry: &Value| {
            let role = entry["role"].as_str().unwrap().to_owned();
            (role, entry["content"][0].clone())
        };
        entries.flatten().map(block).collect()
    }

    /// Waits for `count` blocks of the thread that `is` tells.
    fn told(&self, what: &str, count: usize, is: impl Fn(&Value) -> bool) {
        let until = Instant::now() + Duration::from_secs(30);
        while self.blocks().iter().filter(|(_, block)| is(block)).count() < count {
            assert!(Instant::now() < until, "no {what}: {:#?}", self.blocks());
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    fn steer(&mut self, turn: u32, text: &str) -> Value {
        let call = json!({"taskId": "t", "expectedTurn": turn, "text": text});
        self.call("harness_steer", call)["status"].clone()
    }

    fn stop_agent(&mut self, turn: u32, agent: &str) -> Value {
        let call = json!({"taskId": "t", "expectedTurn": turn, "agentId": agent});
        self.call("harness_interrupt_agent", call)
    }

    /// The kinds of the session's journal, oldest first, without those of its usage.
    fn journal(&mut self) -> Vec<String> {
        let events = self.call("harness_journal", json!({"taskId": "t"}));
        let kinds = events.as_array().unwrap().iter().rev();
        let kinds = kinds.map(|event| event["kind"].as_str().unwrap().to_owned());
        kinds
            .filter(|kind| kind.starts_with("turn.") || kind.starts_with("agent."))
            .collect()
    }

    /// The texts of the thread, as `role: text`.
    fn texts(&mut self) -> Vec<String> {
        let entries = self.call("harness_transcript", json!({"taskId": "t"}));
        let texts = entries.as_array().unwrap().iter().filter_map(|entry| {
            let block = &entry["content"][0];
            let text = block["text"]
                .as_str()
                .filter(|_| block["type"] == "text" || block["type"] == "notice")?;
            Some(format!("{}: {text}", entry["role"].as_str().unwrap()))
        });
        texts.collect()
    }
}

fn is_call(name: &str) -> impl Fn(&Value) -> bool {
    move |block| block["type"] == "tool_use" && block["name"] == name
}

/// A message goes to the running Codex turn while its command works: once, no other turn starts,
/// and the thread and the journal tell it as the Kernel's do.
#[test]
fn a_message_guides_the_running_codex_turn_once_and_starts_no_other() {
    let codex =
        json!([{"bash": "sleep 2; echo first"}, {"await_steer": 1}, {"answer": "Focused."}]);
    let trial = Trial::new("codex", json!({}), codex);
    let mut rpc = trial.daemon();
    let status = rpc.call("harness_status", Value::Null);
    assert_eq!(status["steerProtocol"], 1);
    assert_eq!(status["steeringEngines"], json!(["claude-bash", "codex"]));
    rpc.start(&trial, "codex");
    rpc.told("command", 1, is_call("bash"));
    assert_eq!(rpc.steer(2, "Another turn's"), "unavailable");
    let asked = Instant::now();
    assert_eq!(rpc.steer(1, "Focus on the tests"), "steered");
    assert!(
        asked.elapsed() < Duration::from_millis(1500),
        "it waited for the command"
    );
    assert!(rpc.idle().is_null());
    assert_eq!(rpc.steer(1, "Too late"), "unavailable");
    let got: Vec<_> = trial
        .log("codex.log")
        .into_iter()
        .filter(|line| line["steer"].is_object())
        .collect();
    assert_eq!(got.len(), 1, "{got:?}");
    assert_eq!(got[0]["steer"]["expectedTurnId"], "turn_fake");
    assert_eq!(
        got[0]["steer"]["input"],
        json!([{"type": "text", "text": "Focus on the tests"}])
    );
    assert_eq!(
        rpc.texts(),
        [
            "user: Go",
            "user: Focus on the tests",
            "assistant: Focused."
        ]
    );
    assert_eq!(
        rpc.journal(),
        [
            "turn.started",
            "turn.steer_requested",
            "turn.steered",
            "turn.steer_confirmed",
            "turn.finished"
        ]
    );
}

/// A program that prepares the engine and never ends keeps nobody waiting for the Stop: it is
/// ended with the turn, which was interrupted, not broken. The session goes on.
#[test]
fn a_stop_ends_an_engine_that_never_finishes_its_set_up() {
    let trial = Trial::new("set-up", json!({}), json!([{"answer": "Now."}]));
    fs::write(trial.bin().join("setup-hangs"), "").unwrap();
    let mut rpc = trial.daemon();
    rpc.start(&trial, "codex");
    let pid = trial.bin().join("setup-pid");
    let until = Instant::now() + Duration::from_secs(20);
    while !fs::read_to_string(&pid).is_ok_and(|pid| !pid.is_empty()) {
        assert!(Instant::now() < until, "Codex was not prepared");
        std::thread::sleep(Duration::from_millis(20));
    }
    let asked = Instant::now();
    rpc.call("harness_stop", json!({"taskId": "t"}));
    let took = asked.elapsed();
    assert!(took < Duration::from_secs(8), "{took:?}");
    assert!(rpc.idle().is_null());
    assert_eq!(rpc.texts(), ["user: Go", "system: Bash turn interrupted."]);
    assert_eq!(rpc.journal(), ["turn.started", "turn.interrupted"]);
    let pid = fs::read_to_string(&pid).unwrap();
    let alive = || {
        let mut kill = Command::new("kill");
        let kill = kill.args(["-0", &pid]).stderr(Stdio::null());
        kill.status().unwrap().success()
    };
    while alive() {
        assert!(Instant::now() < until, "what prepared Codex still runs");
        std::thread::sleep(Duration::from_millis(20));
    }
    fs::remove_file(trial.bin().join("setup-hangs")).unwrap();
    rpc.go_on("Again");
    assert_eq!(rpc.texts().last().unwrap(), "assistant: Now.");
}

/// What Codex refuses is said refused: the client keeps it for the next turn, and this one goes on.
#[test]
fn a_message_codex_refuses_stays_the_client_s_and_the_turn_goes_on() {
    for (code, status) in [(-32600, "rejected"), (-32601, "unsupported")] {
        let trial = Trial::new(
            "codex-refuses",
            json!({}),
            json!([{"bash": "sleep 1"}, {"answer": "Alone."}]),
        );
        let options = json!({"steer_error": {"code": code, "message": "no"}});
        fs::write(trial.bin().join("options.json"), options.to_string()).unwrap();
        let mut rpc = trial.daemon();
        rpc.start(&trial, "codex");
        rpc.told("command", 1, is_call("bash"));
        assert_eq!(rpc.steer(1, "Focus"), status);
        assert!(rpc.idle().is_null());
        assert_eq!(rpc.texts(), ["user: Go", "assistant: Alone."]);
        assert_eq!(
            rpc.journal(),
            [
                "turn.started",
                "turn.steer_requested",
                "turn.steer_refused",
                "turn.finished"
            ]
        );
    }
}

/// Claude Code reads the message between two requests, or answers it in a turn of its own right
/// after: for the client it is one turn either way, which got it once.
#[test]
fn a_message_guides_the_running_claude_code_turn_however_it_takes_it() {
    for mode in ["fold", "queue", "race"] {
        let claude = json!({"steer": mode,
            "steps": [{"command": "sleep 1; echo first"}, {"wait_steer": true}, {"text": "The first answer."}],
            "steps_steer": [{"command": "echo second"}, {"text": "Focused."}]});
        let trial = Trial::new(&format!("claude-{mode}"), claude, json!([]));
        let mut rpc = trial.daemon();
        rpc.start(&trial, "claude-bash");
        rpc.told("command", 1, is_call("bash"));
        assert_eq!(rpc.steer(1, "Focus on /the tests"), "steered", "{mode}");
        assert!(rpc.idle().is_null(), "{mode}");
        assert_eq!(rpc.steer(1, "Too late"), "unavailable");
        let log = trial.log("log.jsonl");
        let sent: Vec<_> = log
            .iter()
            .map(|line| &line["received"])
            .filter(|line| line["type"] == "user" && line["priority"] == "next")
            .collect();
        assert_eq!(sent.len(), 1, "{mode}: {sent:?}");
        assert_eq!(
            sent[0]["message"]["content"][0]["text"],
            "Focus on /the tests"
        );
        // As written: no command of Claude Code's is looked for in it.
        assert_eq!(sent[0]["client_composed"], true);
        assert!(sent[0]["uuid"].is_string());
        let mut texts = vec![
            "user: Go",
            "user: Focus on /the tests",
            "assistant: The first answer.",
        ];
        if mode != "fold" {
            texts.push("assistant: Focused.");
        }
        assert_eq!(rpc.texts(), texts, "{mode}");
        assert_eq!(
            rpc.journal(),
            [
                "turn.started",
                "turn.steer_requested",
                "turn.steered",
                "turn.steer_confirmed",
                "turn.finished"
            ],
            "{mode}"
        );
        // One process, one turn: the next message is turn 2.
        assert_eq!(
            fs::read_to_string(trial.bin().join("processes")).unwrap(),
            "1"
        );
    }
}

/// An older Claude Code names no message in its results, or ends without a word on it: the turn
/// ends on its answer, and the thread says that nothing confirms the message.
#[test]
fn a_message_that_claude_code_never_confirms_is_said_so_and_never_sent_again() {
    // An old engine returns a complete result. A lost follow-up times out after
    // the first answer, without the terminal evidence needed to prove completion.
    for (mode, end) in [("old", "turn.finished"), ("lost", "turn.interrupted")] {
        let claude = json!({"steer": mode, "steps": [{"command": "sleep 1"}, {"wait_steer": true}, {"text": "Done."}]});
        let trial = Trial::new(&format!("claude-{mode}"), claude, json!([]));
        let mut rpc = trial.daemon_with(&[("ORCHARNESS_BASH_CLAUDE_STALL_S", "4")]);
        rpc.start(&trial, "claude-bash");
        rpc.told("command", 1, is_call("bash"));
        assert_eq!(rpc.steer(1, "Check the\nschema"), "steered", "{mode}");
        assert!(rpc.idle().is_null(), "{mode}");
        let texts = rpc.texts();
        let notice =
            "system: Delivery unconfirmed for follow-up “Check the schema”. It will not be resent.";
        assert!(texts.contains(&notice.to_owned()), "{mode}: {texts:?}");
        assert_eq!(
            texts
                .iter()
                .filter(|text| *text == "assistant: Done.")
                .count(),
            1,
            "{texts:?}"
        );
        assert_eq!(
            rpc.journal(),
            [
                "turn.started",
                "turn.steer_requested",
                "turn.steered",
                "turn.steer_unconfirmed",
                end
            ],
            "{mode}"
        );
        let log = trial.log("log.jsonl");
        let sent = log
            .iter()
            .filter(|line| line["received"]["priority"] == "next");
        assert_eq!(sent.count(), 1, "{mode}");
    }
}

/// The Stop after a message: Claude Code is asked to drop what it has not read, and no answer to
/// it comes after the Stop.
#[test]
fn a_stop_takes_the_waiting_message_with_it() {
    let claude = json!({"steer": "queue", "steps": [{"command": "sleep 20"}, {"wait_interrupt": true}, {"text": "never"}],
        "steps_steer": [{"text": "never either"}]});
    let trial = Trial::new("steer-stop", claude, json!([]));
    let mut rpc = trial.daemon();
    rpc.start(&trial, "claude-bash");
    rpc.told("command", 1, is_call("bash"));
    assert_eq!(rpc.steer(1, "Focus"), "steered");
    let asked = Instant::now();
    rpc.call("harness_stop", json!({"taskId": "t"}));
    assert!(
        asked.elapsed() < Duration::from_secs(10),
        "{:?}",
        asked.elapsed()
    );
    assert_eq!(rpc.steer(1, "After the Stop"), "unavailable");
    assert!(trial.log("log.jsonl").contains(&json!({"cancelled": 1})));
    let texts = rpc.texts();
    assert!(
        !texts.iter().any(|text| text.contains("never")),
        "{texts:?}"
    );
    assert_eq!(
        rpc.journal(),
        [
            "turn.started",
            "turn.steer_requested",
            "turn.steered",
            "turn.steer_unconfirmed",
            "turn.interrupted"
        ]
    );
}

/// Grok answers one request a process: it is not announced, and a call for it is refused.
#[test]
fn an_engine_that_takes_no_message_is_not_announced_and_refuses_one() {
    let trial = Trial::new("grok", json!({}), json!([]));
    let mut rpc = trial.daemon();
    rpc.start(&trial, "grok");
    assert_eq!(rpc.steer(1, "Focus"), "unsupported");
    rpc.idle();
    assert_eq!(rpc.steer(1, "Focus"), "unsupported");
    for text in ["", " \n", "a\0b", &"x".repeat(16 * 1024 + 1)] {
        let call = json!({"taskId": "t", "expectedTurn": 1, "text": text});
        assert!(rpc.reply("harness_steer", call)["error"].is_string());
    }
    let call = json!({"taskId": "nobody", "expectedTurn": 1, "text": "Focus"});
    assert_eq!(
        rpc.reply("harness_steer", call)["error"],
        "Unknown Bash session"
    );
}

/// Three sub-agents work, the user stops the second: its command ends, the thread says it was
/// stopped, and the two others and the main agent go on to their end.
#[test]
fn one_sub_agent_of_three_stops_alone() {
    let agent = |title: &str| json!({"engine": "codex", "title": title, "prompt": "Count"});
    let agents = json!({"agents": [agent("one"), agent("two"), agent("three")]});
    let claude = json!({"steps": [{"call": "delegate", "input": agents}, {"command": "echo on"}, {"text": "All in."}]});
    // Each writes in a file of its own until its end.
    let beat = "f=$(mktemp beat-XXXXXX); for i in $(seq 60); do echo . >> $f; sleep 0.1; done; echo end >> $f";
    let codex = json!([{"bash": beat}, {"answer": "Counted."}]);
    let trial = Trial::new("three", claude, codex);
    let mut rpc = trial.daemon();
    assert_eq!(
        rpc.call("harness_status", Value::Null)["agentInterruptProtocol"],
        1
    );
    rpc.start(&trial, "claude-bash");
    rpc.told("sub-agents at work", 3, |block| block["step"] == "cell");
    let beats = || {
        let files = fs::read_dir(trial.project()).unwrap().flatten();
        let mut texts: Vec<_> = files
            .map(|file| (file.path(), fs::read_to_string(file.path()).unwrap()))
            .collect();
        texts.sort();
        texts
    };
    let until = Instant::now() + Duration::from_secs(20);
    while beats().len() < 3 {
        assert!(Instant::now() < until, "the commands did not start");
        std::thread::sleep(Duration::from_millis(20));
    }
    // Another turn's, and one that does not exist: nothing stops.
    for (turn, id) in [
        (2, "agents-2-1-2"),
        (1, "agents-2-1-2"),
        (1, "agents-1-1-9"),
        (1, "two"),
    ] {
        let refused = rpc.stop_agent(turn, id);
        assert_eq!(refused["status"], "not_running", "{id}: {refused}");
        assert!(refused["reason"].is_string(), "{refused}");
    }
    assert_eq!(
        rpc.stop_agent(1, "agents-1-1-2"),
        json!({"status": "interrupted", "reason": null})
    );
    rpc.told("end of the second", 1, |block| block["step"] == "finished");
    let stopped = beats();
    std::thread::sleep(Duration::from_millis(400));
    let still: Vec<_> = beats()
        .into_iter()
        .zip(&stopped)
        .filter(|(now, then)| now == *then)
        .collect();
    assert_eq!(still.len(), 1, "its command goes on, or the others stopped");
    // It has already ended: refused, and the others go on.
    assert_eq!(rpc.stop_agent(1, "agents-1-1-2")["status"], "not_running");
    assert!(rpc.idle().is_null());
    assert_eq!(
        beats()
            .iter()
            .filter(|(_, text)| text.ends_with("end\n"))
            .count(),
        2
    );
    let ends: Vec<_> = rpc
        .blocks()
        .into_iter()
        .map(|(_, block)| block)
        .filter(|block| block["step"] == "finished")
        .collect();
    let end = |n: u32| {
        ends.iter()
            .find(|block| block["agentId"] == format!("agents-1-1-{n}"))
            .unwrap()
    };
    for n in [1, 3] {
        assert_eq!(
            (&end(n)["ok"], &end(n)["text"]),
            (&json!(true), &json!("Counted."))
        );
    }
    assert_eq!(end(2)["ok"], false);
    // The Kernel's words, by which the clients tell a sub-agent stopped from one that failed.
    let text = end(2)["text"].as_str().unwrap();
    assert!(text.starts_with("[Stopped before its report (interrupted by the user): its engine and its cell were stopped;"), "{text}");
    assert_eq!(rpc.texts().last().unwrap(), "assistant: All in.");
    assert_eq!(
        rpc.journal(),
        ["turn.started", "agent.interrupt_requested", "turn.finished"]
    );
    // The main agent reads which one was stopped, and the reports of the others.
    let log = trial.log("log.jsonl");
    let report = log
        .iter()
        .find(|line| line["tool_answer"].is_object())
        .unwrap()
        .to_string();
    assert!(
        report.contains("## 2. two (Codex, gpt-fake): no report")
            && report.matches("Counted.").count() == 2,
        "{report}"
    );
    assert_eq!(
        rpc.stop_agent(1, "agents-1-1-1")["status"],
        "not_running",
        "the turn is over"
    );
    let bad = rpc.reply(
        "harness_interrupt_agent",
        json!({"taskId": "t", "expectedTurn": 0, "agentId": "x"}),
    );
    assert!(bad["error"].is_string());
}

/// A sub-agent of Claude Code's own is its engine's to stop: said, and nothing stops.
#[test]
fn a_sub_agent_that_its_engine_runs_is_not_stopped_alone() {
    let claude = json!({"steps": [{"child": "sleep 2; touch child-done"}, {"command": "sleep 3"}, {"text": "Done."}]});
    let trial = Trial::new("native", claude, json!([]));
    let mut rpc = trial.daemon();
    rpc.start(&trial, "claude-bash");
    rpc.told("sub-agent at work", 1, |block| block["step"] == "cell");
    let refused = rpc.stop_agent(1, "agents-1-1-1");
    assert_eq!(refused["status"], "unsupported", "{refused}");
    assert!(
        refused["reason"].as_str().unwrap().contains("`delegate`"),
        "{refused}"
    );
    assert!(rpc.idle().is_null());
    assert!(trial.project().join("child-done").exists());
    assert_eq!(rpc.journal(), ["turn.started", "turn.finished"]);
}

/// Git in `folder`, with no settings of the user's.
fn git(folder: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .args(["-c", "user.name=t", "-c", "user.email=t@example.invalid"])
        .current_dir(folder)
        .args(args)
        .output()
        .unwrap();
    assert!(out.status.success(), "{args:?}: {out:?}");
    String::from_utf8(out.stdout).unwrap()
}

/// Every file of `folder` but Git's own, with its text.
fn files(folder: &Path) -> Vec<(String, String)> {
    let mut found = Vec::new();
    let mut folders = vec![folder.to_path_buf()];
    while let Some(dir) = folders.pop() {
        for entry in fs::read_dir(dir).unwrap().flatten() {
            let path = entry.path();
            if entry.file_name() == ".git" {
                continue;
            }
            if path.is_dir() {
                folders.push(path);
                continue;
            }
            let name = path.strip_prefix(folder).unwrap().display().to_string();
            found.push((name, fs::read_to_string(path).unwrap()));
        }
    }
    found.sort();
    found
}

/// `count` sub-agents on Codex, each in its own copy.
fn apart(count: usize) -> Value {
    let agent = |n: usize| json!({"engine": "codex", "title": format!("part {n}"), "prompt": "Write", "worktree": true});
    json!({"agents": (1..=count).map(agent).collect::<Vec<_>>()})
}

impl Trial {
    /// A repository with a commit, and work that no commit holds: `a.txt` changed, `new.txt`
    /// added, the user's keys in `.env`.
    fn repository(&self) {
        let project = self.project();
        git(&project, &["init", "-q"]);
        for name in ["a.txt", "b.txt", "gone.txt"] {
            fs::write(project.join(name), format!("{name}\n1\n2\n3\n4\n5\n")).unwrap();
        }
        fs::write(project.join(".gitignore"), "ignored\n").unwrap();
        // Committed by mistake, the user's all the same.
        fs::create_dir(project.join("conf")).unwrap();
        fs::write(project.join("conf/.env"), "KEY=committed\n").unwrap();
        git(&project, &["add", "."]);
        git(&project, &["commit", "-qm", "Initial"]);
        fs::write(project.join("a.txt"), "a.txt\n1\n2\n3\n4\nmine\n").unwrap();
        fs::write(project.join("new.txt"), "new\n").unwrap();
        fs::write(project.join(".env"), "KEY=the-user-s\n").unwrap();
        fs::write(project.join("ignored"), "built\n").unwrap();
    }

    /// The copies beside the project, in the order they were made.
    fn copies(&self) -> Vec<PathBuf> {
        let dir = self.0.join("project.worktrees");
        let entries = fs::read_dir(dir).into_iter().flatten().flatten();
        let mut copies: Vec<_> = entries.map(|entry| entry.path()).collect();
        copies.sort();
        copies
    }

    /// The text of each answer that Claude Code got from our tools.
    fn answers(&self) -> Vec<String> {
        let log = self.log("log.jsonl");
        let answers = log.iter().filter(|line| line["tool_answer"].is_object());
        let text = |line: &Value| line["tool_answer"]["result"]["content"][0]["text"].clone();
        answers
            .map(|line| text(line).as_str().unwrap().to_owned())
            .collect()
    }
}

/// Two sub-agents write each in its copy, which starts from the folder as it is. Neither the
/// project nor its index changes until the main agent applies their patches; the session deleted,
/// so are the copies.
#[test]
fn each_sub_agent_writes_in_its_own_copy_until_the_main_agent_integrates() {
    let trial = Trial::new("apart", json!({}), json!([]));
    trial.repository();
    let project = trial.project();
    let outside = [project.join("hack.txt"), trial.0.join("hack.txt")];
    let write = format!(
        "tail -1 a.txt; cat new.txt; ls -a; cat conf/.env; echo x >> conf/.env; for f in {} {} ../bash-x/hack.txt; do echo x > $f; done; echo x >> .git; \
         cat {} && echo READ-THE-KEYS; \
         case $PWD in *-1) sed -i.bak s/^1$/one/ a.txt; rm a.txt.bak gone.txt;; \
         *) mkdir -p deep; printf 'b\\0in' > 'deep/two words.bin'; echo two >> b.txt; echo PORT=1 > .env;; esac; true",
        outside[0].display(),
        outside[1].display(),
        project.join(".env").display(),
    );
    let codex = json!([{"bash": write}, {"answer": "Written."}]);
    fs::write(trial.bin().join("scenario.json"), codex.to_string()).unwrap();
    let claude = json!({"steps": [{"call": "delegate", "input": apart(2)},
        {"command": "cat a.txt b.txt; ls"},
        {"command": "{apply:1} && {apply:2}"}, {"text": "Integrated."}]});
    fs::write(trial.bin().join("script.json"), claude.to_string()).unwrap();
    let (before, status) = (files(&project), git(&project, &["status", "--porcelain"]));
    let head = git(&project, &["rev-parse", "HEAD"]);
    let index = fs::read(project.join(".git/index")).unwrap();

    let mut rpc = trial.daemon();
    rpc.open(&trial, json!({}));
    rpc.told("the two ends", 2, |block| block["step"] == "finished");
    assert!(rpc.idle().is_null());
    let answers = trial.answers();
    let report = &answers[0];
    let copies = trial.copies();
    assert_eq!(copies.len(), 2, "{copies:?}");
    for part in [
        "Written.",
        "Changed there: M a.txt, D gone.txt",
        "Changed there: M b.txt, A deep/two words.bin",
        "Left in the copy, private files, files that Git ignores or repositories of their own: .env",
        copies[0].to_str().unwrap(),
        copies[1].to_str().unwrap(),
    ] {
        assert!(report.contains(part), "{part}: {report}");
    }
    assert!(!report.contains("Changed in several copies"), "{report}");
    // Each started from the folder's own state, less what is private or ignored.
    let log = trial.log("codex.log");
    let ran: Vec<String> = log
        .iter()
        .filter(|line| line["tool_result"].is_object())
        .map(|line| line["tool_result"].to_string())
        .collect();
    assert_eq!(ran.len(), 2);
    for text in &ran {
        assert!(text.contains("mine\\nnew\\n"), "{text}");
        assert!(
            !text.contains("committed")
                && !text.contains("READ-THE-KEYS")
                && !text.contains("the-user-s"),
            "{text}"
        );
        assert!(!text.contains("ignored\\n"), "{text}");
    }
    assert!(
        outside.iter().all(|path| !path.exists()),
        "written outside a copy"
    );
    // Before the integration, the main agent sees its folder as it was.
    let seen = |text: &str| {
        text.contains("a.txt\n1\n2") && !text.contains("two") && text.contains("gone.txt")
    };
    assert!(seen(&answers[1]), "{}", answers[1]);
    assert!(answers[2].contains("[exit code: 0]"), "{}", answers[2]);
    let mut expected = before.clone();
    expected.retain(|(name, _)| name != "gone.txt");
    for (name, text) in &mut expected {
        match name.as_str() {
            "a.txt" => *text = "a.txt\none\n2\n3\n4\nmine\n".into(),
            "b.txt" => text.push_str("two\n"),
            _ => {}
        }
    }
    expected.push(("deep/two words.bin".into(), "b\0in".into()));
    expected.sort();
    assert_eq!(files(&project), expected);
    // The repository of the user has neither commit, branch nor staged file of ours.
    assert_eq!(git(&project, &["rev-parse", "HEAD"]), head);
    assert_eq!(git(&project, &["for-each-ref"]).lines().count(), 1);
    assert_eq!(fs::read(project.join(".git/index")).unwrap(), index);
    assert_ne!(git(&project, &["status", "--porcelain"]), status);

    // Deleted, the session takes away the copy whose work the folder holds. The other one has a
    // file that no patch carried: it stays.
    rpc.call("harness_delete", json!({"taskId": "t"}));
    assert_eq!(trial.copies(), copies[1..]);
    assert_eq!(git(&project, &["worktree", "list"]).lines().count(), 2);
    assert_eq!(files(&project), expected);
}

/// One that works in its own copy proposes no note, as it writes in no additional folder: its lead
/// does, for the session. The client plays the Kernel that keeps the notes.
#[test]
fn a_sub_agent_cannot_propose() {
    let trial = Trial::new("notes", json!({}), json!([]));
    trial.repository();
    let propose = "remember 'from the copy'; echo s=$?";
    let codex = json!([{"bash": propose}, {"answer": "Said."}]);
    fs::write(trial.bin().join("scenario.json"), codex.to_string()).unwrap();
    let claude = json!({"steps": [{"call": "delegate", "input": apart(1)},
        {"command": "remember 'from the lead'; echo s=$?"}, {"text": "Done."}]});
    fs::write(trial.bin().join("script.json"), claude.to_string()).unwrap();
    let mut rpc = trial.daemon();
    rpc.call("harness_mcp_serve", Value::Null);
    rpc.open(&trial, json!({}));
    let (mut answered, mut proposed) = (0, Vec::new());
    let over = |lines: &[Value]| {
        let states = lines.iter().map(|line| &line["event"]["state"]);
        states.filter(|state| *state == "idle").count() > 0
    };
    let until = Instant::now() + Duration::from_secs(60);
    loop {
        let lines = rpc.told.lock().unwrap().clone();
        for line in &lines[answered..] {
            let event = &line["event"];
            if event["type"] != "mcpRequest" {
                continue;
            }
            let request = &event["request"];
            let result = match request["op"].as_str().unwrap() {
                "memory" => json!({"enabled": true, "block": null, "notes": []}),
                "memoryPropose" => {
                    proposed.push(request["text"].clone());
                    json!({"id": "m0000000b", "version": 1, "state": "proposed", "new": true})
                }
                _ => json!({"servers": []}),
            };
            rpc.call(
                "harness_mcp_reply",
                json!({"id": event["id"], "result": result}),
            );
        }
        answered = lines.len();
        if over(&lines) {
            break;
        }
        assert!(Instant::now() < until, "the turn did not end");
        std::thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(proposed, ["from the lead"]);
    let log = trial.log("codex.log");
    let told = log.iter().find(|line| line["tool_result"].is_object());
    let told = told.unwrap()["tool_result"].to_string();
    assert!(
        told.contains("proposes no note") && told.contains("s=1"),
        "{told}"
    );
}

/// Two copies that contradict each other: the second patch names the file and writes nothing, not
/// even the file it only adds. Its copy stays when the session goes, for its work is nowhere else.
#[test]
fn a_patch_in_conflict_names_its_files_and_writes_nothing() {
    let write =
        "n=${PWD##*-}; sed -i.bak s/^1$/from-$n/ b.txt; rm b.txt.bak; echo $n > only-$n.txt";
    let claude = json!({"steps": [{"call": "delegate", "input": apart(2)},
        {"command": "{apply:1}"}, {"command": "{apply:2}"}, {"text": "One left."}]});
    let trial = Trial::new(
        "conflict",
        claude,
        json!([{"bash": write}, {"answer": "Done."}]),
    );
    trial.repository();
    let project = trial.project();
    let mut rpc = trial.daemon();
    rpc.open(&trial, json!({}));
    assert!(rpc.idle().is_null());
    let answers = trial.answers();
    assert!(answers[0].contains("[Changed in several copies, so one patch may refuse to apply after another: b.txt (1, 2)]"), "{}", answers[0]);
    assert!(answers[1].contains("[exit code: 0]"), "{}", answers[1]);
    assert!(
        answers[2].contains("b.txt: patch does not apply") && answers[2].contains("[exit code: 1]"),
        "{}",
        answers[2]
    );
    assert_eq!(
        fs::read_to_string(project.join("b.txt")).unwrap(),
        "b.txt\nfrom-1\n2\n3\n4\n5\n"
    );
    assert!(project.join("only-1.txt").exists() && !project.join("only-2.txt").exists());
    let copies = trial.copies();
    rpc.call("harness_delete", json!({"taskId": "t"}));
    assert_eq!(trial.copies(), copies[1..]);
    assert_eq!(
        fs::read_to_string(copies[1].join("only-2.txt")).unwrap(),
        "2\n"
    );
}

/// A copy for a sub-agent on the session's own engine comes from `delegate`, as for any other:
/// Claude Code's own `Agent` would make it in the project, on a branch of the user's repository.
/// Its sub-agents without a copy are its own still, and its question about them is answered even
/// while a command runs.
#[test]
fn the_session_s_engine_writes_in_a_copy_of_ours_and_never_in_the_project() {
    let own = |worktree: bool| {
        json!({"agents": [{"engine": "claude", "title": "Mine", "prompt": "Write",
            "worktree": worktree}]})
    };
    let claude = json!({"steps": [
        {"agent": {"prompt": "Write", "isolation": "worktree"}},
        {"agent": {"prompt": "Write", "isolation": "remote"}},
        {"command": "sleep 3", "agent_meanwhile": {"prompt": "Look"}},
        {"call": "delegate", "input": own(false)},
        {"call": "delegate", "input": own(true)},
        {"text": "Mine has it."}],
        "steps_next": [{"command": "echo own >> b.txt"}, {"text": "Written apart."}]});
    let trial = Trial::new("own-engine", claude, json!([{"answer": "Hello."}]));
    trial.repository();
    let project = trial.project();
    let before = files(&project);
    let mut rpc = trial.daemon();
    rpc.open(&trial, json!({}));
    let error = rpc.idle();
    assert!(error.is_null(), "{error}");
    let log = trial.log("log.jsonl");
    let hooks: Vec<_> = log
        .iter()
        .filter(|line| line["hook_answer"].is_object())
        .collect();
    let decided = |n: usize| hooks[n]["hook_answer"]["hookSpecificOutput"].clone();
    for (n, told) in [(0, "`delegate`"), (1, "`isolation`")] {
        assert_eq!(decided(n)["permissionDecision"], "deny", "{hooks:?}");
        let why = decided(n)["permissionDecisionReason"].to_string();
        assert!(why.contains(told), "{why}");
    }
    let ran: Vec<_> = log
        .iter()
        .filter(|line| line["agent_ran"].is_object())
        .collect();
    assert_eq!(
        (ran.len(), &ran[0]["agent_ran"]["prompt"]),
        (1, &json!("Look"))
    );
    let at = |key: &str| log.iter().rposition(|line| !line[key].is_null()).unwrap();
    let slept = log
        .iter()
        .position(|line| line["tool_answer"].is_object())
        .unwrap();
    assert!(at("agent_ran") < slept, "it waited for the command");
    let answers = trial.answers();
    assert!(
        answers[1].contains("`worktree: true`") && answers[1].contains("your own sub-agents"),
        "{}",
        answers[1]
    );
    assert!(
        answers[3].contains("Written apart.") && answers[3].contains("git apply"),
        "{}",
        answers[3]
    );
    // One copy, beside the project, which has neither a file, a branch nor a worktree of its own.
    let copies = trial.copies();
    assert_eq!(copies.len(), 1);
    assert!(
        fs::read_to_string(copies[0].join("b.txt"))
            .unwrap()
            .ends_with("own\n")
    );
    assert_eq!(files(&project), before);
    assert_eq!(git(&project, &["for-each-ref"]).lines().count(), 1);
    // Codex has no copies of its own to refuse: `delegate` gives them too.
    let task = json!({"taskId": "x", "repo": project, "engine": "codex", "placement": "folder",
        "permissionMode": "full", "consigne": "Go"});
    rpc.told.lock().unwrap().clear();
    rpc.call("harness_start", task);
    assert!(rpc.idle().is_null());
    let offered = trial
        .log("codex.log")
        .into_iter()
        .find(|line| !line["engines"].is_null());
    let offered = offered.unwrap()["engines"].to_string();
    assert!(
        offered.contains("codex") && offered.contains("claude"),
        "{offered}"
    );
}

/// What a deleted session leaves is said, found again by the next daemon, and removed when the
/// user says so, then or with the session.
#[test]
fn the_copies_a_deleted_session_leaves_are_told_and_can_be_removed_later() {
    let write = "n=${PWD##*-}; echo from-$n > b.txt; echo $n > only-$n.txt";
    let claude = json!({"steps": [{"call": "delegate", "input": apart(2)},
        {"command": "{apply:1}"}, {"text": "One left."}]});
    let codex = json!([{"bash": write}, {"answer": "Done."}]);
    for with_session in [false, true] {
        let trial = Trial::new("kept", claude.clone(), codex.clone());
        trial.repository();
        let mut rpc = trial.daemon();
        let status = rpc.call("harness_status", Value::Null);
        assert_eq!(status["keptCopiesProtocol"], 1);
        rpc.open(&trial, json!({"placement": "worktree"}));
        assert!(rpc.idle().is_null());
        let folder = rpc.call("harness_session_folder", json!({"taskId": "t"}));
        let folder = PathBuf::from(folder.as_str().unwrap());
        let copies = trial.copies();
        assert_eq!(copies.len(), 3);
        let left = copies
            .iter()
            .find(|copy| copy.to_str().unwrap().ends_with("-2"));
        let left = left.unwrap().clone();
        let mut ask = json!({"taskId": "t", "discardCopies": with_session});
        let answer = rpc.call("harness_delete", ask.clone());
        let told = answer["keptCopies"]
            .as_array()
            .unwrap_or_else(|| panic!("{answer}"))
            .clone();
        // The session's own worktree holds the user's work: it has an option of its own.
        let own = told.iter().find(|copy| copy["kind"] == "session").unwrap();
        assert_eq!(own["path"], json!(folder));
        assert!(
            own["reason"].as_str().unwrap().contains("uncommitted"),
            "{own}"
        );
        assert!(folder.join("only-1.txt").exists());
        if with_session {
            assert_eq!(told.len(), 1, "{answer}");
            assert_eq!(trial.copies(), std::slice::from_ref(&folder));
        } else {
            assert_eq!(told.len(), 2, "{answer}");
            let agent = told.iter().find(|copy| copy["kind"] == "agent").unwrap();
            assert_eq!(agent["path"], json!(left));
            let why = agent["reason"].as_str().unwrap();
            assert!(why.contains("b.txt") && why.contains("only-2.txt"), "{why}");
        }
        // The one of the contract's answer for a variant.
        assert_eq!(answer["keptCopy"]["path"], told[0]["path"]);
        drop(rpc);
        let mut rpc = trial.daemon();
        assert_eq!(rpc.call("subscribe", Value::Null)["tasks"], json!([]));
        let listed = rpc.call("harness_kept_copies", Value::Null);
        let listed = listed.as_array().unwrap();
        assert_eq!(listed.len(), told.len(), "{listed:?}");
        for copy in listed {
            assert_eq!(copy["taskId"], "t");
            assert_eq!(copy["project"], json!(trial.project()));
            assert!(
                told.iter()
                    .any(|told| told["path"] == copy["path"] && told["reason"] == copy["reason"])
            );
        }
        // Asked again, without an option: the same answer, and nothing goes.
        ask["discardCopies"] = json!(false);
        assert_eq!(
            rpc.call("harness_delete", ask.clone())["keptCopies"],
            json!(told)
        );
        ask["discardCopies"] = json!(true);
        let rest = rpc.call("harness_delete", ask.clone());
        assert_eq!(rest["keptCopies"].as_array().unwrap().len(), 1, "{rest}");
        assert!(!left.exists() && folder.exists());
        // One that the user removed is not told any more.
        git(
            &trial.project(),
            &["worktree", "remove", "--force", folder.to_str().unwrap()],
        );
        assert_eq!(rpc.call("harness_kept_copies", Value::Null), json!([]));
        assert!(rpc.call("harness_delete", ask).is_null());
        assert_eq!(
            git(&trial.project(), &["worktree", "list"]).lines().count(),
            1
        );
    }
}

/// The session's own worktree goes with its work only when its option says so.
#[test]
fn a_session_s_unfinished_worktree_goes_when_the_user_says_so() {
    let claude = json!({"steps": [{"command": "echo mine > mine.txt"}, {"text": "Done."}]});
    let trial = Trial::new("own-worktree", claude, json!([]));
    trial.repository();
    let mut rpc = trial.daemon();
    rpc.open(&trial, json!({"placement": "worktree"}));
    assert!(rpc.idle().is_null());
    assert_eq!(trial.copies().len(), 1);
    let answer = rpc.call(
        "harness_delete",
        json!({"taskId": "t", "discardWorktree": true}),
    );
    assert!(answer.is_null(), "{answer}");
    assert_eq!(trial.copies().len(), 0);
    assert_eq!(rpc.call("harness_kept_copies", Value::Null), json!([]));
}

/// What Git ignores is in no commit either. The user's own stays with the worktree, named and never
/// read; what a package manager or a build makes again goes with it.
#[test]
fn ignored_files_only_the_worktree_has_keep_it_and_regenerable_ones_do_not() {
    let trial = Trial::new("ignored", json!({"steps": [{"text": "Done."}]}), json!([]));
    trial.repository();
    let exclude = trial.project().join(".git/info/exclude");
    fs::write(exclude, "node_modules/\n.env\n*.sqlite\n").unwrap();
    let mut rpc = trial.daemon();
    let packages = ["node_modules/x/index.js", "node_modules/x/.env"];
    let private = [".env", "data/app.sqlite"];
    let both = [private, packages].concat();
    for (task, added, named) in [
        ("env", &private[..1], ".env"),
        ("packages", &packages[..], ""),
        ("both", &both[..], ".env, data/app.sqlite"),
    ] {
        rpc.told.lock().unwrap().clear();
        rpc.open(&trial, json!({"taskId": task, "placement": "worktree"}));
        assert!(rpc.idle().is_null());
        let folder = rpc.call("harness_session_folder", json!({"taskId": task}));
        let folder = PathBuf::from(folder.as_str().unwrap());
        for name in added {
            let file = folder.join(name);
            fs::create_dir_all(file.parent().unwrap()).unwrap();
            fs::write(file, "SECRET=hunter2\n").unwrap();
        }
        let answer = rpc.call("harness_delete", json!({"taskId": task}));
        if named.is_empty() {
            assert!(answer.is_null() && !folder.exists(), "{task}: {answer}");
            continue;
        }
        let kept = &answer["keptCopies"][0];
        let reason = format!("it has files that Git ignores: {named}");
        assert_eq!(kept["reason"], json!(reason), "{task}: {answer}");
        assert_eq!(kept["code"], "files", "{task}: {answer}");
        let files: Vec<_> = named.split(", ").collect();
        assert_eq!(kept["files"], json!(files), "{task}: {answer}");
        assert!(!answer.to_string().contains("hunter2"));
        assert!(added.iter().all(|name| folder.join(name).exists()));
        // The user said yes.
        let discard = json!({"taskId": task, "discardWorktree": true});
        assert!(rpc.call("harness_delete", discard).is_null());
        assert!(!folder.exists());
    }
    assert_eq!(trial.copies().len(), 0);
}

/// Refused as a whole, before anything starts, and nothing is made: no repository, one without a
/// commit, one that the task made itself, and Plan.
#[test]
fn a_copy_that_cannot_be_is_refused_and_no_sub_agent_starts() {
    let mut calls = apart(2);
    calls["agents"][0]["worktree"] = json!(false);
    let delegate = json!({"call": "delegate", "input": calls});
    let made = "git init -q && git -c user.name=t -c user.email=t@example.invalid commit -q --allow-empty -m x";
    type Prepare = fn(&Trial);
    let cases: [(&str, &str, Option<&str>, Prepare); 4] = [
        (
            "no Git",
            "this folder is in no Git repository, and none is made",
            None,
            |_| {},
        ),
        (
            "no commit",
            "this repository has no commit yet",
            None,
            |trial| {
                git(&trial.project(), &["init", "-q"]);
            },
        ),
        (
            "made by the task",
            "this session made the repository itself",
            Some(made),
            |_| {},
        ),
        ("plan", "Plan mode writes nothing", None, Trial::repository),
    ];
    for (name, why, first, prepare) in cases {
        let mut steps = vec![];
        steps.extend(first.map(|command| json!({"command": command})));
        steps.extend([delegate.clone(), json!({"text": "Alone."})]);
        let codex = json!([{"bash": "touch started"}, {"answer": "never"}]);
        let trial = Trial::new("refused", json!({"steps": steps}), codex);
        prepare(&trial);
        let had = trial.project().join(".git").exists();
        let before = files(&trial.project());
        let mut rpc = trial.daemon();
        let mode = if name == "plan" { "plan" } else { "full" };
        rpc.open(&trial, json!({"permissionMode": mode}));
        assert!(rpc.idle().is_null(), "{name}");
        let answers = trial.answers();
        let answer = answers.last().unwrap();
        assert!(
            answer.starts_with("error: no sub-agent started, `worktree`: ") && answer.contains(why),
            "{name}: {answer}"
        );
        assert!(
            rpc.blocks()
                .iter()
                .all(|(_, block)| block["type"] != "agent"),
            "{name}"
        );
        assert_eq!(files(&trial.project()), before, "{name}");
        assert_eq!(
            trial.project().join(".git").exists(),
            had || first.is_some(),
            "{name}"
        );
        assert!(!trial.0.join("project.worktrees").exists(), "{name}");
    }
}

/// The Stop ends the commands of the sub-agents. What they had written stays in their copies, said in
/// the thread, then to the main agent at its next turn, which can take it.
#[test]
fn a_stopped_sub_agent_s_copy_is_found_again_and_can_still_be_integrated() {
    let write = "echo half > half-${PWD##*-}.txt; for i in $(seq 100); do echo . >> beat.txt; sleep 0.1; done";
    let claude = json!({"steps": [{"call": "delegate", "input": apart(2)}, {"wait_interrupt": true}, {"text": "never"}],
        "steps2": [{"command": "{apply:1}; ls"}, {"text": "Taken."}]});
    let trial = Trial::new(
        "apart-stop",
        claude,
        json!([{"bash": write}, {"answer": "never"}]),
    );
    trial.repository();
    let mut rpc = trial.daemon();
    rpc.open(&trial, json!({}));
    let written = |copies: &[PathBuf]| {
        copies.len() == 2 && copies.iter().all(|copy| copy.join("beat.txt").exists())
    };
    let until = Instant::now() + Duration::from_secs(20);
    while !written(&trial.copies()) {
        assert!(Instant::now() < until, "the sub-agents did not start");
        std::thread::sleep(Duration::from_millis(20));
    }
    rpc.call("harness_stop", json!({"taskId": "t"}));
    let copies = trial.copies();
    assert_still(&copies);
    let ends: Vec<_> = rpc
        .blocks()
        .into_iter()
        .map(|(_, block)| block)
        .filter(|block| block["step"] == "finished")
        .collect();
    assert_eq!(ends.len(), 2);
    for (end, copy) in ends.iter().zip(&copies) {
        let _ = copy;
        let text = end["text"].as_str().unwrap();
        // As the Kernel says a sub-agent stopped, by which a client tells it from a failure.
        assert!(
            text.starts_with(
                "[Stopped before its report (the turn ended): its engine and its cell were stopped;"
            ),
            "{text}"
        );
        assert!(text.contains("A beat.txt, A half-"), "{text}");
    }
    assert!(
        files(&trial.project())
            .iter()
            .all(|(name, _)| !name.starts_with("half"))
    );

    rpc.go_on("Go on");
    let prompts = || -> Vec<String> {
        let log = trial.log("log.jsonl");
        log.iter()
            .filter_map(|line| line["prompt"].as_str().map(str::to_owned))
            .collect()
    };
    let told = prompts().pop().unwrap();
    assert!(
        told.starts_with(
            "[From the harness: the last turn ended before you got the work of these sub-agents.]"
        ),
        "{told}"
    );
    assert!(
        told.ends_with("\nGo on")
            && copies
                .iter()
                .all(|copy| told.contains(copy.to_str().unwrap())),
        "{told}"
    );
    assert_eq!(
        rpc.texts()
            .iter()
            .filter(|text| text.starts_with("user: "))
            .count(),
        2,
        "the thread keeps the user's words"
    );
    assert!(trial.project().join("half-1.txt").exists());
    // Said once.
    rpc.go_on("Again");
    assert!(
        prompts().pop().unwrap().ends_with("Again")
            && !prompts().pop().unwrap().contains("From the harness")
    );
    rpc.call("harness_delete", json!({"taskId": "t"}));
    assert_eq!(trial.copies(), copies[1..], "the one not integrated stays");
}

/// The same from a folder beneath its repository, whose Git the sandbox does not see, and from a
/// session's own worktree: the copy has the session's folder alone to write in, and lies beside the
/// other worktrees.
#[test]
fn a_copy_follows_the_session_s_folder_beneath_a_repository_or_in_a_worktree() {
    let write = "basename $PWD; echo by-copy >> a.txt; echo x > ../out.txt; true";
    let claude = json!({"steps": [{"call": "delegate", "input": apart(1)},
        {"command": "{apply:1}; cat a.txt"}, {"text": "Done."}]});
    for place in ["beneath", "worktree"] {
        let codex = json!([{"bash": write}, {"answer": "Written."}]);
        let trial = Trial::new(place, claude.clone(), codex);
        trial.repository();
        let project = trial.project();
        let sub = project.join("packages/app");
        fs::create_dir_all(&sub).unwrap();
        fs::write(sub.join("a.txt"), "beneath\n").unwrap();
        let mut rpc = trial.daemon();
        rpc.open(
            &trial,
            match place {
                "beneath" => json!({"repo": sub}),
                _ => json!({"placement": place}),
            },
        );
        assert!(rpc.idle().is_null(), "{place}");
        let answers = trial.answers();
        assert!(
            answers[0].contains("Changed there: M a.txt\n"),
            "{place}: {}",
            answers[0]
        );
        assert!(
            answers[1].contains("by-copy\n") && answers[1].contains("[exit code: 0]"),
            "{place}: {}",
            answers[1]
        );
        let folder = rpc.call("harness_session_folder", json!({"taskId": "t"}));
        let folder = PathBuf::from(folder.as_str().unwrap());
        let (dir, copies) = (trial.0.join("project.worktrees"), trial.copies());
        let copy = copies
            .iter()
            .find(|copy| copy.to_str().unwrap().ends_with("-1"))
            .unwrap();
        match place {
            "beneath" => {
                assert_eq!(
                    fs::read_to_string(sub.join("a.txt")).unwrap(),
                    "beneath\nby-copy\n"
                );
                assert!(copy.join("packages/app/a.txt").exists());
                assert!(
                    !copy.join("packages/out.txt").exists(),
                    "written above its folder"
                );
            }
            _ => {
                assert_eq!((copies.len(), folder.parent().unwrap()), (2, &*dir));
                assert!(
                    fs::read_to_string(folder.join("a.txt"))
                        .unwrap()
                        .ends_with("5\nby-copy\n")
                );
                assert!(
                    fs::read_to_string(project.join("a.txt"))
                        .unwrap()
                        .ends_with("mine\n")
                );
            }
        }
        rpc.call("harness_delete", json!({"taskId": "t"}));
        // The session's worktree holds the work, and stays with it (`deleteProtocol` 2).
        let left = if place == "worktree" {
            vec![folder]
        } else {
            vec![]
        };
        assert_eq!(trial.copies(), left, "{place}");
    }
}

/// None of `copies` changes any more: nothing works there.
fn assert_still(copies: &[PathBuf]) {
    let read = || {
        copies
            .iter()
            .map(|copy| fs::read_to_string(copy.join("beat.txt")).unwrap())
            .collect::<Vec<_>>()
    };
    let then = read();
    std::thread::sleep(Duration::from_millis(500));
    assert_eq!(read(), then, "a command goes on");
}

/// The daemon killed outright: its sub-agents' commands end, and the daemon that comes after finds
/// their copies, tells the main agent, and removes with the session those that hold nothing new.
#[test]
fn a_killed_daemon_leaves_copies_that_the_next_one_finds() {
    let write = "echo half > half.txt; for i in $(seq 200); do echo . >> beat.txt; sleep 0.1; done";
    let claude = json!({"steps": [{"call": "delegate", "input": apart(1)}, {"text": "never"}],
        "steps2": [{"command": "{apply:1}"}, {"text": "Taken."}]});
    let trial = Trial::new(
        "apart-killed",
        claude,
        json!([{"bash": write}, {"answer": "never"}]),
    );
    trial.repository();
    let mut rpc = trial.daemon();
    rpc.open(&trial, json!({}));
    let until = Instant::now() + Duration::from_secs(20);
    while !trial
        .copies()
        .iter()
        .any(|copy| copy.join("beat.txt").exists())
    {
        assert!(Instant::now() < until, "the sub-agent did not start");
        std::thread::sleep(Duration::from_millis(20));
    }
    rpc.child.kill().unwrap();
    rpc.child.wait().unwrap();
    drop(rpc);
    let copies = trial.copies();
    // The runner sees the daemon gone within a quarter of a second, then stops its turn.
    std::thread::sleep(Duration::from_secs(3));
    assert_still(&copies);

    let mut rpc = trial.daemon();
    let thread = rpc
        .call("harness_transcript", json!({"taskId": "t"}))
        .to_string();
    assert!(thread.contains(copies[0].to_str().unwrap()), "{thread}");
    rpc.go_on("Go on");
    let project = trial.project();
    assert_eq!(
        fs::read_to_string(project.join("half.txt")).unwrap(),
        "half\n"
    );
    rpc.call("harness_delete", json!({"taskId": "t"}));
    assert!(!trial.0.join("project.worktrees").exists());
    assert_eq!(git(&project, &["worktree", "list"]).lines().count(), 1);
}

/// A sub-agent in a copy has no Docker, which would write in the project and beyond, not even
/// by speaking to the proxy itself. The main agent keeps its own.
#[test]
fn a_sub_agent_in_a_copy_gets_no_docker() {
    let ask = "command -v docker; printf '%s' \"{\\\"args\\\":[\\\"--version\\\"],\\\"folder\\\":\\\"$PWD\\\",\\\"env\\\":{}}\" > ask.json; \
        curl -s -w ' %{http_code}' --data-binary @ask.json http://docker.orcharness.internal/ | tr -d '\\0'; rm ask.json";
    let mut agents = apart(2);
    agents["agents"][1]["worktree"] = json!(false);
    let claude = json!({"steps": [{"call": "delegate", "input": agents}, {"text": "Done."}]});
    let trial = Trial::new(
        "no-docker",
        claude,
        json!([{"bash": ask}, {"answer": "Asked."}]),
    );
    trial.repository();
    let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fake_docker.sh");
    fs::copy(source, trial.bin().join("docker")).unwrap();
    let mut chmod = Command::new("chmod");
    assert!(
        chmod
            .arg("700")
            .arg(trial.bin().join("docker"))
            .status()
            .unwrap()
            .success()
    );
    let mut rpc = trial.daemon();
    rpc.open(&trial, json!({}));
    assert!(rpc.idle().is_null());
    let output = |n: u32| {
        let blocks = rpc.blocks();
        let is = |block: &&Value| {
            block["step"] == "output" && block["agentId"] == format!("agents-1-1-{n}")
        };
        let found = blocks.iter().map(|(_, block)| block).find(is);
        found.unwrap()["text"].as_str().unwrap().to_owned()
    };
    let (copy, here) = (output(1), output(2));
    assert!(
        here.contains("Docker version 99") && here.contains(" 200"),
        "{here}"
    );
    assert!(
        copy.contains("has no Docker") && copy.contains(" 403"),
        "{copy}"
    );
}
