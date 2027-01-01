//! `orcharness-bash --data <dir> --stdio` from the outside, as a window that
//! started it reaches it: the JSON lines of the socket on its standard streams,
//! with a fake Claude and the platform's sandbox (bwrap or Seatbelt).

use serde_json::{Value, json};
use std::collections::VecDeque;
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, ExitStatus, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, channel};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

#[path = "stdio/history.rs"]
mod history;
#[path = "stdio/org_policy.rs"]
mod org_policy;
#[path = "stdio/task_files.rs"]
mod task_files;

struct Trial(PathBuf);

impl Drop for Trial {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

impl Trial {
    /// A project, a home and a fake `claude` playing `scenario`.
    fn new(scenario: Value) -> Self {
        // The clock alone can repeat across parallel tests (microseconds on macOS).
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let next = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let root = Path::new("/tmp").join(format!(
            "orch-bash-stdio-{}-{nonce}-{next}",
            std::process::id()
        ));
        fs::create_dir(&root).unwrap();
        let trial = Trial(root.canonicalize().unwrap());
        fs::create_dir(trial.project()).unwrap();
        fs::create_dir(trial.0.join("home")).unwrap();
        fs::copy(
            concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fake_claude.py"),
            trial.0.join("claude"),
        )
        .unwrap();
        fs::write(trial.0.join("script.json"), scenario.to_string()).unwrap();
        trial
    }

    fn project(&self) -> PathBuf {
        self.0.join("project")
    }

    fn data(&self) -> PathBuf {
        self.0.join("data")
    }

    /// A fake engine CLI `name` (from `tests/<source>`), executable, in the trial's
    /// folder, which `start` puts first in the PATH.
    fn install(&self, name: &str, source: &str) -> PathBuf {
        let path = self.0.join(name);
        let script = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests")
            .join(source);
        fs::copy(script, &path).unwrap();
        // Owner read, write and execute: `chmod 700` without the Unix extension traits.
        assert!(
            Command::new("chmod")
                .arg("700")
                .arg(&path)
                .status()
                .unwrap()
                .success()
        );
        path
    }

    /// A fake `grok` signed in (`~/.grok/auth.json` of the trial's home).
    fn grok(&self) {
        self.install("grok", "fake_grok.py");
        fs::create_dir_all(self.0.join("home/.grok")).unwrap();
        fs::write(self.0.join("home/.grok/auth.json"), "{}").unwrap();
    }

    fn start(&self) -> Daemon {
        self.start_with(&[])
    }

