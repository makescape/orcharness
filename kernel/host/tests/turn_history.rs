//! A turn the client names is taken back in an open session, through the daemon
//! (`turnHistoryProtocol`): whatever the engine (the scripted Claude Code, Codex and ACP agent
//! of this repository, so no model runs), the next message opens a new conversation that
//! holds the turns before it and nothing of it, in that daemon and in the next one. A variant
//! of the session (`variantForkProtocol`) reads the turns it keeps alone. The rules
//! themselves, on closed tasks: `src/turn_history/tests.rs`, `src/variant_fork/tests.rs`.
// The local daemon refuses to start when the server feature enables the SSH host backend.
#![cfg(all(unix, not(feature = "server")))]
#[path = "../../cli/tests/support/executable.rs"]
mod executable_fixture;
use orcharness_kernel_core::flags::{write_file, Flag};
use orcharness_kernel_host::daemon::client::{Client, CALL_LIMIT};
use orcharness_kernel_host::daemon::local;
use orcharness_kernel_sandbox::testing::{backend_or_skip, skip};
use serde_json::{json, Value};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const ORCHARNESS_KERNELD: &str = env!("CARGO_BIN_EXE_orcharness-kerneld");
const TASK: &str = "desk-turn-history";
const WAIT: Duration = Duration::from_secs(180);

/// The daemon's stdin, closed to end it as a window that goes away does.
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

/// A data folder, a project, and one scripted engine, which logs all it receives.
struct Setup {
    dir: tempfile::TempDir,
    engine: &'static str,
    variable: &'static str,
}

impl Setup {
    /// `None` once skipped.
    fn new(engine: &'static str) -> Option<Self> {
        backend_or_skip()?;
        let Some(python) = orcharness_kernel_python::find_python() else {
            skip("the fake engines are Python 3 scripts, not found here");
            return None;
        };
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let data = root.join("data");
        std::fs::create_dir_all(&data).unwrap();
        write_file(&data, Flag::PythonEnv, Some(false)).unwrap();
        // The scripts live in this repository, which the engine profile does not read.
        write_file(&data, Flag::EngineSandbox, Some(false)).unwrap();
        // `claude -p`: the SDK bridge is not built for tests.
        write_file(&data, Flag::ClaudeSdk, Some(false)).unwrap();
        let (variable, version, printed, script) = match engine {
            "claude" => (
                "ORCHARNESS_KERNEL_CLAUDE",
                orcharness_kernel_engine_claude::CLAUDE_VERSION,
                "VERSION (Claude Code)",
                "/../engine-claude/tests/fake_claude.py",
            ),
            "codex" => (
                "ORCHARNESS_KERNEL_CODEX",
                orcharness_kernel_engine_codex::CODEX_VERSION,
                "codex-cli VERSION",
                "/tests/fixtures/daemon_codex.py",
            ),
            _ => (
                "ORCHARNESS_KERNEL_OPENCODE",
                orcharness_kernel_engine_acp::opencode::OPENCODE_VERSION,
                "opencode vVERSION",
                "/../engine-acp/tests/fake_acp.py",
            ),
        };
        let script = format!("{}{script}", env!("CARGO_MANIFEST_DIR"));
        // Its settings by the environment for Claude Code, by arguments for the two others.
        let settings = format!(
            "FAKE_TURN=$turn FAKE_LOG='{log}' FAKE_VERSION={version} FAKE_CLAUDE_VERSION={version} \
             FAKE_SIGNED_IN=1 FAKE_NAME=OpenCode FAKE_LOAD=1",
            log = root.join("engine.log").display(),
        );
        let run = if engine == "claude" {
            format!("{settings} exec {python:?} {script:?} \"$@\"")
        } else {
            format!("exec {python:?} {script:?} {settings} \"$@\"")
        };
        executable_fixture::write(
            &root.join("engine"),
            format!(
                "#!/bin/sh\n[ \"$1\" = --version ] && {{ echo '{printed}'; exit 0; }}\n\
                 turn=tool\n[ -f '{hang}' ] && turn=hang\n{run}\n",
                printed = printed.replace("VERSION", version),
                hang = root.join("hang").display(),
            ),
            0o755,
        );
        let repo = root.join("project");
        std::fs::create_dir_all(&repo).unwrap();
        std::fs::write(repo.join("project.txt"), "project\n").unwrap();
        for args in [
            &["init", "-q", "-b", "main"][..],
            &["add", "."],
            &["commit", "-q", "-m", "init"],
        ] {
            let done = Command::new("git")
                .arg("-C")
                .arg(&repo)
                .args(["-c", "user.name=t", "-c", "user.email=t@t"])
                .args(args)
                .status()
                .unwrap();
            assert!(done.success());
        }
        Some(Self {
            dir,
            engine,
            variable,
        })
    }

