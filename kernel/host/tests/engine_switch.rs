//! A session switches engine between two turns through the daemon (`harness_send` with
//! `engine`): same task id, worktree, kernel and transcript; the old engine's process ends,
//! the new one starts from a bounded recap of the earlier turns, and the journal says so
//! (`task.engine_changed` with `inSession`). A switch refused (a turn running, an unknown
//! engine) or failed (the new engine does not start) leaves the session on its engine with
//! no message admitted; a daemon started again goes on with the engine switched to. The
//! scripted Claude Code (`fake_claude.py`, `claude -p`) and Codex (`daemon_codex.py`) stand
//! in for the real ones, so no model runs.
// The local daemon refuses to start when the server feature enables the SSH host backend.
#![cfg(all(unix, not(feature = "server")))]
use orcharness_kernel_core::flags::{write_file, Flag};
use orcharness_kernel_host::daemon::client::{Client, CALL_LIMIT};
use orcharness_kernel_host::daemon::local;
use orcharness_kernel_sandbox::testing::{backend_or_skip, skip};
use serde_json::{json, Value};
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const ORCHARNESS_KERNELD: &str = env!("CARGO_BIN_EXE_orcharness-kerneld");
const FAKE_CLAUDE: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../engine-claude/tests/fake_claude.py"
);
const FAKE_CODEX: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/tests/fixtures/daemon_codex.py"
);
const TASK: &str = "desk-engine-switch";
const WAIT: Duration = Duration::from_secs(180);
/// The head of the recap an engine switched to reads (`switched_recap`).
const SWITCHED: &str = "switched this task from";
/// The longest recap (`RECAP_MAX_CHARS` in `resume/recap.rs`).
const RECAP_MAX: usize = 12_000;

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

