//! `orcharness-kerneld --stdio` from the outside: the binary on a data directory of its own,
//! reached on its standard streams as a window that started it reaches it. The only
//! way in on Windows, and the same lines as the socket everywhere.
// The local daemon refuses to start when the server feature enables the SSH host backend.
#![cfg(not(feature = "server"))]

#[cfg(unix)]
#[path = "../../cli/tests/support/executable.rs"]
mod executable_fixture;

use orcharness_kernel_host::daemon::client::{Client, CALL_LIMIT};
use orcharness_kernel_host::daemon::local;
use serde_json::{json, Value};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{channel, Receiver};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const ORCHARNESS_KERNELD: &str = env!("CARGO_BIN_EXE_orcharness-kerneld");
const WAIT: Duration = Duration::from_secs(60);

/// The data of a daemon under test: `orcharness-kerneld` prepares orcharness's Python environment
/// when it opens, a download a test never makes.
fn offline_data(dir: &Path) -> PathBuf {
    use orcharness_kernel_core::flags::{write_file, Flag};
    let data = dir.join("data");
    std::fs::create_dir_all(&data).unwrap();
    write_file(&data, Flag::PythonEnv, Some(false)).unwrap();
    data
}

/// The daemon's stdin, which the test closes as a window that goes away does.
#[derive(Clone)]
struct Input(Arc<Mutex<Option<ChildStdin>>>);

impl Write for Input {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        match self.0.lock().unwrap().as_mut() {
            Some(input) => input.write(bytes),
            None => Err(std::io::ErrorKind::BrokenPipe.into()),
        }
    }

    fn flush(&mut self) -> std::io::Result<()> {
        match self.0.lock().unwrap().as_mut() {
            Some(input) => input.flush(),
            None => Ok(()),
        }
    }
}

