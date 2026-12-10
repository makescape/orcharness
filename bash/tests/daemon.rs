//! The local RPC contract with a fake Claude and real Bubblewrap execution.

#![cfg(target_os = "linux")]

use serde_json::{Value, json};
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::DirBuilderExt;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

struct TrialDirectory(PathBuf);

impl Drop for TrialDirectory {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

struct Daemon(Child);

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

struct Rpc(BufReader<UnixStream>);

impl Rpc {
    fn connect(socket: &Path) -> std::io::Result<Self> {
        let stream = UnixStream::connect(socket)?;
        stream.set_read_timeout(Some(Duration::from_secs(15)))?;
        stream.set_write_timeout(Some(Duration::from_secs(15)))?;
        Ok(Self(BufReader::new(stream)))
    }

    fn read(&mut self) -> Value {
        let mut line = String::new();
        assert_ne!(self.0.read_line(&mut line).unwrap(), 0, "RPC socket closed");
        serde_json::from_str(&line).unwrap()
    }

    fn call(&mut self, method: &str, params: Value) -> Value {
        let request = json!({"id": 1, "method": method, "params": params});
        writeln!(self.0.get_mut(), "{request}").unwrap();
        let reply = self.read();
        assert_eq!(reply["id"], 1, "{method}: {reply}");
        assert!(reply.get("error").is_none(), "{method}: {reply}");
        reply.get("result").expect("missing RPC result").clone()
    }

    fn finish_turn(&mut self, task: &str) -> (Value, Option<Value>) {
        let mut started = false;
        let mut answer = None;
        loop {
            let frame = self.read();
            let event = frame.get("event").expect("expected RPC notification");
            assert_eq!(event["taskId"], task);
            match (event["type"].as_str(), event["state"].as_str()) {
                (Some("status"), Some("running")) => started = true,
                (Some("status"), Some("idle")) if started => return (event.clone(), answer),
                (Some("entries"), _) => {
                    for entry in event["entries"].as_array().unwrap() {
                        if entry["role"] == "assistant" {
                            answer = Some(entry.clone());
                        }
                    }
                }
                _ => {}
            }
        }
    }
}

#[test]
fn daemon_runs_resumes_and_stops_a_bash_session_over_rpc() {
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    // Keep the entire socket path short enough for sockaddr_un, even with a deep checkout.
    let root = Path::new("/tmp").join(format!("orch-bash-{}-{nonce}", std::process::id()));
    fs::DirBuilder::new().mode(0o700).create(&root).unwrap();
    let trial = TrialDirectory(root);
    let project = trial.0.join("project");
    let data = trial.0.join("data");
    let home = trial.0.join("home");
    fs::create_dir(&project).unwrap();
    fs::create_dir(&home).unwrap();
    let fake = trial.0.join("claude");
    fs::copy(
        concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fake_claude.py"),
        &fake,
    )
    .unwrap();
    let scenario = json!({
        "steps": [{"command": "echo first > first.txt"}, {"text": "First turn done."}],
        "steps2": [
            {"command": "if test -f resumed.txt; then touch stopping && sleep 30 && touch too-late; else cat first.txt > resumed.txt; fi"},
            {"text": "Resumed turn done."}
        ]
    });
    fs::write(trial.0.join("script.json"), scenario.to_string()).unwrap();

    let child = Command::new(env!("CARGO_BIN_EXE_orcharness-bash"))
        .arg("--data")
        .arg(&data)
        .env("ORCHARNESS_BASH_CLAUDE", &fake)
        .env("HOME", &home)
        .env_remove("CLAUDE_CODE_OAUTH_TOKEN")
        .stdin(Stdio::null())
        .spawn()
        .unwrap();
    let mut daemon = Daemon(child);
    let socket = data.join("orcharness-kerneld.sock");
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut rpc = loop {
        match Rpc::connect(&socket) {
            Ok(rpc) => break rpc,
            Err(error) => {
                assert!(
                    daemon.0.try_wait().unwrap().is_none(),
                    "daemon exited: {error}"
                );
                assert!(Instant::now() < deadline, "daemon did not listen: {error}");
                std::thread::sleep(Duration::from_millis(20));
            }
        }
    };
    let version = rpc.call("server_version", Value::Null);
    assert!(version.as_str().unwrap().starts_with("orcharness-bash "));
    let mut events = Rpc::connect(&socket).unwrap();
    assert_eq!(events.call("subscribe", Value::Null)["tasks"], json!([]));

    let task = "test-bash-rpc";
    let model = "claude-fake-rpc";
    let started = rpc.call(
        "harness_start",
        json!({
            "taskId": task, "repo": project, "engine": "claude-bash", "placement": "folder",
            "permissionMode": "full", "consigne": "Write first.txt", "model": model
        }),
    );
    assert_eq!(started["taskId"], task);
    let (idle, answer) = events.finish_turn(task);
    assert!(idle["error"].is_null(), "{idle}");
    assert_eq!(answer.unwrap()["content"][0]["text"], "First turn done.");

    let continued = rpc.call(
        "harness_send",
        json!({
            "taskId": task, "permissionMode": "full", "consigne": "Copy first.txt to resumed.txt"
        }),
    );
    assert_eq!(continued["taskId"], task);
    let (idle, answer) = events.finish_turn(task);
    assert!(idle["error"].is_null(), "{idle}");
    assert_eq!(answer.unwrap()["content"][0]["text"], "Resumed turn done.");
    assert_eq!(
        fs::read_to_string(project.join("resumed.txt")).unwrap(),
        "first\n"
    );

    let journal = rpc.call("harness_journal", json!({"taskId": task}));
    let last_turn = journal
        .as_array()
        .unwrap()
        .iter()
        .filter(|entry| entry["turn"] == 2);
    let budget = last_turn
        .clone()
        .find(|entry| entry["kind"] == "budget.usage")
        .unwrap();
    assert_eq!(
        budget["payload"]["models"][0],
        json!({
            "model": model, "input": 6, "output": 25, "cacheRead": 300, "cacheWrite": 100
        })
    );
    assert_eq!(
        last_turn
            .filter(|entry| entry["kind"] == "tool.requested")
            .count(),
        1
    );

    rpc.call(
        "harness_send",
        json!({
            "taskId": task, "permissionMode": "full", "consigne": "Start the long command"
        }),
    );
    let deadline = Instant::now() + Duration::from_secs(10);
    while !project.join("stopping").exists() {
        assert!(
            Instant::now() < deadline,
            "the long Bash command did not start"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    rpc.call("harness_stop", json!({"taskId": task}));
    let (_, answer) = events.finish_turn(task);
    assert!(
        answer.is_none(),
        "stopped turn produced an answer: {answer:?}"
    );
    assert!(!project.join("too-late").exists());
    rpc.call("harness_close", json!({"taskId": task}));
    rpc.call("server_shutdown", Value::Null);

    let deadline = Instant::now() + Duration::from_secs(10);
    let exit = loop {
        if let Some(exit) = daemon.0.try_wait().unwrap() {
            break exit;
        }
        assert!(Instant::now() < deadline, "daemon did not shut down");
        std::thread::sleep(Duration::from_millis(20));
    };
    assert!(exit.success(), "{exit}");
    assert!(!socket.exists());
}