    fn repo(&self) -> PathBuf {
        self.dir.path().join("project")
    }

    /// Everything the engine received so far, its command line included.
    fn log(&self) -> String {
        std::fs::read_to_string(self.dir.path().join("engine.log")).unwrap_or_default()
    }

    fn message(&self, consigne: &str) -> Value {
        json!({ "taskId": TASK, "engine": self.engine, "consigne": consigne, "attachments": [],
                "model": null, "effort": null, "fast": null })
    }

    /// A session of three turns, idle.
    fn three_turns(&self, placement: &str) -> Daemon {
        let daemon = Daemon::start(self);
        let mut start = self.message("MARKER-ONE");
        for (key, value) in [
            ("repo", json!(self.repo())),
            ("placement", json!(placement)),
            ("permissionMode", json!("full")),
            ("system", Value::Null),
            ("systemDigest", Value::Null),
        ] {
            start[key] = value;
        }
        daemon.call("harness_start", start);
        daemon.finished(1);
        for (n, consigne) in [(2, "MARKER-TWO"), (3, "MARKER-THREE")] {
            daemon.send(consigne);
            daemon.finished(n);
        }
        daemon
    }
}

/// `orcharness-kerneld --stdio` on the setup's engine.
struct Daemon {
    child: Child,
    input: Input,
    client: Arc<Client>,
}

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Daemon {
    fn start(setup: &Setup) -> Self {
        let mut child = Command::new(ORCHARNESS_KERNELD)
            .arg(local::STDIO_ARG)
            .arg("--data")
            .arg(setup.dir.path().join("data"))
            .env(setup.variable, setup.dir.path().join("engine"))
            .env_remove("ORCHARNESS_KERNEL_CLAUDE_SDK")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let input = Input(Arc::new(Mutex::new(child.stdin.take())));
        let client = Arc::new(Client::new(input.clone(), local::PEER));
        let output = child.stdout.take().unwrap();
        let reader = Arc::clone(&client);
        std::thread::spawn(move || reader.read(output, |_| {}));
        Self {
            child,
            input,
            client,
        }
    }

    fn call(&self, method: &str, params: Value) -> Value {
        self.client
            .call(method, params, CALL_LIMIT)
            .unwrap_or_else(|error| panic!("{method} : {error}"))
    }

    /// Admitted durably, under a key of its own, as a window sends it.
    fn send(&self, consigne: &str) {
        self.call(
            "harness_send",
            json!({ "taskId": TASK, "consigne": consigne, "attachments": [],
                    "model": null, "effort": null, "fast": null, "idempotencyKey": consigne }),
        );
    }

    fn edit(&self, method: &str, turn: u32, files: &str, key: &str) -> Value {
        let params = json!({ "taskId": TASK, "expectedTurn": turn, "files": files,
                             "idempotencyKey": key });
        self.call(method, params)
    }

    fn history(&self) -> Value {
        self.call("harness_turn_history", json!({ "taskId": TASK }))
    }

    fn state(&self, task_id: &str) -> Value {
        let snapshot = self.call("subscribe", Value::Null);
        let tasks = snapshot["tasks"].as_array().unwrap();
        tasks
            .iter()
            .find(|task| task["taskId"] == task_id)
            .map_or(Value::Null, |task| task["state"].clone())
    }

    /// Until `count` turns finished and the task is idle; a failed one fails the test.
    fn finished(&self, count: usize) {
        self.finished_task(TASK, count);
    }

    fn finished_task(&self, task_id: &str, count: usize) {
        let deadline = Instant::now() + WAIT;
        loop {
            let params = json!({ "limit": 1000, "taskId": task_id });
            let events = self.call("harness_journal", params);
            let events = events.as_array().unwrap();
            if let Some(failed) = events.iter().find(|e| e["kind"] == "turn.failed") {
                panic!("turn failed: {failed}");
            }
            let ended = events.iter().filter(|e| e["kind"] == "turn.finished");
            if ended.count() >= count && self.state(task_id) == "idle" {
                return;
            }
            assert!(Instant::now() < deadline, "turn {count} never finished");
            std::thread::sleep(Duration::from_millis(100));
        }
    }

    /// Closes the task and ends by its standard input, as when its window goes away.
    fn close(mut self) {
        self.call("harness_close", json!({ "taskId": TASK }));
        self.input.0.lock().unwrap().take();
        let deadline = Instant::now() + WAIT;
        while self.child.try_wait().unwrap().is_none() {
            assert!(Instant::now() < deadline, "the daemon does not stop");
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}

/// The two files a turn of the scripted engines may leave, and the project's.
fn files(folder: &Path) -> Vec<(String, Vec<u8>)> {
    let mut found: Vec<_> = std::fs::read_dir(folder)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.is_file() && !path.ends_with(".git"))
        .map(|path| {
            let name = path.file_name().unwrap().to_string_lossy().into_owned();
            (name, std::fs::read(&path).unwrap())
        })
        .collect();
    found.sort();
    found
}

/// What the engine receives from the message after the undo to the end of the next daemon's
/// turn: the turns before, never the one taken back, and no session from before it.
fn the_engine_forgets_the_turn(engine: &'static str, placement: &str, asked: &str) {
    let Some(setup) = Setup::new(engine) else {
        return;
    };
    let daemon = setup.three_turns(placement);
    let before = setup.log();
    assert!(
        before.contains("MARKER-THREE"),
        "{engine} logs what it reads"
    );
    let folder = match placement {
        "folder" => setup.repo(),
        _ => setup.dir.path().join("data/worktrees").join(TASK),
    };
    let left = files(&folder);

    let undone = daemon.edit("harness_undo_turn", 3, asked, "undo");
    assert_eq!(undone["status"], "done", "{undone}");
    assert_eq!(undone["prompt"], "MARKER-THREE");
    assert_eq!(undone["turns"], json!([1, 2]));
    if asked == "keep" {
        assert_eq!(files(&folder), left);
    }
    daemon.send("MARKER-FOUR");
    daemon.finished(4);
    let log = setup.log();
    let read = &log[before.len()..];
    for kept in ["MARKER-ONE", "MARKER-TWO", "MARKER-FOUR"] {
        assert!(read.contains(kept), "{engine} without {kept}: {read}");
    }
    for gone in ["MARKER-THREE", "--resume", "session/load", "thread/resume"] {
        assert!(!read.contains(gone), "{engine} reads {gone}: {read}");
    }
    assert_eq!(daemon.history()["turns"], json!([1, 2, 4]));

    daemon.close();
    let daemon = Daemon::start(&setup);
    daemon.call("harness_resume", setup.message("MARKER-FIVE"));
    daemon.finished(5);
    let log = setup.log();
    let read = &log[before.len()..];
    assert!(read.contains("MARKER-FIVE"));
    assert!(!read.contains("MARKER-THREE"), "{engine}: {read}");
    // The receipt outlives the daemon that gave it.
    let again = daemon.edit("harness_undo_turn", 3, asked, "undo");
    assert_eq!(again, undone);
}

#[test]
fn claude_code_forgets_a_turn_taken_back() {
    the_engine_forgets_the_turn("claude", "worktree", "restore");
}

#[test]
fn codex_forgets_a_turn_taken_back_with_its_files_in_the_users_folder() {
    the_engine_forgets_the_turn("codex", "folder", "restore");
}

#[test]
fn an_acp_agent_forgets_a_turn_taken_back_in_the_users_folder() {
    the_engine_forgets_the_turn("opencode", "folder", "keep");
}

/// A message bound to the turn its client saw (`expectedTurn`, `sendAdmissionProtocol`):
/// refused once the thread went on or back, run once when it stands, and what became of its
/// key is read afterwards, by the next daemon too.
#[test]
fn a_message_bound_to_a_turn_runs_only_after_that_turn_and_its_key_tells_so() {
    let Some(setup) = Setup::new("codex") else {
        return;
    };
    let daemon = setup.three_turns("folder");
    let status = daemon.call("harness_status", Value::Null);
    assert_eq!(status["sendAdmissionProtocol"], 1);
    let bound = |text: &str, turn: u32, key: &str| {
        let mut message = setup.message(text);
        message["expectedTurn"] = json!(turn);
        message["idempotencyKey"] = json!(key);
        message
    };
    let told = |daemon: &Daemon, key: &str| {
        let params = json!({ "taskId": TASK, "idempotencyKey": key });
        daemon.call("harness_send_admission", params)
    };
    let refused = |daemon: &Daemon, method: &str, params: Value| {
        let answer = daemon.client.call(method, params, CALL_LIMIT);
        let error = answer.unwrap_err();
        assert_eq!(error, orcharness_rpc::admission::EXPECTED_TURN_CHANGED);
    };
    // Behind and ahead of the thread: nothing is taken, and the key stays free.
    refused(&daemon, "harness_send", bound("MARKER-LATE", 2, "bound"));
    refused(&daemon, "harness_send", bound("MARKER-LATE", 4, "bound"));
    assert_eq!(told(&daemon, "bound"), json!({ "admitted": false }));
    // The turn it saw was taken back since: the last one is the turn before.
    let undone = daemon.edit("harness_undo_turn", 3, "keep", "undo");
    assert_eq!(undone["status"], "done", "{undone}");
    refused(&daemon, "harness_send", bound("MARKER-LATE", 3, "bound"));
    daemon.call("harness_send", bound("MARKER-BOUND", 2, "bound"));
    daemon.finished(4);
    let taken = json!({ "admitted": true, "state": "started", "turn": 4 });
    assert_eq!(told(&daemon, "bound"), taken);
    // Sent again, though the thread went on: the same message, already taken.
    daemon.call("harness_send", bound("MARKER-BOUND", 2, "bound"));
    assert_eq!(daemon.history()["turns"], json!([1, 2, 4]));

    // A closed session, opened again by the next daemon.
    daemon.close();
    let daemon = Daemon::start(&setup);
    assert_eq!(told(&daemon, "bound"), taken);
    refused(&daemon, "harness_resume", bound("MARKER-LATE", 2, "again"));
    assert_eq!(told(&daemon, "again"), json!({ "admitted": false }));
    assert_ne!(
        daemon.state(TASK),
        "idle",
        "a refused message opens nothing"
    );
    daemon.call("harness_resume", bound("MARKER-AGAIN", 4, "again"));
    daemon.finished(5);
    assert_eq!(told(&daemon, "again")["turn"], 5);
    let log = setup.log();
    assert!(!log.contains("MARKER-LATE"));
    // A session this daemon does not know is no proof that nothing was sent.
    let unknown = json!({ "taskId": "desk-unknown", "idempotencyKey": "bound" });
    let unknown = daemon
        .client
        .call("harness_send_admission", unknown, CALL_LIMIT);
    assert!(unknown.is_err());
    // Bound without a key: its client could not learn what became of it.
    let mut keyless = bound("MARKER-LATE", 5, "none");
    keyless.as_object_mut().unwrap().remove("idempotencyKey");
    let error = daemon.client.call("harness_send", keyless, CALL_LIMIT);
    assert!(error.unwrap_err().contains("needs an idempotencyKey"));
}

/// Put back before the next message, the turn is one the engine reads again.
#[test]
fn a_turn_put_back_is_read_again() {
    let Some(setup) = Setup::new("codex") else {
        return;
    };
    let daemon = setup.three_turns("worktree");
    let before = setup.log().len();
    let undone = daemon.edit("harness_undo_turn", 3, "restore", "undo");
    let redone = daemon.edit("harness_redo_turn", 3, "restore", "redo");
    assert_eq!(redone["turns"], json!([1, 2, 3]));
    assert_eq!(redone["treeAfter"], undone["treeBefore"]);
    daemon.send("MARKER-FOUR");
    daemon.finished(4);
    let read = setup.log()[before..].to_owned();
    assert!(read.contains("MARKER-THREE"), "{read}");
    let late = daemon.edit("harness_redo_turn", 3, "keep", "late");
    assert_eq!(late["code"], "redo_expired");
}

/// A variant made from the second message of an open session: its engine reads the first
/// exchange alone, and the source goes on in its own conversation, untouched.
#[test]
fn a_variant_reads_the_turns_it_keeps_and_its_source_goes_on() {
    const VARIANT: &str = "desk-turn-variant";
    let sessions = [
        ("codex", "folder"),
        ("claude", "folder"),
        ("opencode", "worktree"),
    ];
    for (engine, placement) in sessions {
        let Some(setup) = Setup::new(engine) else {
            return;
        };
        let daemon = setup.three_turns(placement);
        let status = daemon.call("harness_status", Value::Null);
        assert_eq!(status["variantForkProtocol"], 1);
        let folder = match placement {
            "folder" => setup.repo(),
            _ => setup.dir.path().join("data/worktrees").join(TASK),
        };
        let left = files(&folder);
        let before = setup.log().len();
        let made = daemon.call(
            "harness_fork_task",
            json!({ "taskId": TASK, "forkId": VARIANT, "variantId": "v", "anchorTurn": 1,
                    "files": "keep", "untracked": [] }),
        );
        assert_eq!(made["status"], "done", "{engine}: {made}");
        assert_eq!(made["worktree"], true);
        assert_eq!(made["folder"].is_string(), placement == "folder", "{made}");
        let mut first = setup.message("MARKER-VARIANT");
        first["taskId"] = json!(VARIANT);
        daemon.call("harness_resume", first);
        daemon.finished_task(VARIANT, 1);
        let read = setup.log()[before..].to_owned();
        for kept in ["MARKER-ONE", "MARKER-VARIANT"] {
            assert!(read.contains(kept), "{engine} without {kept}: {read}");
        }
        for gone in ["MARKER-TWO", "MARKER-THREE", "--resume", "session/load"] {
            assert!(!read.contains(gone), "{engine} reads {gone}: {read}");
        }
        assert_eq!(files(&folder), left);

        let before = setup.log().len();
        daemon.send("MARKER-FOUR");
        daemon.finished(4);
        let read = setup.log()[before..].to_owned();
        assert!(read.contains("MARKER-FOUR"), "{read}");
        assert!(!read.contains("MARKER-VARIANT"), "{read}");
        // The conversation it had, not a new one from a recap.
        assert!(!read.contains("MARKER-ONE"), "{engine}: {read}");
    }
}

/// While a turn runs, an undo is refused and the turn goes on; two windows that ask at once
/// take one turn back, not two. Once the daemon was killed during the turn, nothing runs it
/// any more: it is taken back like any other, and its message is not sent again.
#[test]
fn a_running_turn_refuses_until_its_host_is_gone_and_two_requests_take_one_turn_back() {
    let Some(setup) = Setup::new("claude") else {
        return;
    };
    let daemon = setup.three_turns("worktree");
    let answers: Vec<Value> = std::thread::scope(|scope| {
        let ask = |key: &'static str| {
            let daemon = &daemon;
            scope.spawn(move || daemon.edit("harness_undo_turn", 3, "keep", key))
        };
        let asked = [ask("window-1"), ask("window-2")];
        asked.map(|answer| answer.join().unwrap()).to_vec()
    });
    let done = answers.iter().filter(|answer| answer["status"] == "done");
    assert_eq!(done.count(), 1, "{answers:?}");
    let refused = answers.iter().find(|answer| answer["status"] == "refused");
    let code = refused.unwrap()["code"].as_str().unwrap();
    assert!(["busy", "top_changed"].contains(&code), "{answers:?}");
    assert_eq!(daemon.history()["turns"], json!([1, 2]));
    daemon.close();

    std::fs::write(setup.dir.path().join("hang"), "").unwrap();
    let daemon = Daemon::start(&setup);
    daemon.call("harness_resume", setup.message("MARKER-FOUR"));
    let deadline = Instant::now() + WAIT;
    while !setup.log().contains("MARKER-FOUR") {
        assert!(Instant::now() < deadline, "the turn never started");
        std::thread::sleep(Duration::from_millis(50));
    }
    for turn in [2, 4] {
        let refused = daemon.edit("harness_undo_turn", turn, "keep", "during");
        assert_eq!(refused["code"], "turn_running", "{refused}");
    }
    assert_eq!(daemon.state(TASK), "running");
    let history = daemon.history();
    assert_eq!(history["busy"], true);
    assert_eq!(history["turns"], json!([1, 2, 4]));

    drop(daemon);
    std::fs::remove_file(setup.dir.path().join("hang")).unwrap();
    let daemon = Daemon::start(&setup);
    let history = daemon.history();
    assert_eq!(history["busy"], false, "{history}");
    assert_eq!(history["undo"]["turn"], 4);
    let undone = daemon.edit("harness_undo_turn", 4, "restore", "after");
    assert_eq!(undone["status"], "done", "{undone}");
    assert_eq!(undone["turns"], json!([1, 2]));
    let before = setup.log().len();
    daemon.call("harness_resume", setup.message("MARKER-FIVE"));
    daemon.finished(3);
    let read = setup.log()[before..].to_owned();
    assert!(read.contains("MARKER-FIVE"), "{read}");
    assert!(!read.contains("MARKER-FOUR"), "{read}");
    assert_eq!(daemon.history()["turns"], json!([1, 2, 5]));
}
