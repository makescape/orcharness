//! `orcharness-kerneld` from the outside (DEV-ESC-46): the binary on a data directory of its own,
//! reached on its socket as the window reaches it, with the scripted Codex app-server
//! standing in for Codex (`ORCHARNESS_KERNEL_CODEX`), so no model runs.
// The local daemon refuses to start when the server feature enables the SSH host backend.
#![cfg(all(unix, not(feature = "server")))]
#[path = "../../cli/tests/support/executable.rs"]
mod executable_fixture;

use orcharness_kernel_host::daemon::local::{self, Build, Connection};
use serde_json::{json, Value};
use std::io::{Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{channel, Receiver};
use std::time::{Duration, Instant};

const ORCHARNESS_KERNELD: &str = env!("CARGO_BIN_EXE_orcharness-kerneld");
const FAKE: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/tests/fixtures/daemon_codex.py"
);
const WAIT: Duration = Duration::from_secs(60);

/// What the test needs from the machine, or why it is skipped.
fn ready() -> Option<PathBuf> {
    orcharness_kernel_sandbox::testing::backend_or_skip()?;
    let python = orcharness_kernel_python::find_python();
    if python.is_none() {
        orcharness_kernel_sandbox::testing::skip(
            "the scripted agent is a Python 3 script, not found here",
        );
    }
    python
}

/// The scripted app-server answers initialize, playing the requested lifecycle scenario.
fn agent(dir: &Path, python: &Path, turn: &str, settings: &[(&str, &Path)]) -> PathBuf {
    let mut line = format!(
        "exec '{}' '{FAKE}' FAKE_VERSION={} FAKE_TURN={turn}",
        python.display(),
        orcharness_kernel_engine_codex::CODEX_VERSION
    );
    for (key, path) in settings {
        line.push_str(&format!(" '{key}={}'", path.display()));
    }
    let script = dir.join("codex");
    executable_fixture::write(&script, format!("#!/bin/sh\n{line} \"$@\"\n"), 0o700);
    script
}

/// `orcharness-kerneld` started by the test, killed if the test ends early.
struct Daemon(Child);

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn spawn(data: &Path, agent: &Path) -> Daemon {
    spawn_from(data, agent, false)
}

