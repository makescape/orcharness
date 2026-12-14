//! `orcharness-bash --data <dir>` serving its Unix socket, on Linux and macOS:
//! connections that last (several requests each), several clients at once, a
//! turn with a fake Claude, and a clear refusal of a socket path too long to bind.
//! (`tests/daemon.rs` covers the Bubblewrap semantics on Linux.)

use serde_json::{Value, json};
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const SOCKET: &str = "orcharness-kerneld.sock";

struct Trial(PathBuf);

impl Drop for Trial {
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

/// A short trial folder (the socket path stays under `sockaddr_un`'s limit) with a
/// project, a home and a fake `claude` playing `scenario`.
fn trial(scenario: Value) -> Trial {
    // The clock alone can repeat across parallel tests (microseconds on macOS).
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos()
        % 1_000_000_000;
    let next = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let root = Path::new("/tmp").join(format!("obs-{}-{nonce}-{next}", std::process::id()));
    fs::create_dir(&root).unwrap();
    let trial = Trial(root.canonicalize().unwrap());
    fs::create_dir(trial.0.join("project")).unwrap();
    fs::create_dir(trial.0.join("home")).unwrap();
    let fake = trial.0.join("claude");
    fs::copy(
        concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fake_claude.py"),
        &fake,
    )
    .unwrap();
    assert!(
        Command::new("chmod")
            .arg("700")
            .arg(&fake)
            .status()
            .unwrap()
            .success()
    );
    fs::write(trial.0.join("script.json"), scenario.to_string()).unwrap();
    trial
}

fn command(trial: &Trial, data: &Path) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_orcharness-bash"));
    command
        .arg("--data")
        .arg(data)
        .env("ORCHARNESS_BASH_CLAUDE", trial.0.join("claude"))
        .env("HOME", trial.0.join("home"))
        .env_remove("CLAUDE_CODE_OAUTH_TOKEN")
        .stdin(Stdio::null());
    command
}

fn start(trial: &Trial) -> (Daemon, PathBuf) {
    let data = trial.0.join("data");
    let daemon = Daemon(
        command(trial, &data)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    );
    let socket = data.join(SOCKET);
    let deadline = Instant::now() + Duration::from_secs(10);
    while UnixStream::connect(&socket).is_err() {
        assert!(Instant::now() < deadline, "the daemon did not listen");
        std::thread::sleep(Duration::from_millis(20));
    }
    (daemon, socket)
}

struct Rpc {
    input: BufReader<UnixStream>,
    id: u64,
}

impl Rpc {
    fn connect(socket: &Path) -> Self {
        let stream = UnixStream::connect(socket).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(20)))
            .unwrap();
        Self {
            input: BufReader::new(stream),
            id: 0,
        }
    }

    fn read(&mut self) -> Value {
        let mut line = String::new();
        assert_ne!(self.input.read_line(&mut line).unwrap(), 0, "socket closed");
        serde_json::from_str(&line).unwrap()
    }

    fn call(&mut self, method: &str, params: Value) -> Value {
        self.id += 1;
        let request = json!({"id": self.id, "method": method, "params": params});
        writeln!(self.input.get_mut(), "{request}").unwrap();
        loop {
            let frame = self.read();
            if frame.get("event").is_none() {
                assert_eq!(frame["id"], self.id, "{method}: {frame}");
                assert!(frame.get("error").is_none(), "{method}: {frame}");
                return frame["result"].clone();
            }
        }
    }
}

#[test]
fn a_connection_carries_many_requests_and_clients_share_the_daemon() {
    let trial = trial(json!({}));
    let (_daemon, socket) = start(&trial);
    let mut first = Rpc::connect(&socket);
    let mut second = Rpc::connect(&socket);
    for _ in 0..3 {
        assert!(
            first
                .call("server_version", Value::Null)
                .as_str()
                .unwrap()
                .starts_with("orcharness-bash ")
        );
        assert_eq!(first.call("harness_status", Value::Null)["available"], true);
        assert!(second.call("harness_engines", Value::Null).is_array());
    }
    // A client that waits before its next request is still served.
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(second.call("subscribe", Value::Null)["tasks"], json!([]));
    assert!(first.call("server_version", Value::Null).is_string());
}

#[test]
fn a_turn_runs_over_the_socket_and_its_events_reach_a_subscriber() {
    let trial = trial(json!({"steps": [
        {"command": "echo socket-witness > out.txt; echo product=$((6 * 7))"},
        {"text": "Done."}
    ]}));
    let (_daemon, socket) = start(&trial);
    let mut events = Rpc::connect(&socket);
    events.call("subscribe", Value::Null);
    let mut rpc = Rpc::connect(&socket);
    rpc.call(
        "harness_start",
        json!({"taskId": "socket-turn", "repo": trial.0.join("project"), "engine": "claude-bash",
            "placement": "folder", "permissionMode": "full", "consigne": "Use bash"}),
    );
    let mut output = None;
    let mut started = false;
    loop {
        let frame = events.read();
        let event = &frame["event"];
        match (event["type"].as_str(), event["state"].as_str()) {
            (Some("status"), Some("running")) => started = true,
            (Some("status"), Some("idle")) if started => {
                assert!(event["error"].is_null(), "{event}");
                break;
            }
            (Some("entries"), _) => {
                for entry in event["entries"].as_array().unwrap() {
                    if let Some(text) = entry["content"][0]["output"].as_str() {
                        output = Some(text.to_owned());
                    }
                }
            }
            _ => {}
        }
    }
    assert!(output.unwrap().contains("product=42"));
    assert_eq!(
        fs::read_to_string(trial.0.join("project/out.txt")).unwrap(),
        "socket-witness\n"
    );
    // The same connection keeps answering after the turn.
    assert!(rpc.call("server_version", Value::Null).is_string());
}

#[test]
fn a_data_folder_too_deep_for_a_socket_is_refused_with_the_way_out() {
    let trial = trial(json!({}));
    let mut data = trial.0.join("data");
    while data.join(SOCKET).as_os_str().len() <= 110 {
        data = data.join("deeper-folder");
    }
    fs::create_dir_all(&data).unwrap();
    let output = command(&trial, &data).output().unwrap();
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("shorter --data folder") && stderr.contains("--stdio"),
        "{stderr}"
    );
    // The same folder serves one client on its standard streams.
    let mut stdio = command(&trial, &data)
        .arg("--stdio")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    writeln!(
        stdio.stdin.as_mut().unwrap(),
        "{}",
        json!({"id": 1, "method": "server_version"})
    )
    .unwrap();
    let mut line = String::new();
    BufReader::new(stdio.stdout.take().unwrap())
        .read_line(&mut line)
        .unwrap();
    assert!(line.contains("orcharness-bash "), "{line}");
    drop(stdio.stdin.take());
    assert!(stdio.wait().unwrap().success());
}
