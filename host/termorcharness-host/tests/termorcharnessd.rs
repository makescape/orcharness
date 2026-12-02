//! `termorcharnessd` from the outside (DEV-ESC-46): the binary on a data directory of its own,
//! reached on its socket as the window reaches it, with the scripted Codex app-server
//! standing in for Codex (`TERMORCHARNESS_CODEX`), so no model runs.
// The local daemon refuses to start when the server feature enables the SSH host backend.
#![cfg(all(unix, not(feature = "server")))]
#[path = "../../../tests/support/executable.rs"]
mod executable_fixture;

use serde_json::{json, Value};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{channel, Receiver};
use std::time::{Duration, Instant};
use termorcharness_host::daemon::local::{self, Build, Connection};

const TERMORCHARNESSD: &str = env!("CARGO_BIN_EXE_termorcharnessd");
const FAKE: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/tests/fixtures/daemon_codex.py"
);
const WAIT: Duration = Duration::from_secs(60);

/// What the test needs from the machine, or why it is skipped.
fn ready() -> Option<PathBuf> {
    termorcharness_sandbox::testing::backend_or_skip()?;
    let python = termorcharness_kernel::find_python();
    if python.is_none() {
        termorcharness_sandbox::testing::skip(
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
        termorcharness_engine_codex::CODEX_VERSION
    );
    for (key, path) in settings {
        line.push_str(&format!(" '{key}={}'", path.display()));
    }
    let script = dir.join("codex");
    executable_fixture::write(&script, format!("#!/bin/sh\n{line} \"$@\"\n"), 0o700);
    script
}

/// `termorcharnessd` started by the test, killed if the test ends early.
struct Daemon(Child);

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn spawn(data: &Path, agent: &Path) -> Daemon {
    spawn_from(data, agent, false, &[])
}

/// `blocked`: the daemon starts as from a thread that blocks its signals, which a process
/// keeps across exec (measured from the desktop app: SIGINT, SIGTERM, SIGHUP and others).
fn spawn_from(data: &Path, agent: &Path, blocked: bool, env: &[(&str, &str)]) -> Daemon {
    let mut command = Command::new(TERMORCHARNESSD);
    command
        .arg("--data")
        .arg(data)
        .env("TERMORCHARNESS_CODEX", agent)
        .envs(env.iter().copied())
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
            "termorcharnessd n’a pas ouvert son socket"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
    Daemon(child)
}

/// `termorcharnessd` as a window starts it (`local::start`), ended with the process named
/// by `watched`: never left behind by a test that is killed, its data folder kept or not.
fn bounded(data: &Path, watched: u32) -> PathBuf {
    let exe = data
        .parent()
        .unwrap()
        .join(format!("termorcharnessd-watching-{watched}"));
    if !exe.exists() {
        executable_fixture::write(
            &exe,
            format!(
                "#!/bin/sh\n{}={watched} exec '{TERMORCHARNESSD}' \"$@\"\n",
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
        termorcharness_store::journal::Journal::open_query_only(data.join("journal.sqlite3"))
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

/// The data of a daemon under test: `termorcharnessd` prepares termorcharness's Python environment when
/// it opens (DEV-ESC-83), a download a test never makes. The scripted agent is a script
/// of a temporary folder running one of this repository, which the engine profile cannot
/// read (both under denied roots): `engine.sandbox` off, tested by `termorcharness-engine-acp`.
fn offline_data(dir: &Path) -> PathBuf {
    use termorcharness_core::flags::{write_file, Flag};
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
fn killing_termorcharnessd_ends_its_kernels_and_engines_and_it_listens_on_no_port() {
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
        Err(error) => termorcharness_sandbox::testing::skip(format_args!(
            "lsof introuvable ({error}) : ports en écoute non vérifiés"
        )),
    }

    // Sessions work: neither a shutdown nor another build replaces it.
    let refused = window.call("server_shutdown_for_update", Value::Null);
    assert!(refused.is_err(), "{refused:?}");
    let (other, build) = local::reach_current(Path::new(TERMORCHARNESSD), &data).unwrap();
    assert_eq!(build, Build::Older);
    drop(other);

    daemon.0.kill().unwrap();
    daemon.0.wait().unwrap();
    until("le kernel ou le moteur survit à termorcharnessd", || {
        !alive(&kernel) && !alive(&engine)
    });
}

#[test]
fn the_window_starts_termorcharnessd_once_and_replaces_an_idle_one_of_another_build() {
    if termorcharness_sandbox::testing::backend_or_skip().is_none() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let data = offline_data(dir.path());
    let exe = &bounded(&data, std::process::id());

    let first = local::reach(exe, &data).unwrap();
    // Its harness holds the data: a window cannot open one beside it.
    assert!(local::hold_in_process(&data).unwrap().is_none());
    // A second daemon on the same data finds the first one and leaves.
    let second = Command::new(TERMORCHARNESSD)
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

    let window = Connection::open(stream, |_| {}, || {}).unwrap();
    let status = window.call("harness_status", Value::Null).unwrap();
    assert_eq!(status["available"], true, "{status}");
    // Read once it answered: it binds its socket, logs its start, then serves, so a
    // connection may come between the first two (seen under load: 1 start read).
    let log = std::fs::read_to_string(data.join(local::LOG)).unwrap();
    let starts = log.lines().filter(|l| l.contains("(sandbox :")).count();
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
    // Right after `idle`: the host's wake check of that turn may still run, and the
    // shutdown waits for it (`reserve_update`), never refused for it.
    second.call("server_shutdown", Value::Null).unwrap();
    assert!(daemon.0.wait().unwrap().success());
}

// ---- The user's Stop (`harness_stop`) ---------------------------------------------------

fn events(data: &Path, task: &str) -> Vec<termorcharness_store::journal::Event> {
    termorcharness_store::journal::Journal::open_query_only(data.join("journal.sqlite3"))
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

/// The requests termorcharness sent the app-server with this method.
fn requests(log: &Path, method: &str) -> usize {
    logged(log, "received")
        .iter()
        .filter(|message| message["method"] == method)
        .count()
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
    until("Codex n’a pas pris le tour", || {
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
    until("le tour arrêté ne s’est pas terminé", || {
        !turn_ends(&data, task).is_empty()
    });
    // As the engine's own stop test: `STOP_POLL`, then a cleanup the fake answers; and the
    // daemon's journal read every 50 ms.
    assert!(
        stopped.elapsed() < Duration::from_millis(1000 + 1500 + 500),
        "{:?}",
        stopped.elapsed()
    );
    until("la session n’est pas revenue au repos", || {
        state(&window, task).as_deref() == Some("idle")
    });
    let journal = events(&data, task);
    let at = |kind: &str| journal.iter().rposition(|e| e.kind == kind).unwrap();
    assert!(at("checkpoint.created") < at("turn.failed"));
    let failed = &journal[at("turn.failed")].payload;
    assert_eq!(failed["reason"], "interrupted");
    assert_eq!(
        failed["error"],
        "tour arrêté avant sa fin : arrêté par l’utilisateur"
    );
    assert_eq!(requests(&log, "turn/interrupt"), 1);
    // The thread says why the turn ended.
    let transcript = window
        .call("harness_transcript", json!({ "taskId": task }))
        .unwrap();
    assert!(
        transcript
            .to_string()
            .contains("tour arrêté avant sa fin : arrêté par l’utilisateur"),
        "{transcript}"
    );

    // No turn runs: harmless, and the next message runs to its end in the same thread.
    let idle = window
        .call("harness_stop", json!({ "taskId": task }))
        .unwrap();
    assert_eq!(idle, json!(false));
    send(&window, task, "Continue.");
    until("le tour suivant ne s’est pas terminé", || {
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
    until("la session n’est pas revenue au repos", || {
        state(&window, task).as_deref() == Some("idle")
    });
    // The stop raised with no turn running reached neither of them.
    send(&window, task, "Encore.");
    until("le troisième tour ne s’est pas terminé", || {
        turn_ends(&data, task).len() == 3
    });
    assert_eq!(turn_ends(&data, task)[2].0, "turn.finished");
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
        let _daemon = spawn_from(&data, &agent, blocked, &[]);
        let (window, _updates) = window(&data);
        window.call("subscribe", Value::Null).unwrap();
        start(&window, task, &folder);
        until("la cellule n’a pas démarré", || {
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
        until("le tour ne s’est pas terminé", || {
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
            // The withheld call was dropped by `turn/interrupt`, and answered only once Codex
            // confirmed it: a failed "Operation aborted", never its result.
            assert_eq!(logged(&log, "pending_at_interrupt"), [json!("s-2-U1")]);
            until(
                "l’appel retenu n’a pas reçu sa réponse d’abandon",
                || !logged(&log, "late_answer").is_empty(),
            );
            let replies: Vec<Value> = logged(&log, "received")
                .into_iter()
                .filter(|m| m["id"] == "s-2-U1" && m.get("method").is_none())
                .collect();
            assert_eq!(replies.len(), 1, "{replies:?}");
            assert_eq!(replies[0]["result"]["success"], false);
            assert_eq!(
                replies[0]["result"]["contentItems"][0]["text"],
                "Operation aborted"
            );
        } else {
            assert_eq!(
                turn_ends(&data, task),
                [("turn.finished".to_owned(), Value::Null)]
            );
            assert_eq!(answers.len(), 1, "{answers:?}");
        }
        until("la session n’est pas revenue au repos", || {
            state(&window, task).as_deref() == Some("idle")
        });
        // The cell ended by its SIGINT, not with its kernel: the same process is there.
        assert!(alive(&kernel), "{method}: kernel {kernel} is gone");
        send(&window, task, "Continue.");
        until("le tour suivant ne s’est pas terminé", || {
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
    termorcharness_core::flags::write_file(
        &data,
        termorcharness_core::flags::Flag::RuntimeContext,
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
    until("Codex n’a pas pris le tour", || {
        requests(&log, "turn/start") == 1
    });
    std::thread::sleep(Duration::from_millis(300));
    window
        .call("harness_stop", json!({ "taskId": task }))
        .unwrap();
    until("la session n’est pas revenue au repos", || {
        !turn_ends(&data, task).is_empty() && state(&window, task).as_deref() == Some("idle")
    });
    send(&window, task, "Continue.");
    until("le tour suivant ne s’est pas terminé", || {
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
    assert!(prompts[1].contains("Travaille."), "{}", prompts[1]);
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
    termorcharness_core::flags::write_file(
        &data,
        termorcharness_core::flags::Flag::RuntimeContext,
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
    until("le premier tour ne s’est pas terminé", || {
        turn_ends(&data, task).len() == 1 && state(&window, task).as_deref() == Some("idle")
    });
    window
        .call("harness_close", json!({ "taskId": task }))
        .unwrap();
    until("la session n’est pas fermée", || {
        state(&window, task).as_deref() == Some("closed")
    });
    // What an earlier version left: a question never read, Python data saved.
    let journal =
        termorcharness_store::journal::Journal::open(data.join("journal.sqlite3")).unwrap();
    journal
        .append(task, Some(1), "kernel.state_saved", json!({"name": "rows"}))
        .unwrap();
    journal
        .append(
            task,
            None,
            "mail.sent",
            json!({"id": "q-1", "from": "w", "to": task, "kind": "question",
                "text": "texte secret"}),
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
    until("le tour repris ne s’est pas terminé", || {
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
    assert!(!notes.contains("texte secret"), "{notes}");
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
        until("la tâche préparée n’est pas prête", || {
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
    until("le premier tour ne s’est pas terminé", || {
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
    until("la session ne s’est pas remise en attente", || {
        state(&window, used).as_deref() == Some("idle")
    });
    assert!(!data.join("prepared").join(used).exists());
    send(&window, used, "Encore.");
    until("le deuxième tour ne s’est pas terminé", || {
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
    prepare(moved, "ask").unwrap();
    waits(moved);
    start(&window, moved, &folder);
    until("le tour dans un autre mode ne s’est pas terminé", || {
        !turn_ends(&data, moved).is_empty()
    });
    let kinds = kinds(moved);
    let created = kinds.iter().filter(|kind| *kind == "task.created").count();
    assert_eq!(created, 1, "{kinds:?}");
    let at = |kind: &str| kinds.iter().position(|k| k == kind);
    assert!(at("task.mode_changed") < at("turn.started"), "{kinds:?}");
    assert!(at("task.mode_changed").is_some(), "{kinds:?}");
}

/// A daemon whose socket is gone (its data folder removed: a test that panicked drops
/// its temporary folder) exits by itself instead of staying an orphan.
#[test]
fn a_daemon_whose_socket_is_gone_exits() {
    if termorcharness_sandbox::testing::backend_or_skip().is_none() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let data = offline_data(dir.path());
    let mut daemon = spawn(&data, Path::new("/bin/false"));
    std::fs::remove_file(local::socket(&data)).unwrap();
    until("le daemon ne s’est pas arrêté sans son socket", || {
        daemon.0.try_wait().unwrap().is_some()
    });
}

/// A factory reset moves the data folder, socket included, before it answers: a daemon
/// that looks for its socket all along still sends that answer before it exits.
#[test]
fn a_factory_reset_answers_although_it_moves_the_socket() {
    if termorcharness_sandbox::testing::backend_or_skip().is_none() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let data = offline_data(dir.path());
    // Enough files for the purge to outlast many looks at the socket.
    let filler = data.join("scratch");
    std::fs::create_dir_all(&filler).unwrap();
    for n in 0..4000 {
        std::fs::write(filler.join(n.to_string()), "x").unwrap();
    }
    let mut daemon = spawn_from(
        &data,
        Path::new("/bin/false"),
        false,
        &[("TERMORCHARNESSD_SOCKET_CHECK_MS", "1")],
    );
    let (window, _updates) = window(&data);
    let report = window
        .call("harness_factory_reset", json!({ "dataDir": data }))
        .expect("la réponse de la réinitialisation doit arriver");
    assert!(report.is_object(), "{report}");
    assert!(!data.exists(), "les données doivent être retirées");
    until("le daemon doit s’arrêter après sa réponse", || {
        daemon.0.try_wait().unwrap().is_some()
    });
}

/// A daemon on data whose purge outlasts many looks at its socket, looked for every ms.
fn resetting_daemon(dir: &Path) -> (PathBuf, Daemon) {
    let data = offline_data(dir);
    let filler = data.join("scratch");
    std::fs::create_dir_all(&filler).unwrap();
    for n in 0..4000 {
        std::fs::write(filler.join(n.to_string()), "x").unwrap();
    }
    let daemon = spawn_from(
        &data,
        Path::new("/bin/false"),
        false,
        &[("TERMORCHARNESSD_SOCKET_CHECK_MS", "1")],
    );
    (data, daemon)
}

/// Two resets on one connection: the one refused beside the other never lets the
/// watcher back during the other's purge, and both answers arrive.
#[test]
fn two_resets_at_once_both_answer() {
    if termorcharness_sandbox::testing::backend_or_skip().is_none() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let (data, _daemon) = resetting_daemon(dir.path());
    let (window, _updates) = window(&data);
    let params = json!({ "dataDir": data });
    let (first, second) = std::thread::scope(|scope| {
        let first = scope.spawn(|| window.call("harness_factory_reset", params.clone()));
        let second = scope.spawn(|| window.call("harness_factory_reset", params.clone()));
        (first.join().unwrap(), second.join().unwrap())
    });
    let answers = [&first, &second];
    assert_eq!(
        answers.iter().filter(|answer| answer.is_ok()).count(),
        1,
        "{first:?} {second:?}"
    );
    assert!(
        answers.iter().all(|answer| answer
            .as_ref()
            .err()
            .is_none_or(|e| e != "connexion perdue")),
        "{first:?} {second:?}"
    );
}

/// A reset that fails after its quarantine (its purge finds the quarantine still filled,
/// written into as it empties it) sends its error before the watcher may end the daemon
/// whose socket went with the data.
#[test]
fn a_reset_failing_after_its_quarantine_answers_its_error() {
    use std::sync::atomic::{AtomicBool, Ordering};
    if termorcharness_sandbox::testing::backend_or_skip().is_none() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let (data, mut daemon) = resetting_daemon(dir.path());
    let (window, _updates) = window(&data);
    let answered = AtomicBool::new(false);
    let outcome = std::thread::scope(|scope| {
        scope.spawn(|| {
            let mut n = 0;
            while !answered.load(Ordering::SeqCst) {
                let quarantine = std::fs::read_dir(dir.path()).ok().and_then(|entries| {
                    entries
                        .flatten()
                        .find(|e| e.file_name().to_string_lossy().starts_with("data.reset-"))
                });
                if let Some(quarantine) = quarantine {
                    let _ = std::fs::write(quarantine.path().join(format!("late-{n}")), "x");
                    n += 1;
                }
            }
        });
        let outcome = window.call("harness_factory_reset", json!({ "dataDir": data }));
        answered.store(true, Ordering::SeqCst);
        outcome
    });
    let error = outcome.unwrap_err();
    // Refused at its purge, the data already in quarantine: its own error, not a lost line.
    assert!(error.contains("non gérées"), "{error}");
    assert!(!data.exists());
    until("le daemon doit s’arrêter, son socket parti", || {
        daemon.0.try_wait().unwrap().is_some()
    });
}

/// A daemon a window started (`local::start`) ends with the process its environment
/// names, its socket and data folder still there: a killed test leaves none behind.
#[test]
fn a_daemon_ends_with_the_process_it_watches() {
    if termorcharness_sandbox::testing::backend_or_skip().is_none() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let data = offline_data(dir.path());
    let mut watched = Command::new("sleep").arg("60").spawn().unwrap();
    let stream = local::reach(&bounded(&data, watched.id()), &data).unwrap();
    let window = Connection::open(stream, |_| {}, || {}).unwrap();
    assert!(window.call("server_version", Value::Null).is_ok());
    watched.kill().unwrap();
    watched.wait().unwrap();
    until("le daemon survit au processus qu’il surveille", || {
        std::os::unix::net::UnixStream::connect(local::socket(&data)).is_err()
    });
    assert!(data.exists());
}