/// `blocked`: the daemon starts as from a thread that blocks its signals, which a process
/// keeps across exec (measured from the desktop app: SIGINT, SIGTERM, SIGHUP and others).
fn spawn_from(data: &Path, agent: &Path, blocked: bool) -> Daemon {
    let mut command = Command::new(ORCHARNESS_KERNELD);
    command
        .arg("--data")
        .arg(data)
        .env("ORCHARNESS_KERNEL_CODEX", agent)
        // Ends with the test process on every Unix, also killed before `prctl` below.
        .env(local::WATCH_PID_ENV, std::process::id().to_string())
        .stdin(Stdio::null());
    // Killed with the test process, even when it is killed itself (no `Drop` then).
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::process::CommandExt;
        // SAFETY: between fork and exec, prctl alone.
        unsafe {
            command.pre_exec(|| {
                libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL);
                Ok(())
            });
        }
    }
    if blocked {
        use std::os::unix::process::CommandExt;
        // SAFETY: between fork and exec, only async-signal-safe calls on a local set.
        unsafe {
            command.pre_exec(|| {
                let mut set = std::mem::MaybeUninit::<libc::sigset_t>::uninit();
                libc::sigemptyset(set.as_mut_ptr());
                for signal in [libc::SIGINT, libc::SIGTERM, libc::SIGHUP, libc::SIGQUIT] {
                    libc::sigaddset(set.as_mut_ptr(), signal);
                }
                libc::pthread_sigmask(libc::SIG_BLOCK, set.as_ptr(), std::ptr::null_mut());
                Ok(())
            });
        }
    }
    let child = command.spawn().unwrap();
    let deadline = Instant::now() + WAIT;
    while !local::socket(data).exists() {
        assert!(
            Instant::now() < deadline,
            "orcharness-kerneld did not open its socket"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
    Daemon(child)
}

/// `orcharness-kerneld` as a window starts it (`local::start`), ended with the process named
/// by `watched`: never left behind by a test that is killed, its data folder kept or not.
fn bounded(data: &Path, watched: u32) -> PathBuf {
    let exe = data
        .parent()
        .unwrap()
        .join(format!("orcharness-kerneld-watching-{watched}"));
    if !exe.exists() {
        executable_fixture::write(
            &exe,
            format!(
                "#!/bin/sh\n{}={watched} exec '{ORCHARNESS_KERNELD}' \"$@\"\n",
                local::WATCH_PID_ENV
            ),
            0o700,
        );
    }
    exe
}

/// A window: its connection and the updates it receives.
fn window(data: &Path) -> (Connection, Receiver<Value>) {
    let (sender, updates) = channel();
    let stream = local::reach(&bounded(data, std::process::id()), data).unwrap();
    let connection = Connection::open(
        stream,
        move |update| {
            let _ = sender.send(update);
        },
        || {},
    )
    .unwrap();
    (connection, updates)
}

#[test]
fn two_resets_on_one_connection_receive_a_report_and_an_explicit_refusal() {
    use std::io::{BufRead, BufReader, Write};
    use std::os::unix::net::UnixStream;
    let dir = tempfile::tempdir().unwrap();
    let data = offline_data(dir.path());
    let mut daemon = spawn(&data, &dir.path().join("codex"));
    let mut socket = UnixStream::connect(local::socket(&data)).unwrap();
    socket.set_read_timeout(Some(WAIT)).unwrap();
    let reset = |id| json!({"method":"harness_factory_reset","id":id,"params":{"dataDir":data}});
    socket
        .write_all(format!("{}\n{}\n", reset(1), reset(2)).as_bytes())
        .unwrap();
    let replies = BufReader::new(socket)
        .lines()
        .take(2)
        .map(|line| serde_json::from_str::<Value>(&line.unwrap()).unwrap())
        .collect::<Vec<_>>();
    assert_eq!(replies.len(), 2, "{replies:?}");
    let reply = |id| replies.iter().find(|r| r["id"] == id).unwrap();
    assert!(reply(1)["result"]["phasesDone"]
        .as_array()
        .unwrap()
        .contains(&json!("purge")));
    assert!(
        reply(2)["error"]
            .as_str()
            .unwrap()
            .contains("already running"),
        "{replies:?}"
    );
    until("daemon did not exit after reset", || {
        daemon.0.try_wait().unwrap().is_some()
    });
}

fn until(what: &str, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + WAIT;
    while !done() {
        assert!(Instant::now() < deadline, "{what}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn start(window: &Connection, task: &str, folder: &Path) -> Value {
    start_in(window, task, folder, "auto")
}

fn start_in(window: &Connection, task: &str, folder: &Path, mode: &str) -> Value {
    window
        .call(
            "harness_start",
            json!({
                "taskId": task,
                "repo": folder,
                "engine": "codex",
                "placement": "folder",
                "permissionMode": mode,
                "consigne": "Work.",
                "attachments": [],
            }),
        )
        .unwrap()
}

fn state_of(snapshot: &Value, task: &str) -> Option<String> {
    snapshot["tasks"]
        .as_array()?
        .iter()
        .find(|t| t["taskId"] == task)
        .map(|t| t["state"].as_str().unwrap_or_default().to_owned())
}

fn alive(pid: &str) -> bool {
    Command::new("kill")
        .args(["-0", pid])
        .stderr(Stdio::null())
        .status()
        .unwrap()
        .success()
}

/// The kernel can see a different PID inside its Linux PID namespace. Resolve
/// it only within the launcher tree named by the daemon's journal.
#[cfg(target_os = "linux")]
fn host_kernel_pid(data: &Path, task: &str, inner: &str) -> Option<String> {
    let journal =
        orcharness_kernel_store::journal::Journal::open_query_only(data.join("journal.sqlite3"))
            .ok()?;
    let launcher = journal
        .task_events(task)
        .ok()?
        .into_iter()
        .rev()
        .find(|event| event.kind == "kernel.started")?
        .payload["pid"]
        .as_u64()?;
    let mut pending = vec![launcher];
    let mut visited = std::collections::HashSet::new();
    let mut found: Option<(usize, u64)> = None;
    let mut ambiguous = false;
    while let Some(pid) = pending.pop() {
        if !visited.insert(pid) || visited.len() > 8192 {
            return None;
        }
        let status = std::fs::read_to_string(format!("/proc/{pid}/status")).ok()?;
        let namespace_pids = status
            .lines()
            .find_map(|line| line.strip_prefix("NSpid:"))
            .map(|line| line.split_whitespace().collect::<Vec<_>>())?;
        if namespace_pids.last().copied() == Some(inner.trim()) {
            match found {
                Some((depth, _)) if depth == namespace_pids.len() => ambiguous = true,
                Some((depth, _)) if depth > namespace_pids.len() => {}
                _ => {
                    found = Some((namespace_pids.len(), pid));
                    ambiguous = false;
                }
            }
        }
        let tasks = std::fs::read_dir(format!("/proc/{pid}/task")).ok()?;
        for thread in tasks.flatten() {
            if let Ok(children) = std::fs::read_to_string(thread.path().join("children")) {
                pending.extend(
                    children
                        .split_whitespace()
                        .filter_map(|child| child.parse::<u64>().ok()),
                );
            }
        }
    }
    (!ambiguous).then_some(found?.1.to_string())
}

#[cfg(not(target_os = "linux"))]
fn host_kernel_pid(_data: &Path, _task: &str, inner: &str) -> Option<String> {
    Some(inner.to_owned())
}

/// The data of a daemon under test: `orcharness-kerneld` prepares orcharness's Python environment when
/// it opens (DEV-ESC-83), a download a test never makes. The scripted agent is a script
/// of a temporary folder running one of this repository, which the engine profile cannot
/// read (both under denied roots): `engine.sandbox` off, tested by `orcharness-kernel-engine-acp`.
fn offline_data(dir: &Path) -> PathBuf {
    use orcharness_kernel_core::flags::{write_file, Flag};
    let data = dir.join("data");
    std::fs::create_dir_all(&data).unwrap();
    write_file(&data, Flag::PythonEnv, Some(false)).unwrap();
    write_file(&data, Flag::EngineSandbox, Some(false)).unwrap();
    data
}

fn folder(dir: &Path) -> PathBuf {
    let folder = dir.join("work");
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(folder.join("a.txt"), "a\n").unwrap();
    folder
}

#[test]
fn a_turn_goes_on_without_a_window_and_the_next_one_reads_it_back() {
    let Some(python) = ready() else { return };
    let dir = tempfile::tempdir().unwrap();
    let data = offline_data(dir.path());
    let release = dir.path().join("release");
    let agent = agent(dir.path(), &python, "wait", &[("FAKE_RELEASE", &release)]);
    let folder = folder(dir.path());
    let mut daemon = spawn(&data, &agent);
    let task = "desk-esc46-window";

    let (first, updates) = window(&data);
    let snapshot = first.call("subscribe", Value::Null).unwrap();
    assert_eq!(snapshot["tasks"], json!([]));
    start(&first, task, &folder);
    until("the turn did not start", || {
        updates.try_iter().any(|u| {
            assert!(u["type"] != "error" && u["state"] != "failed", "{u}");
            u["type"] == "status" && u["taskId"] == task && u["state"] == "running"
        })
    });
    // The window closes during the turn; only then may the agent answer.
    first.close();
    drop(updates);
    std::fs::write(&release, "").unwrap();

    let (second, _updates) = window(&data);
    until("the turn did not end without a window", || {
        let snapshot = second.call("subscribe", Value::Null).unwrap();
        state_of(&snapshot, task).as_deref() == Some("idle")
    });
    let transcript = second
        .call("harness_transcript", json!({ "taskId": task }))
        .unwrap();
    assert!(transcript.to_string().contains("Libéré."), "{transcript}");

    // Nobody works now: a shutdown is honoured, and the socket goes with the daemon.
    second
        .call("server_shutdown_for_update", Value::Null)
        .unwrap();
    let status = daemon.0.wait().unwrap();
    assert!(status.success(), "{status}");
    assert!(!local::socket(&data).exists());
}

#[test]
fn killing_orcharness_kerneld_ends_its_kernels_and_engines_and_it_listens_on_no_port() {
    let Some(python) = ready() else { return };
    let dir = tempfile::tempdir().unwrap();
    let data = offline_data(dir.path());
    let agent_pid = dir.path().join("agent.pid");
    let agent = agent(dir.path(), &python, "hold", &[("FAKE_PID", &agent_pid)]);
    let folder = folder(dir.path());
    let mut daemon = spawn(&data, &agent);
    let task = "desk-esc46-kill";

    let (window, _updates) = window(&data);
    window.call("subscribe", Value::Null).unwrap();
    start(&window, task, &folder);
    let kernel_pid = folder.join("kernel.pid");
    until("the kernel did not start its cell", || {
        std::fs::read_to_string(&kernel_pid).is_ok_and(|p| !p.is_empty())
    });
    let mut kernel = None;
    until("the kernel PID is not visible from the host", || {
        kernel = std::fs::read_to_string(&kernel_pid)
            .ok()
            .and_then(|inner| host_kernel_pid(&data, task, &inner));
        kernel.is_some()
    });
    let kernel = kernel.unwrap();
    let engine = std::fs::read_to_string(&agent_pid).unwrap();
    assert!(alive(&kernel), "kernel {kernel} is not running");
    assert!(alive(&engine), "engine {engine} is not running");

    // A socket in the data directory, private, and no TCP port, even during a turn, but
    // the proxy of a kernel on macOS: on 127.0.0.1, and it serves nobody without the
    // credential of a kernel of its task.
    let socket = std::fs::metadata(local::socket(&data)).unwrap();
    assert_eq!(socket.permissions().mode() & 0o777, 0o600);
    match Command::new("lsof")
        .args(["-nP", "-Fn", "-a", "-iTCP", "-sTCP:LISTEN", "-p"])
        .arg(daemon.0.id().to_string())
        .output()
    {
        Ok(listening) => {
            let listening = String::from_utf8_lossy(&listening.stdout);
            let ports: Vec<&str> = listening
                .lines()
                .filter_map(|line| line.strip_prefix("n127.0.0.1:"))
                .collect();
            let names = listening.lines().filter(|l| l.starts_with('n')).count();
            assert!(
                ports.len() == names && (cfg!(target_os = "macos") || ports.is_empty()),
                "{listening}"
            );
            for port in ports {
                let mut proxy = std::net::TcpStream::connect(format!("127.0.0.1:{port}")).unwrap();
                proxy
                    .write_all(b"CONNECT registry.npmjs.org:443 HTTP/1.1\r\n\r\n")
                    .unwrap();
                let mut answer = String::new();
                let _ = proxy.read_to_string(&mut answer);
                assert!(answer.starts_with("HTTP/1.1 407"), "{port}: {answer}");
            }
        }
        Err(error) => orcharness_kernel_sandbox::testing::skip(format_args!(
            "lsof not found ({error}): listening ports not checked"
        )),
    }

    // Sessions work: neither a shutdown nor another build replaces it.
    let refused = window.call("server_shutdown_for_update", Value::Null);
    assert!(refused.is_err(), "{refused:?}");
    let (other, build) = local::reach_current(&bounded(&data, std::process::id()), &data).unwrap();
    assert_eq!(build, Build::Older);
    drop(other);

    daemon.0.kill().unwrap();
    daemon.0.wait().unwrap();
    until(
        "the kernel or the engine outlives orcharness-kerneld",
        || !alive(&kernel) && !alive(&engine),
    );
}

#[test]
fn the_window_starts_orcharness_kerneld_once_and_replaces_an_idle_one_of_another_build() {
    if orcharness_kernel_sandbox::testing::backend_or_skip().is_none() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let data = offline_data(dir.path());
    let exe = &bounded(&data, std::process::id());

    let first = local::reach(exe, &data).unwrap();
    // Its harness holds the data: a window cannot open one beside it.
    assert!(local::hold_in_process(&data).unwrap().is_none());
    // A second daemon on the same data finds the first one and leaves.
    let second = Command::new(ORCHARNESS_KERNELD)
        .arg("--data")
        .arg(&data)
        .output()
        .unwrap();
    assert!(second.status.success());
    assert!(String::from_utf8_lossy(&second.stderr).contains("already answers"));
    drop(first);

    // This test is another build than the binary: an idle daemon is replaced.
    let (stream, build) = local::reach_current(exe, &data).unwrap();
    assert_eq!(build, Build::Current);

    let window = Connection::open(stream, |_| {}, || {}).unwrap();
    let status = window.call("harness_status", Value::Null).unwrap();
    assert_eq!(status["available"], true, "{status}");
    // Read once it answered: it binds its socket, logs its start, then serves, so a
    // connection may come between the first two (seen under load: 1 start read).
    let log = std::fs::read_to_string(data.join(local::LOG)).unwrap();
    let starts = log.lines().filter(|l| l.contains("(sandbox:")).count();
    assert_eq!(starts, 2, "{log}");
    assert_ne!(status["sandbox"], "host");
    // A window back without the mode dev stops the idle daemon and takes the data back.
    let lock = local::take_back(&data).unwrap();
    assert!(!local::socket(&data).exists());
    drop((lock, window));
}

#[test]
fn a_card_left_by_a_closed_window_waits_for_the_next_one() {
    let Some(python) = ready() else { return };
    let dir = tempfile::tempdir().unwrap();
    let data = offline_data(dir.path());
    let agent = agent(dir.path(), &python, "protected", &[]);
    let folder = folder(dir.path());
    std::fs::write(folder.join(".env"), "MODE_TEST=0").unwrap();
    let mut daemon = spawn(&data, &agent);
    let task = "desk-esc46-card";

    let (first, updates) = window(&data);
    first.call("subscribe", Value::Null).unwrap();
    // Auto asks before it writes the `.env` the folder had, and the turn waits on it.
    start_in(&first, task, &folder, "auto");
    until("the card did not come", || {
        updates.try_iter().any(|u| {
            assert!(u["type"] != "error" && u["state"] != "failed", "{u}");
            u["type"] == "card"
        })
    });
    first.close();
    drop(updates);
    std::thread::sleep(Duration::from_millis(200));

    let (second, _updates) = window(&data);
    let snapshot = second.call("subscribe", Value::Null).unwrap();
    let cards = snapshot["cards"].as_array().unwrap();
    assert_eq!(cards.len(), 1, "{snapshot}");
    assert_eq!(cards[0]["taskId"], task);
    assert_eq!(state_of(&snapshot, task).as_deref(), Some("running"));
    let card = cards[0]["id"].as_str().unwrap().to_owned();
    second
        .call(
            "harness_answer",
            json!({ "cardId": card, "decision": "allow", "scope": "once" }),
        )
        .unwrap();
    until("the turn did not end after the card", || {
        let snapshot = second.call("subscribe", Value::Null).unwrap();
        state_of(&snapshot, task).as_deref() == Some("idle")
    });
    assert_eq!(
        std::fs::read_to_string(folder.join(".env")).unwrap(),
        "MODE_TEST=1"
    );
    // Right after `idle`: the host's wake check of that turn may still run, and the
    // shutdown waits for it (`reserve_update`), never refused for it.
    second.call("server_shutdown", Value::Null).unwrap();
    assert!(daemon.0.wait().unwrap().success());
}

// ---- The user's Stop (`harness_stop`) ---------------------------------------------------

fn stop_target(data: &Path, task: &str, number: u32) -> Value {
    let rows = events(data, task);
    let birth = rows.iter().find(|e| e.kind == "task.created").unwrap();
    let start = rows
        .iter()
        .find(|e| e.kind == "turn.started" && e.turn == Some(number))
        .unwrap();
    json!({
        "taskId": task, "expectedCreated": birth.seq, "expectedCreatedMs": birth.ts_ms,
        "expectedTurn": number, "expectedStartedSeq": start.seq,
    })
}

#[test]
fn targeted_stop_does_not_interrupt_a_second_windows_turn_or_answer_its_card() {
    let Some(python) = ready() else { return };
    let dir = tempfile::tempdir().unwrap();
    let data = offline_data(dir.path());
    let ask = dir.path().join("ask-before-writing");
    let agent = agent(
        dir.path(),
        &python,
        "work",
        &[("FAKE_PROTECTED_CASE", &ask)],
    );
    let folder = folder(dir.path());
    std::fs::write(folder.join(".env"), "MODE_TEST=0").unwrap();
    let mut daemon = spawn(&data, &agent);
    let task = "desk-targeted-stop";
    let (a, _first) = window(&data);
    let (b, _second) = window(&data);
    a.call("subscribe", Value::Null).unwrap();
    b.call("subscribe", Value::Null).unwrap();
    start_in(&a, task, &folder, "auto");
    until("the first turn did not finish", || {
        state(&a, task).as_deref() == Some("idle")
    });
    let old = stop_target(&data, task, 1);
    std::fs::write(&ask, "").unwrap();
    send(&b, task, "Ask before writing.");
    let cards = || b.call("subscribe", Value::Null).unwrap()["cards"].clone();
    until("second turn did not ask", || {
        cards().as_array().unwrap().len() == 1
    });
    let pending = cards();
    let status = a.call("harness_status", Value::Null).unwrap();
    assert_eq!(status["stopTurnProtocol"], 1);
    assert_eq!(status["scheduledTurnProtocol"], 1);
    let methods = a.call("server_methods", Value::Null).unwrap();
    assert!(methods
        .as_array()
        .unwrap()
        .iter()
        .any(|m| m["name"] == "harness_stop_turn" && m["startsWork"] == false));
    let stop = |params| a.call("harness_stop_turn", params);
    let stale = stop(old).unwrap();
    assert_eq!((stale, cards()), (json!(false), pending.clone()));
    let current = stop_target(&data, task, 2);
    for field in [
        "expectedCreated",
        "expectedCreatedMs",
        "expectedTurn",
        "expectedStartedSeq",
    ] {
        let mut changed = current.clone();
        changed[field] = json!(changed[field].as_i64().unwrap() + 1);
        assert_eq!(stop(changed).unwrap(), false, "{field}");
        for value in [json!(0), json!(-1), json!(null), json!("1")] {
            let mut invalid = current.clone();
            invalid[field] = value;
            assert!(stop(invalid).is_err(), "{field}");
        }
        let mut missing = current.clone();
        missing.as_object_mut().unwrap().remove(field);
        assert!(stop(missing).is_err(), "{field}");
    }
    let mut invalid = current.clone();
    invalid["unexpected"] = json!(true);
    assert!(stop(invalid).is_err());
    // Serde also accepts structs by position. The wire must require named proof fields.
    assert!(stop(json!([
        task,
        current["expectedCreated"],
        current["expectedCreatedMs"],
        current["expectedTurn"],
        current["expectedStartedSeq"]
    ]))
    .is_err());
    let mut missing = current.clone();
    missing.as_object_mut().unwrap().remove("taskId");
    assert!(stop(missing).is_err());
    let mut other = current.clone();
    other["taskId"] = json!("desk-other-task");
    assert_eq!(stop(other.clone()).unwrap(), false);
    other["taskId"] = json!("?");
    assert!(stop(other).is_err());
    assert_eq!(cards(), pending);
    b.call(
        "harness_answer",
        json!({"cardId": pending[0]["id"], "decision":"allow", "scope":"once"}),
    )
    .unwrap();
    until("the second turn did not finish", || {
        state(&b, task).as_deref() == Some("idle")
    });
    assert_eq!(stop(current).unwrap(), false);
    assert_eq!(
        std::fs::read_to_string(folder.join(".env")).unwrap(),
        "MODE_TEST=1"
    );
    assert_eq!(
        turn_ends(&data, task),
        vec![("turn.finished".into(), Value::Null); 2]
    );
    b.call("server_shutdown", Value::Null).unwrap();
    assert!(daemon.0.wait().unwrap().success());
}

#[test]
fn targeted_stop_racing_another_client_ends_one_turn_and_only_its_card() {
    let Some(python) = ready() else { return };
    let dir = tempfile::tempdir().unwrap();
    let data = offline_data(dir.path());
    let ask = dir.path().join("ask-before-writing");
    std::fs::write(&ask, "").unwrap();
    let agent = agent(
        dir.path(),
        &python,
        "work",
        &[("FAKE_PROTECTED_CASE", &ask)],
    );
    let folder = folder(dir.path());
    std::fs::write(folder.join(".env"), "MODE_TEST=0").unwrap();
    let mut daemon = spawn(&data, &agent);
    let task = "desk-stop-race";
    let (a, _first) = window(&data);
    let (b, _second) = window(&data);
    a.call("subscribe", Value::Null).unwrap();
    b.call("subscribe", Value::Null).unwrap();
    start_in(&a, task, &folder, "auto");
    let cards = || b.call("subscribe", Value::Null).unwrap()["cards"].clone();
    until("first turn did not ask", || {
        cards().as_array().unwrap().len() == 1
    });
    let target = stop_target(&data, task, 1);
    let barrier = std::sync::Barrier::new(2);
    let stop = |client: &Connection| {
        barrier.wait();
        client.call("harness_stop_turn", target.clone()).unwrap()
    };
    let (one, two) = std::thread::scope(|scope| {
        let first = scope.spawn(|| stop(&a));
        let second = stop(&b);
        (first.join().unwrap(), second)
    });
    assert!(one.is_boolean() && two.is_boolean());
    assert_ne!(one, two);
    until("the targeted stop did not release its card", || {
        cards() == json!([]) && state(&a, task).as_deref() == Some("idle")
    });
    assert_eq!(
        turn_ends(&data, task),
        vec![("turn.failed".into(), json!("interrupted"))]
    );
    assert_eq!(
        std::fs::read_to_string(folder.join(".env")).unwrap(),
        "MODE_TEST=0"
    );
    std::fs::remove_file(ask).unwrap();
    send(&b, task, "Do the usual work.");
    assert_eq!(a.call("harness_stop_turn", target).unwrap(), false);
    until("second turn did not finish normally", || {
        state(&b, task).as_deref() == Some("idle")
    });
    assert_eq!(
        turn_ends(&data, task),
        vec![
            ("turn.failed".into(), json!("interrupted")),
            ("turn.finished".into(), Value::Null)
        ]
    );
    b.call("server_shutdown", Value::Null).unwrap();
    assert!(daemon.0.wait().unwrap().success());
}

fn events(data: &Path, task: &str) -> Vec<orcharness_kernel_store::journal::Event> {
    orcharness_kernel_store::journal::Journal::open_query_only(data.join("journal.sqlite3"))
        .unwrap()
        .task_events(task)
        .unwrap()
}

/// The turns' ends in the journal, in order: `turn.finished` or `turn.failed` with its reason.
fn turn_ends(data: &Path, task: &str) -> Vec<(String, Value)> {
    events(data, task)
        .into_iter()
        .filter(|e| matches!(e.kind.as_str(), "turn.finished" | "turn.failed"))
        .map(|e| (e.kind, e.payload["reason"].clone()))
        .collect()
}

/// What the scripted app-server logged under `key`.
fn logged(log: &Path, key: &str) -> Vec<Value> {
    std::fs::read_to_string(log)
        .unwrap_or_default()
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .filter_map(|entry| entry.get(key).cloned())
        .collect()
}

/// The requests orcharness sent the app-server with this method.
fn requests(log: &Path, method: &str) -> usize {
    logged(log, "received")
        .iter()
        .filter(|message| message["method"] == method)
        .count()
}

/// After turn/interrupt the strict fake logs replies to the dropped call only as late answers.
fn assert_only_abort_reply(log: &Path) {
    assert_eq!(logged(log, "pending_at_interrupt"), [json!("s-2-U1")]);
    until("the held call did not get its abandon answer", || {
        !logged(log, "late_answer").is_empty()
    });
    let replies: Vec<Value> = logged(log, "received")
        .into_iter()
        .filter(|m| m["id"] == "s-2-U1" && m.get("method").is_none())
        .collect();
    assert_eq!(replies.len(), 1, "{replies:?}");
    assert_eq!(
        replies[0]["result"],
        json!({"success":false,"contentItems":[{"type":"inputText","text":"Operation aborted"}]})
    );
}

fn state(window: &Connection, task: &str) -> Option<String> {
    state_of(&window.call("subscribe", Value::Null).unwrap(), task)
}

fn send(window: &Connection, task: &str, consigne: &str) {
    window
        .call(
            "harness_send",
            json!({ "taskId": task, "consigne": consigne, "attachments": [] }),
        )
        .unwrap();
}

/// Stop during a silent inference Codex took (its `turn/start` answered): the turn ends within
/// the bounds of the stop tests, checkpointed, failed as `interrupted`, with the user's reason;
/// the session stays open and the next message runs a complete turn in the same thread. A
/// second Stop of the same turn, and a Stop with no turn running, change nothing.
#[test]
fn harness_stop_ends_a_silent_turn_and_the_session_takes_the_next_message() {
    let Some(python) = ready() else { return };
    let dir = tempfile::tempdir().unwrap();
    let data = offline_data(dir.path());
    let log = dir.path().join("codex.log");
    let agent = agent(dir.path(), &python, "hang_once", &[("FAKE_LOG", &log)]);
    let folder = folder(dir.path());
    let _daemon = spawn(&data, &agent);
    let task = "desk-stop-silent";
    let (window, _updates) = window(&data);
    window.call("subscribe", Value::Null).unwrap();
    // A client finds the method in the daemon's table.
    let methods = window.call("server_methods", Value::Null).unwrap();
    assert!(
        methods
            .as_array()
            .unwrap()
            .iter()
            .any(|m| m["name"] == "harness_stop" && m["startsWork"] == false),
        "{methods}"
    );

    start(&window, task, &folder);
    until("Codex did not take the turn", || {
        requests(&log, "turn/start") == 1
    });
    std::thread::sleep(Duration::from_millis(300));
    let stopped = Instant::now();
    let first = window
        .call("harness_stop", json!({ "taskId": task }))
        .unwrap();
    assert_eq!(first, json!(true));
    let second = window
        .call("harness_stop", json!({ "taskId": task }))
        .unwrap();
    assert!(second.is_boolean(), "{second}");
    until("the stopped turn did not end", || {
        !turn_ends(&data, task).is_empty()
    });
    // As the engine's own stop test: `STOP_POLL`, then a cleanup the fake answers; and the
    // daemon's journal read every 50 ms.
    assert!(
        stopped.elapsed() < Duration::from_millis(1000 + 1500 + 500),
        "{:?}",
        stopped.elapsed()
    );
    until("the session did not come back to idle", || {
        state(&window, task).as_deref() == Some("idle")
    });
    let journal = events(&data, task);
    let at = |kind: &str| journal.iter().rposition(|e| e.kind == kind).unwrap();
    assert!(at("checkpoint.created") < at("turn.failed"));
    let failed = &journal[at("turn.failed")].payload;
    assert_eq!(failed["reason"], "interrupted");
    assert_eq!(
        failed["error"],
        "turn stopped before its end: stopped by the user"
    );
    assert_eq!(requests(&log, "turn/interrupt"), 1);
    // The thread says why the turn ended.
    let transcript = window
        .call("harness_transcript", json!({ "taskId": task }))
        .unwrap();
    assert!(
        transcript
            .to_string()
            .contains("turn stopped before its end: stopped by the user"),
        "{transcript}"
    );

    // No turn runs: harmless, and the next message runs to its end in the same thread.
    let idle = window
        .call("harness_stop", json!({ "taskId": task }))
        .unwrap();
    assert_eq!(idle, json!(false));
    send(&window, task, "Continue.");
    until("the next turn did not end", || {
        turn_ends(&data, task).len() == 2
    });
    assert_eq!(
        turn_ends(&data, task),
        [
            ("turn.failed".to_owned(), json!("interrupted")),
            ("turn.finished".to_owned(), Value::Null)
        ]
    );
    // The second turn's cell ran, sent at once after a Stop with no turn admitted, and its
    // whole result went to Codex.
    let answers = logged(&log, "tool_answer");
    assert_eq!(answers.len(), 1);
    assert!(
        !answers[0].to_string().to_lowercase().contains("interrupt"),
        "{answers:?}"
    );
    assert_eq!(requests(&log, "thread/start"), 1);
    assert_eq!(requests(&log, "turn/start"), 2);
    until("the session did not come back to idle", || {
        state(&window, task).as_deref() == Some("idle")
    });
    // The stop raised with no turn running reached neither of them.
    send(&window, task, "Once more.");
    until("the third turn did not end", || {
        turn_ends(&data, task).len() == 3
    });
    assert_eq!(turn_ends(&data, task)[2].0, "turn.finished");
}

/// The folder a running process works in.
fn working_folder(pid: u32) -> PathBuf {
    if cfg!(target_os = "linux") {
        return std::fs::read_link(format!("/proc/{pid}/cwd")).unwrap();
    }
    let listed = Command::new("/usr/sbin/lsof")
        .args(["-a", "-d", "cwd", "-Fn", "-p", &pid.to_string()])
        .output()
        .unwrap();
    let listed = String::from_utf8(listed.stdout).unwrap();
    let folder = listed.lines().find_map(|line| line.strip_prefix('n'));
    folder.expect("no working folder").into()
}

/// The first client can start the shared daemon from a project deleted later: it works from
/// elsewhere.
#[test]
fn a_shared_daemon_does_not_work_in_the_folder_it_was_started_from() {
    let dir = tempfile::tempdir().unwrap();
    let data = offline_data(dir.path());
    let project = data.parent().unwrap().join("project");
    std::fs::create_dir(&project).unwrap();
    let child = Command::new(ORCHARNESS_KERNELD)
        .arg("--data")
        .arg(&data)
        .current_dir(&project)
        .env(local::WATCH_PID_ENV, std::process::id().to_string())
        .stdin(Stdio::null())
        .spawn()
        .unwrap();
    let daemon = Daemon(child);
    until("the daemon did not open its socket", || {
        local::socket(&data).exists()
    });
    std::fs::remove_dir(&project).unwrap();
    assert_eq!(working_folder(daemon.0.id()), Path::new("/"));
    let (window, _updates) = window(&data);
    assert!(window.call("harness_status", Value::Null).is_ok());
}

/// A session deleted while its cell runs: the turn ends there, its result never reaches Codex,
/// and nothing of the session stays.
#[test]
fn deleting_a_session_ends_its_running_turn_and_asks_nothing_more_of_the_model() {
    let Some(python) = ready() else { return };
    let dir = tempfile::tempdir().unwrap();
    let data = offline_data(dir.path());
    let log = dir.path().join("codex.log");
    let agent = agent(dir.path(), &python, "hold_once", &[("FAKE_LOG", &log)]);
    let folder = folder(dir.path());
    let _daemon = spawn(&data, &agent);
    let (window, updates) = window(&data);
    window.call("subscribe", Value::Null).unwrap();
    let task = "desk-delete-cell";
    start(&window, task, &folder);
    until("the cell did not start", || {
        std::fs::read_to_string(folder.join("kernel.pid")).is_ok_and(|p| !p.is_empty())
    });
    let raised = Instant::now();
    window
        .call("harness_delete", json!({ "taskId": task }))
        .unwrap();
    assert!(raised.elapsed() < Duration::from_secs(10));
    assert!(logged(&log, "tool_answer").is_empty());
    assert_only_abort_reply(&log);
    assert_eq!(requests(&log, "turn/start"), 1);
    assert!(events(&data, task).is_empty());
    // Whoever follows the turn hears why it ended.
    let said: Vec<Value> = updates.try_iter().collect();
    let why = |update: &Value| update.to_string().contains("its session was deleted");
    assert!(said.iter().any(why), "{said:?}");
}

/// Stop during a running cell: the cell is interrupted at once and its result never reaches
/// Codex; the turn ends as stopped and the next message runs. Interrupt alone
/// (`harness_interrupt`) is unchanged: the cell ends, its result goes to Codex, and the turn goes on to its end.
#[test]
fn harness_stop_ends_a_running_cell_without_its_result_and_interrupt_lets_the_turn_go_on() {
    let Some(python) = ready() else { return };
    // The third case: a daemon whose launcher blocked its signals. The cell's interrupt is a
    // SIGINT inside the kernel, which inherited that mask: found on 29/11/2026 with a real
    // turn through the candidate package, where the cell ran to its limit after Stop.
    for (method, task, blocked) in [
        ("harness_stop", "desk-stop-cell", false),
        ("harness_interrupt", "desk-interrupt-cell", false),
        ("harness_stop", "desk-stop-cell-blocked", true),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let data = offline_data(dir.path());
        let log = dir.path().join("codex.log");
        let agent = agent(dir.path(), &python, "hold_once", &[("FAKE_LOG", &log)]);
        let folder = folder(dir.path());
        let _daemon = spawn_from(&data, &agent, blocked);
        let (window, _updates) = window(&data);
        window.call("subscribe", Value::Null).unwrap();
        start(&window, task, &folder);
        until("the cell did not start", || {
            std::fs::read_to_string(folder.join("kernel.pid")).is_ok_and(|p| !p.is_empty())
        });
        let kernel = std::fs::read_to_string(folder.join("kernel.pid"))
            .ok()
            .and_then(|inner| host_kernel_pid(&data, task, &inner))
            .unwrap();
        // The engine was started with no signal blocked, whatever the daemon's launcher did:
        // the daemon's own reset, which the kernel's (it empties its mask itself) would hide.
        let masks = logged(&log, "sigmask");
        assert!(
            !masks.is_empty() && masks.iter().all(|mask| mask == &json!([])),
            "{method} blocked={blocked}: {masks:?}"
        );
        let raised = Instant::now();
        let answer = window.call(method, json!({ "taskId": task })).unwrap();
        assert_eq!(answer, json!(true), "{method}");
        until("the turn did not end", || {
            !turn_ends(&data, task).is_empty()
        });
        // The cell slept 300 s: it was interrupted, not waited for.
        assert!(
            raised.elapsed() < Duration::from_secs(10),
            "{method}: {:?}",
            raised.elapsed()
        );
        let answers = logged(&log, "tool_answer");
        if method == "harness_stop" {
            assert_eq!(
                turn_ends(&data, task),
                [("turn.failed".to_owned(), json!("interrupted"))]
            );
            assert!(answers.is_empty(), "{answers:?}");
            assert_only_abort_reply(&log);
        } else {
            assert_eq!(
                turn_ends(&data, task),
                [("turn.finished".to_owned(), Value::Null)]
            );
            assert_eq!(answers.len(), 1, "{answers:?}");
        }
        until("the session did not come back to idle", || {
            state(&window, task).as_deref() == Some("idle")
        });
        // The cell ended by its SIGINT, not with its kernel: the same process is there.
        assert!(alive(&kernel), "{method}: kernel {kernel} is gone");
        send(&window, task, "Continue.");
        until("the next turn did not end", || {
            turn_ends(&data, task).len() == 2
        });
        assert_eq!(turn_ends(&data, task)[1].0, "turn.finished", "{method}");
        assert!(folder.join("hello.txt").exists(), "{method}");
        // The next turn had its own ids, and nothing of the first one was still waiting.
        assert!(logged(&log, "turn_refused_pending").is_empty(), "{method}");
        let answers = logged(&log, "tool_answer");
        assert_eq!(answers.last().unwrap()["id"], "s-2-U2", "{method}");
        if method == "harness_stop" {
            // Nor did another reply come later, with the next turn: the abort was the only one.
            let replies = logged(&log, "received")
                .into_iter()
                .filter(|m| m["id"] == "s-2-U1" && m.get("method").is_none())
                .count();
            assert_eq!(replies, 1, "{method}");
        }
    }
}

/// With `runtime.context` on, every failed turn is a boundary of the saved context: after a
/// Stop, Codex's thread is not kept. The next message rebuilds the context from the journal
/// in a new thread and runs to its end.
#[test]
fn after_harness_stop_with_runtime_context_the_next_message_rebuilds_its_context() {
    let Some(python) = ready() else { return };
    let dir = tempfile::tempdir().unwrap();
    let data = offline_data(dir.path());
    orcharness_kernel_core::flags::write_file(
        &data,
        orcharness_kernel_core::flags::Flag::RuntimeContext,
        Some(true),
    )
    .unwrap();
    let log = dir.path().join("codex.log");
    let agent = agent(dir.path(), &python, "hang_once", &[("FAKE_LOG", &log)]);
    let folder = folder(dir.path());
    let _daemon = spawn(&data, &agent);
    let task = "desk-stop-context";
    let (window, _updates) = window(&data);
    window.call("subscribe", Value::Null).unwrap();
    start(&window, task, &folder);
    until("Codex did not take the turn", || {
        requests(&log, "turn/start") == 1
    });
    std::thread::sleep(Duration::from_millis(300));
    window
        .call("harness_stop", json!({ "taskId": task }))
        .unwrap();
    until("the session did not come back to idle", || {
        !turn_ends(&data, task).is_empty() && state(&window, task).as_deref() == Some("idle")
    });
    send(&window, task, "Continue.");
    until("the next turn did not end", || {
        turn_ends(&data, task).len() == 2
    });
    let failures: Vec<Value> = events(&data, task)
        .into_iter()
        .filter(|e| e.kind == "turn.failed")
        .map(|e| e.payload)
        .collect();
    assert_eq!(turn_ends(&data, task)[1].0, "turn.finished", "{failures:?}");
    assert_eq!(requests(&log, "thread/start"), 2);
    let starts: Vec<Value> = logged(&log, "received")
        .into_iter()
        .filter(|m| m["method"] == "turn/start")
        .collect();
    // The next prompt went to the new thread, not the old one.
    assert_eq!(starts[0]["params"]["threadId"], "T1");
    assert_eq!(starts[1]["params"]["threadId"], "T2");
    let prompts: Vec<String> = starts
        .iter()
        .map(|m| m["params"]["input"][0]["text"].as_str().unwrap().to_owned())
        .collect();
    assert!(prompts[1].contains("Work."), "{}", prompts[1]);
    assert!(
        prompts[1].contains("Current user request:\nContinue."),
        "{}",
        prompts[1]
    );
}

/// With `runtime.context` on, a reopened session's engine gets no recap, yet still reads
/// what removed features left behind: mail never delivered (named, never its text) and
/// Python data saved by `rlm.state_save`.
#[test]
fn a_resumed_session_with_runtime_context_names_what_removed_features_left_pending() {
    let Some(python) = ready() else { return };
    let dir = tempfile::tempdir().unwrap();
    let data = offline_data(dir.path());
    orcharness_kernel_core::flags::write_file(
        &data,
        orcharness_kernel_core::flags::Flag::RuntimeContext,
        Some(true),
    )
    .unwrap();
    let log = dir.path().join("codex.log");
    let agent = agent(dir.path(), &python, "plain", &[("FAKE_LOG", &log)]);
    let folder = folder(dir.path());
    let task = "desk-context-left";
    let _daemon = spawn(&data, &agent);
    let (window, _updates) = window(&data);
    window.call("subscribe", Value::Null).unwrap();
    start(&window, task, &folder);
    until("the first turn did not end", || {
        turn_ends(&data, task).len() == 1 && state(&window, task).as_deref() == Some("idle")
    });
    window
        .call("harness_close", json!({ "taskId": task }))
        .unwrap();
    until("the session is not closed", || {
        state(&window, task).as_deref() == Some("closed")
    });
    // What an earlier version left: a question never read, Python data saved.
    let journal =
        orcharness_kernel_store::journal::Journal::open(data.join("journal.sqlite3")).unwrap();
    journal
        .append(task, Some(1), "kernel.state_saved", json!({"name": "rows"}))
        .unwrap();
    journal
        .append(
            task,
            None,
            "mail.sent",
            json!({"id": "q-1", "from": "w", "to": task, "kind": "question",
                "text": "secret text"}),
        )
        .unwrap();
    drop(journal);
    window
        .call(
            "harness_resume",
            json!({"taskId": task, "engine": "codex", "consigne": "Continue.",
                "attachments": []}),
        )
        .unwrap();
    until("the resumed turn did not end", || {
        turn_ends(&data, task).len() == 2
    });
    let starts: Vec<Value> = logged(&log, "received")
        .into_iter()
        .filter(|m| m["method"] == "thread/start")
        .collect();
    assert_eq!(
        turn_ends(&data, task)[1].0,
        "turn.finished",
        "{:?}",
        turn_ends(&data, task)
    );
    assert_eq!(starts.len(), 2, "{starts:?}");
    let notes = starts[1]["params"]["developerInstructions"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(
        notes.contains("Conversation history is restored separately"),
        "{notes}"
    );
    assert!(notes.contains("question q-1 from w"), "{notes}");
    assert!(notes.contains("`rlm.state_save`"), "{notes}");
    assert!(!notes.contains("secret text"), "{notes}");
}

/// `harness_prepare` (30/11/2026): the task and its engine are set up before the first
/// message, which `harness_start` then brings under the same id. Until then no turn
/// exists, Codex got a thread and no `turn/start`, and no client lists the task (neither
/// the journal read without a task nor a window's snapshot); one that is never used is
/// deleted whole, and one prepared for something else starts cold.
#[test]
fn a_prepared_task_runs_its_first_message_and_an_unused_one_leaves_nothing() {
    let Some(python) = ready() else { return };
    let dir = tempfile::tempdir().unwrap();
    let data = offline_data(dir.path());
    let log = dir.path().join("codex.log");
    let agent = agent(dir.path(), &python, "tool", &[("FAKE_LOG", &log)]);
    let folder = folder(dir.path());
    let _daemon = spawn(&data, &agent);
    let (window, updates) = window(&data);
    window.call("subscribe", Value::Null).unwrap();
    let prepare = |task: &str, mode: &str| {
        let call = json!({
            "taskId": task,
            "repo": folder,
            "engine": "codex",
            "placement": "folder",
            "permissionMode": mode,
        });
        window.call("harness_prepare", call)
    };
    let listed = |task: &str| {
        let call = json!({ "limit": 500, "kind": "task.created" });
        let created = window.call("harness_journal", call).unwrap();
        created
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["taskId"] == task)
    };
    let waits = |task: &str| {
        until("the prepared task is not ready", || {
            updates.try_iter().any(|u| {
                assert!(u["type"] != "error" && u["state"] != "failed", "{u}");
                u["type"] == "status" && u["taskId"] == task && u["state"] == "idle"
            })
        });
    };

    let used = "desk-prepared-used";
    assert_eq!(prepare(used, "auto").unwrap()["state"], "starting");
    waits(used);
    let kinds =
        |task: &str| -> Vec<String> { events(&data, task).into_iter().map(|e| e.kind).collect() };
    assert!(
        kinds(used).contains(&"session.prepared".to_owned()),
        "{:?}",
        kinds(used)
    );
    assert!(
        events(&data, used).iter().all(|e| e.turn.is_none()),
        "no turn before a message"
    );
    assert_eq!(requests(&log, "thread/start"), 1);
    assert_eq!(
        requests(&log, "turn/start"),
        0,
        "nothing is asked of the model"
    );
    assert!(!listed(used));
    assert_eq!(state(&window, used), None, "not in a window's snapshot");
    assert!(data.join("prepared").join(used).exists());
    // Asked again for the same thing: the same task. A message goes through `harness_start`.
    assert_eq!(prepare(used, "auto").unwrap()["state"], "idle");
    let sent = window.call(
        "harness_send",
        json!({ "taskId": used, "consigne": "suite", "attachments": [] }),
    );
    assert!(sent.unwrap_err().contains("harness_start"));

    // Its first message runs on what was prepared: one task, one thread.
    assert_eq!(start(&window, used, &folder)["state"], "running");
    until("the first turn did not end", || {
        !turn_ends(&data, used).is_empty()
    });
    assert_eq!(turn_ends(&data, used)[0].0, "turn.finished");
    let created = kinds(used)
        .iter()
        .filter(|kind| *kind == "task.created")
        .count();
    assert_eq!(created, 1);
    assert_eq!(requests(&log, "thread/start"), 1);
    assert_eq!(requests(&log, "turn/start"), 1);
    assert!(listed(used));
    // A session like any other from here: in a window's snapshot, and it takes a message.
    until("the session did not go back to waiting", || {
        state(&window, used).as_deref() == Some("idle")
    });
    assert!(!data.join("prepared").join(used).exists());
    send(&window, used, "Once more.");
    until("the second turn did not end", || {
        turn_ends(&data, used).len() == 2
    });

    // Never used: deleted by its client, nothing of it is left.
    let unused = "desk-prepared-unused";
    prepare(unused, "auto").unwrap();
    waits(unused);
    window
        .call("harness_delete", json!({ "taskId": unused }))
        .unwrap();
    assert!(events(&data, unused).is_empty());
    assert!(!data.join("prepared").join(unused).exists());
    assert!(!data.join("sessions").join(unused).exists());
    assert!(!listed(unused));

    // Prepared in a worktree-less folder for one mode, started in another: the mode comes
    // with the message, the prepared task is kept.
    let moved = "desk-prepared-mode";
    prepare(moved, "full").unwrap();
    waits(moved);
    start(&window, moved, &folder);
    until("the turn in another mode did not end", || {
        !turn_ends(&data, moved).is_empty()
    });
    let kinds = kinds(moved);
    let created = kinds.iter().filter(|kind| *kind == "task.created").count();
    assert_eq!(created, 1, "{kinds:?}");
    let at = |kind: &str| kinds.iter().position(|k| k == kind);
    assert!(at("task.mode_changed") < at("turn.started"), "{kinds:?}");
    assert!(at("task.mode_changed").is_some(), "{kinds:?}");
}

/// `mcpDisabled` of `harness_start` on the wire (issue #159): an invalid name is refused
/// before anything starts, with the check every MCP method makes; a valid one leaves the
/// task's server off after its first turn.
#[test]
fn harness_start_turns_off_the_mcp_servers_it_names() {
    let Some(python) = ready() else { return };
    let dir = tempfile::tempdir().unwrap();
    let data = offline_data(dir.path());
    let agent = agent(dir.path(), &python, "tool", &[]);
    let folder = folder(dir.path());
    let _daemon = spawn(&data, &agent);
    let (window, _updates) = window(&data);
    let config = json!({ "type": "remote", "url": "http://127.0.0.1:9/mcp" });
    let added = json!({ "name": "docs", "config": config });
    window.call("harness_mcp_add", added).unwrap();
    let start = |task: &str, off: Value| {
        window.call(
            "harness_start",
            json!({
                "taskId": task,
                "repo": folder,
                "engine": "codex",
                "placement": "folder",
                "permissionMode": "auto",
                "consigne": "Work.",
                "attachments": [],
                "mcpDisabled": off,
            }),
        )
    };
    let refused = start("desk-mcp-off-wire-1", json!(["a b"])).unwrap_err();
    assert!(refused.contains("invalid server name \"a b\""), "{refused}");
    assert!(events(&data, "desk-mcp-off-wire-1").is_empty());
    let task = "desk-mcp-off-wire-2";
    start(task, json!(["docs"])).unwrap();
    until("the first turn did not end", || {
        !turn_ends(&data, task).is_empty()
    });
    let statuses = window
        .call("harness_mcp_statuses", json!({ "taskId": task }))
        .unwrap();
    let docs = statuses
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["name"] == "docs");
    let docs = docs.unwrap_or_else(|| panic!("{statuses}"));
    assert_eq!(
        docs["status"],
        json!({ "status": "disabled" }),
        "{statuses}"
    );
}

/// Data it cannot open end the daemon with the reason, naming the file: it holds neither the socket
/// nor the lock, and the next one opens as soon as the file is repaired.
#[test]
fn a_daemon_that_cannot_open_its_data_says_why_and_leaves() {
    let dir = tempfile::tempdir().unwrap();
    let data = offline_data(dir.path());
    let flags = data.join("flags.json");
    let sound = std::fs::read(&flags).ok();
    for damaged in ["{", "[]", r#"{"python_env":"yes"}"#] {
        std::fs::write(&flags, damaged).unwrap();
        let deadline = Instant::now() + WAIT;
        let mut child = Command::new(ORCHARNESS_KERNELD)
            .arg("--data")
            .arg(&data)
            .env(local::WATCH_PID_ENV, std::process::id().to_string())
            .stdin(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let status = loop {
            if let Some(status) = child.try_wait().unwrap() {
                break status;
            }
            if Instant::now() > deadline {
                let _ = child.kill();
                panic!("{damaged}: the daemon stays");
            }
            std::thread::sleep(Duration::from_millis(20));
        };
        let mut said = String::new();
        child
            .stderr
            .take()
            .unwrap()
            .read_to_string(&mut said)
            .unwrap();
        assert!(!status.success(), "{damaged}: {said}");
        assert!(
            said.lines().last().unwrap().contains("flags.json"),
            "{damaged}: {said}"
        );
        assert!(!local::socket(&data).exists(), "{damaged}");
    }
    match sound {
        Some(sound) => std::fs::write(&flags, sound).unwrap(),
        None => std::fs::remove_file(&flags).unwrap(),
    }
    let _daemon = spawn(&data, Path::new("/nonexistent"));
    let (window, _events) = window(&data);
    drop(window);
}

/// A daemon the test starts itself ([`spawn_from`]) watches the test process, so that it
/// ends with it where no parent death signal holds (macOS, the window between fork and
/// `prctl`). Linux only: it reads the daemon's environment in `/proc`.
#[cfg(target_os = "linux")]
#[test]
fn a_daemon_the_test_starts_watches_the_test_process() {
    let dir = tempfile::tempdir().unwrap();
    let data = offline_data(dir.path());
    let daemon = spawn(&data, &dir.path().join("codex"));
    let environ = std::fs::read(format!("/proc/{}/environ", daemon.0.id())).unwrap();
    let watched = format!("{}={}", local::WATCH_PID_ENV, std::process::id());
    assert!(
        environ.split(|b| *b == 0).any(|v| v == watched.as_bytes()),
        "{watched} absent"
    );
}

/// A daemon a window started (`local::start`) ends with the process its environment
/// names, its socket and data folder still there: a killed test leaves none behind.
#[test]
fn a_daemon_ends_with_the_process_it_watches() {
    let dir = tempfile::tempdir().unwrap();
    let data = offline_data(dir.path());
    let mut watched = Command::new("sleep").arg("60").spawn().unwrap();
    let stream = local::reach(&bounded(&data, watched.id()), &data).unwrap();
    let window = Connection::open(stream, |_| {}, || {}).unwrap();
    assert!(window.call("server_version", Value::Null).is_ok());
    watched.kill().unwrap();
    watched.wait().unwrap();
    until("the daemon outlives the process it watches", || {
        std::os::unix::net::UnixStream::connect(local::socket(&data)).is_err()
    });
    assert!(data.exists());
}

#[cfg(target_os = "linux")]
#[test]
fn a_daemon_stops_while_the_watched_process_is_still_a_zombie() {
    let dir = tempfile::tempdir().unwrap();
    let data = offline_data(dir.path());
    let mut watched = Command::new("sleep").arg("60").spawn().unwrap();
    let stream = local::reach(&bounded(&data, watched.id()), &data).unwrap();
    let window = Connection::open(stream, |_| {}, || {}).unwrap();
    assert!(window.call("server_version", Value::Null).is_ok());
    watched.kill().unwrap();
    let deadline = Instant::now() + WAIT;
    let stopped = loop {
        if std::os::unix::net::UnixStream::connect(local::socket(&data)).is_err() {
            break true;
        }
        if Instant::now() >= deadline {
            break false;
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    watched.wait().unwrap();
    assert!(
        stopped,
        "daemon waited for the parent to reap the watched process"
    );
}