/// `orcharness-kerneld --stdio`, its Claude Code and Codex the scripted ones.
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
            .arg(&setup.data)
            .env("ORCHARNESS_KERNEL_CLAUDE", &setup.claude)
            .env("ORCHARNESS_KERNEL_CODEX", &setup.codex)
            // A real difference between the user's MCP configurations legitimately
            // adds a capabilities note to the next prompt. Keep both test homes empty.
            .env("CLAUDE_CONFIG_DIR", setup.data.join("claude-config"))
            .env("CODEX_HOME", setup.data.join("codex-home"))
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

    fn try_call(&self, method: &str, params: Value) -> Result<Value, String> {
        self.client.call(method, params, CALL_LIMIT)
    }

    fn call(&self, method: &str, params: Value) -> Value {
        self.try_call(method, params)
            .unwrap_or_else(|error| panic!("{method} : {error}"))
    }

    fn events(&self) -> Vec<Value> {
        self.events_for(TASK)
    }

    fn events_for(&self, task: &str) -> Vec<Value> {
        let mut events = self.call("harness_journal", json!({ "limit": 1000, "taskId": task }));
        let mut events = std::mem::take(events.as_array_mut().unwrap());
        events.sort_by_key(|e| e["seq"].as_i64());
        events
    }

    fn kinds(&self, kind: &str) -> Vec<Value> {
        self.events()
            .into_iter()
            .filter(|e| e["kind"] == kind)
            .map(|e| e["payload"].clone())
            .collect()
    }

    /// The RPC returns a display preview above 4096 characters. Check that
    /// preview against the exact durable event before inspecting its recap.
    fn engine_changes(&self, setup: &Setup) -> Vec<Value> {
        let visible: Vec<_> = self
            .events()
            .into_iter()
            .filter(|e| e["kind"] == "task.engine_changed")
            .collect();
        let journal = orcharness_kernel_store::journal::Journal::open_query_only(
            setup.data.join("journal.sqlite3"),
        )
        .unwrap();
        let recorded = journal
            .task_kinds(&[TASK], &["task.engine_changed"])
            .unwrap();
        assert_eq!(visible.len(), recorded.len());
        visible
            .into_iter()
            .zip(recorded)
            .map(|(view, event)| {
                assert_eq!(view["seq"], event.seq);
                let text = event.payload.to_string();
                if text.chars().count() > 4096 {
                    assert_eq!(
                        view["payload"],
                        json!({"truncated":text.chars().take(4096).collect::<String>()})
                    );
                } else {
                    assert_eq!(view["payload"], event.payload);
                }
                event.payload
            })
            .collect()
    }

    /// Until `count` turns of the task ended, finished or failed, and the task is idle.
    fn ended(&self, count: usize) {
        let deadline = Instant::now() + WAIT;
        while self
            .events()
            .iter()
            .filter(|e| e["kind"] == "turn.finished" || e["kind"] == "turn.failed")
            .count()
            < count
        {
            assert!(Instant::now() < deadline, "turn {count} never finished");
            std::thread::sleep(Duration::from_millis(200));
        }
        loop {
            let state = self.task()["state"].as_str().map(str::to_owned);
            match state.as_deref() {
                Some("idle") => return,
                None | Some("failed" | "closed") => {
                    panic!("task never back to idle: state {state:?}")
                }
                _ => {}
            }
            assert!(
                Instant::now() < deadline,
                "task never back to idle: state {state:?}"
            );
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    /// Until `count` turns finished; a failed one fails the test.
    fn finished(&self, count: usize) {
        self.ended(count);
        let failed = self.kinds("turn.failed");
        assert!(failed.is_empty(), "turn failed: {failed:?}");
    }

    /// The task as the daemon shows it to a window (`subscribe`), `Null` when absent.
    fn task(&self) -> Value {
        let snapshot = self.call("subscribe", Value::Null);
        snapshot["tasks"]
            .as_array()
            .and_then(|tasks| tasks.iter().find(|task| task["taskId"] == TASK).cloned())
            .unwrap_or(Value::Null)
    }

    /// Until the task's state is `state`.
    fn reaches(&self, state: &str) {
        let deadline = Instant::now() + WAIT;
        while self.task()["state"] != state {
            assert!(Instant::now() < deadline, "never in state {state}");
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    /// Closes the task and ends the daemon by its standard input, as when the app quits.
    fn close(mut self) {
        self.call("harness_close", json!({ "taskId": TASK }));
        self.input.0.lock().unwrap().take();
        let deadline = Instant::now() + WAIT;
        while self.child.try_wait().unwrap().is_none() {
            assert!(
                Instant::now() < deadline,
                "orcharness-kerneld does not stop"
            );
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}

/// A data folder, a project, and the scripted Claude Code and Codex the daemon runs.
struct Setup {
    dir: tempfile::TempDir,
    data: PathBuf,
    repo: PathBuf,
    claude: PathBuf,
    codex: PathBuf,
}

impl Setup {
    /// `None` once skipped. Switches are files of the test folder, since the engine's
    /// environment is cleared: `hang_turns` (Claude Code's turns never end), `refuse_effort`
    /// (Claude Code refuses any effort it is set to) and
    /// `codex_broken` (Codex's app-server exits at once, `--version` aside). Codex writes
    /// the pid of its app-server to `codex.pid` at every start.
    fn new() -> Option<Self> {
        backend_or_skip()?;
        let Some(python) = orcharness_kernel_python::find_python() else {
            skip("the fake engines are Python 3 scripts, not found here");
            return None;
        };
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("data");
        std::fs::create_dir_all(&data).unwrap();
        write_file(&data, Flag::PythonEnv, Some(false)).unwrap();
        // The scripts live in this repository, which the engine profile does not read.
        write_file(&data, Flag::EngineSandbox, Some(false)).unwrap();
        // `claude -p`: the SDK bridge is not built for tests.
        write_file(&data, Flag::ClaudeSdk, Some(false)).unwrap();
        let root = dir.path();
        let claude = root.join("claude");
        executable(
            &claude,
            format!(
                "#!/bin/sh\n\
                 if [ \"$1\" = --version ]; then echo '{version} (Claude Code)'; exit 0; fi\n\
                 [ -f '{root}/hang_turns' ] && export FAKE_TURN=hang\n\
                 [ -f '{root}/refuse_effort' ] && export FAKE_REFUSE_EFFORT=1\n\
                 FAKE_LOG='{root}/claude.log' FAKE_SIGNED_IN=1 FAKE_TURN=${{FAKE_TURN:-tool}} \
                 FAKE_CLAUDE_VERSION='{version}' exec '{python}' '{FAKE_CLAUDE}' \"$@\"\n",
                version = orcharness_kernel_engine_claude::CLAUDE_VERSION,
                root = root.display(),
                python = python.display(),
            ),
        );
        let codex = root.join("codex");
        executable(
            &codex,
            format!(
                "#!/bin/sh\n\
                 if [ \"$1\" != --version ] && [ -f '{root}/codex_broken' ]; then\n\
                 echo 'codex broken' >&2; exit 3\n\
                 fi\n\
                 if [ -f '{root}/report_model' ]; then export FAKE_CONFIGURED_MODEL=gpt-test; fi\n\
                 exec '{python}' '{FAKE_CODEX}' FAKE_VERSION={version} FAKE_TURN=tool \
                 'FAKE_LOG={root}/codex.log' 'FAKE_PID={root}/codex.pid' 'FAKE_PLAN_CASE={root}/plan_decisions' \"$@\"\n",
                python = python.display(),
                version = orcharness_kernel_engine_codex::CODEX_VERSION,
                root = root.display(),
            ),
        );
        let repo = repository(root);
        Some(Self {
            data,
            repo,
            claude,
            codex,
            dir,
        })
    }

    fn switch(&self, name: &str, on: bool) {
        let path = self.dir.path().join(name);
        if on {
            std::fs::write(path, "").unwrap();
        } else {
            std::fs::remove_file(path).unwrap();
        }
    }

    fn log(&self, name: &str) -> Vec<Value> {
        std::fs::read_to_string(self.dir.path().join(name))
            .unwrap_or_default()
            .lines()
            .filter_map(|l| serde_json::from_str(l).ok())
            .collect()
    }

    /// argv of every `claude -p` process of a session, in order: the request for its title
    /// (`shared/claude_title.rs`) runs beside it and is none.
    fn claude_launches(&self) -> Vec<Vec<String>> {
        self.log("claude.log")
            .iter()
            .filter_map(|e| e["argv"].as_array())
            .filter(|argv| !argv.contains(&json!("claude-haiku-5-5")))
            .map(|a| a.iter().map(|s| s.as_str().unwrap().to_owned()).collect())
            .filter(|a: &Vec<String>| a.first().map(String::as_str) == Some("-p"))
            .collect()
    }

    /// The user messages Claude Code received, in order.
    fn claude_prompts(&self) -> Vec<String> {
        self.log("claude.log")
            .iter()
            .filter(|e| e["received"]["type"] == "user")
            .filter_map(|e| {
                e["received"]["message"]["content"]
                    .as_str()
                    .map(str::to_owned)
            })
            .collect()
    }

    /// The instructions of every Codex thread, in order.
    fn codex_threads(&self) -> Vec<String> {
        self.log("codex.log")
            .iter()
            .filter(|e| e["received"]["method"] == "thread/start")
            .map(|e| {
                e["received"]["params"]["developerInstructions"]
                    .as_str()
                    .unwrap_or_default()
                    .to_owned()
            })
            .collect()
    }

    /// The pid of the last Codex app-server started.
    fn codex_pid(&self) -> String {
        std::fs::read_to_string(self.dir.path().join("codex.pid"))
            .unwrap()
            .trim()
            .to_owned()
    }
}

fn executable(path: &Path, script: String) {
    std::fs::write(path, script).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700)).unwrap();
}

fn repository(dir: &Path) -> PathBuf {
    let repo = dir.join("project");
    std::fs::create_dir_all(&repo).unwrap();
    for args in [
        &["init", "-q", "-b", "main"][..],
        &[
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@t",
            "commit",
            "-q",
            "--allow-empty",
            "-m",
            "init",
        ],
    ] {
        assert!(Command::new("git")
            .arg("-C")
            .arg(&repo)
            .args(args)
            .status()
            .unwrap()
            .success());
    }
    repo
}

/// Whether a process of that pid still runs (reaped: no).
fn alive(pid: &str) -> bool {
    Command::new("kill")
        .args(["-0", pid])
        .stderr(Stdio::null())
        .status()
        .unwrap()
        .success()
}

fn message(consigne: &str) -> Value {
    json!({ "taskId": TASK, "consigne": consigne, "attachments": [],
            "model": null, "effort": null, "fast": null })
}

/// `message` naming `engine`.
fn on(engine: &str, consigne: &str) -> Value {
    let mut params = message(consigne);
    params["engine"] = json!(engine);
    params
}

/// The first turn, on `engine`, in a new daemon.
fn first_turn(setup: &Setup, engine: &str) -> Daemon {
    first_turn_with(setup, engine, "Write hello.txt")
}

fn first_turn_with(setup: &Setup, engine: &str, prompt: &str) -> Daemon {
    let daemon = Daemon::start(setup);
    let mut start = on(engine, prompt);
    for (key, value) in [
        ("repo", json!(setup.repo)),
        ("placement", json!("worktree")),
        ("permissionMode", json!("full")),
        ("system", Value::Null),
        ("systemDigest", Value::Null),
    ] {
        start[key] = value;
    }
    daemon.call("harness_start", start);
    daemon
}

fn flag(argv: &[String], name: &str) -> Option<String> {
    argv.windows(2).find(|w| w[0] == name).map(|w| w[1].clone())
}

#[cfg(feature = "orchestration")]
#[test]
fn fresh_sessions_use_separately_trusted_system_revisions_from_one_catalog() {
    let Some(setup) = Setup::new() else {
        return;
    };
    write_file(&setup.data, Flag::OrchestrationSystems, Some(true)).unwrap();
    let root = orcharness_kernel_platform::canonicalize(setup.dir.path()).unwrap();
    let project_a = root.join("project-a");
    let project_b = root.join("project-b");
    let package = root.join("package");
    for path in [&project_a, &project_b, &package] {
        std::fs::create_dir(path).unwrap();
    }
    let daemon = Daemon::start(&setup);
    let status = daemon.call("harness_status", Value::Null);
    assert_eq!(status["systemsProtocol"], 1);
    assert_eq!(status["systemDigestProtocol"], 1);
    let import = |version: &str, instructions: &str| {
        let manifest = json!({
            "schemaVersion": 1, "id": "mission", "version": version,
            "name": "Mission", "orchestrator": "orchestrator.md"
        });
        std::fs::write(package.join("system.json"), manifest.to_string()).unwrap();
        std::fs::write(package.join("orchestrator.md"), instructions).unwrap();
        daemon.call("harness_system_import", json!({ "path": package }))
    };
    let start_params = |task: &str, project: &Path, digest: &Value| {
        json!({
            "taskId": task, "repo": project, "placement": "folder", "engine": "codex",
            "permissionMode": "auto", "consigne": "Work.", "attachments": [],
            "system": "mission", "systemDigest": digest
        })
    };
    let wait = |task: &str, state: &str| {
        let deadline = Instant::now() + WAIT;
        loop {
            let snapshot = daemon.call("subscribe", Value::Null);
            let view = snapshot["tasks"]
                .as_array()
                .unwrap()
                .iter()
                .find(|view| view["taskId"] == task)
                .unwrap();
            if view["state"] == state {
                return view.clone();
            }
            assert_ne!(view["state"], "failed", "{view}");
            assert!(
                Instant::now() < deadline,
                "{task} never reached {state}: {view}"
            );
            std::thread::sleep(Duration::from_millis(25));
        }
    };
    let decide = |task: &str, project: &Path, digest: &Value, decision: &str| {
        let deadline = Instant::now() + WAIT;
        loop {
            let snapshot = daemon.call("subscribe", Value::Null);
            if let Some(card) = snapshot["cards"]
                .as_array()
                .unwrap()
                .iter()
                .find(|card| card["taskId"] == task)
            {
                assert_eq!(card["kind"], "trust", "{card}");
                assert_eq!(card["input"]["project"], json!(project));
                assert_eq!(card["input"]["declarations"][0]["sha256"], *digest);
                assert!(!daemon
                    .events_for(task)
                    .iter()
                    .any(|e| e["kind"] == "turn.started"));
                daemon.call(
                    "harness_answer",
                    json!({ "cardId": card["id"], "decision": decision, "scope": "once",
                        "note": (decision == "deny").then_some("Declined this revision.") }),
                );
                return;
            }
            assert!(
                Instant::now() < deadline,
                "no trust card for {task}: {snapshot}"
            );
            std::thread::sleep(Duration::from_millis(25));
        }
    };
    let first = import("1.0.0", "Use the first mission instructions.");
    daemon.call(
        "harness_start",
        start_params("desk-trust-a", &project_a, &first["digest"]),
    );
    decide("desk-trust-a", &project_a, &first["digest"], "allow");
    wait("desk-trust-a", "idle");

    let second = import("2.0.0", "Use the second mission instructions.");
    assert_ne!(first["digest"], second["digest"]);
    daemon.call(
        "harness_start",
        start_params("desk-trust-b", &project_b, &second["digest"]),
    );
    decide("desk-trust-b", &project_b, &second["digest"], "allow");
    wait("desk-trust-b", "idle");

    for (task, project, revision) in [
        ("desk-pinned-a", &project_a, &first),
        ("desk-pinned-b", &project_b, &second),
    ] {
        daemon.call(
            "harness_start",
            start_params(task, project, &revision["digest"]),
        );
        wait(task, "idle");
        let events = daemon.events_for(task);
        let created = events.iter().find(|e| e["kind"] == "task.created").unwrap();
        assert_eq!(
            created["payload"]["system"],
            json!({ "id": "mission", "version": revision["version"], "digest": revision["digest"] })
        );
        assert!(events.iter().any(|e| e["kind"] == "turn.finished"));
        assert!(!events.iter().any(|e| e["kind"] == "project.trust_asked"));
    }
    assert_eq!(
        daemon.call("harness_system_inspect", json!({ "id": "mission" })),
        second
    );

    daemon.call("harness_close", json!({ "taskId": "desk-pinned-a" }));
    wait("desk-pinned-a", "closed");
    daemon.call(
        "harness_resume",
        json!({ "taskId": "desk-pinned-a", "engine": "codex", "consigne": "Continue.",
            "attachments": [] }),
    );
    wait("desk-pinned-a", "idle");
    assert_eq!(
        daemon
            .events_for("desk-pinned-a")
            .iter()
            .filter(|e| e["kind"] == "turn.finished")
            .count(),
        2
    );
    assert!(setup
        .codex_threads()
        .last()
        .unwrap()
        .contains("Use the first mission instructions."));

    daemon.call(
        "harness_start",
        start_params("desk-declined", &project_b, &first["digest"]),
    );
    decide("desk-declined", &project_b, &first["digest"], "deny");
    let declined = wait("desk-declined", "failed");
    assert!(declined["error"]
        .as_str()
        .unwrap()
        .contains("Trust in the system was refused"));
    assert!(!daemon.events_for("desk-declined").iter().any(|e| matches!(
        e["kind"].as_str(),
        Some("session.engine_ready" | "turn.started")
    )));

    let absent = json!("0".repeat(64));
    let error = daemon
        .try_call(
            "harness_start",
            start_params("desk-missing", &project_a, &absent),
        )
        .unwrap_err();
    assert!(
        error.contains("Cannot open the selected system revision"),
        "{error}"
    );
    assert!(!error.contains(absent.as_str().unwrap()), "{error}");
    assert!(daemon.events_for("desk-missing").is_empty());

    let installed = setup
        .data
        .join("systems/mission")
        .join(first["digest"].as_str().unwrap());
    std::fs::write(
        installed.join("orchestrator.md"),
        "These bytes were changed.",
    )
    .unwrap();
    let error = daemon
        .try_call(
            "harness_start",
            start_params("desk-modified", &project_a, &first["digest"]),
        )
        .unwrap_err();
    assert!(
        error.contains("The digest of the installed system changed"),
        "{error}"
    );
    assert!(daemon.events_for("desk-modified").is_empty());

    daemon.call("harness_system_revoke", json!({ "id": "mission" }));
    let error = daemon
        .try_call(
            "harness_start",
            start_params("desk-revoked", &project_a, &first["digest"]),
        )
        .unwrap_err();
    assert!(error.contains("was revoked"), "{error}");
    assert!(daemon.events_for("desk-revoked").is_empty());
}

/// A tool-heavy turn can exceed the unknown-model allowance even when the whole
/// handoff fits Claude Code. The sender need not choose an explicit model.
#[test]
fn default_claude_takes_a_large_last_turn_and_the_new_message_once() {
    let Some(setup) = Setup::new() else {
        return;
    };
    let history = format!("BEGIN-HISTORY {} END-HISTORY", "history ".repeat(4800));
    let daemon = first_turn_with(&setup, "codex", &history);
    daemon.finished(1);
    daemon.call("harness_send", on("claude", "yo"));
    daemon.finished(2);
    assert_eq!(daemon.task()["engine"], "claude");
    let changes = daemon.engine_changes(&setup);
    assert_eq!(changes.len(), 1);
    let recap = changes[0]["recap"].as_str().unwrap();
    assert!(recap.contains(&history));
    let launches = setup.claude_launches();
    assert_eq!(launches.len(), 1);
    let system = flag(&launches[0], "--system-prompt").unwrap();
    assert!(system.contains(recap));
    assert_eq!(setup.claude_prompts(), ["yo"]);
    daemon.close();
}

/// Codex, then Claude Code, then Codex again in one open session: each switch stops the
/// engine before it, starts the new one from the recap of the earlier turns, and keeps the
/// task, its id and its transcript. A message without `engine` stays on the engine switched
/// to; a keyed switch replayed runs nothing twice. Closed, then reopened on a new daemon
/// without naming an engine, the task goes on with the last engine switched to.
#[test]
fn a_session_switches_engine_in_place_and_keeps_it_across_a_daemon_restart() {
    let Some(setup) = Setup::new() else {
        return;
    };
    let prompt = format!("Write hello.txt. {} END-FIRST-TURN", "context ".repeat(600));
    let daemon = first_turn_with(&setup, "codex", &prompt);
    daemon.finished(1);
    let status = daemon.call("harness_status", Value::Null);
    assert_eq!(status["engineSwitchProtocol"], 1, "{status}");
    let codex = setup.codex_pid();
    assert!(alive(&codex));
    let worktree = daemon.task()["repo"].clone();

    // To Claude Code: the answer comes once the new engine started and the message is in.
    assert_eq!(
        daemon.call("harness_send", on("claude", "MARKER-CLAUDE")),
        Value::Null
    );
    daemon.finished(2);
    assert!(!alive(&codex), "the Codex app-server outlived the switch");
    let task = daemon.task();
    assert_eq!(task["engine"], "claude", "{task}");
    assert_eq!(task["instance"], "claude", "{task}");
    assert_eq!(task["repo"], worktree, "same task folder");
    let changes = daemon.engine_changes(&setup);
    assert_eq!(changes.len(), 1, "{changes:?}");
    let change = &changes[0];
    assert_eq!(
        (&change["from"], &change["to"]),
        (&json!("codex"), &json!("claude"))
    );
    assert_eq!(change["inSession"], true);
    assert_eq!(change["afterTurn"], 1);
    let recap = change["recap"].as_str().unwrap();
    assert!(
        recap.contains("from Codex to you (Claude Code)") && recap.contains(&prompt),
        "{recap}"
    );
    assert!(recap.len() <= RECAP_MAX, "{}", recap.len());
    // Claude Code got that recap in its instructions, and the message as is.
    let launches = setup.claude_launches();
    assert_eq!(launches.len(), 1, "{launches:?}");
    let system = flag(&launches[0], "--system-prompt").unwrap();
    assert!(
        system.contains(SWITCHED) && system.contains(&prompt),
        "{system}"
    );
    assert_eq!(setup.claude_prompts().last().unwrap(), "MARKER-CLAUDE");

    // Without `engine`: the same engine, no change, no new Codex thread.
    daemon.call("harness_send", message("Third turn"));
    daemon.finished(3);
    assert_eq!(daemon.kinds("task.engine_changed").len(), 1);
    assert_eq!(setup.codex_threads().len(), 1);
    assert_eq!(setup.claude_launches().len(), 1);
    assert_eq!(setup.claude_prompts().last().unwrap(), "Third turn");
    // Naming the session's own engine is an ordinary send too. Both ends of
    // this message must reach Codex when the history fits its context.
    let long = format!(
        "EARLY-HANDOFF-MARKER {} LATE-HANDOFF-MARKER",
        "body ".repeat(600)
    );
    daemon.call("harness_send", on("claude", &long));
    daemon.finished(4);
    assert_eq!(daemon.kinds("task.engine_changed").len(), 1);

    // Back to Codex, keyed: a replay of the same key runs nothing more.
    let mut keyed = on("codex", "MARKER-CODEX");
    keyed["idempotencyKey"] = json!("switch-back-1");
    daemon.call("harness_send", keyed.clone());
    daemon.finished(5);
    daemon.call("harness_send", keyed);
    std::thread::sleep(Duration::from_millis(500));
    assert_eq!(daemon.kinds("turn.started").len(), 5);
    assert_eq!(daemon.kinds("task.engine_changed").len(), 2);
    let threads = setup.codex_threads();
    assert_eq!(threads.len(), 2, "{threads:?}");
    assert!(
        threads[1].contains("from Claude Code to you (Codex)")
            && threads[1].contains("MARKER-CLAUDE"),
        "{}",
        threads[1]
    );
    assert!(
        threads[1].contains(&long),
        "Codex lost part of the long message"
    );
    assert_eq!(daemon.task()["engine"], "codex");
    daemon.close();

    // A new daemon: reopened without naming an engine, on the one switched to last.
    let second = Daemon::start(&setup);
    let listed = second.call("harness_sessions", json!({}));
    let row = listed
        .as_array()
        .and_then(|rows| rows.iter().find(|r| r["taskId"] == TASK))
        .cloned()
        .unwrap_or_else(|| panic!("{listed}"));
    assert_eq!(row["engine"], "codex", "{row}");
    let mut resume = message("After the restart");
    resume["permissionMode"] = json!("full");
    second.call("harness_resume", resume);
    second.finished(6);
    assert_eq!(second.task()["engine"], "codex");
    assert_eq!(second.kinds("task.engine_changed").len(), 2);
    assert_eq!(setup.codex_threads().len(), 3);
    assert_eq!(setup.claude_launches().len(), 1);
    second.close();

    // Clients that must close and reopen also get the portable history.
    let third = Daemon::start(&setup);
    let mut resume = on("claude", "Continue after closing");
    resume["permissionMode"] = json!("full");
    third.call("harness_resume", resume);
    third.finished(7);
    let launches = setup.claude_launches();
    let system = flag(&launches[1], "--system-prompt").unwrap();
    assert!(
        system.contains(&long),
        "reopening lost part of the long message"
    );
    assert!(system.contains("The Python kernel is new."));
}

/// A switch while a turn runs is refused like any message, an unknown engine before
/// anything; neither admits a message nor changes the engine.
#[test]
fn a_switch_is_refused_during_a_turn_and_for_an_unknown_engine() {
    let Some(setup) = Setup::new() else {
        return;
    };
    setup.switch("hang_turns", true);
    let daemon = first_turn(&setup, "claude");
    let deadline = Instant::now() + WAIT;
    while daemon.kinds("turn.started").is_empty() {
        assert!(Instant::now() < deadline, "turn never started");
        std::thread::sleep(Duration::from_millis(100));
    }
    daemon.reaches("running");
    let busy = daemon
        .try_call("harness_send", on("codex", "Too early"))
        .unwrap_err();
    assert!(busy.contains("working"), "{busy}");
    let unknown = daemon
        .try_call("harness_send", on("unknown", "Nowhere"))
        .unwrap_err();
    assert!(
        unknown.contains("engine unknown is not plugged"),
        "{unknown}"
    );
    assert!(daemon.kinds("task.engine_changed").is_empty());
    assert_eq!(daemon.kinds("turn.started").len(), 1);
    assert_eq!(daemon.task()["engine"], "claude");
    assert!(setup.codex_threads().is_empty());
}

/// The engine switched to cannot start: the answer says so and that the session stays on
/// its engine, which never stopped; the message is not admitted, so the next one runs once,
/// on that engine. The journal notes the change and its revert. Repaired, the switch goes.
#[test]
fn a_switch_whose_engine_cannot_start_keeps_the_session_on_its_engine() {
    let Some(setup) = Setup::new() else {
        return;
    };
    let daemon = first_turn(&setup, "claude");
    daemon.finished(1);
    setup.switch("codex_broken", true);
    let mut keyed = on("codex", "Lost?");
    keyed["idempotencyKey"] = json!("switch-broken-1");
    let failed = daemon.try_call("harness_send", keyed.clone()).unwrap_err();
    assert!(
        failed.contains("Codex could not start")
            && failed.contains("the session stays on Claude Code")
            && failed.contains("Your message was not sent"),
        "{failed}"
    );
    let task = daemon.task();
    assert_eq!(task["engine"], "claude", "{task}");
    assert_eq!(task["state"], "idle", "{task}");
    assert_eq!(daemon.kinds("turn.started").len(), 1);
    let changes = daemon.engine_changes(&setup);
    assert_eq!(changes.len(), 2, "{changes:?}");
    assert_eq!(changes[1]["to"], "claude");
    assert_eq!(changes[1]["reverted"], true);

    daemon.call("harness_send", message("Still Claude"));
    daemon.finished(2);
    assert_eq!(daemon.kinds("turn.started").len(), 2);
    assert_eq!(setup.claude_launches().len(), 1, "the same Claude Code");
    assert_eq!(setup.claude_prompts().last().unwrap(), "Still Claude");

    // Repaired, the very request the failure refused (its key was never admitted) goes
    // through, once.
    setup.switch("codex_broken", false);
    daemon.call("harness_send", keyed.clone());
    daemon.finished(3);
    daemon.call("harness_send", keyed);
    std::thread::sleep(Duration::from_millis(500));
    assert_eq!(daemon.kinds("turn.started").len(), 3);
    assert_eq!(daemon.task()["engine"], "codex");
    assert_eq!(setup.codex_threads().len(), 1);
}

#[test]
fn a_changed_codex_window_reuses_the_task_and_only_replaces_the_thread_once() {
    let Some(setup) = Setup::new() else { return };
    setup.switch("report_model", true);
    let daemon = first_turn_with(&setup, "codex", "Remember the marker apricot.");
    daemon.finished(1);
    let mut next = message("Continue with the larger window.");
    next["model"] = json!("gpt-test");
    next["modelContext"] = json!({"window":872000,"autoCompact":{"percent":80}});
    daemon.call("harness_send", next.clone());
    daemon.finished(2);
    next["consigne"] = json!("Same context, different effort.");
    next["effort"] = json!("high");
    daemon.call("harness_send", next.clone());
    daemon.finished(3);
    assert_eq!(daemon.kinds("turn.started").len(), 3);
    assert!(daemon.kinds("task.engine_changed").is_empty());
    assert_eq!(daemon.kinds("engine.codex.context_changed").len(), 1);
    assert_eq!(
        daemon.kinds("task.model_selected").last().unwrap()["modelContext"],
        next["modelContext"]
    );
    let threads = setup.codex_threads();
    assert_eq!(threads.len(), 2);
    assert!(threads[1].contains("apricot"));
    let starts: Vec<_> = setup
        .log("codex.log")
        .into_iter()
        .filter(|event| event["received"]["method"] == "thread/start")
        .collect();
    assert_eq!(
        starts[1]["received"]["params"]["config"],
        json!({
            "model_context_window":872000,"model_auto_compact_token_limit":662720
        })
    );
    // A replacement that cannot launch never discards the original thread.
    setup.switch("codex_broken", true);
    let mut broken = next.clone();
    broken["modelContext"]["window"] = json!(272000);
    daemon.call("harness_send", broken);
    // The failed launch precedes turn.started, so it only sets the idle
    // task's error. It must not consume a turn number or a prompt.
    let deadline = Instant::now() + WAIT;
    loop {
        let task = daemon.task();
        if task["state"] == "idle" && task["error"].is_string() {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "no rejected launch on the idle task"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
    assert_eq!(daemon.kinds("turn.started").len(), 3);
    next["consigne"] = json!("Keep using the previous thread.");
    daemon.call("harness_send", next);
    daemon.finished(4);
    assert!(daemon.task()["error"].is_null());
    assert_eq!(setup.codex_threads().len(), 2);
}

/// The model or effort a switching message names is the new engine's, handed to it before
/// the switch: refused there, the switch is refused and the session stays on its engine.
/// Named none, the new engine runs on its defaults.
#[test]
fn a_model_the_new_engine_refuses_refuses_the_switch() {
    let Some(setup) = Setup::new() else {
        return;
    };
    let daemon = first_turn(&setup, "codex");
    daemon.finished(1);
    setup.switch("refuse_effort", true);
    let mut high = on("claude", "Effort refused");
    high["effort"] = json!("high");
    let refused = daemon.try_call("harness_send", high).unwrap_err();
    assert!(
        refused.contains("Claude Code refuses the chosen model or effort")
            && refused.contains("the session stays on Codex"),
        "{refused}"
    );
    assert_eq!(daemon.task()["engine"], "codex");
    assert_eq!(daemon.kinds("turn.started").len(), 1);
    assert!(daemon.kinds("task.model_selected").is_empty());

    daemon.call("harness_send", on("claude", "Without effort"));
    daemon.finished(2);
    assert_eq!(daemon.task()["engine"], "claude");
    assert_eq!(setup.claude_prompts().last().unwrap(), "Without effort");
}

#[test]
fn the_daemon_keeps_then_approves_the_latest_plan_exactly_once() {
    let Some(setup) = Setup::new() else {
        return;
    };
    setup.switch("plan_decisions", true);
    let daemon = Daemon::start(&setup);
    assert_eq!(
        daemon.call("harness_status", Value::Null)["planDecisionProtocol"],
        1
    );
    let mut start = on("codex", "Make a plan for hello.txt");
    start["repo"] = json!(setup.repo);
    start["placement"] = json!("worktree");
    start["permissionMode"] = json!("plan");
    daemon.call("harness_start", start);
    daemon.finished(1);

    let plans = daemon.kinds("plan.proposed");
    assert_eq!(plans.len(), 1);
    let original = &plans[0]["planId"];
    let worktree = PathBuf::from(
        daemon.kinds("task.created")[0]["worktree"]
            .as_str()
            .unwrap(),
    );
    assert!(!worktree.join("hello.txt").exists());
    let approve = |plan_id: &Value| json!({"taskId":TASK, "planId":plan_id, "decision":"approve", "mode":"auto"});
    let mut unspecified = approve(original);
    unspecified.as_object_mut().unwrap().remove("mode");
    assert!(daemon
        .try_call("harness_plan_decide", unspecified)
        .unwrap_err()
        .contains("explicit Auto"));

    let keep = json!({
        "taskId": TASK, "planId": original, "decision": "keep_planning", "note": "Check the spelling.",
    });
    assert!(daemon.call("harness_plan_decide", keep.clone()).is_null());
    assert!(daemon.call("harness_plan_decide", keep).is_null());
    daemon.finished(2);
    assert!(!worktree.join("hello.txt").exists());
    assert!(daemon.kinds("turn.started")[1]["consigne"]
        .as_str()
        .unwrap()
        .contains("Check the spelling."));
    assert!(daemon.kinds("task.mode_changed").is_empty());

    assert!(daemon
        .try_call("harness_plan_decide", approve(original))
        .is_err());
    let plans = daemon.kinds("plan.proposed");
    assert_eq!(plans.len(), 2);
    let approval = approve(&plans[1]["planId"]);
    assert!(daemon
        .call("harness_plan_decide", approval.clone())
        .is_null());
    assert!(daemon.call("harness_plan_decide", approval).is_null());
    daemon.finished(3);
    assert_eq!(daemon.kinds("turn.started").len(), 3);
    assert_eq!(daemon.kinds("turn.queued_by_user").len(), 2);
    assert_eq!(daemon.kinds("task.mode_changed")[0]["to"], "auto");
    assert!(daemon.kinds("turn.started")[2]["consigne"]
        .as_str()
        .unwrap()
        .ends_with("Write bonjour to hello.txt."));
    assert_eq!(
        std::fs::read_to_string(worktree.join("hello.txt")).unwrap(),
        "bonjour\n"
    );
    daemon.close();
}