/// `orcharness-kerneld --stdio` started by the test, killed if the test ends early.
struct Daemon {
    child: Child,
    input: Input,
    client: Arc<Client>,
    events: Receiver<Value>,
    /// Sent once the daemon closed its stdout.
    ended: Receiver<()>,
}

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Daemon {
    fn start(data: &Path) -> Self {
        Self::spawn(data, Command::new(ORCHARNESS_KERNELD))
    }

    fn spawn(data: &Path, mut command: Command) -> Self {
        let mut child = command
            .arg(local::STDIO_ARG)
            .arg("--data")
            .arg(data)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let input = Input(Arc::new(Mutex::new(child.stdin.take())));
        let client = Arc::new(Client::new(input.clone(), local::PEER));
        let output = child.stdout.take().unwrap();
        let (sender, events) = channel();
        let (end, ended) = channel();
        let reader = Arc::clone(&client);
        std::thread::spawn(move || {
            reader.read(output, move |event| {
                let _ = sender.send(event);
            });
            let _ = end.send(());
        });
        Self {
            child,
            input,
            client,
            events,
            ended,
        }
    }

    fn call(&self, method: &str, params: Value) -> Result<Value, String> {
        self.client.call(method, params, CALL_LIMIT)
    }

    /// The exit of the daemon, which must come by itself.
    fn exit(&mut self) -> std::process::ExitStatus {
        let deadline = Instant::now() + WAIT;
        loop {
            if let Some(status) = self.child.try_wait().unwrap() {
                return status;
            }
            assert!(
                Instant::now() < deadline,
                "orcharness-kerneld does not stop"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

#[test]
fn a_window_calls_the_daemon_it_started_on_its_standard_streams() {
    let dir = tempfile::tempdir().unwrap();
    let data = offline_data(dir.path());
    let daemon = Daemon::start(&data);

    let version = daemon.call("server_version", Value::Null).unwrap();
    let version = version.as_str().unwrap();
    assert!(
        version.starts_with(&format!("{}+", orcharness_kernel_core::VERSION)),
        "{version}"
    );
    let methods = daemon.call("server_methods", Value::Null).unwrap();
    assert!(methods.to_string().contains("harness_start"), "{methods}");

    let snapshot = daemon.call("subscribe", Value::Null).unwrap();
    assert_eq!(snapshot["tasks"], json!([]), "{snapshot}");
    assert_eq!(snapshot["cards"], json!([]), "{snapshot}");
    let status = daemon.call("harness_status", Value::Null).unwrap();
    assert_eq!(status["available"], true, "{status}");
    assert_ne!(status["sandbox"], "host");
    let engines = daemon.call("harness_engines", Value::Null).unwrap();
    assert!(engines.is_array(), "{engines}");

    // An error is the call's own, in its line, and the next call is answered.
    let refused = daemon.call("harness_no_such_method", Value::Null);
    assert!(refused.is_err(), "{refused:?}");
    assert!(daemon.call("server_version", Value::Null).is_ok());
    // Nothing was pushed: no task ran, and stdout carried answers only.
    assert!(daemon.events.try_iter().next().is_none());

    // No socket and no second harness on these data while it runs.
    assert!(!local::socket(&data).exists());
    assert!(local::hold_in_process(&data).unwrap().is_none());

    // Windows never resets: no reset or host lock beside the data, where the default
    // `C:\orcharness` would have put them at the drive root.
    if cfg!(windows) {
        let beside: Vec<String> = std::fs::read_dir(dir.path())
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|name| name.contains(".reset"))
            .collect();
        assert!(beside.is_empty(), "{beside:?}");
    }
}

#[test]
fn the_daemon_ends_with_its_standard_input() {
    let dir = tempfile::tempdir().unwrap();
    let data = offline_data(dir.path());
    let mut daemon = Daemon::start(&data);
    assert!(daemon.call("harness_status", Value::Null).is_ok());

    // The window is gone: its end of stdin closes.
    drop(daemon.input.0.lock().unwrap().take());
    let status = daemon.exit();
    assert!(status.success(), "{status}");
    daemon.ended.recv_timeout(WAIT).unwrap();
    #[cfg(unix)]
    assert!(!dir
        .path()
        .join(format!("data.reset-host-{}.lock", daemon.child.id()))
        .exists());
    // The data are free again for a window's own harness.
    let deadline = Instant::now() + WAIT;
    while local::hold_in_process(&data).unwrap().is_none() {
        assert!(Instant::now() < deadline, "lock kept after the exit");
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn an_idle_daemon_stops_when_asked_after_answering() {
    let dir = tempfile::tempdir().unwrap();
    let data = offline_data(dir.path());
    let mut daemon = Daemon::start(&data);
    assert_eq!(daemon.call("server_shutdown", Value::Null), Ok(Value::Null));
    let status = daemon.exit();
    assert!(status.success(), "{status}");
    #[cfg(unix)]
    assert!(!dir
        .path()
        .join(format!("data.reset-host-{}.lock", daemon.child.id()))
        .exists());
}

#[test]
fn a_second_daemon_on_the_same_data_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let data = offline_data(dir.path());
    let first = Daemon::start(&data);
    assert!(first.call("harness_status", Value::Null).is_ok());

    let second = Command::new(ORCHARNESS_KERNELD)
        .arg(local::STDIO_ARG)
        .arg("--data")
        .arg(&data)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .unwrap();
    assert!(!second.status.success());
    assert!(second.stdout.is_empty());
    let error = String::from_utf8_lossy(&second.stderr);
    assert!(error.contains("already open"), "{error}");
    // The first one never noticed.
    assert!(first.call("harness_status", Value::Null).is_ok());
}

#[cfg(target_os = "linux")]
#[test]
fn losing_the_daemon_stops_pip_and_allows_the_next_preparation() {
    use orcharness_kernel_core::flags::{write_file, Flag};
    use orcharness_kernel_python::python_env::{prepare, Index, Recipe};
    use std::fs;

    for killed in [true, false] {
        let dir = tempfile::tempdir().unwrap();
        let data = offline_data(dir.path());
        write_file(&data, Flag::PythonEnv, Some(true)).unwrap();
        let base = dir.path().join("python3.14");
        let pid_file = dir.path().join("installer.pid");
        let slow = dir.path().join("slow");
        fs::write(&slow, "").unwrap();
        executable_fixture::write(
            &base,
            r#"#!/bin/sh
set -eu
case "$3" in
    -c) printf '%s\n' '{"implementation":"cpython","version":"3.14.0","minor":"3.14","machine":"test","inVenv":false}' ;;
    venv) mkdir -p "$4/bin"; ln -s "$0" "$4/bin/python3" ;;
    pip)
        control=$(dirname "$(readlink "$0")")
        if [ -e "$control/slow" ]; then
            echo "$$" > "$control/pid.tmp"
            mv "$control/pid.tmp" "$control/installer.pid"
            exec sleep 15
        fi
        ;;
    *) printf '[]\n' ;;
esac
"#,
            0o700,
        );
        let mut command = Command::new(ORCHARNESS_KERNELD);
        command
            .env_remove("ORCHARNESS_KERNEL_PYTHON")
            .env("PATH", dir.path())
            .env("HOME", dir.path());
        let mut daemon = Daemon::spawn(&data, command);
        let deadline = Instant::now() + Duration::from_secs(8);
        while !pid_file.exists() {
            assert!(Instant::now() < deadline, "fake installer was not started");
            std::thread::sleep(Duration::from_millis(10));
        }
        let pid = fs::read_to_string(pid_file).unwrap();
        let stat = format!("/proc/{}/stat", pid.trim());
        let running = || fs::read_to_string(&stat).is_ok_and(|s| !s.contains(") Z "));
        assert!(running());
        if killed {
            daemon.child.kill().unwrap();
        } else {
            drop(daemon.input.0.lock().unwrap().take());
        }
        daemon.exit();
        let deadline = Instant::now() + Duration::from_secs(2);
        while running() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(!running(), "pip survived daemon exit (killed={killed})");
        fs::remove_file(slow).unwrap();
        let recipe = Recipe {
            lock: "",
            packages: &[],
            index: Index::Wheels(dir.path().into()),
            timeout: Duration::from_secs(10),
        };
        let prepared = prepare(&data, &base, &recipe).unwrap();
        assert!(prepared.installed && prepared.env.python.is_file());
        orcharness_kernel_python::python_env::remove(&prepared.env.dir).unwrap();
    }
}