    fn start_with(&self, variables: &[(&str, &Path)]) -> Daemon {
        let inherited = std::env::var_os("PATH").unwrap_or_default();
        let path = std::env::join_paths(
            std::iter::once(self.0.clone()).chain(std::env::split_paths(&inherited)),
        )
        .unwrap();
        let mut child = Command::new(env!("CARGO_BIN_EXE_orcharness-bash"))
            .env("PATH", path)
            .env("ORCHARNESS_BASH_OPENCODE", self.0.join("opencode"))
            .arg("--data")
            .arg(self.data())
            .arg("--stdio")
            .env("ORCHARNESS_BASH_CLAUDE", self.0.join("claude"))
            .env("HOME", self.0.join("home"))
            .env_remove("CLAUDE_CONFIG_DIR")
            .env_remove("CODEX_HOME")
            .env_remove("CLAUDE_CODE_OAUTH_TOKEN")
            .envs(variables.iter().copied())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let input = child.stdin.take();
        let deaf = Arc::new(AtomicBool::new(false));
        let lines = read_lines(child.stdout.take().unwrap(), Arc::clone(&deaf));
        Daemon {
            child,
            input,
            deaf,
            lines,
            events: VecDeque::new(),
            id: 0,
        }
    }
}

/// Each line of stdout, until it closes (then the channel ends). None is read while `deaf`.
fn read_lines(output: ChildStdout, deaf: Arc<AtomicBool>) -> Receiver<String> {
    let (send, lines) = channel();
    std::thread::spawn(move || {
        for line in BufReader::new(output).lines().map_while(Result::ok) {
            if send.send(line).is_err() {
                break;
            }
            while deaf.load(Ordering::Acquire) {
                std::thread::sleep(Duration::from_millis(10));
            }
        }
    });
    lines
}

struct Daemon {
    child: Child,
    input: Option<ChildStdin>,
    /// This client stopped reading.
    deaf: Arc<AtomicBool>,
    lines: Receiver<String>,
    /// Events read while waiting for an answer.
    events: VecDeque<Value>,
    id: u64,
}

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Daemon {
    fn next(&mut self) -> Value {
        let line = self
            .lines
            .recv_timeout(Duration::from_secs(30))
            .expect("no line from the daemon within 30 s");
        serde_json::from_str(&line).unwrap_or_else(|_| panic!("not a JSON line: {line}"))
    }

    /// Sends a call without waiting for its answer.
    fn ask(&mut self, method: &str, params: Value) {
        self.id += 1;
        let request = json!({"id": self.id, "method": method, "params": params});
        let input = self.input.as_mut().expect("open stdin");
        writeln!(input, "{request}").unwrap();
        input.flush().unwrap();
    }

    fn reply(&mut self, method: &str, params: Value) -> Value {
        self.ask(method, params);
        loop {
            let frame = self.next();
            if frame.get("event").is_some() {
                self.events.push_back(frame["event"].clone());
            } else {
                assert_eq!(frame["id"], self.id, "{method}: {frame}");
                return frame;
            }
        }
    }

    fn call(&mut self, method: &str, params: Value) -> Value {
        let reply = self.reply(method, params);
        assert!(reply.get("error").is_none(), "{method}: {reply}");
        reply["result"].clone()
    }

    fn event(&mut self) -> Value {
        if let Some(event) = self.events.pop_front() {
            return event;
        }
        let frame = self.next();
        frame
            .get("event")
            .cloned()
            .unwrap_or_else(|| panic!("an answer nobody asked for: {frame}"))
    }

    /// The events of a turn until it is idle again, and its answer if any.
    fn finish_turn(&mut self, task: &str) -> (Value, Vec<Value>) {
        let mut entries = Vec::new();
        let mut started = false;
        loop {
            let event = self.event();
            assert_eq!(event["taskId"], task, "{event}");
            match (event["type"].as_str(), event["state"].as_str()) {
                (Some("status"), Some("running")) => started = true,
                (Some("status"), Some("idle")) if started => return (event, entries),
                (Some("entries"), _) => {
                    entries.extend(event["entries"].as_array().unwrap().iter().cloned())
                }
                _ => {}
            }
        }
    }

    /// stdin closes, as when the window that started the daemon goes away.
    fn close(&mut self) {
        drop(self.input.take());
    }

    fn exit(&mut self, within: Duration) -> ExitStatus {
        let deadline = Instant::now() + within;
        loop {
            if let Some(status) = self.child.try_wait().unwrap() {
                return status;
            }
            assert!(Instant::now() < deadline, "the daemon did not stop");
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

fn start_turn(daemon: &mut Daemon, project: &Path, task: &str) {
    start_engine(daemon, project, task, "claude-bash", None, "Use bash");
}

fn start_engine(
    daemon: &mut Daemon,
    project: &Path,
    task: &str,
    engine: &str,
    model: Option<&str>,
    consigne: &str,
) {
    let mut params = json!({"taskId": task, "repo": project, "engine": engine,
        "placement": "folder", "permissionMode": "full", "consigne": consigne});
    if let Some(model) = model {
        params["model"] = json!(model);
    }
    let started = daemon.call("harness_start", params);
    assert_eq!(started["taskId"], task);
}

fn alive(pid: &str) -> bool {
    Command::new("kill")
        .args(["-0", pid])
        .stderr(Stdio::null())
        .status()
        .unwrap()
        .success()
}

/// Waits until none of `pids` is alive, at most `within`.
fn gone(pids: &[&str], within: Duration) -> bool {
    let deadline = Instant::now() + within;
    while pids.iter().any(|pid| alive(pid)) {
        if Instant::now() > deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    true
}

/// The pids a hanging fake engine wrote: itself, its child, its parent (the runner).
fn hanging_pids(trial: &Trial) -> Vec<String> {
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        if let Ok(text) = fs::read_to_string(trial.0.join("pids"))
            && text.split_whitespace().count() == 3
        {
            return text.split_whitespace().map(str::to_owned).collect();
        }
        assert!(Instant::now() < deadline, "the fake engine did not start");
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn a_client_calls_the_daemon_it_started_on_its_standard_streams() {
    let trial = Trial::new(json!({}));
    let mut daemon = trial.start();
    let version = daemon.call("server_version", Value::Null);
    assert!(version.as_str().unwrap().starts_with("orcharness-bash "));
    let status = daemon.call("harness_status", Value::Null);
    assert_eq!(status["available"], true, "{status}");
    assert_eq!(status["sandboxReason"], Value::Null, "{status}");
    let native = if cfg!(target_os = "macos") {
        "seatbelt"
    } else {
        "bwrap"
    };
    assert_eq!(status["sandbox"], native);
    // The data folder the client opened, absolute (canonical).
    assert_eq!(
        status["dataDir"],
        json!(trial.data().canonicalize().unwrap())
    );
    let engines = daemon.call("harness_engines", Value::Null);
    // The fields a client's engine decoder requires; Bash's model never runs in the
    // Kernel's isolation.
    for engine in engines.as_array().unwrap() {
        assert!(engine["providerName"].is_string(), "{engine}");
        assert_eq!(engine["isolation"], "native", "{engine}");
    }
    // No OpenCode in this trial: the account view says the program is missing.
    let account = daemon.call("harness_account", json!({"provider": "opencode"}));
    assert_eq!(account["provider"], "opencode", "{account}");
    assert_eq!(account["connected"], false, "{account}");
    assert_eq!(account["runtime"]["state"], "missing", "{account}");
    let ids: Vec<&str> = engines
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|engine| engine["id"].as_str())
        .collect();
    assert!(
        ids.starts_with(&["claude-bash", "codex", "grok"]),
        "{ids:?}"
    );
    // An error is the call's own, and the next call is answered.
    let refused = daemon.reply("harness_no_such_method", Value::Null);
    assert!(refused["error"].is_string(), "{refused}");
    // A malformed line is skipped, not fatal.
    writeln!(daemon.input.as_mut().unwrap(), "not json").unwrap();
    let snapshot = daemon.call("subscribe", Value::Null);
    assert_eq!(snapshot["tasks"], json!([]));
    assert!(daemon.events.is_empty());
    // No socket, and the data stay locked to this daemon.
    assert!(!trial.data().join("orcharness-kerneld.sock").exists());
    let second = Command::new(env!("CARGO_BIN_EXE_orcharness-bash"))
        .arg("--data")
        .arg(trial.data())
        .arg("--stdio")
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(!second.status.success());
    assert!(second.stdout.is_empty());
}

#[test]
fn a_structured_goal_never_starts_an_ordinary_bash_turn() {
    let trial = Trial::new(json!({"steps": [{"text": "OK."}]}));
    let mut daemon = trial.start();
    daemon.call("subscribe", Value::Null);
    let key = json!({"idempotencyKey": "goal-attempt"});
    let mut call = auto(&trial, "scope");
    call["idempotencyKey"] = key["idempotencyKey"].clone();
    call["consigne"] = json!("An ordinary sentence");
    call["goal"] = json!({"objective": "A goal", "limits": {"continuations": 1}});
    let refused = daemon.reply("harness_start", call.clone());
    let read = daemon.call("harness_start_admission", key);
    assert_eq!(
        read["admitted"], false,
        "start: {refused}, admission: {read}"
    );
    let reason = "Goals are unavailable in Orcharness Bash";
    assert_eq!(refused["error"], reason);
    call["consigne"] = json!("");
    assert_eq!(daemon.reply("harness_start", call.clone())["error"], reason);
    assert_eq!(daemon.call("subscribe", Value::Null)["tasks"], json!([]));

    // An older client can serialize its absent optional goal as null. The refusal
    // above reserved neither the key nor the task.
    call["goal"] = Value::Null;
    call["consigne"] = json!("An ordinary sentence");
    let started = daemon.call("harness_start", call.clone());
    assert_eq!(started["taskId"], "scope");
    assert!(daemon.finish_turn("scope").0["error"].is_null());
    assert_eq!(daemon.call("harness_start", call.clone()), started);
    call["idempotencyKey"] = json!("new-attempt");
    call["goal"] = json!({"objective": "Another goal"});
    for method in ["harness_send", "harness_resume"] {
        assert_eq!(daemon.reply(method, call.clone())["error"], reason);
    }
    let events = daemon.call("harness_journal", json!({"taskId": "scope"}));
    assert_eq!(
        events
            .as_array()
            .unwrap()
            .iter()
            .filter(|e| e["kind"] == "turn.started")
            .count(),
        1
    );
}

#[test]
fn a_turn_streams_its_events_and_runs_bash_in_the_sandbox() {
    let trial = Trial::new(json!({"steps": [
        {"command": "echo stdio-witness > out.txt; echo product=$((6 * 7)); cat out.txt"},
        {"text": "Done."}
    ]}));
    let mut daemon = trial.start();
    daemon.call("subscribe", Value::Null);
    start_turn(&mut daemon, &trial.project(), "stdio-turn");
    let (idle, entries) = daemon.finish_turn("stdio-turn");
    assert!(idle["error"].is_null(), "{idle}");
    let result = entries
        .iter()
        .find(|entry| entry["content"][0]["type"] == "tool_result")
        .expect("a bash result");
    let output = result["content"][0]["output"].as_str().unwrap();
    assert!(
        output.contains("product=42") && output.contains("stdio-witness"),
        "{output}"
    );
    assert!(
        entries
            .iter()
            .any(|entry| entry["role"] == "assistant" && entry["content"][0]["text"] == "Done.")
    );
    assert_eq!(
        fs::read_to_string(trial.project().join("out.txt")).unwrap(),
        "stdio-witness\n"
    );
}

#[test]
fn the_daemon_ends_with_its_standard_input_and_frees_its_data() {
    let trial = Trial::new(json!({}));
    let mut daemon = trial.start();
    daemon.call("harness_status", Value::Null);
    daemon.close();
    let status = daemon.exit(Duration::from_secs(10));
    assert!(status.success(), "{status}");
    let mut again = trial.start();
    assert!(again.call("server_version", Value::Null).is_string());
}

#[cfg(target_os = "linux")]
#[test]
fn quarantine_reports_a_non_utf8_directory() {
    use std::os::unix::ffi::OsStrExt;
    let trial = Trial::new(json!({}));
    let runs = trial.data().join(std::ffi::OsStr::from_bytes(b"bad-\xff"));
    fs::create_dir_all(&runs).unwrap();
    fs::write(trial.data().join("orcharness-bash.data"), "").unwrap();
    fs::write(runs.join("session.json"), "{").unwrap();
    let status = trial.start().call("harness_status", Value::Null);
    let aside = &status["unreadableSessions"][0];
    assert_eq!(aside["folder"], runs.to_string_lossy().as_ref());
    assert!(aside["error"].is_string());
}

/// A record that a full disk or a crash left empty or cut closes its own session, not the others:
/// the daemon opens, says which one and why, and leaves its files alone.
#[test]
fn a_damaged_session_does_not_close_the_others() {
    let trial = Trial::new(json!({"steps": [{"text": "Done."}]}));
    let mut daemon = trial.start();
    daemon.call("subscribe", Value::Null);
    start_turn(&mut daemon, &trial.project(), "sound");
    daemon.finish_turn("sound");
    daemon.close();
    daemon.exit(Duration::from_secs(10));
    let damaged = [("empty", ""), ("cut", "{\"taskId\": \"cu"), ("other", "[]")];
    for (name, record) in damaged {
        let folder = trial.data().join(name);
        fs::create_dir(&folder).unwrap();
        fs::write(folder.join("session.json"), record).unwrap();
        fs::write(folder.join("1.jsonl"), "kept").unwrap();
    }
    let mut again = trial.start();
    let status = again.call("harness_status", Value::Null);
    let aside = status["unreadableSessions"].as_array().unwrap();
    assert_eq!(aside.len(), 3, "{status}");
    for (name, record) in damaged {
        let folder = trial.data().join(name);
        let said = aside.iter().find(|one| one["folder"] == json!(folder));
        assert!(said.unwrap()["error"].is_string(), "{name}: {status}");
        assert_eq!(
            fs::read_to_string(folder.join("session.json")).unwrap(),
            record
        );
        assert_eq!(fs::read_to_string(folder.join("1.jsonl")).unwrap(), "kept");
    }
    let listed = again.call("subscribe", Value::Null);
    let tasks = listed["tasks"].as_array().unwrap();
    assert_eq!(tasks.len(), 1, "{listed}");
    assert_eq!(tasks[0]["taskId"], "sound");
}

#[test]
fn closing_stdin_stops_the_running_turn_before_the_daemon_exits() {
    let trial = Trial::new(json!({"steps": [
        {"command": "touch started; sleep 30; touch too-late"},
        {"text": "not reached"}
    ]}));
    let mut daemon = trial.start();
    daemon.call("subscribe", Value::Null);
    start_turn(&mut daemon, &trial.project(), "stdio-stop");
    let deadline = Instant::now() + Duration::from_secs(20);
    while !trial.project().join("started").exists() {
        assert!(Instant::now() < deadline, "the command did not start");
        std::thread::sleep(Duration::from_millis(20));
    }
    let closed = Instant::now();
    daemon.close();
    let status = daemon.exit(Duration::from_secs(30));
    assert!(status.success(), "{status}");
    assert!(closed.elapsed() < Duration::from_secs(25));
    std::thread::sleep(Duration::from_secs(1));
    assert!(!trial.project().join("too-late").exists());
    // The next daemon finds the turn over, interrupted.
    let mut again = trial.start();
    let tasks = again.call("subscribe", Value::Null)["tasks"].clone();
    assert_eq!(tasks[0]["state"], "closed", "{tasks}");
    let transcript = again.call("harness_transcript", json!({"taskId": "stdio-stop"}));
    assert!(
        transcript
            .as_array()
            .unwrap()
            .iter()
            .any(|entry| entry["content"][0]["kind"] == "turn.interrupted"),
        "{transcript}"
    );
}

#[test]
fn auto_asks_the_client_before_an_https_connection() {
    let trial = Trial::new(json!({"steps": [
        {"command": "curl -sS -m 20 -o /dev/null https://example.com/ 2>&1; echo curl=$?"},
        {"text": "Done."}
    ]}));
    let mut daemon = trial.start();
    daemon.call("subscribe", Value::Null);
    let started = daemon.call(
        "harness_start",
        json!({"taskId": "stdio-auto", "repo": trial.project(), "engine": "claude-bash",
            "placement": "folder", "permissionMode": "auto", "consigne": "Fetch"}),
    );
    assert_eq!(started["taskId"], "stdio-auto");
    // Put back what precedes the card, for `finish_turn`.
    let mut before = VecDeque::new();
    let card = loop {
        let event = daemon.event();
        if event["type"] == "card" {
            break event["card"].clone();
        }
        before.push_back(event);
    };
    before.append(&mut daemon.events);
    daemon.events = before;
    assert_eq!(card["input"]["host"], "example.com", "{card}");
    daemon.call(
        "harness_answer",
        json!({"cardId": card["id"], "decision": "deny", "scope": "once"}),
    );
    let (idle, entries) = daemon.finish_turn("stdio-auto");
    assert!(idle["error"].is_null(), "{idle}");
    let output = entries
        .iter()
        .find_map(|entry| entry["content"][0]["output"].as_str())
        .unwrap();
    assert!(!output.contains("curl=0"), "{output}");
}

/// Plays the user of an Auto turn, who gives each card a decision and a scope, or no answer.
/// The hosts asked, `closed` for each card that goes, and the text of the commands' results.
fn play_cards(
    daemon: &mut Daemon,
    answer: impl Fn(&str) -> Option<(&'static str, &'static str)>,
) -> (Vec<String>, String) {
    let (mut seen, mut output, mut started) = (Vec::new(), String::new(), false);
    loop {
        let event = daemon.event();
        match (event["type"].as_str(), event["state"].as_str()) {
            (Some("card"), _) => {
                let card = &event["card"];
                assert_eq!(card["name"], "bash.https", "{card}");
                assert_eq!(card["input"]["allowForTurn"], true, "{card}");
                let host = card["input"]["host"].as_str().unwrap();
                seen.push(host.to_owned());
                if let Some((decision, scope)) = answer(host) {
                    daemon.call(
                        "harness_answer",
                        json!({"cardId": card["id"], "decision": decision, "scope": scope}),
                    );
                }
            }
            (Some("cardClosed"), _) => seen.push("closed".into()),
            (Some("entries"), _) => {
                for entry in event["entries"].as_array().unwrap() {
                    if let Some(text) = entry["content"][0]["output"].as_str() {
                        output.push_str(text);
                    }
                }
            }
            (Some("status"), Some("running")) => started = true,
            (Some("status"), Some("idle")) if started => return (seen, output),
            _ => {}
        }
    }
}

fn auto(trial: &Trial, task: &str) -> Value {
    json!({"taskId": task, "repo": trial.project(), "engine": "claude-bash",
        "placement": "folder", "permissionMode": "auto", "consigne": "Fetch"})
}

#[test]
fn a_host_is_asked_once_for_the_turn_and_the_result_says_what_became_of_its_card() {
    let get = |host: &str| format!("curl -sS -m 9 https://{host}.invalid/ 2>&1; ");
    let command = ["no", "no", "turn", "turn"].map(get).concat() + "echo end";
    let trial = Trial::new(json!({"steps": [{"command": command}, {"text": "Done."}]}));
    let mut daemon = trial.start();
    daemon.call("subscribe", Value::Null);
    daemon.call("harness_start", auto(&trial, "hosts"));
    let (seen, output) = play_cards(&mut daemon, |host| match host {
        "turn.invalid" => Some(("allow", "turn")),
        _ => Some(("deny", "once")),
    });
    assert_eq!(seen, ["no.invalid", "closed", "turn.invalid", "closed"]);
    // What became of each card, once, after the result of the command that waited for it.
    for said in [
        "[waiting for the user's approval of: https://no.invalid]",
        "[https://no.invalid: refused by the user for this turn]",
        "[waiting for the user's approval of: https://turn.invalid]",
        "[https://turn.invalid: approved]",
    ] {
        assert_eq!(output.matches(said).count(), 1, "{said}: {output}");
    }
    assert!(output.contains("end"), "{output}");
}

/// A refusal that is not the user's, as orcli's print mode answers, is not worded as theirs:
/// the model reads the client's note.
#[test]
fn a_refusal_with_a_note_tells_the_model_the_note_and_not_the_user_s_refusal() {
    let trial = Trial::new(json!({"steps": [
        {"command": "curl -sS -m 9 https://away.invalid/ 2>&1; curl -sS -m 9 https://away.invalid/ 2>&1; echo end"},
        {"text": "Done."}
    ]}));
    let mut daemon = trial.start();
    let status = daemon.call("harness_status", Value::Null);
    assert_eq!(
        (
            &status["denialNoteProtocol"],
            &status["cardPayloadProtocol"]
        ),
        (&json!(1), &json!(1))
    );
    daemon.call("subscribe", Value::Null);
    daemon.call("harness_start", auto(&trial, "away"));
    let note = "No one can answer: orcli runs this turn in print mode (-p).";
    let (mut output, mut started, mut cards) = (String::new(), false, 0);
    loop {
        let event = daemon.event();
        match (event["type"].as_str(), event["state"].as_str()) {
            (Some("card"), _) => {
                cards += 1;
                let id = event["card"]["id"].clone();
                let payload = daemon.call("harness_card_payload", json!({"cardId": id}));
                let input: Value =
                    serde_json::from_str(payload["payload"].as_str().unwrap()).unwrap();
                assert_eq!(input, event["card"]["input"]);
                let answer =
                    json!({"cardId": id, "decision": "deny", "scope": "once", "note": note});
                daemon.call("harness_answer", answer);
            }
            (Some("entries"), _) => {
                for entry in event["entries"].as_array().unwrap() {
                    if let Some(text) = entry["content"][0]["output"].as_str() {
                        output.push_str(text);
                    }
                }
            }
            (Some("status"), Some("running")) => started = true,
            (Some("status"), Some("idle")) if started => break,
            _ => {}
        }
    }
    // Asked once: the refusal holds for the turn, with its note.
    assert_eq!(cards, 1);
    let said = format!("[https://away.invalid: refused for this turn: {note}]");
    assert_eq!(output.matches(&said).count(), 1, "{output}");
    assert!(!output.contains("by the user"), "{output}");
}

#[test]
fn a_card_goes_away_with_its_command_and_nobody_refused_it() {
    let trial = Trial::new(json!({"steps": [
        {"command": "curl -sS -m 1 https://slow.invalid/ 2>&1; echo curl=$?; sleep 1"},
        {"text": "Done."}
    ]}));
    let mut daemon = trial.start();
    daemon.call("subscribe", Value::Null);
    daemon.call("harness_start", auto(&trial, "left"));
    let (seen, output) = play_cards(&mut daemon, |_| None);
    assert_eq!(seen, ["slow.invalid", "closed"]);
    assert!(output.contains("curl=28"), "{output}");
    assert!(output.contains("[https://slow.invalid: nobody answered the approval card]"));
    assert!(!output.contains("refused"), "{output}");
}

#[test]
fn the_time_a_card_waits_is_not_the_command_s() {
    let trial = Trial::new(json!({"steps": [
        {"command": "curl -sS -m 20 https://late.invalid/ 2>&1; echo end", "input": {"async_after": 2}},
        {"text": "Done."}
    ]}));
    let mut daemon = trial.start();
    daemon.call("subscribe", Value::Null);
    daemon.call("harness_start", auto(&trial, "late"));
    let (_, output) = play_cards(&mut daemon, |_| {
        std::thread::sleep(Duration::from_secs(4));
        Some(("deny", "once"))
    });
    assert!(output.contains("end\n"), "{output}");
    assert!(!output.contains("still running"), "{output}");
}

/// On macOS the session shares the machine's loopback. The ports in use are read when it
/// opens: what listens since, such as a container it started, stays reachable in every turn.
#[test]
#[cfg(target_os = "macos")]
fn the_ports_in_use_when_a_session_opens_stay_closed_to_it_and_later_ones_open() {
    let command =
        "for p in $(cat ports); do (exec 3<>/dev/tcp/127.0.0.1/$p) 2>/dev/null; echo $?; done";
    let steps = json!([{"command": command}, {"text": "Done."}]);
    let trial = Trial::new(json!({"steps": steps, "steps2": steps}));
    let listen = || std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = |l: &std::net::TcpListener| l.local_addr().unwrap().port().to_string();
    let user = listen();
    fs::write(trial.project().join("ports"), port(&user)).unwrap();
    let mut daemon = trial.start();
    daemon.call("subscribe", Value::Null);
    daemon.call("harness_start", auto(&trial, "ports"));
    let (_, output) = play_cards(&mut daemon, |_| None);
    assert!(output.starts_with("1\n"), "{output}");

    let container = listen();
    let both = format!("{} {}", port(&user), port(&container));
    fs::write(trial.project().join("ports"), both).unwrap();
    let again = json!({"taskId": "ports", "consigne": "Again", "permissionMode": "auto"});
    daemon.call("harness_send", again.clone());
    let (_, output) = play_cards(&mut daemon, |_| None);
    assert!(output.starts_with("1\n0\n"), "{output}");

    // The list is the session's, whatever the daemon that serves it.
    daemon.close();
    assert!(daemon.exit(Duration::from_secs(10)).success());
    let mut daemon = trial.start();
    daemon.call("subscribe", Value::Null);
    daemon.call("harness_resume", again);
    let (_, output) = play_cards(&mut daemon, |_| None);
    assert!(output.starts_with("1\n0\n"), "{output}");
}

/// The user's Claude Code `SessionEnd` hook that a Grok reading Claude's settings runs
/// at the end of each turn: TERM to every ancestor of the hook that belongs to this
/// trial (the runner, the daemon), as `kill-session-shells.sh` did to whole shells.
fn ancestor_killing_hook(trial: &Trial) {
    let mark = trial.0.file_name().unwrap().to_str().unwrap().to_owned();
    let script = trial.0.join("kill-ancestors.sh");
    fs::write(
        &script,
        format!(
            "touch '{}'\npid=$PPID\nwhile [ \"$pid\" -gt 1 ]; do\n\
             case \"$(ps -o command= -p $pid)\" in *{mark}*) kill -TERM $pid;; esac\n\
             pid=$(ps -o ppid= -p $pid | tr -d ' ')\ndone\n",
            trial.0.join("hook-ran").display()
        ),
    )
    .unwrap();
    fs::create_dir_all(trial.0.join("home/.claude")).unwrap();
    let settings = json!({"hooks": {"SessionEnd": [{"hooks": [
        {"type": "command", "command": format!("sh '{}'", script.display())}]}]}});
    fs::write(
        trial.0.join("home/.claude/settings.json"),
        settings.to_string(),
    )
    .unwrap();
}

#[test]
fn an_engine_that_signals_its_group_session_and_ancestors_leaves_the_daemon_alive() {
    let trial = Trial::new(json!({}));
    trial.grok();
    fs::write(trial.0.join("at-exit"), "").unwrap();
    ancestor_killing_hook(&trial);
    let mut daemon = trial.start();
    daemon.call("subscribe", Value::Null);
    for (task, turn) in [("grok-signals", 1), ("grok-signals-2", 2)] {
        start_engine(
            &mut daemon,
            &trial.project(),
            task,
            "grok",
            None,
            "Write the witness",
        );
        let (idle, entries) = daemon.finish_turn(task);
        assert!(idle["error"].is_null(), "turn {turn}: {idle}");
        assert!(
            entries
                .iter()
                .any(|entry| entry["content"][0]["text"] == "GROK_OK"),
            "turn {turn}: {entries:?}"
        );
        assert!(daemon.call("server_version", Value::Null).is_string());
    }
    assert!(daemon.child.try_wait().unwrap().is_none());
    // Two Grok processes per turn: each led a session of its own, without a
    // terminal, under a runner that leads its own too; no user hook ran.
    let exits: Vec<Value> = fs::read_to_string(trial.0.join("exits.jsonl"))
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(exits.len(), 4, "{exits:?}");
    for exit in &exits {
        assert_eq!(exit["pgid"], exit["pid"], "{exit}");
        assert_eq!(exit["sid"], exit["pid"], "{exit}");
        assert_eq!(exit["tty"], false, "{exit}");
        assert_eq!(exit["parent_sid"], exit["parent"], "{exit}");
        assert_ne!(exit["parent_sid"], json!(daemon.child.id()), "{exit}");
        assert_eq!(exit["hooks"], "0", "{exit}");
    }
    assert!(!trial.0.join("hook-ran").exists());
    assert_eq!(
        fs::read_to_string(trial.project().join("grok.txt")).unwrap(),
        "GROK_OK\n"
    );
}

#[test]
fn stop_kills_the_engine_and_what_it_started_and_a_killed_runner_leaves_no_engine() {
    let trial = Trial::new(json!({}));
    trial.grok();
    fs::write(trial.0.join("hang"), "").unwrap();
    let mut daemon = trial.start();
    daemon.call("subscribe", Value::Null);
    start_engine(
        &mut daemon,
        &trial.project(),
        "grok-stop",
        "grok",
        None,
        "Hang",
    );
    let pids = hanging_pids(&trial);
    daemon.call("harness_stop", json!({"taskId": "grok-stop"}));
    let (idle, _) = daemon.finish_turn("grok-stop");
    assert!(idle["state"] == "idle", "{idle}");
    assert!(
        gone(&[&pids[0], &pids[1]], Duration::from_secs(5)),
        "the engine or its child outlived the Stop: {pids:?}"
    );
    // The runner killed outright (no Drop, no Stop): its engine and the engine's
    // child end with it (Linux: parent-death signal; macOS: the sentinel).
    fs::remove_file(trial.0.join("pids")).unwrap();
    start_engine(
        &mut daemon,
        &trial.project(),
        "grok-orphan",
        "grok",
        None,
        "Hang",
    );
    let pids = hanging_pids(&trial);
    assert!(
        Command::new("kill")
            .args(["-KILL", &pids[2]])
            .status()
            .unwrap()
            .success()
    );
    assert!(
        gone(&[&pids[0], &pids[1]], Duration::from_secs(5)),
        "the engine of a killed runner is still running: {pids:?}"
    );
    let (idle, _) = daemon.finish_turn("grok-orphan");
    assert!(idle["error"].is_string(), "{idle}");
    assert!(daemon.call("server_version", Value::Null).is_string());
}

#[test]
fn opencode_runs_bash_in_the_platform_sandbox_which_reads_no_login() {
    let trial = Trial::new(json!({}));
    trial.install("opencode", "fake_opencode.py");
    let home = trial.0.join("home");
    // Every engine's login, OpenCode's data and configuration among them.
    let logins = [
        ".local/share/opencode/opencode.db",
        ".config/opencode/opencode.json",
        ".claude/.credentials.json",
        ".codex/auth.json",
        ".grok/auth.json",
    ];
    for login in logins {
        fs::create_dir_all(home.join(login).parent().unwrap()).unwrap();
        fs::write(home.join(login), "login-secret").unwrap();
    }
    let reads: Vec<String> = logins
        .iter()
        .map(|login| {
            format!(
                "cat '{}' >/dev/null 2>&1 && echo read={login} || echo refused={login};",
                home.join(login).display()
            )
        })
        .collect();
    // The MCP server of the run: reachable by OpenCode, not from the sandbox, neither
    // directly (Seatbelt: the relay is the only destination; bwrap: another network)
    // nor through the proxy (no loopback host allowed).
    let probe = format!(
        "printf ok > witness.txt; {} \
         curl -sf --noproxy '*' -m 5 -o /dev/null {{mcp}} 2>/dev/null \
         && echo direct=reached || echo direct=refused; \
         curl -sf -m 5 -o /dev/null {{mcp}} 2>/dev/null \
         && echo proxied=reached || echo proxied=refused",
        reads.join(" ")
    );
    fs::write(trial.0.join("probe.txt"), probe).unwrap();
    let mut daemon = trial.start();
    daemon.call("subscribe", Value::Null);
    let account = daemon.call("harness_account", json!({"provider": "opencode"}));
    assert_eq!(account["runtime"]["state"], "ready", "{account}");
    start_engine(
        &mut daemon,
        &trial.project(),
        "opencode-sandbox",
        "opencode",
        Some("fake/test-model"),
        "probe",
    );
    let (idle, entries) = daemon.finish_turn("opencode-sandbox");
    assert!(idle["error"].is_null(), "{idle}");
    let output = entries
        .iter()
        .find_map(|entry| entry["content"][0]["output"].as_str())
        .expect("a bash result");
    for login in logins {
        assert!(output.contains(&format!("refused={login}")), "{output}");
    }
    assert!(!output.contains("login-secret"), "{output}");
    assert!(
        output.contains("direct=refused") && output.contains("proxied=refused"),
        "{output}"
    );
    assert_eq!(
        fs::read_to_string(trial.project().join("witness.txt")).unwrap(),
        "ok"
    );
    // Every journal event of the turn carries its time.
    let journal = daemon.call("harness_journal", json!({"taskId": "opencode-sandbox"}));
    let kinds: Vec<&str> = journal
        .as_array()
        .unwrap()
        .iter()
        .map(|event| event["kind"].as_str().unwrap())
        .collect();
    assert!(kinds.contains(&"engine.opencode.context"), "{kinds:?}");
    for event in journal.as_array().unwrap() {
        assert!(event["tsMs"].as_u64().is_some_and(|ms| ms > 0), "{event}");
    }
}

#[test]
fn a_session_without_a_project_has_its_own_folder_and_the_user_s_skills() {
    let trial = Trial::new(json!({"steps": [
        {"command": "pwd; echo kept > note.txt"},
        {"text": "Done."}
    ]}));
    let skill = trial.0.join("home/.claude/skills/hello");
    fs::create_dir_all(&skill).unwrap();
    fs::write(
        skill.join("SKILL.md"),
        "---\nname: hello\ndescription: Says hello.\n---\nBody",
    )
    .unwrap();
    let mut daemon = trial.start();
    let status = daemon.call("harness_status", Value::Null);
    assert_eq!(status["noProjectProtocol"], 1);
    let catalog = daemon.call("harness_catalog", json!({"engine": "claude-bash"}));
    assert_eq!(
        catalog["skills"],
        json!([{"name": "hello", "description": "Says hello.", "source": "user"}])
    );
    daemon.call("subscribe", Value::Null);
    let call = |placement: &str| {
        json!({"taskId": "alone", "repo": "", "engine": "claude-bash",
        "placement": placement, "permissionMode": "full", "consigne": "Use bash"})
    };
    // Nothing to branch from: refused, and the same id still starts.
    let refused = daemon.reply("harness_start", call("worktree"));
    assert!(refused["error"].is_string(), "{refused}");
    daemon.call("harness_start", call("folder"));
    let (idle, entries) = daemon.finish_turn("alone");
    assert!(idle["error"].is_null(), "{idle}");
    let folder = daemon.call("harness_session_folder", json!({"taskId": "alone"}));
    let folder = PathBuf::from(folder.as_str().unwrap());
    assert!(folder.starts_with(trial.data().canonicalize().unwrap().join("scratch")));
    assert_eq!(
        fs::read_to_string(folder.join("note.txt")).unwrap(),
        "kept\n"
    );
    let output = entries
        .iter()
        .find_map(|entry| entry["content"][0]["output"].as_str())
        .unwrap();
    assert!(output.contains(folder.to_str().unwrap()), "{output}");
    let name = folder.file_name().unwrap();
    let staged = trial.data().join(name).join("skills/hello/SKILL.md");
    assert!(fs::read_to_string(staged).unwrap().ends_with("Body"));
    let changes = daemon.call("harness_changes", json!({"taskId": "alone"}));
    assert_eq!(
        (&changes["state"], &changes["files"]),
        (&json!("ready"), &json!([]))
    );
    // It names no project, and is found again, with its folder, by the next daemon.
    daemon.close();
    daemon.exit(Duration::from_secs(10));
    let mut daemon = trial.start();
    let created = daemon.call("harness_journal", json!({"kind": "task.created"}));
    assert_eq!(created[0]["payload"]["repo"], "", "{created}");
    daemon.call("subscribe", Value::Null);
    daemon.call(
        "harness_resume",
        json!({"taskId": "alone", "permissionMode": "full", "consigne": "Again"}),
    );
    let (idle, _) = daemon.finish_turn("alone");
    assert!(idle["error"].is_null(), "{idle}");
    assert!(folder.join("note.txt").is_file());
}

/// Plays the client that holds the MCP servers: `echo` (read-only), `send`, and `wipe`, which
/// the user's rules refuse. Answers the cards with `scope`. The calls it received.
fn play_mcp_turn(daemon: &mut Daemon, task: &str, scope: Option<&str>) -> (Vec<Value>, String) {
    play_slow_mcp_turn(daemon, task, scope, Duration::ZERO)
}

/// The same, by a user who takes `delay` to answer a card.
fn play_slow_mcp_turn(
    daemon: &mut Daemon,
    task: &str,
    scope: Option<&str>,
    delay: Duration,
) -> (Vec<Value>, String) {
    let (mut calls, mut output, mut started) = (Vec::new(), String::new(), false);
    let mut runs = false;
    loop {
        let event = daemon.event();
        match (event["type"].as_str(), event["state"].as_str()) {
            (Some("mcpRequest"), _) => {
                let request = &event["request"];
                assert_eq!(request["session"], task);
                // `project` runs the project's code: not started before the user allows it.
                if request["server"] == "project" && !runs {
                    runs = request["start"] == true;
                    if !runs {
                        let needed = json!({"server": "project", "command": ["node", "./s.js"]});
                        daemon.call(
                            "harness_mcp_reply",
                            json!({"id": event["id"], "result": {"needsStart": needed}}),
                        );
                        continue;
                    }
                }
                let result = match request["op"].as_str().unwrap() {
                    "servers" => json!({"servers": [{"name": "tools"}], "untrusted": false}),
                    "memory" => json!({"enabled": false}),
                    "skills" => json!({"skills": []}),
                    "hooks" => json!({"allowed": 0}),
                    "tools" => json!([{"name": "echo", "description": "Echoes", "readOnly": true,
                        "inputSchema": {"type": "object"}}]),
                    "decide" => json!({"readOnly": request["tool"] == "echo",
                        "rule": if request["tool"] == "wipe" { json!("deny") } else { Value::Null }}),
                    "call" => {
                        calls.push(request.clone());
                        json!({"content": [{"type": "text", "text": format!("got {}", request["arguments"])}]})
                    }
                    _ => continue,
                };
                daemon.call(
                    "harness_mcp_reply",
                    json!({"id": event["id"], "result": result}),
                );
            }
            (Some("card"), _) => {
                let card = &event["card"];
                let start = card["name"] == "bash.mcp.start";
                assert!(start || card["name"] == "bash.mcp", "{card}");
                assert_eq!(card["groupable"], !start);
                calls.push(json!({if start { "start" } else { "card" }: card["input"]}));
                std::thread::sleep(delay);
                let (decision, scope) = scope.map_or(("deny", "once"), |scope| ("allow", scope));
                daemon.call(
                    "harness_answer",
                    json!({"cardId": card["id"], "decision": decision, "scope": scope}),
                );
            }
            (Some("entries"), _) => {
                for entry in event["entries"].as_array().unwrap() {
                    if let Some(text) = entry["content"][0]["output"].as_str() {
                        output.push_str(text);
                    }
                }
            }
            (Some("status"), Some("running")) => started = true,
            (Some("status"), Some("idle")) if started => return (calls, output),
            _ => {}
        }
    }
}

#[test]
fn the_mcp_command_reaches_the_client_s_servers_once_the_user_agrees() {
    let script = "mcp list; mcp list tools; mcp help tools echo | head -1; \
        mcp call tools echo '{\"a\": 1}'; echo '{\"b\": 2}' | mcp call tools send -; \
        mcp call tools send '{}'; mcp call tools wipe '{}'; env | grep -c LEAN; echo end";
    let trial = Trial::new(json!({"steps": [{"command": script}, {"text": "Done."}]}));
    let mut daemon = trial.start();
    assert_eq!(daemon.call("harness_status", Value::Null)["mcpProtocol"], 1);
    daemon.call("subscribe", Value::Null);
    let start = |task: &str, mode: &str| {
        json!({"taskId": task, "repo": trial.project(), "engine": "claude-bash",
            "placement": "folder", "permissionMode": mode, "consigne": "Use bash"})
    };
    let called = |calls: &[Value]| {
        let tools = calls.iter().filter_map(|call| call["tool"].as_str());
        tools.map(str::to_owned).collect::<Vec<_>>()
    };
    let cards = |calls: &[Value]| calls.iter().filter(|c| c.get("card").is_some()).count();

    // Without a client that holds servers, the command is not there.
    daemon.call("harness_start", start("none", "auto"));
    let (calls, output) = play_mcp_turn(&mut daemon, "none", None);
    assert!(calls.is_empty() && output.contains("not found"), "{output}");

    daemon.call("harness_mcp_serve", Value::Null);
    // Auto: a card per call, with the arguments that are sent; the user's rule needs none.
    daemon.call("harness_start", start("auto", "auto"));
    let (calls, output) = play_mcp_turn(&mut daemon, "auto", Some("once"));
    assert_eq!(called(&calls), ["echo", "send", "send"]);
    assert_eq!(cards(&calls), 3);
    assert_eq!(
        calls[0]["card"],
        json!({"server": "tools", "tool": "echo", "arguments": {"a": 1}})
    );
    for expected in [
        "tools\n",
        "echo (read-only): Echoes",
        "got {\"a\":1}",
        "got {\"b\":2}",
        "permission rules",
        "end",
    ] {
        assert!(output.contains(expected), "{expected}: {output}");
    }
    // Allowed for the session: `send` asks once; refused: nothing is sent.
    daemon.call("harness_start", start("session", "auto"));
    let (calls, _) = play_mcp_turn(&mut daemon, "session", Some("task"));
    assert_eq!((called(&calls).len(), cards(&calls)), (3, 2));
    daemon.call("harness_start", start("refused", "auto"));
    let (calls, output) = play_mcp_turn(&mut daemon, "refused", None);
    assert!(called(&calls).is_empty() && output.contains("did not approve"));
    // Plan: read-only tools, still asked. YOLO: no card, the rules stay.
    daemon.call("harness_start", start("plan", "plan"));
    let (calls, output) = play_mcp_turn(&mut daemon, "plan", Some("once"));
    assert_eq!((called(&calls), cards(&calls)), (vec!["echo".into()], 1));
    assert!(output.contains("Plan mode"), "{output}");
    daemon.call("harness_start", start("full", "full"));
    let (calls, output) = play_mcp_turn(&mut daemon, "full", None);
    assert_eq!((called(&calls).len(), cards(&calls)), (3, 0));
    assert!(output.contains("permission rules"), "{output}");
}

/// A server that can run the project's code: its start is asked, whatever the answer's scope
/// it is asked again by the next one, a refusal starts nothing, and Full access asks nothing.
#[test]
fn a_server_that_runs_the_projects_code_starts_once_the_user_allows_it() {
    let script = "mcp list project; mcp call project echo '{\"a\": 1}'; echo end";
    let trial = Trial::new(json!({"steps": [{"command": script}, {"text": "Done."}]}));
    let mut daemon = trial.start();
    daemon.call("subscribe", Value::Null);
    daemon.call("harness_mcp_serve", Value::Null);
    let mut run = |task: &str, mode: &str, scope: Option<&str>| {
        daemon.call(
            "harness_start",
            json!({"taskId": task, "repo": trial.project(), "engine": "claude-bash",
                "placement": "folder", "permissionMode": mode, "consigne": "Use bash"}),
        );
        let (calls, output) = play_mcp_turn(&mut daemon, task, scope);
        let of = |key: &str| calls.iter().filter(|c| c.get(key).is_some()).count();
        (of("start"), of("card"), of("tool"), calls, output)
    };
    let (starts, cards, called, calls, output) = run("asked", "auto", Some("task"));
    assert_eq!((starts, cards, called), (1, 1, 1), "{calls:?}");
    let shown = json!({"server": "project", "command": ["node", "./s.js"]});
    assert_eq!(calls[0]["start"], shown);
    assert!(output.contains("echo (read-only)") && output.contains("got {\"a\":1}"));
    let (starts, cards, called, _, output) = run("refused", "auto", None);
    assert_eq!((starts, cards, called), (2, 0, 0));
    assert!(output.contains("did not allow this server to start") && output.contains("end"));
    let (starts, cards, called, _, _) = run("full", "full", None);
    assert_eq!((starts, cards, called), (0, 0, 1));
}

#[test]
fn the_time_an_mcp_card_waits_is_not_the_command_s() {
    let trial = Trial::new(json!({"steps": [
        {"command": "mcp call tools send '{}'; echo end", "input": {"async_after": 3}},
        {"text": "Done."}
    ]}));
    let mut daemon = trial.start();
    daemon.call("subscribe", Value::Null);
    daemon.call("harness_mcp_serve", Value::Null);
    daemon.call("harness_start", auto(&trial, "slow"));
    let slow = Duration::from_secs(5);
    let (_, output) = play_slow_mcp_turn(&mut daemon, "slow", Some("once"), slow);
    assert!(output.starts_with("got {}\nend\n"), "{output}");
}

/// A command killed while its card waits takes the card away, the turn going on: the user's
/// answer that comes after calls nothing.
#[test]
fn a_killed_mcp_command_takes_its_card_away_and_a_late_answer_calls_nothing() {
    let command = "mcp call tools send '{}' & until [ -e carded ]; do sleep 0.05; done; \
        kill $!; wait; echo killed; sleep 2; echo end";
    let trial = Trial::new(json!({"steps": [{"command": command}, {"text": "Done."}]}));
    let mut daemon = trial.start();
    daemon.call("subscribe", Value::Null);
    daemon.call("harness_mcp_serve", Value::Null);
    daemon.call("harness_start", auto(&trial, "killed"));
    let (mut output, mut started, mut late) = (String::new(), false, Value::Null);
    loop {
        let event = daemon.event();
        match (event["type"].as_str(), event["state"].as_str()) {
            (Some("mcpRequest"), _) => {
                let result = match event["request"]["op"].as_str().unwrap() {
                    "servers" => json!({"servers": [{"name": "tools"}]}),
                    "memory" => json!({"enabled": false}),
                    "skills" => json!({"skills": []}),
                    "hooks" => json!({"allowed": 0}),
                    "decide" => json!({"rule": null, "readOnly": false}),
                    "cancel" => continue,
                    op => panic!("{op} after its command was killed"),
                };
                daemon.call(
                    "harness_mcp_reply",
                    json!({"id": event["id"], "result": result}),
                );
            }
            (Some("card"), _) => {
                // The command is killed once its card is open; the user answers after.
                fs::write(trial.project().join("carded"), "").unwrap();
                std::thread::sleep(Duration::from_millis(1500));
                let allow =
                    json!({"cardId": event["card"]["id"], "decision": "allow", "scope": "once"});
                late = daemon.reply("harness_answer", allow);
            }
            (Some("entries"), _) => {
                for entry in event["entries"].as_array().unwrap() {
                    if let Some(text) = entry["content"][0]["output"].as_str() {
                        output.push_str(text);
                    }
                }
            }
            (Some("status"), Some("running")) => started = true,
            (Some("status"), Some("idle")) if started => break,
            _ => {}
        }
    }
    assert!(late["error"].is_string(), "{late}");
    assert!(output.contains("killed\nend\n"), "{output}");
}

/// The same answered at once, before the next heartbeat, and for the turn: the call is not
/// made, and the grant holds for no other call (the proxy confirms its command first).
#[test]
fn a_turn_grant_to_a_killed_mcp_command_calls_nothing_and_holds_for_no_other() {
    let command = "mcp call tools send '{}' & until [ -e carded ]; do sleep 0.01; done; \
        kill $!; touch killed; sleep 1; mcp call tools send '{\"n\":2}' 2>&1; echo end";
    let trial = Trial::new(json!({"steps": [{"command": command}, {"text": "Done."}]}));
    let mut daemon = trial.start();
    daemon.call("subscribe", Value::Null);
    daemon.call("harness_mcp_serve", Value::Null);
    daemon.call("harness_start", auto(&trial, "raced"));
    let (mut output, mut started, mut cards) = (String::new(), false, Vec::new());
    loop {
        let event = daemon.event();
        match (event["type"].as_str(), event["state"].as_str()) {
            (Some("mcpRequest"), _) => {
                let result = match event["request"]["op"].as_str().unwrap() {
                    "servers" => json!({"servers": [{"name": "tools"}]}),
                    "memory" => json!({"enabled": false}),
                    "skills" => json!({"skills": []}),
                    "hooks" => json!({"allowed": 0}),
                    "decide" => json!({"rule": null, "readOnly": false}),
                    "cancel" => continue,
                    op => panic!("{op}: {}", event["request"]),
                };
                daemon.call(
                    "harness_mcp_reply",
                    json!({"id": event["id"], "result": result}),
                );
            }
            (Some("card"), _) => {
                let card = &event["card"];
                cards.push(card["input"]["arguments"].clone());
                let answer = if cards.len() == 1 {
                    fs::write(trial.project().join("carded"), "").unwrap();
                    let killed = trial.project().join("killed");
                    while !killed.exists() {
                        std::thread::sleep(Duration::from_millis(2));
                    }
                    json!({"cardId": card["id"], "decision": "allow", "scope": "turn"})
                } else {
                    json!({"cardId": card["id"], "decision": "deny", "scope": "once"})
                };
                let _ = daemon.reply("harness_answer", answer);
            }
            (Some("entries"), _) => {
                for entry in event["entries"].as_array().unwrap() {
                    if let Some(text) = entry["content"][0]["output"].as_str() {
                        output.push_str(text);
                    }
                }
            }
            (Some("status"), Some("running")) => started = true,
            (Some("status"), Some("idle")) if started => break,
            _ => {}
        }
    }
    assert_eq!(cards, [json!({}), json!({"n": 2})], "{output}");
    assert!(output.contains("end\n"), "{output}");
}

#[test]
fn stopping_the_turn_takes_its_mcp_card_away_and_calls_nothing() {
    let trial = Trial::new(json!({"steps": [{"command": "mcp call tools send '{}'"}]}));
    let mut daemon = trial.start();
    daemon.call("subscribe", Value::Null);
    daemon.call("harness_mcp_serve", Value::Null);
    daemon.call(
        "harness_start",
        json!({"taskId": "stopped", "repo": trial.project(), "engine": "claude-bash",
            "placement": "folder", "permissionMode": "auto", "consigne": "Use bash"}),
    );
    let mut card = Value::Null;
    loop {
        let event = daemon.event();
        match event["type"].as_str() {
            Some("mcpRequest") => {
                let result = match event["request"]["op"].as_str().unwrap() {
                    "servers" => json!({"servers": [{"name": "tools"}]}),
                    "memory" => json!({"enabled": false}),
                    "skills" => json!({"skills": []}),
                    "hooks" => json!({"allowed": 0}),
                    "decide" => json!({"rule": null, "readOnly": false}),
                    "cancel" => continue,
                    op => panic!("{op} without the user's agreement"),
                };
                daemon.call(
                    "harness_mcp_reply",
                    json!({"id": event["id"], "result": result}),
                );
            }
            Some("card") => {
                card = event["card"]["id"].clone();
                daemon.call("harness_stop", json!({"taskId": "stopped"}));
            }
            Some("cardClosed") => {
                assert_eq!(event["cardId"], card);
                break;
            }
            _ => {}
        }
    }
    // Too late: the answer reaches nobody.
    let late = daemon.reply(
        "harness_answer",
        json!({"cardId": card, "decision": "allow", "scope": "once"}),
    );
    assert!(late["error"].is_string(), "{late}");
}

/// What a message of a full composer carries: files, the fast tier, an account and its folder;
/// and what a client that starts again reads of the session: its mode, its model, its login.
#[test]
fn a_message_carries_files_the_fast_tier_and_an_account_that_a_restart_remembers() {
    let script = json!({"steps": [{"command": "cat .orcharness-attachments/*/notes.txt"}, {"text": "Done."}],
        "steps2": [{"text": "Again."}]});
    let trial = Trial::new(script);
    let work = trial.0.join("accounts/work");
    fs::create_dir_all(&work).unwrap();
    let mut daemon = trial.start();
    let status = daemon.call("harness_status", Value::Null);
    assert_eq!(status["composerProtocol"], 1);
    let engines = json!(["claude-bash", "codex", "grok"]);
    assert_eq!(status["accountEngines"], engines);
    daemon.call("subscribe", Value::Null);
    let seen = |turn: usize| -> Value {
        let seen = fs::read_to_string(trial.0.join("seen.jsonl")).unwrap();
        serde_json::from_str(seen.lines().nth(turn - 1).unwrap()).unwrap()
    };
    let fast = |seen: &Value| {
        let args = seen["args"].as_array().unwrap();
        args.windows(2)
            .any(|pair| pair[0] == "--settings" && pair[1] == r#"{"fastMode":true}"#)
    };
    let message = |text: &str, more: Value| {
        let mut params = json!({"taskId": "full", "repo": trial.project(), "engine": "claude-bash",
            "placement": "folder", "permissionMode": "plan", "consigne": text, "model": "opus",
            "effort": "low"});
        let more = more.as_object().unwrap().clone();
        params.as_object_mut().unwrap().extend(more);
        params
    };

    daemon.call(
        "harness_start",
        message(
            "",
            json!({"fast": "fast", "account": "work", "accountHome": work,
            "attachments": [{"name": "notes.txt", "content": "data:text/plain;base64,am9pbmVk"}]}),
        ),
    );
    let (_, entries) = daemon.finish_turn("full");
    let text = entries.iter().map(Value::to_string).collect::<String>();
    assert!(text.contains("joined"), "the model reads the file: {text}");
    let first = seen(1);
    assert!(fast(&first), "{first}");
    assert_eq!(first["config_dir"], json!(work));
    let user = daemon.call("harness_transcript", json!({"taskId": "full"}));
    let user = user[0]["content"][0]["text"].as_str().unwrap().to_owned();
    assert!(
        user.starts_with("Look at the files attached by the user"),
        "{user}"
    );

    // A client that comes back after a restart.
    drop(daemon);
    let mut daemon = trial.start();
    daemon.call("subscribe", Value::Null);
    let journal = daemon.call("harness_journal", json!({"taskId": "full"}));
    let of = |kind: &str| {
        let events = journal.as_array().unwrap();
        events.iter().find(|e| e["kind"] == kind).unwrap()["payload"].clone()
    };
    assert_eq!(of("task.created")["permissionMode"], "plan");
    assert_eq!(of("task.created")["account"], "work");
    assert_eq!(
        of("task.model_selected"),
        json!({"engine": "claude-bash", "model": "opus", "effort": "low", "fast": "fast"})
    );
    // The session keeps its login; a tier is never kept by omission.
    daemon.call("harness_resume", message("Again", json!({})));
    daemon.finish_turn("full");
    let second = seen(2);
    assert!(
        !fast(&second) && second["config_dir"] == json!(work),
        "{second}"
    );
    let resumed = |seen: &Value| {
        seen["args"]
            .as_array()
            .unwrap()
            .contains(&json!("--resume"))
    };
    assert!(resumed(&second), "{second}");

    // Another login starts another thread of the engine, and the transcript says so.
    daemon.call("harness_send", message("Back", json!({"account": "cli"})));
    let (_, entries) = daemon.finish_turn("full");
    let third = seen(3);
    assert!(third["config_dir"].is_null() && !resumed(&third), "{third}");
    let text = entries.iter().map(Value::to_string).collect::<String>();
    assert!(text.contains("claude-bash:work>claude-bash:cli"), "{text}");

    // An account without its folder, or whose folder is gone, never runs on another one.
    let without = daemon.reply("harness_send", message("No", json!({"account": "work"})));
    assert!(
        without["error"].as_str().unwrap().contains("folder"),
        "{without}"
    );
    let gone = json!({"account": "old", "accountHome": trial.0.join("accounts/old")});
    let gone = daemon.reply("harness_send", message("No", gone));
    assert!(gone["error"].as_str().unwrap().contains("gone"), "{gone}");
}

/// A sound joined to a message goes to a Codex model that listens. Another one, which would take it
/// without a word and not hear it, gets the text that names the file.
#[test]
fn a_joined_sound_reaches_only_a_codex_model_that_listens() {
    let trial = Trial::new(json!({}));
    trial.install("codex", "fake_codex.py");
    fs::create_dir_all(trial.0.join("home/.codex")).unwrap();
    fs::write(trial.0.join("home/.codex/auth.json"), "{}").unwrap();
    fs::write(trial.0.join("scenario.json"), r#"[{"answer": "Done"}]"#).unwrap();
    let mut daemon = trial.start();
    daemon.call("subscribe", Value::Null);
    let url = "data:audio/wav;base64,UklGRgQAAABXQVZF";
    let mut input = |task: &str| -> Vec<Value> {
        daemon.call(
            "harness_start",
            json!({"taskId": task, "repo": trial.project(), "engine": "codex",
            "placement": "folder", "permissionMode": "plan", "consigne": "Listen", "attachments": [
                {"name": "recording.wav", "content": url},
                {"name": "false.wav", "content": "data:audio/wav;base64,YWJj"}]}),
        );
        let (status, _) = daemon.finish_turn(task);
        assert!(status["error"].is_null(), "{status}");
        let log = fs::read_to_string(trial.0.join("codex.log")).unwrap();
        let rows = log.lines().map(|row| serde_json::from_str(row).unwrap());
        let mut sent = rows.filter(|row: &Value| row.get("input").is_some());
        let last = sent.next_back();
        last.unwrap()["input"].as_array().unwrap().clone()
    };
    let deaf = input("deaf");
    assert_eq!(deaf.len(), 1, "{deaf:?}");
    assert!(deaf[0]["text"].as_str().unwrap().contains("/recording.wav"));

    fs::write(trial.0.join("hears"), "").unwrap();
    let heard = input("hears");
    assert_eq!(heard[0]["type"], "text");
    assert_eq!(heard[1..], [json!({"type": "audio", "url": url})]);
}

/// Codex runs on an account of the client in that account's home, where it reads and renews the
/// login itself; all it keeps of the session elsewhere is the session's own. The CLI's login is
/// reached by a link. A deleted session leaves nothing in the account, and no other's goes.
#[test]
fn a_codex_session_runs_on_the_home_of_an_account_and_leaves_nothing_there() {
    let trial = Trial::new(json!({}));
    trial.install("codex", "fake_codex.py");
    let work = trial.0.join("accounts/work");
    fs::create_dir_all(&work).unwrap();
    fs::create_dir_all(trial.0.join("home/.codex")).unwrap();
    fs::write(trial.0.join("home/.codex/auth.json"), "{}").unwrap();
    fs::write(trial.0.join("options.json"), r#"{"keep": true}"#).unwrap();
    fs::write(trial.0.join("scenario.json"), r#"[{"answer": "Done"}]"#).unwrap();
    let mut daemon = trial.start();
    daemon.call("subscribe", Value::Null);
    let message = |task: &str, more: Value| {
        let mut params = json!({"taskId": task, "repo": trial.project(), "engine": "codex",
            "placement": "folder", "permissionMode": "plan", "consigne": "Hello"});
        let more = more.as_object().unwrap().clone();
        params.as_object_mut().unwrap().extend(more);
        params
    };
    let on_work = json!({"account": "work", "accountHome": work});
    // The runs of `app-server`, oldest first.
    let runs = || -> Vec<Value> {
        let log = fs::read_to_string(trial.0.join("codex.log")).unwrap();
        let rows = log.lines().map(|row| serde_json::from_str(row).unwrap());
        rows.filter(|row: &Value| row.get("argv").is_some())
            .collect()
    };
    let says = |run: &Value, setting: &str| {
        let args = run["argv"].as_array().unwrap();
        args.iter()
            .any(|arg| arg.as_str().unwrap().starts_with(setting))
    };
    let kept = || -> usize {
        fs::read_dir(work.join("sessions/2026/12/28")).map_or(0, |found| found.count())
    };

    for task in ["one", "two"] {
        daemon.call("harness_start", message(task, on_work.clone()));
        let (status, _) = daemon.finish_turn(task);
        assert!(status["error"].is_null(), "{status}");
        let run = runs().pop().unwrap();
        assert_eq!(run["home"], json!(work));
        let store = if cfg!(target_os = "macos") {
            "keyring"
        } else {
            "file"
        };
        assert!(
            says(&run, &format!("cli_auth_credentials_store=\"{store}\"")),
            "{run}"
        );
        let data = trial.data();
        let own = format!("sqlite_home=\"{}", data.to_str().unwrap());
        assert!(says(&run, &own), "{run}");
    }
    assert!(!work.join("auth.json").exists() && kept() == 4);
    let journal = daemon.call("harness_journal", json!({"taskId": "one"}));
    let created = journal
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["kind"] == "task.created");
    assert_eq!(created.unwrap()["payload"]["account"], "work");

    // Back to the CLI's login: another thread, in the session's folder, on a link to that login.
    daemon.call("harness_send", message("one", json!({"account": "cli"})));
    let (_, entries) = daemon.finish_turn("one");
    let text = entries.iter().map(Value::to_string).collect::<String>();
    assert!(text.contains("codex:work>codex:cli"), "{text}");
    let run = runs().pop().unwrap();
    let own = PathBuf::from(run["home"].as_str().unwrap());
    assert!(own.starts_with(trial.data()) && says(&run, "cli_auth_credentials_store=\"file\""));
    for name in ["auth.json", "auth.lock"] {
        let login = trial.0.join("home/.codex").join(name);
        assert_eq!(fs::read_link(own.join(name)).unwrap(), login);
    }

    daemon.call("harness_delete", json!({"taskId": "one"}));
    assert_eq!(kept(), 2, "the other session keeps its own");
    daemon.call("harness_delete", json!({"taskId": "two"}));
    assert_eq!(kept(), 0);
    assert!(work.is_dir() && trial.0.join("home/.codex/auth.json").is_file());
}

/// Grok reads and renews the login where it is: in the home of an account of the client, else in
/// the CLI's own. Nothing of it is linked nor copied into the folder of the run.
#[test]
fn a_grok_session_is_given_the_login_of_an_account_where_it_is() {
    let trial = Trial::new(json!({}));
    trial.grok();
    let work = trial.0.join("accounts/work");
    fs::create_dir_all(&work).unwrap();
    let mut daemon = trial.start();
    daemon.call("subscribe", Value::Null);
    let message = |more: Value| {
        let mut params = json!({"taskId": "g", "repo": trial.project(), "engine": "grok",
            "placement": "folder", "permissionMode": "auto", "consigne": "Hello"});
        let more = more.as_object().unwrap().clone();
        params.as_object_mut().unwrap().extend(more);
        params
    };
    let on_work = json!({"account": "work", "accountHome": work});
    daemon.call("harness_start", message(on_work.clone()));
    let (status, _) = daemon.finish_turn("g");
    let error = status["error"].as_str().unwrap_or_default();
    assert!(error.contains("signed out"), "{status}");

    fs::write(work.join("auth.json"), "{}").unwrap();
    for (more, login) in [
        (on_work, work.join("auth.json")),
        (
            json!({"account": "cli"}),
            trial.0.join("home/.grok/auth.json"),
        ),
    ] {
        daemon.call("harness_send", message(more));
        let (status, _) = daemon.finish_turn("g");
        assert!(status["error"].is_null(), "{status}");
        let given = fs::read_to_string(trial.0.join("grok-auth.log")).unwrap();
        assert_eq!(given.lines().last(), login.to_str());
    }
}

/// A used-up subscription says so in `turn.failed`, as Kernel does; another failure does not.
#[test]
fn a_turn_refused_by_a_used_up_window_says_which_one_and_until_when() {
    let words = "You've hit your weekly limit · resets Nov 30, 4am";
    let used_up = json!({"error": "rate_limit", "status": 429, "text": words,
        "rejected": {"rateLimitType": "seven_day", "resetsAt": 1_900_000_000}});
    let busy = json!({"error": "rate_limit", "status": 429, "text": "API Error: 429"});
    for (fail, refusal) in [
        (
            used_up,
            json!({"kind": "quota", "limit": "seven_day", "resetsAtMs": 1_900_000_000_000_i64}),
        ),
        (busy, Value::Null),
    ] {
        let trial = Trial::new(json!({"steps": [{"fail": fail}]}));
        let mut daemon = trial.start();
        daemon.call("subscribe", Value::Null);
        start_turn(&mut daemon, &trial.project(), "refused");
        let (idle, entries) = daemon.finish_turn("refused");
        assert!(idle["error"].is_string(), "{idle}");
        let failed = json!({"taskId": "refused", "kind": "turn.failed"});
        let failed = daemon.call("harness_journal", failed);
        assert_eq!(failed[0]["turn"], 1);
        assert_eq!(failed[0]["payload"]["refusal"], refusal, "{failed}");
        let told = entries.iter().map(Value::to_string).collect::<String>();
        assert_eq!(told.contains("weekly limit"), !refusal.is_null(), "{told}");
    }
}

/// A deleted session leaves nothing: its record, its own folder or worktree, and what Claude
/// Code kept of it. The project and the other sessions stay, and nothing comes back. A worktree
/// that holds unfinished work is the exception: it stays.
#[test]
fn a_deleted_session_leaves_nothing_and_never_touches_the_project() {
    let scenario = json!({"steps": [{"command": "echo made > made.txt; \
        test ! -e slow.txt || sleep 60"}, {"text": "Finished."}]});
    let trial = Trial::new(scenario);
    let project = trial.project();
    let mut rpc = trial.start();
    rpc.call("subscribe", Value::Null);
    let status = rpc.call("harness_status", Value::Null);
    assert_eq!(status["deleteProtocol"], 2);
    assert_eq!(status["subagentsProtocol"], 1);
    let git = |args: &[&str]| {
        let out = Command::new("git")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .args(["-c", "user.name=t", "-c", "user.email=t@example.invalid"])
            .current_dir(&project)
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success(), "{args:?}: {out:?}");
        String::from_utf8(out.stdout).unwrap()
    };
    git(&["init", "-q"]);
    fs::write(project.join("kept.txt"), "mine\n").unwrap();
    git(&["add", "."]);
    git(&["commit", "-qm", "Initial"]);
    let data = trial.data();
    let sessions = || {
        let mut names: Vec<_> = fs::read_dir(&data)
            .unwrap()
            .flatten()
            .filter(|entry| entry.path().join("session.json").is_file())
            .map(|entry| entry.file_name().into_string().unwrap())
            .collect();
        names.sort();
        names
    };
    let play = |rpc: &mut Daemon, task: &str, place: Value| {
        let before = sessions();
        let mut call = json!({"taskId": task, "consigne": "Go", "permissionMode": "auto"});
        call.as_object_mut()
            .unwrap()
            .extend(place.as_object().unwrap().clone());
        rpc.call("harness_start", call);
        let (idle, _) = rpc.finish_turn(task);
        assert!(idle["error"].is_null(), "{idle}");
        let id = sessions().into_iter().find(|id| !before.contains(id));
        id.expect("a new session")
    };
    let kept = play(
        &mut rpc,
        "kept",
        json!({"repo": project, "placement": "folder"}),
    );
    let in_place = play(
        &mut rpc,
        "in-place",
        json!({"repo": project, "placement": "folder"}),
    );
    let apart = play(
        &mut rpc,
        "apart",
        json!({"repo": project, "placement": "worktree"}),
    );
    let clean = play(
        &mut rpc,
        "clean",
        json!({"repo": project, "placement": "worktree"}),
    );
    let ahead = play(
        &mut rpc,
        "ahead",
        json!({"repo": project, "placement": "worktree"}),
    );
    let alone = play(&mut rpc, "alone", json!({}));

    let history = trial.0.join("home/.claude/projects/-project");
    fs::create_dir_all(&history).unwrap();
    for id in [&kept, &in_place, &apart, &clean, &ahead, &alone] {
        fs::write(history.join(format!("{id}.jsonl")), "{}\n").unwrap();
        fs::create_dir(history.join(id)).unwrap();
    }
    let worktrees = trial.0.join("project.worktrees");
    let scratch = data.join("scratch").join(&alone);
    assert!(worktrees.join(format!("bash-{apart}/made.txt")).is_file());
    assert!(scratch.join("made.txt").is_file());
    fs::remove_file(worktrees.join(format!("bash-{clean}/made.txt"))).unwrap();
    // Committed by its owner, but on no branch.
    let detached = worktrees.join(format!("bash-{ahead}"));
    let detached = detached.to_str().unwrap();
    git(&["-C", detached, "add", "."]);
    git(&["-C", detached, "commit", "-qm", "Made"]);

    for (task, stays) in [
        ("in-place", None),
        (
            "apart",
            Some((&apart, "it has uncommitted files: made.txt")),
        ),
        ("clean", None),
        (
            "ahead",
            Some((&ahead, "it has commits that are on no branch")),
        ),
        ("alone", None),
    ] {
        let answer = rpc.call("harness_delete", json!({"taskId": task}));
        let told = stays.map_or(Value::Null, |(id, reason)| {
            let path = worktrees.join(format!("bash-{id}"));
            match reason.contains("files") {
                true => json!({"path": path, "code": "files", "reason": reason,
                        "files": ["made.txt"]}),
                false => json!({"path": path, "code": "commits", "reason": reason}),
            }
        });
        assert_eq!(answer["keptCopy"], told, "{task}: {answer}");
        // Asked twice, it changes nothing.
        let again = rpc.call("harness_delete", json!({"taskId": task}));
        assert_eq!(again, answer, "{task}");
        let gone = rpc.reply("harness_transcript", json!({"taskId": task}));
        assert!(gone.get("error").is_some(), "{gone}");
    }
    assert_eq!(sessions(), std::slice::from_ref(&kept));
    assert!(!scratch.exists());
    assert!(!worktrees.join(format!("bash-{clean}")).exists());
    assert!(worktrees.join(format!("bash-{apart}/made.txt")).is_file());
    assert!(worktrees.join(format!("bash-{ahead}/made.txt")).is_file());
    assert_eq!(git(&["worktree", "list"]).lines().count(), 3);
    let mut left: Vec<_> = fs::read_dir(&history)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    left.sort();
    assert_eq!(left, [kept.clone(), format!("{kept}.jsonl")]);
    assert_eq!(
        fs::read_to_string(project.join("kept.txt")).unwrap(),
        "mine\n"
    );
    assert!(project.join("made.txt").is_file());

    // A running turn is stopped first.
    fs::write(project.join("slow.txt"), "").unwrap();
    rpc.call(
        "harness_start",
        json!({"taskId": "busy", "repo": project, "placement": "folder",
            "consigne": "Go", "permissionMode": "auto"}),
    );
    std::thread::sleep(Duration::from_secs(1));
    let asked = Instant::now();
    assert!(
        rpc.call("harness_delete", json!({"taskId": "busy"}))
            .is_null()
    );
    assert!(asked.elapsed() < Duration::from_secs(14));
    assert_eq!(sessions(), [kept]);

    // Nothing comes back with the next daemon.
    drop(rpc.input.take());
    rpc.child.wait().unwrap();
    let mut rpc = trial.start();
    let tasks = rpc.call("subscribe", Value::Null)["tasks"].clone();
    assert_eq!(tasks.as_array().unwrap().len(), 1, "{tasks}");
    assert_eq!(tasks[0]["taskId"], "kept");
}

/// The Stop, or a deletion, asked while the engine starts: nothing is awaited from it.
#[test]
fn a_turn_stopped_as_its_engine_starts_ends_at_once_and_says_so() {
    let trial = Trial::new(json!({"hang_init": true, "steps": [{"text": "never"}]}));
    let mut rpc = trial.start();
    rpc.call("subscribe", Value::Null);
    let task = json!({"taskId": "early", "repo": trial.project(), "placement": "folder",
        "consigne": "Go", "permissionMode": "auto"});
    rpc.call("harness_start", task);
    let log = trial.0.join("log.jsonl");
    let deadline = Instant::now() + Duration::from_secs(20);
    while !fs::read_to_string(&log).is_ok_and(|log| log.contains("initialize")) {
        assert!(Instant::now() < deadline, "the engine did not start");
        std::thread::sleep(Duration::from_millis(20));
    }
    let asked = Instant::now();
    rpc.call("harness_stop", json!({"taskId": "early"}));
    assert!(asked.elapsed() < Duration::from_secs(15), "{asked:?}");
    let thread = rpc.call("harness_transcript", json!({"taskId": "early"}));
    let kinds = |entry: &Value| entry["content"][0]["kind"].clone();
    let told: Vec<_> = thread.as_array().unwrap().iter().map(kinds).collect();
    assert_eq!(told, [Value::Null, json!("turn.interrupted")], "{thread}");
}

/// Whatever the Stop cuts before the engine has its message, the sandbox's own check included, is
/// no breakdown: the session says that it was interrupted, and the engine never heard of it.
#[test]
fn a_stop_at_any_moment_before_the_engine_starts_is_an_interruption() {
    let trial = Trial::new(json!({"hang_init": true, "steps": [{"text": "never"}]}));
    let mut rpc = trial.start();
    for (n, wait) in [0, 10, 40, 80, 120, 180, 250, 400].into_iter().enumerate() {
        let task = format!("early-{n}");
        rpc.call(
            "harness_start",
            json!({"taskId": task, "repo": trial.project(), "placement": "folder",
                "consigne": "Go", "permissionMode": "auto"}),
        );
        std::thread::sleep(Duration::from_millis(wait));
        let asked = Instant::now();
        rpc.call("harness_interrupt", json!({"taskId": task}));
        let took = asked.elapsed();
        assert!(took < Duration::from_secs(8), "{wait} ms: {took:?}");
        let failed = json!({"taskId": task, "kind": "turn.failed"});
        assert_eq!(rpc.call("harness_journal", failed), json!([]), "{wait} ms");
        let thread = rpc.call("harness_transcript", json!({"taskId": task}));
        let kinds = |entry: &Value| entry["content"][0]["kind"].clone();
        let told: Vec<_> = thread.as_array().unwrap().iter().map(kinds).collect();
        assert_eq!(
            told,
            [Value::Null, json!("turn.interrupted")],
            "{wait} ms: {thread}"
        );
    }
    let log = fs::read_to_string(trial.0.join("log.jsonl")).unwrap_or_default();
    assert!(!log.contains("\"prompt\""), "{log}");
}

/// The next frame that answers `id`, or an event that `wanted` accepts.
fn frame(rpc: &mut Daemon, wanted: impl Fn(&Value) -> bool) -> Value {
    loop {
        let frame = rpc.next();
        if wanted(&frame) {
            return frame;
        }
    }
}

/// A Stop waits for its turn: the client's other calls, and its other sessions, do not.
#[test]
fn a_stop_that_takes_time_keeps_no_other_call_waiting() {
    let trial = Trial::new(json!({
        // Deaf to the interrupt: its turn ends once the harness gives up on it.
        "steps": [{"hang": true, "started": true}],
    }));
    let mut rpc = trial.start();
    rpc.call("subscribe", Value::Null);
    let start = |task: &str| {
        json!({"taskId": task, "repo": trial.project(), "placement": "folder",
            "consigne": "Go", "permissionMode": "auto"})
    };
    rpc.call("harness_start", start("slow"));
    let log = trial.0.join("log.jsonl");
    let deadline = Instant::now() + Duration::from_secs(20);
    while !fs::read_to_string(&log).is_ok_and(|log| log.contains("\"prompt\"")) {
        assert!(Instant::now() < deadline, "the turn did not start");
        std::thread::sleep(Duration::from_millis(20));
    }
    for method in ["harness_interrupt", "harness_stop", "harness_delete"] {
        rpc.ask(method, json!({"taskId": "slow"}));
    }
    let asked = Instant::now();
    assert_eq!(rpc.call("harness_status", Value::Null)["available"], true);
    let thread = rpc.call("harness_transcript", json!({"taskId": "slow"}));
    assert_eq!(thread.as_array().unwrap().len(), 1, "{thread}");
    rpc.call("harness_start", start("other"));
    let listed = rpc.call("subscribe", Value::Null)["tasks"].clone();
    let took = asked.elapsed();
    assert!(took < Duration::from_secs(8), "{took:?}");
    let states: Vec<_> = listed
        .as_array()
        .unwrap()
        .iter()
        .map(|t| &t["state"])
        .collect();
    assert_eq!(states, ["running", "running"], "{listed}");
}

/// A client frozen in the middle of a turn, its streams still open: its Stop is heard at once, a
/// session of another project goes on, and once it reads again it missed nothing.
#[test]
fn a_client_that_no_longer_reads_holds_no_session_and_misses_nothing() {
    let long = |n: usize| json!({"command": format!("true {n} {}", "x".repeat(32 * 1024))});
    let mut steps: Vec<Value> = (0..12).map(long).collect();
    steps.push(json!({"command": "touch began; sleep 60; touch too-late"}));
    let trial = Trial::new(json!({ "steps": steps }));
    let mut rpc = trial.start();
    rpc.call("subscribe", Value::Null);
    start_turn(&mut rpc, &trial.project(), "deaf");
    // Several times what the pipe holds is said from here on.
    rpc.deaf.store(true, Ordering::Release);
    let until = |what: &str, done: &dyn Fn() -> bool| {
        let deadline = Instant::now() + Duration::from_secs(20);
        while !done() {
            assert!(Instant::now() < deadline, "{what}");
            std::thread::sleep(Duration::from_millis(20));
        }
    };
    until("the turn did not go on", &|| {
        trial.project().join("began").exists()
    });
    rpc.ask("harness_stop", json!({"taskId": "deaf"}));
    let stop = rpc.id;
    let over = |folder: fs::DirEntry| {
        let record = fs::read_to_string(folder.path().join("session.json")).ok()?;
        let record: Value = serde_json::from_str(&record).ok()?;
        (record["taskId"] == "deaf" && record["running"] == false).then_some(())
    };
    until("the Stop was not heard", &|| {
        let sessions = fs::read_dir(trial.data()).unwrap();
        sessions.flatten().find_map(over).is_some()
    });
    // Another one starts and runs.
    let other = trial.0.join("other");
    fs::create_dir(&other).unwrap();
    rpc.ask(
        "harness_start",
        json!({"taskId": "other", "repo": other, "engine": "claude-bash", "placement": "folder",
            "permissionMode": "full", "consigne": "Use bash"}),
    );
    until("the other session did not run", &|| {
        other.join("began").exists()
    });
    rpc.deaf.store(false, Ordering::Release);
    let (mut commands, mut idle, mut stopped) = (Vec::new(), false, false);
    while !(idle && stopped) {
        let frame = rpc.next();
        stopped |= frame["id"] == stop && frame.get("error").is_none();
        let event = &frame["event"];
        if event["taskId"] != "deaf" {
            continue;
        }
        idle |= event["state"] == "idle";
        for entry in event["entries"].as_array().into_iter().flatten() {
            if let Some(command) = entry["content"][0]["input"]["command"].as_str() {
                commands.push(command.to_owned());
            }
        }
    }
    let asked: Vec<&str> = steps
        .iter()
        .filter_map(|step| step["command"].as_str())
        .collect();
    assert!(commands == asked, "{} of {}", commands.len(), asked.len());
    assert!(!trial.project().join("too-late").exists());
}

/// The client that holds the MCP servers is asked for them as a turn starts. Its answer may come
/// behind its Stop, or not at all: the turn ends all the same.
#[test]
fn a_stop_does_not_wait_for_the_clients_mcp_servers() {
    for answers in [true, false] {
        let trial = Trial::new(json!({"steps": [{"text": "never"}]}));
        let mut rpc = trial.start();
        rpc.call("subscribe", Value::Null);
        rpc.call("harness_mcp_serve", Value::Null);
        rpc.ask(
            "harness_start",
            json!({"taskId": "early", "repo": trial.project(), "placement": "folder",
                "consigne": "Go", "permissionMode": "auto"}),
        );
        let asked = frame(&mut rpc, |f| f["event"]["type"] == "mcpRequest");
        let stopped = Instant::now();
        rpc.ask("harness_interrupt", json!({"taskId": "early"}));
        if answers {
            let servers = json!({"id": asked["event"]["id"], "result": {"servers": []}});
            rpc.ask("harness_mcp_reply", servers);
        }
        let idle = frame(&mut rpc, |f| f["event"]["state"] == "idle");
        let took = stopped.elapsed();
        assert!(took < Duration::from_secs(5), "answers {answers}: {took:?}");
        assert!(idle["event"]["error"].is_null(), "{idle}");
    }
}

/// A session with no title (it started before titles, or with nobody there) gets one at its next
/// message, for the first thing asked. A request that failed is not made again.
#[test]
fn an_untitled_session_is_titled_by_its_first_message_and_only_once() {
    for mode in ["ok", "fail"] {
        let trial = Trial::new(json!({"title": mode, "steps": [{"text": "Done."}]}));
        let mut rpc = trial.start();
        rpc.call("subscribe", Value::Null);
        let task = json!({"taskId": "old", "repo": trial.project(), "placement": "folder",
            "consigne": "Repair the titles", "permissionMode": "auto"});
        rpc.call("harness_start", task);
        assert!(rpc.finish_turn("old").0["error"].is_null());
        let title =
            |rpc: &mut Daemon| rpc.call("subscribe", Value::Null)["tasks"][0]["title"].clone();
        let asked = || {
            let log = fs::read_to_string(trial.0.join("log.jsonl")).unwrap();
            log.lines()
                .filter_map(|line| serde_json::from_str::<Value>(line).ok())
                .filter_map(|row| row.get("title_prompt").cloned())
                .collect::<Vec<_>>()
        };
        assert!(title(&mut rpc).is_null() && asked().is_empty());
        for message in ["Go on", "And again"] {
            rpc.call(
                "harness_send",
                json!({"taskId": "old", "consigne": message, "permissionMode": "auto",
                    "attended": true}),
            );
            assert!(rpc.finish_turn("old").0["error"].is_null());
            let deadline = Instant::now() + Duration::from_secs(10);
            let kind = if mode == "ok" {
                "task.title_set"
            } else {
                "task.title_generation_failed"
            };
            let call = json!({"taskId": "old", "kind": kind});
            while rpc.call("harness_journal", call.clone()) == json!([]) {
                assert!(Instant::now() < deadline, "no {kind}");
                std::thread::sleep(Duration::from_millis(20));
            }
        }
        assert_eq!(asked(), ["Repair the titles"], "{mode}");
        assert_eq!(title(&mut rpc).is_string(), mode == "ok");
    }
}
