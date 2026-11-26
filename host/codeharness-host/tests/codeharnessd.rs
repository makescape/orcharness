//! `codeharnessd` from the outside (DEV-ESC-46): the binary on a data directory of its own,
//! reached on its socket as the window reaches it, with the scripted Codex app-server
//! standing in for Codex (`CODEHARNESS_CODEX`), so no model runs.
#![cfg(unix)]

use codeharness_host::daemon::local::{self, Build, Connection};
use serde_json::{json, Value};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{channel, Receiver};
use std::time::{Duration, Instant};

const CODEHARNESSD: &str = env!("CARGO_BIN_EXE_codeharnessd");
const FAKE: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/tests/fixtures/daemon_codex.py"
);
const WAIT: Duration = Duration::from_secs(60);

/// What the test needs from the machine, or why it is skipped.
fn ready() -> Option<PathBuf> {
    codeharness_sandbox::testing::backend_or_skip()?;
    let python = codeharness_kernel::find_python();
    if python.is_none() {
        codeharness_sandbox::testing::skip(
            "l’agent scripté est un script Python 3, introuvable ici",
        );
    }
    python
}

/// The scripted app-server answers initialize, playing the requested lifecycle scenario.
fn agent(dir: &Path, python: &Path, turn: &str, settings: &[(&str, &Path)]) -> PathBuf {
    let mut line = format!(
        "exec '{}' '{FAKE}' FAKE_VERSION={} FAKE_TURN={turn}",
        python.display(),
        codeharness_engine_codex::CODEX_VERSION
    );
    for (key, path) in settings {
        line.push_str(&format!(" '{key}={}'", path.display()));
    }
    let script = dir.join("codex");
    std::fs::write(&script, format!("#!/bin/sh\n{line} \"$@\"\n")).unwrap();
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o700)).unwrap();
    script
}

/// `codeharnessd` started by the test, killed if the test ends early.
struct Daemon(Child);

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn spawn(data: &Path, agent: &Path) -> Daemon {
    let child = Command::new(CODEHARNESSD)
        .arg("--data")
        .arg(data)
        .env("CODEHARNESS_CODEX", agent)
        .stdin(Stdio::null())
        .spawn()
        .unwrap();
    let deadline = Instant::now() + WAIT;
    while !local::socket(data).exists() {
        assert!(
            Instant::now() < deadline,
            "codeharnessd n’a pas ouvert son socket"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
    Daemon(child)
}

/// A window: its connection and the updates it receives.
fn window(data: &Path) -> (Connection, Receiver<Value>) {
    let (sender, updates) = channel();
    let stream = local::reach(Path::new(CODEHARNESSD), data).unwrap();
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
                "consigne": "Travaille.",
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
        codeharness_store::journal::Journal::open_query_only(data.join("journal.sqlite3")).ok()?;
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

/// The data of a daemon under test: `codeharnessd` prepares codeharness's Python environment when
/// it opens (DEV-ESC-83), a download a test never makes. The scripted agent is a script
/// of a temporary folder running one of this repository, which the engine profile cannot
/// read (both under denied roots): `engine.sandbox` off, tested by `codeharness-engine-acp`.
fn offline_data(dir: &Path) -> PathBuf {
    use codeharness_core::flags::{write_file, Flag};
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
    until("le tour n’a pas commencé", || {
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
    until("le tour ne s’est pas terminé sans fenêtre", || {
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
fn killing_codeharnessd_ends_its_kernels_and_engines_and_it_listens_on_no_port() {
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
    until("le kernel n’a pas démarré sa cellule", || {
        std::fs::read_to_string(&kernel_pid).is_ok_and(|p| !p.is_empty())
    });
    let mut kernel = None;
    until(
        "le PID du kernel n’est pas visible depuis l’hôte",
        || {
            kernel = std::fs::read_to_string(&kernel_pid)
                .ok()
                .and_then(|inner| host_kernel_pid(&data, task, &inner));
            kernel.is_some()
        },
    );
    let kernel = kernel.unwrap();
    let engine = std::fs::read_to_string(&agent_pid).unwrap();
    assert!(alive(&kernel), "kernel {kernel} is not running");
    assert!(alive(&engine), "engine {engine} is not running");

    // A socket in the data directory, private, and no TCP port, even during a turn.
    let socket = std::fs::metadata(local::socket(&data)).unwrap();
    assert_eq!(socket.permissions().mode() & 0o777, 0o600);
    match Command::new("lsof")
        .args(["-nP", "-a", "-iTCP", "-sTCP:LISTEN", "-p"])
        .arg(daemon.0.id().to_string())
        .output()
    {
        Ok(listening) => assert!(
            listening.stdout.is_empty(),
            "{}",
            String::from_utf8_lossy(&listening.stdout)
        ),
        Err(error) => codeharness_sandbox::testing::skip(format_args!(
            "lsof introuvable ({error}) : ports en écoute non vérifiés"
        )),
    }

    // Sessions work: neither a shutdown nor another build replaces it.
    let refused = window.call("server_shutdown_for_update", Value::Null);
    assert!(refused.is_err(), "{refused:?}");
    let (other, build) = local::reach_current(Path::new(CODEHARNESSD), &data).unwrap();
    assert_eq!(build, Build::Older);
    drop(other);

    daemon.0.kill().unwrap();
    daemon.0.wait().unwrap();
    until("le kernel ou le moteur survit à codeharnessd", || {
        !alive(&kernel) && !alive(&engine)
    });
}

#[test]
fn the_window_starts_codeharnessd_once_and_replaces_an_idle_one_of_another_build() {
    if codeharness_sandbox::testing::backend_or_skip().is_none() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let data = offline_data(dir.path());
    let exe = Path::new(CODEHARNESSD);

    let first = local::reach(exe, &data).unwrap();
    // Its harness holds the data: a window cannot open one beside it.
    assert!(local::hold_in_process(&data).unwrap().is_none());
    // A second daemon on the same data finds the first one and leaves.
    let second = Command::new(CODEHARNESSD)
        .arg("--data")
        .arg(&data)
        .output()
        .unwrap();
    assert!(second.status.success());
    assert!(String::from_utf8_lossy(&second.stderr).contains("répond déjà"));
    drop(first);

    // This test is another build than the binary: an idle daemon is replaced.
    let (stream, build) = local::reach_current(exe, &data).unwrap();
    assert_eq!(build, Build::Current);
    let log = std::fs::read_to_string(data.join(local::LOG)).unwrap();
    let starts = log.lines().filter(|l| l.contains("(sandbox :")).count();
    assert_eq!(starts, 2, "{log}");

    let window = Connection::open(stream, |_| {}, || {}).unwrap();
    let status = window.call("harness_status", Value::Null).unwrap();
    assert_eq!(status["available"], true, "{status}");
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
    let agent = agent(dir.path(), &python, "tool", &[]);
    let folder = folder(dir.path());
    let mut daemon = spawn(&data, &agent);
    let task = "desk-esc46-card";

    let (first, updates) = window(&data);
    first.call("subscribe", Value::Null).unwrap();
    // Demander: the cell asks for its card, and the turn waits on it.
    start_in(&first, task, &folder, "ask");
    until("la carte n’est pas arrivée", || {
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
    until("le tour ne s’est pas terminé après la carte", || {
        let snapshot = second.call("subscribe", Value::Null).unwrap();
        state_of(&snapshot, task).as_deref() == Some("idle")
    });
    assert!(folder.join("hello.txt").exists());
    second.call("server_shutdown", Value::Null).unwrap();
    assert!(daemon.0.wait().unwrap().success());
}