#[cfg(unix)]
#[test]
fn caller_schema_is_checked_before_work_and_applies_to_one_codex_turn() {
    use orcharness_kernel_core::flags::{write_file, Flag};
    use orcharness_kernel_sandbox::testing::{backend_or_skip, skip};
    use orcharness_kernel_store::journal::Journal;
    if backend_or_skip().is_none() {
        return;
    }
    let Some(python) = orcharness_kernel_python::find_python() else {
        skip("the scripted Codex needs Python 3");
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    let data = offline_data(dir.path());
    write_file(&data, Flag::EngineSandbox, Some(false)).unwrap();
    let folder = dir.path().join("project");
    std::fs::create_dir(&folder).unwrap();
    let log = dir.path().join("codex.log");
    let agent = dir.path().join("codex");
    let fake = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/fixtures/daemon_codex.py"
    );
    executable_fixture::write(
        &agent,
        format!("#!/bin/sh\nexec '{}' '{fake}' FAKE_VERSION={} FAKE_TURN=structured 'FAKE_LOG={}' \"$@\"\n",
            python.display(), orcharness_kernel_engine_codex::CODEX_VERSION, log.display()),
        0o700,
    );
    let mut command = Command::new(ORCHARNESS_KERNELD);
    command.env("ORCHARNESS_KERNEL_CODEX", agent);
    let window = Daemon::spawn(&data, command);
    let task = "desk-output-schema";
    let events = || {
        Journal::open_query_only(data.join("journal.sqlite3"))
            .unwrap()
            .task_events(task)
            .unwrap()
    };
    let turn_ends = || {
        events()
            .into_iter()
            .filter(|event| matches!(event.kind.as_str(), "turn.finished" | "turn.failed"))
            .map(|event| event.kind)
            .collect::<Vec<_>>()
    };
    let wait_idle = |count| {
        let deadline = Instant::now() + WAIT;
        loop {
            let snapshot = window.call("subscribe", Value::Null).unwrap();
            if snapshot["tasks"]
                .as_array()
                .unwrap()
                .iter()
                .any(|entry| entry["taskId"] == task && entry["state"] == "idle")
                && turn_ends().len() == count
            {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "turn {count} did not end: {snapshot}"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
    };
    let schema = json!({
        "type":"object", "required":["verdict", "findings"], "additionalProperties":false,
        "properties":{
            "verdict":{"type":"string", "enum":["pass","fail"]},
            "findings":{"type":"array", "items":{"type":"string"}}
        }
    });
    let mut start = json!({
        "taskId": task, "repo": folder, "engine": "codex", "placement": "folder",
        "permissionMode": "auto", "consigne": "Structured response", "attachments": [],
        "outputSchema": {"type":"object"},
    });
    let status = window.call("harness_status", Value::Null).unwrap();
    assert_eq!(status["outputSchemaProtocol"], 1);
    let error = window.call("harness_start", start.clone()).unwrap_err();
    assert!(
        error.contains("object schemas require a properties object"),
        "{error}"
    );
    start["outputSchema"] = schema.clone();
    start["engine"] = json!("claude");
    let error = window.call("harness_start", start.clone()).unwrap_err();
    assert!(
        error.contains("outputSchema requires the Codex engine"),
        "{error}"
    );
    start["engine"] = json!("codex");
    start["permissionMode"] = json!("plan");
    let error = window.call("harness_start", start.clone()).unwrap_err();
    assert!(
        error.contains("outputSchema is unavailable in Plan mode"),
        "{error}"
    );
    assert!(events().is_empty());
    assert!(!log.exists());

    start["permissionMode"] = json!("auto");
    window.call("harness_start", start).unwrap();
    wait_idle(1);
    let messages = |turn| {
        events()
            .into_iter()
            .filter(|event| event.turn == Some(turn) && event.kind == "engine.message")
            .map(|event| event.payload)
            .collect::<Vec<_>>()
    };
    let first = messages(1);
    assert_eq!(first.len(), 1);
    assert_eq!(first[0]["final"], true);
    assert_eq!(first[0]["source"], "outputSchema");
    let reply: Value = serde_json::from_str(first[0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(reply, json!({"verdict":"pass","findings":[]}));
    assert_eq!(turn_ends()[0], "turn.finished");

    for (index, (prompt, reason)) in [
        ("Malformed structured response", "not valid JSON"),
        (
            "Mismatched structured response",
            "does not match outputSchema",
        ),
        (
            "Missing structured response",
            "Missing structured final response",
        ),
    ]
    .into_iter()
    .enumerate()
    {
        let turn = u32::try_from(index).unwrap() + 2;
        window
            .call(
                "harness_send",
                json!({
                    "taskId": task, "consigne": prompt, "attachments": [], "outputSchema": schema,
                    "idempotencyKey": format!("structured-response-{index}"),
                }),
            )
            .unwrap();
        wait_idle(index + 2);
        let failed = events()
            .into_iter()
            .find(|event| event.turn == Some(turn) && event.kind == "turn.failed")
            .unwrap();
        assert!(
            failed.payload["error"].as_str().unwrap().contains(reason),
            "{failed:?}"
        );
        assert!(messages(turn).is_empty());
    }

    window
        .call(
            "harness_send",
            json!({
                "taskId": task, "consigne": "Plain response", "attachments": [],
            }),
        )
        .unwrap();
    wait_idle(5);
    assert_eq!(turn_ends()[4], "turn.finished");
    assert!(messages(5)
        .iter()
        .any(|message| message["text"] == "Ordinary reply."));

    let starts = std::fs::read_to_string(log)
        .unwrap()
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .filter(|frame| frame["received"]["method"] == "turn/start")
        .map(|frame| frame["received"]["params"].clone())
        .collect::<Vec<_>>();
    assert_eq!(starts.len(), 5);
    assert!(starts[..4]
        .iter()
        .all(|params| params["outputSchema"] == schema));
    assert!(starts[4].get("outputSchema").is_none());
}

#[cfg(target_os = "linux")]
#[test]
fn the_official_device_login_is_separate_from_a_confined_managed_codex_conversation() {
    use orcharness_kernel_core::flags::{write_file, Flag};
    use orcharness_kernel_engine_codex::accounts::account_dir;
    use std::fs;
    use std::os::unix::fs::PermissionsExt;

    if orcharness_kernel_sandbox::testing::backend_or_skip().is_none() {
        return;
    }
    let Some(python) = orcharness_kernel_python::find_python() else {
        orcharness_kernel_sandbox::testing::skip("the fake app-server requires Python 3");
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    let data = offline_data(dir.path());
    write_file(&data, Flag::EngineSandbox, Some(true)).unwrap();
    let home = dir.path().join("user");
    fs::create_dir(&home).unwrap();
    let private = home.join("fixture-private");
    fs::write(&private, "private fixture").unwrap();
    let program = dir.path().join("codex");
    let script = include_str!("fixtures/device_codex.py")
        .replace(
            "@CODEX_VERSION@",
            orcharness_kernel_engine_codex::CODEX_VERSION,
        )
        .replace("@PRIVATE_PATH@", private.to_str().unwrap());
    executable_fixture::write(&program, format!("#!{}\n{script}", python.display()), 0o700);
    let mut command = Command::new(ORCHARNESS_KERNELD);
    command
        .env("HOME", &home)
        .env("ORCHARNESS_KERNEL_CODEX", &program);
    let daemon = Daemon::spawn(&data, command);
    let call = |method, params| daemon.call(method, params).unwrap();
    let added = call(
        "harness_engine_account_add",
        json!({"engine":"codex","name":"Fixture"}),
    );
    let account = added["id"].as_str().unwrap();
    let managed = account_dir(&data, account);
    let login = json!({"provider":"chatgpt","account":account});
    std::thread::scope(|scope| {
        let login_request = login.clone();
        let client = Arc::clone(&daemon.client);
        let signing_in = scope.spawn(move || {
            client.call(
                "harness_login",
                json!({
                    "provider":login_request["provider"], "account":login_request["account"],
                    "loginMethod":"device",
                }),
                CALL_LIMIT,
            )
        });
        let until = Instant::now() + WAIT;
        let code = loop {
            if signing_in.is_finished() {
                panic!(
                    "device login returned before offering a code: {:?}",
                    signing_in.join().unwrap()
                );
            }
            let code = call("harness_login_device_code", login.clone());
            if !code.is_null() {
                break code;
            }
            assert!(
                Instant::now() < until,
                "the fake CLI never offered a device code"
            );
            std::thread::sleep(Duration::from_millis(10));
        };
        assert_eq!(
            code,
            json!({"url":"https://example.test/device","code":"FIXTURE-CODE"})
        );
        fs::write(managed.join("fixture-authorized"), "").unwrap();
        assert_eq!(signing_in.join().unwrap().unwrap(), json!("connected"));
    });
    assert!(call("harness_login_device_code", login.clone()).is_null());
    assert!(call("harness_login_url", login).is_null());
    let credential_file = managed.join("auth.json");
    assert_eq!(
        fs::metadata(&credential_file).unwrap().permissions().mode() & 0o777,
        0o600
    );
    let login_log = fs::read_to_string(managed.join("fixture-log.jsonl")).unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(login_log.trim()).unwrap(),
        json!({"device":true,"host":true})
    );
    assert!(!home.join(".codex/auth.json").exists());

    let task = "desk-device-login";
    let project = dir.path().join("project");
    fs::create_dir(&project).unwrap();
    let journal = || call("harness_journal", json!({"taskId":task,"limit":200}));
    let wait = |count| {
        let deadline = Instant::now() + WAIT;
        loop {
            let events = journal();
            let events = events.as_array().unwrap();
            assert!(
                !events.iter().any(|e| e["kind"] == "turn.failed"),
                "the fake authenticated turn failed"
            );
            let snapshot = call("subscribe", Value::Null);
            let idle = snapshot["tasks"].as_array().is_some_and(|tasks| {
                tasks
                    .iter()
                    .any(|entry| entry["taskId"] == task && entry["state"] == "idle")
            });
            if idle
                && events
                    .iter()
                    .filter(|e| e["kind"] == "turn.finished")
                    .count()
                    == count
            {
                return;
            }
            assert!(
                Instant::now() < deadline,
                "the fake authenticated turn never finished"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
    };
    call(
        "harness_start",
        json!({
            "taskId":task, "repo":project, "placement":"folder", "engine":"codex",
            "account":account, "permissionMode":"auto", "consigne":"First fixture message", "attachments":[],
        }),
    );
    wait(1);
    call(
        "harness_send",
        json!({
            "taskId":task, "consigne":"Second fixture message", "attachments":[],
        }),
    );
    wait(2);
    let runtime = managed.join("engine");
    assert!(!runtime.join("auth.json").exists());
    let runtime_log = fs::read_to_string(runtime.join("fixture-log.jsonl")).unwrap();
    let records: Vec<Value> = runtime_log
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(records.len(), 3);
    assert_eq!(
        records[0],
        json!({"access_only":true,"isolated":true,"ephemeral":true})
    );
    assert_eq!(records[1]["thread"], records[2]["thread"]);
    assert_eq!(
        records[2]["history"],
        json!(["First fixture message", "Second fixture message"])
    );
    let events = journal().to_string();
    let transcript = call("harness_transcript", json!({"taskId":task,"limit":100})).to_string();
    assert!(transcript.contains("First fixture message; Second fixture message"));
    for marker in [
        "fixture-device-access",
        "fixture-device-refresh",
        "FIXTURE-CODE",
    ] {
        assert!(
            !events.contains(marker)
                && !transcript.contains(marker)
                && !login_log.contains(marker)
                && !runtime_log.contains(marker),
            "private fixture value escaped"
        );
    }
}
