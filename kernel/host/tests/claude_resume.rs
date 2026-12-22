//! A Claude Code task goes on in its own conversation through the daemon: closed, then
//! `harness_resume` on a new `orcharness-kerneld`, or its engine dead and started again, Claude
//! Code gets `--resume` with the session the task journaled, never a recap. It starts from
//! the recap after an engine switch, a checkpoint restore, or a session Claude Code refuses;
//! deleting the task removes the transcripts it kept. The scripted Claude Code
//! (`fake_claude.py`, `claude -p`) keeps its sessions as Claude Code does, so no model runs.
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
const TASK: &str = "desk-claude-resume";
const WAIT: Duration = Duration::from_secs(180);
/// The head of the recap a reopened task's engine reads (`resume/recap.rs`).
const RECAP: &str = "below is what the journal kept of it";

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
        Self::start_with_home(setup, None)
    }

    fn start_with_home(setup: &Setup, home: Option<&Path>) -> Self {
        let mut command = Command::new(ORCHARNESS_KERNELD);
        if let Some(home) = home {
            command.env("HOME", home);
        }
        let mut child = command
            .arg(local::STDIO_ARG)
            .arg("--data")
            .arg(&setup.data)
            .env("ORCHARNESS_KERNEL_CLAUDE", &setup.claude)
            .env_remove("ORCHARNESS_KERNEL_CLAUDE_SDK")
            .env("ORCHARNESS_KERNEL_CODEX", &setup.codex)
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

    fn events(&self) -> Vec<Value> {
        let mut events = self.call("harness_journal", json!({ "limit": 500, "taskId": TASK }));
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

    /// Until `count` turns of the task ended, finished or failed.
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
        // The journal says the turn ended before its session lets go of it (`end_turn`):
        // the next message waits for the task to be idle, as a window does (seen under
        // load: "the task is already working"). Missing, failed or closed, it never will be.
        loop {
            let state = self.state();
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

    /// The task's state as the daemon shows it to a window.
    fn state(&self) -> Option<String> {
        let snapshot = self.call("subscribe", Value::Null);
        snapshot["tasks"]
            .as_array()?
            .iter()
            .find(|task| task["taskId"] == TASK)
            .map(|task| task["state"].as_str().unwrap_or_default().to_owned())
    }

    /// Until `count` turns of the task finished; a failed one fails the test.
    fn finished(&self, count: usize) {
        self.ended(count);
        let failed = self.kinds("turn.failed");
        assert!(failed.is_empty(), "turn failed: {failed:?}");
    }

    /// Ends by its standard input, as when its window goes away.
    fn end(mut self) {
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

    /// Closes the task and ends the daemon, as when the app quits.
    fn close(self) {
        self.call("harness_close", json!({ "taskId": TASK }));
        self.end();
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
    /// `None` once skipped. The Claude script reads its switches from files of the test
    /// folder, since the engine's environment is cleared: `resume_fail` (refuse every
    /// `--resume`), `text_turns` (turns that only write text, no cell to approve),
    /// `hang_turns` (turns that never end),
    /// `crash_once` (the next `-p` process dies during its turn) and `kill_daemon` (the next
    /// `-p` process kills the daemon that started it before any prompt).
    fn new() -> Option<Self> {
        backend_or_skip()?;
        let Some(python) = orcharness_kernel_python::find_python() else {
            skip("the fake Claude Code is a Python 3 script, not found here");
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
                 [ -f '{root}/resume_fail' ] && export FAKE_RESUME_FAIL=1\n\
                 [ -f '{root}/text_turns' ] && export FAKE_TURN=stream FAKE_FOR=0.2\n\
                 [ -f '{root}/hang_turns' ] && export FAKE_TURN=hang\n\
                 if [ \"$1\" = -p ] && [ -f '{root}/kill_daemon' ]; then\n\
                 rm '{root}/kill_daemon'; export FAKE_KILL_PID=$PPID\n\
                 fi\n\
                 if [ \"$1\" = -p ] && [ -f '{root}/crash_once' ]; then\n\
                 rm '{root}/crash_once'; export FAKE_TURN=crash\n\
                 fi\n\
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
                "#!/bin/sh\nexec '{}' '{FAKE_CODEX}' FAKE_VERSION={} FAKE_TURN=tool 'FAKE_LOG={}' \"$@\"\n",
                python.display(),
                orcharness_kernel_engine_codex::CODEX_VERSION,
                root.join("codex.log").display()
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

    fn switch(&self, name: &str) {
        std::fs::write(self.dir.path().join(name), "").unwrap();
    }

    fn log(&self) -> Vec<Value> {
        std::fs::read_to_string(self.dir.path().join("claude.log"))
            .unwrap_or_default()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect()
    }

    /// argv of every `claude -p` process of a session, in order: the request for its title
    /// (`shared/claude_title.rs`) runs beside it and is none.
    fn launches(&self) -> Vec<Vec<String>> {
        self.log()
            .iter()
            .filter_map(|e| e["argv"].as_array())
            .filter(|argv| !argv.contains(&json!("claude-haiku-5-5")))
            .map(|a| a.iter().map(|s| s.as_str().unwrap().to_owned()).collect())
            .filter(|a: &Vec<String>| a.first().map(String::as_str) == Some("-p"))
            .collect()
    }

    /// The user messages Claude Code received, in order.
    fn prompts(&self) -> Vec<String> {
        self.log()
            .iter()
            .filter(|e| e["received"]["type"] == "user")
            .filter_map(|e| {
                e["received"]["message"]["content"]
                    .as_str()
                    .map(str::to_owned)
            })
            .collect()
    }

    /// The transcripts Claude Code kept in orcharness's folder of the account.
    fn transcripts(&self) -> Vec<PathBuf> {
        let projects = self.data.join("claude-home/projects");
        let Ok(folders) = std::fs::read_dir(projects) else {
            return Vec::new();
        };
        folders
            .flatten()
            .flat_map(|folder| std::fs::read_dir(folder.path()).unwrap().flatten())
            .map(|entry| entry.path())
            .filter(|path| path.extension().is_some_and(|e| e == "jsonl"))
            .collect()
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

fn turn(engine: &str, consigne: &str) -> Value {
    json!({ "taskId": TASK, "engine": engine, "consigne": consigne, "attachments": [],
            "model": null, "effort": null, "fast": null })
}

/// The first turn, on Claude Code, in a new daemon.
fn first_turn(setup: &Setup) -> Daemon {
    let daemon = Daemon::start(setup);
    let mut start = turn("claude", "Write hello.txt");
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

#[test]
fn a_cold_sdk_effort_refusal_leaves_no_choice_and_the_next_message_uses_defaults() {
    use orcharness_kernel_engine_claude::sdk;
    use sha2::{Digest, Sha256};
    let Some(setup) = Setup::new() else {
        return;
    };
    let python = orcharness_kernel_python::find_python().unwrap();
    let folder = setup.data.join("runtime/claude-sdk");
    std::fs::create_dir_all(&folder).unwrap();
    let name = "orcharness-kernel-claude-sdk";
    let log = setup.dir.path().join("claude.log");
    let script = format!(
        "#!/bin/sh\nFAKE_LOG={log:?} FAKE_SDK_VERSION={} FAKE_SDK_PROTOCOL={} \
         FAKE_REFUSE_COLD_EFFORT=1 FAKE_REPORTED_EFFORT=high FAKE_TURN=stream FAKE_FOR=0.2 \
         exec {python:?} {FAKE_CLAUDE:?} \"$@\"\n",
        sdk::version().unwrap(),
        sdk::PROTOCOL_VERSION
    );
    std::fs::write(
        folder.join(sdk::METADATA),
        json!({"executable": name, "protocolVersion": sdk::PROTOCOL_VERSION,
               "sha256": format!("{:x}", Sha256::digest(script.as_bytes()))})
        .to_string(),
    )
    .unwrap();
    executable(&folder.join(name), script);
    write_file(&setup.data, Flag::ClaudeSdk, Some(true)).unwrap();
    let daemon = Daemon::start(&setup);
    let mut start = turn("claude", "Unsuitable effort");
    start["repo"] = json!(setup.repo);
    start["placement"] = json!("worktree");
    start["permissionMode"] = json!("full");
    start["model"] = json!("claude-opus-5-5");
    start["effort"] = json!("max");
    daemon.call("harness_start", start);
    daemon.ended(1);
    assert!(daemon.kinds("task.model_selected").is_empty());
    let failed = &daemon.kinds("turn.failed")[0];
    let error = failed["error"].as_str().unwrap();
    assert!(
        error.contains("effort not available") && error.contains("Choose another one"),
        "{error}"
    );
    let refused = &daemon.kinds("engine.claude.model_not_restored")[0];
    assert_eq!(refused["effort"], "max");
    assert!(setup.prompts().is_empty());

    daemon.call(
        "harness_send",
        json!({"taskId": TASK, "consigne": "On the defaults", "attachments": []}),
    );
    daemon.ended(2);
    assert_eq!(daemon.kinds("turn.finished").len(), 1);
    assert_eq!(setup.prompts().len(), 1);
    assert!(setup.prompts()[0].contains("On the defaults"));
    let argv = setup
        .log()
        .into_iter()
        .filter_map(|entry| entry["argv"].as_array().cloned())
        .filter(|argv| argv.contains(&json!("--orcharness-sdk-cli")))
        .collect::<Vec<_>>();
    let (refused, replacements) = argv.split_first().unwrap();
    assert!(refused.contains(&json!("--effort")));
    // The restart can try the reserved session ID, then start a fresh session if the
    // CLI has no transcript yet. Neither attempt applies the refused settings.
    assert!(!replacements.is_empty());
    assert!(replacements
        .iter()
        .all(|args| !args.contains(&json!("--effort")) && !args.contains(&json!("--model"))));

    daemon.call(
        "harness_send",
        json!({"taskId": TASK, "consigne": "On an accepted choice", "attachments": [],
            "model": "claude-opus-5-5", "effort": "max"}),
    );
    daemon.ended(3);
    assert_eq!(
        daemon.kinds("task.model_selected"),
        [json!({"engine": "claude", "model": "claude-fake", "effort": "high", "fast": null})]
    );
}

fn flag(argv: &[String], name: &str) -> Option<String> {
    argv.windows(2).find(|w| w[0] == name).map(|w| w[1].clone())
}

/// The session the task journaled for Claude Code (`engine.claude.session`), once.
fn journaled_session(daemon: &Daemon) -> String {
    let sessions = daemon.kinds("engine.claude.session");
    assert_eq!(sessions.len(), 1, "{sessions:?}");
    sessions[0]["sessionId"].as_str().unwrap().to_owned()
}

/// What each turn cost, as the journal counts it (`costUsd` of `engine.claude.usage`), and
/// the tokens the budget charged for it.
fn charged(daemon: &Daemon) -> (Vec<Value>, Vec<Value>) {
    let costs = daemon
        .kinds("engine.claude.usage")
        .iter()
        .map(|u| u["costUsd"].clone())
        .collect();
    let tokens = daemon
        .kinds("budget.usage")
        .iter()
        .map(|u| u["added"]["tokens"].clone())
        .collect();
    (costs, tokens)
}

/// Closed, its daemon gone, then reopened on a new daemon: Claude Code goes on in the session
/// the task journaled (`--resume`), its system prompt the one that session was opened with,
/// with a short note and no recap; its earlier cost is not charged again. Deleting the task
/// then removes the transcript Claude Code kept.
#[test]
fn a_closed_claude_task_resumes_in_its_own_session_through_the_daemon() {
    let Some(setup) = Setup::new() else {
        return;
    };
    let first = first_turn(&setup);
    first.finished(1);
    let session = journaled_session(&first);
    first.close();
    let second = Daemon::start(&setup);
    second.call("harness_resume", turn("claude", "MARKER-NEXT"));
    second.finished(2);

    let launches = setup.launches();
    assert_eq!(launches.len(), 2, "{launches:?}");
    assert_eq!(flag(&launches[0], "--session-id"), Some(session.clone()));
    assert!(!launches[0].iter().any(|a| a == "--no-session-persistence"));
    assert_eq!(flag(&launches[1], "--resume"), Some(session.clone()));
    // The same system prompt as the session's first process: its cache still holds.
    let system = |argv: &[String]| flag(argv, "--system-prompt").unwrap();
    assert_eq!(system(&launches[1]), system(&launches[0]));
    assert!(!system(&launches[1]).contains(RECAP));
    let prompts = setup.prompts();
    assert!(
        prompts[1].starts_with(orcharness_kernel_core::engine::RESUMED_NOTE)
            && prompts[1].ends_with("MARKER-NEXT"),
        "{prompts:?}"
    );
    assert!(!prompts[1].contains(RECAP), "{prompts:?}");
    let resumed = setup
        .log()
        .into_iter()
        .find(|e| e.get("resumed").is_some())
        .unwrap();
    assert_eq!(resumed["history"], json!(["Write hello.txt"]));
    let resume = &second.kinds("engine.claude.resume")[0];
    assert_eq!(resume["sessionId"], json!(session));
    assert_eq!(resume["sessionUsd"], 0.01);
    // Claude Code's total goes on from 0.01: the resumed turn costs its own 0.01 only, and
    // the budget charges it the tokens of its own requests.
    let (costs, tokens) = charged(&second);
    assert_eq!(costs, [json!(0.01), json!(0.01)]);
    assert_eq!(tokens.len(), 2);
    assert_eq!(tokens[0], tokens[1]);
    assert_eq!(journaled_session(&second), session);

    let kept = setup.transcripts();
    assert_eq!(kept.len(), 1, "{kept:?}");
    assert!(kept[0].ends_with(format!("{session}.jsonl")), "{kept:?}");
    second.call("harness_delete", json!({ "taskId": TASK }));
    assert!(setup.transcripts().is_empty(), "{:?}", setup.transcripts());
}

/// Its engine dead during a turn, the next message starts Claude Code again in the same
/// session (`task.engine_restarted` with `resume: "native"`), never from a recap.
#[test]
fn a_restarted_claude_engine_goes_on_in_its_own_session() {
    let Some(setup) = Setup::new() else {
        return;
    };
    setup.switch("crash_once");
    let daemon = first_turn(&setup);
    daemon.ended(1);
    assert_eq!(daemon.kinds("turn.failed").len(), 1);
    let session = journaled_session(&daemon);
    daemon.call(
        "harness_send",
        json!({ "taskId": TASK, "consigne": "MARKER-NEXT", "attachments": [],
                "model": null, "effort": null, "fast": null }),
    );
    daemon.ended(2);
    assert_eq!(daemon.kinds("turn.finished").len(), 1);
    let restarted = &daemon.kinds("task.engine_restarted")[0];
    assert_eq!(restarted["resume"], "native");
    assert!(restarted.get("recap").is_none(), "{restarted}");
    let launches = setup.launches();
    assert_eq!(launches.len(), 2, "{launches:?}");
    assert_eq!(flag(&launches[1], "--resume"), Some(session));
    let prompts = setup.prompts();
    assert!(
        prompts[1].starts_with(orcharness_kernel_core::engine::RESUMED_NOTE),
        "{prompts:?}"
    );
}

/// Asserts the last Claude Code process started a new session from the recap: no
/// `--resume`, a new `--session-id`, the recap in its instructions.
fn started_from_the_recap(setup: &Setup, refused: Option<&str>, intro: &str) {
    let launches = setup.launches();
    let last = launches.last().unwrap();
    assert_eq!(flag(last, "--resume"), None, "{launches:?}");
    let fresh = flag(last, "--session-id").unwrap();
    assert_ne!(Some(fresh.as_str()), refused);
    let system = flag(last, "--system-prompt").unwrap();
    assert!(
        system.contains(intro) && system.contains("Write hello.txt"),
        "{system}"
    );
    let prompt = setup.prompts().pop().unwrap();
    assert!(
        !prompt.contains(orcharness_kernel_core::engine::RESUMED_NOTE),
        "{prompt}"
    );
}

/// Claude Code no longer has the session (it ends at once on `--resume`): one attempt, then a
/// new session from the recap, the refusal journaled.
#[test]
fn a_session_claude_code_refuses_falls_back_to_the_recap() {
    let Some(setup) = Setup::new() else {
        return;
    };
    let first = first_turn(&setup);
    first.finished(1);
    let session = journaled_session(&first);
    first.close();
    setup.switch("resume_fail");
    let second = Daemon::start(&setup);
    second.call("harness_resume", turn("claude", "MARKER-NEXT"));
    second.finished(2);
    let launches = setup.launches();
    assert_eq!(launches.len(), 3, "{launches:?}");
    assert_eq!(flag(&launches[1], "--resume"), Some(session.clone()));
    started_from_the_recap(&setup, Some(&session), RECAP);
    let refusal = &second.kinds("engine.claude.resume")[0];
    assert_eq!(refusal["sessionId"], json!(session));
    assert_eq!(refusal["loaded"], false);
    // The new session is the task's from now on.
    assert_eq!(second.kinds("engine.claude.session").len(), 2);
}

/// Its folder restored to a checkpoint before it is reopened, the task is not resumed in its
/// session (it holds turns whose files are gone): the recap says the folder went back.
#[test]
fn a_claude_task_restored_to_a_checkpoint_resumes_from_its_recap() {
    let Some(setup) = Setup::new() else {
        return;
    };
    let first = first_turn(&setup);
    first.finished(1);
    first.close();
    let second = Daemon::start(&setup);
    let created = &second.kinds("checkpoint.created")[0];
    let start = created["parent"]
        .as_str()
        .unwrap_or_else(|| panic!("{created}"));
    second.call(
        "harness_restore_checkpoint",
        json!({ "taskId": TASK, "checkpoint": start }),
    );
    second.call("harness_resume", turn("claude", "MARKER-NEXT"));
    second.finished(2);
    assert_eq!(setup.launches().len(), 2);
    started_from_the_recap(&setup, None, RECAP);
    assert!(second.kinds("engine.claude.resume").is_empty());
}

/// A task that ran on Codex after its Claude session goes back to Claude Code from the recap:
/// that session misses the turns Codex ran.
#[test]
fn a_claude_task_that_changed_engine_resumes_from_its_recap() {
    let Some(setup) = Setup::new() else {
        return;
    };
    let first = first_turn(&setup);
    first.finished(1);
    first.close();
    let codex = Daemon::start(&setup);
    codex.call("harness_resume", turn("codex", "Turn on Codex"));
    codex.finished(2);
    codex.close();
    let second = Daemon::start(&setup);
    second.call("harness_resume", turn("claude", "MARKER-NEXT"));
    second.finished(3);
    assert_eq!(setup.launches().len(), 2);
    started_from_the_recap(
        &setup,
        None,
        "switched this task from Codex to you (Claude Code)",
    );
    let system = flag(setup.launches().last().unwrap(), "--system-prompt").unwrap();
    assert!(system.contains("Turn on Codex"));
    assert!(system.contains("The Python kernel is new."));
    assert!(second.kinds("engine.claude.resume").is_empty());
}

fn send(daemon: &Daemon, consigne: &str) {
    daemon.call(
        "harness_send",
        json!({ "taskId": TASK, "consigne": consigne, "attachments": [],
                "model": null, "effort": null, "fast": null }),
    );
}

/// The session ids journaled for Claude Code, in order.
fn sessions(daemon: &Daemon) -> Vec<String> {
    daemon
        .kinds("engine.claude.session")
        .iter()
        .map(|p| p["sessionId"].as_str().unwrap().to_owned())
        .collect()
}

/// A checkpoint restored while the task is open ends Claude Code's conversation: the next
/// turn runs in a new session from a recap that says the folder went back, and the old
/// session, with the turns of the files that are gone, is never journaled again nor loaded
/// when the task is reopened.
#[test]
fn a_hot_restore_ends_the_session_and_the_reopened_task_never_loads_it() {
    let Some(setup) = Setup::new() else {
        return;
    };
    let daemon = first_turn(&setup);
    daemon.finished(1);
    send(&daemon, "Second turn");
    daemon.finished(2);
    let old = journaled_session(&daemon);
    let first = daemon.kinds("checkpoint.created")[0]["commit"]
        .as_str()
        .unwrap()
        .to_owned();
    daemon.call(
        "harness_restore_checkpoint",
        json!({ "taskId": TASK, "checkpoint": first }),
    );
    send(&daemon, "After the restore");
    daemon.finished(3);
    let launches = setup.launches();
    assert_eq!(launches.len(), 2, "{launches:?}");
    let renewed = flag(&launches[1], "--session-id").unwrap();
    assert_ne!(renewed, old);
    assert_eq!(flag(&launches[1], "--resume"), None);
    let system = flag(&launches[1], "--system-prompt").unwrap();
    assert!(
        system.contains("restored to a checkpoint or rebased"),
        "{system}"
    );
    assert_eq!(sessions(&daemon), [old.clone(), renewed.clone()]);
    daemon.close();
    let second = Daemon::start(&setup);
    second.call("harness_resume", turn("claude", "MARKER-NEXT"));
    second.finished(4);
    let launches = setup.launches();
    assert_eq!(flag(&launches[2], "--resume"), Some(renewed));
}

/// Reopened in another mode than the session was opened in (Full, then Auto through
/// `harness_resume`): the mode change comes before any load, so the very launch that
/// reopens it starts from the recap with the notes of Auto, never the Full session. That new
/// session is the one a later reopening loads.
#[test]
fn a_resume_in_another_mode_starts_from_the_recap() {
    let Some(setup) = Setup::new() else {
        return;
    };
    let first = first_turn(&setup);
    first.finished(1);
    first.close();
    let full = "Nobody approves your commands";
    let launches = setup.launches();
    assert!(flag(&launches[0], "--system-prompt")
        .unwrap()
        .contains(full));
    setup.switch("text_turns");
    let second = Daemon::start(&setup);
    let mut auto = turn("claude", "In Auto mode");
    auto["permissionMode"] = json!("auto");
    second.call("harness_resume", auto);
    second.finished(2);
    assert_eq!(second.kinds("task.mode_changed").len(), 1);
    let launches = setup.launches();
    assert_eq!(launches.len(), 2, "{launches:?}");
    started_from_the_recap(&setup, None, RECAP);
    let system = flag(&launches[1], "--system-prompt").unwrap();
    assert!(!system.contains(full), "{system}");
    let renewed = flag(&launches[1], "--session-id").unwrap();
    second.close();
    let third = Daemon::start(&setup);
    third.call("harness_resume", turn("claude", "MARKER-NEXT"));
    third.finished(3);
    assert_eq!(flag(&setup.launches()[2], "--resume"), Some(renewed));
}

/// A message holding a value the journal masks (a token format) bars native resume: the
/// transcripts, which keep it unmasked, are removed when the task closes, and the reopened
/// task starts from the recap.
#[test]
fn a_secret_in_a_message_removes_the_transcripts_at_close_and_bars_resume() {
    let Some(setup) = Setup::new() else {
        return;
    };
    let first = first_turn(&setup);
    first.finished(1);
    send(
        &first,
        "The token is ghp_abcdefghijklmnopqrstuvwxyz0123456789",
    );
    first.finished(2);
    assert_eq!(first.kinds("turn.started")[1]["secretInMessage"], true);
    assert_eq!(setup.transcripts().len(), 1);
    // Closed for good (its session thread ended, `task.closed`): nothing of it is kept.
    first.call("harness_close", json!({ "taskId": TASK }));
    let deadline = Instant::now() + WAIT;
    while first.kinds("task.closed").is_empty() {
        assert!(Instant::now() < deadline, "task never closed");
        std::thread::sleep(Duration::from_millis(100));
    }
    assert!(setup.transcripts().is_empty(), "{:?}", setup.transcripts());
    first.end();
    let second = Daemon::start(&setup);
    second.call("harness_resume", turn("claude", "MARKER-NEXT"));
    second.finished(3);
    assert_eq!(setup.launches().len(), 2);
    started_from_the_recap(&setup, None, RECAP);
}

/// The resumed process dies during its turn, before any usage of it is journaled: the
/// restarted engine still finds the session's cost baseline (journaled with its id) and
/// the next turn costs its own 0.01 only.
#[test]
fn a_crash_before_the_next_usage_keeps_the_cost_baseline() {
    let Some(setup) = Setup::new() else {
        return;
    };
    let first = first_turn(&setup);
    first.finished(1);
    let session = journaled_session(&first);
    first.close();
    setup.switch("crash_once");
    let second = Daemon::start(&setup);
    second.call("harness_resume", turn("claude", "Turn that crashes"));
    second.ended(2);
    assert_eq!(second.kinds("turn.failed").len(), 1);
    send(&second, "MARKER-NEXT");
    second.ended(3);
    assert_eq!(second.kinds("turn.finished").len(), 2);
    assert_eq!(second.kinds("task.engine_restarted")[0]["resume"], "native");
    let launches = setup.launches();
    assert_eq!(flag(launches.last().unwrap(), "--resume"), Some(session));
    let (costs, _) = charged(&second);
    assert_eq!(costs, [json!(0.01), json!(0.01)]);
}

/// The app quit before the close of such a task ended: its transcripts go when it reopens.
#[test]
fn a_barred_task_left_open_loses_its_transcripts_when_it_reopens() {
    let Some(setup) = Setup::new() else {
        return;
    };
    let first = first_turn(&setup);
    first.finished(1);
    let old = journaled_session(&first);
    send(
        &first,
        "The token is ghp_abcdefghijklmnopqrstuvwxyz0123456789",
    );
    first.finished(2);
    first.close();
    let second = Daemon::start(&setup);
    second.call("harness_resume", turn("claude", "MARKER-NEXT"));
    second.finished(3);
    let kept = setup.transcripts();
    assert!(
        kept.iter()
            .all(|path| !path.ends_with(format!("{old}.jsonl"))),
        "{kept:?}"
    );
    started_from_the_recap(&setup, None, RECAP);
}

/// The daemon dies as Claude Code starts, before the first prompt is sent, in a task whose
/// first message held a secret: the session id was journaled before Claude Code started, so
/// the reopened task finds the transcript and removes it, and starts from the recap.
#[test]
fn a_crash_before_the_first_prompt_leaves_the_session_id_journaled() {
    let Some(setup) = Setup::new() else {
        return;
    };
    setup.switch("kill_daemon");
    let mut first = Daemon::start(&setup);
    let mut start = turn(
        "claude",
        "The token is ghp_abcdefghijklmnopqrstuvwxyz0123456789",
    );
    for (key, value) in [
        ("repo", json!(setup.repo)),
        ("placement", json!("worktree")),
        ("permissionMode", json!("full")),
        ("system", Value::Null),
        ("systemDigest", Value::Null),
    ] {
        start[key] = value;
    }
    first.call("harness_start", start);
    let deadline = Instant::now() + WAIT;
    while first.child.try_wait().unwrap().is_none() {
        assert!(Instant::now() < deadline, "the daemon was not killed");
        std::thread::sleep(Duration::from_millis(50));
    }
    drop(first);
    let kept = setup.transcripts();
    assert_eq!(kept.len(), 1, "{kept:?}");
    let second = Daemon::start(&setup);
    let session = journaled_session(&second);
    assert!(kept[0].ends_with(format!("{session}.jsonl")), "{kept:?}");
    second.call("harness_resume", turn("claude", "MARKER-NEXT"));
    // The first turn never ended: the daemon died in it.
    second.ended(1);
    assert_eq!(second.kinds("turn.finished").len(), 1);
    assert!(
        setup
            .transcripts()
            .iter()
            .all(|path| !path.ends_with(format!("{session}.jsonl"))),
        "{:?}",
        setup.transcripts()
    );
    let launches = setup.launches();
    let last = launches.last().unwrap();
    assert_eq!(flag(last, "--resume"), None, "{launches:?}");
    assert_ne!(flag(last, "--session-id"), Some(session));
}

/// A Plan task whose admitted message never started (the daemon died as Claude Code started
/// for it), reopened in Full through `harness_resume`: the Full mode applies before the engine
/// starts, so the Plan session is never loaded, even for the recovered message, which still
/// runs in Plan (never wider than it was admitted), before the resume request runs in Full.
#[test]
fn a_recovered_turn_never_loads_the_session_of_a_mode_the_resume_changes() {
    let Some(setup) = Setup::new() else {
        return;
    };
    let plan = plan_task_with_an_admitted_message(&setup);
    let before = setup.launches().len();

    let second = Daemon::start(&setup);
    let mut full = turn("claude", "MARKER-FULL");
    full["permissionMode"] = json!("full");
    second.call("harness_resume", full);
    let deadline = Instant::now() + WAIT;
    while second.kinds("turn.finished").len() < 2 {
        assert!(Instant::now() < deadline, "resumed turns never finished");
        std::thread::sleep(Duration::from_millis(200));
    }
    let launches = setup.launches();
    let reopened = &launches[before..];
    assert!(!reopened.is_empty(), "{launches:?}");
    for argv in reopened {
        assert_eq!(flag(argv, "--resume"), None, "{launches:?}");
        assert_ne!(flag(argv, "--session-id"), Some(plan.clone()));
    }
    assert!(
        !flag(&reopened[0], "--system-prompt")
            .unwrap()
            .contains(FULL_NOTE),
        "the recovered Plan turn cannot read Full instructions"
    );
    // Full before the engine, Plan for the recovered message, Full again for the request.
    let events = second.events();
    let changes: Vec<_> = events
        .iter()
        .filter(|e| e["kind"] == "task.mode_changed")
        .map(|e| e["payload"]["to"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(changes, ["full", "plan", "full"]);
    let seq = |kind: &str, marker: &str| {
        events
            .iter()
            .position(|e| e["kind"] == kind && e["payload"].to_string().contains(marker))
            .unwrap_or_else(|| panic!("{kind} {marker} absent"))
    };
    let to_plan = seq("task.mode_changed", "\"to\":\"plan\"");
    assert!(to_plan < seq("turn.started", "MARKER-ADMITTED"));
    assert!(seq("turn.started", "MARKER-ADMITTED") < seq("turn.started", "MARKER-FULL"));
}

/// The same Full resume, with an idempotency key, and a second crash during the recovered
/// Plan message, before the request starts: the client sends the same request again. A
/// request replayed after a second stop never runs wider than the last mode journaled
/// (Plan, by the recovered message): it runs in Plan (a known limit: ask again in Full).
#[test]
fn a_keyed_full_resume_replayed_after_a_second_crash_runs_no_wider_than_plan() {
    let Some(setup) = Setup::new() else {
        return;
    };
    let plan = plan_task_with_an_admitted_message(&setup);
    let full = keyed_full("MARKER-FULL");

    setup.switch("hang_turns");
    let second = Daemon::start(&setup);
    second.call("harness_resume", full.clone());
    wait_dispatched(&second, "MARKER-ADMITTED");
    let session = journaled_session_of(&second);
    assert_ne!(session, plan, "the recovered message needs a new session");
    drop(second);
    std::fs::remove_file(setup.dir.path().join("hang_turns")).unwrap();
    let before = setup.launches().len();

    let third = Daemon::start(&setup);
    third.call("harness_resume", full);
    wait_finished(&third, "MARKER-FULL");
    let launches = setup.launches();
    let reopened = &launches[before..];
    assert!(!reopened.is_empty(), "{launches:?}");
    // Only the session with the recovered Plan message may go on. The first Plan session
    // had ended on the change to Full, and the recovered turn must already have Plan notes.
    for argv in reopened {
        assert_ne!(flag(argv, "--resume").as_ref(), Some(&plan), "{launches:?}");
        assert!(
            !flag(argv, "--system-prompt").unwrap().contains(FULL_NOTE),
            "a Plan resume cannot load Full instructions"
        );
        if let Some(resumed) = flag(argv, "--resume") {
            assert_eq!(resumed, session, "{launches:?}");
        }
    }
    assert_eq!(mode_it_ran_in(&third, "MARKER-FULL"), "plan");
}

/// An older keyed Full resume and an admitted message wait; the user then resumes in Plan
/// (no key), the message starts and the daemon stops before the Full request. Sent again,
/// that older request never overrides the newer Plan: it runs in Plan, never in Full.
#[test]
fn an_older_full_resume_replayed_never_overrides_a_newer_plan() {
    let Some(setup) = Setup::new() else {
        return;
    };
    plan_task_with_an_admitted_message(&setup);
    let full = keyed_full("MARKER-FULL");
    // Admitted, then the daemon dies as Claude Code starts: both requests wait.
    setup.switch("kill_daemon");
    let mut second = Daemon::start(&setup);
    second.call("harness_resume", full.clone());
    let deadline = Instant::now() + WAIT;
    while second.child.try_wait().unwrap().is_none() {
        assert!(Instant::now() < deadline, "the daemon was not killed");
        std::thread::sleep(Duration::from_millis(50));
    }
    drop(second);

    setup.switch("hang_turns");
    let third = Daemon::start(&setup);
    let mut plan = turn("claude", "MARKER-PLAN");
    plan["permissionMode"] = json!("plan");
    third.call("harness_resume", plan);
    wait_dispatched(&third, "MARKER-ADMITTED");
    drop(third);
    std::fs::remove_file(setup.dir.path().join("hang_turns")).unwrap();

    let fourth = Daemon::start(&setup);
    fourth.call("harness_resume", full);
    wait_finished(&fourth, "MARKER-FULL");
    assert_eq!(mode_it_ran_in(&fourth, "MARKER-FULL"), "plan");
}

/// Its notes in Full mode (`PermissionMode::Full`).
const FULL_NOTE: &str = "Nobody approves your commands";

fn keyed_full(consigne: &str) -> Value {
    let mut full = turn("claude", consigne);
    full["permissionMode"] = json!("full");
    full["idempotencyKey"] = json!("resume-full");
    full
}

/// `turn.started` precedes session reservation. A crash before dispatch can leave
/// another start for the same admission. Wait for the latest turn's own dispatch
/// so the recovered session is in the journal before the next crash.
fn wait_dispatched(daemon: &Daemon, marker: &str) {
    let deadline = Instant::now() + WAIT;
    loop {
        let events = daemon.events();
        if let Some(started) = events
            .iter()
            .rfind(|e| e["kind"] == "turn.started" && e["payload"]["consigne"] == marker)
        {
            let id = started["payload"]["admissionId"].as_str().unwrap();
            if events.iter().any(|e| {
                e["kind"] == "turn.admission_dispatched"
                    && e["turn"] == started["turn"]
                    && e["payload"]["admissionId"] == id
            }) {
                return;
            }
        }
        assert!(Instant::now() < deadline, "{marker} never dispatched");
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// Until a turn finished after the one whose message holds `marker` started.
fn wait_finished(daemon: &Daemon, marker: &str) {
    let deadline = Instant::now() + WAIT;
    loop {
        let events = daemon.events();
        let started = events.iter().position(|e| {
            e["kind"] == "turn.started" && e["payload"]["consigne"].to_string().contains(marker)
        });
        if started.is_some_and(|at| events[at..].iter().any(|e| e["kind"] == "turn.finished")) {
            return;
        }
        assert!(Instant::now() < deadline, "{marker} never finished");
        std::thread::sleep(Duration::from_millis(200));
    }
}

/// The mode the turn whose message holds `marker` ran in: the last one journaled before it
/// started (`task.created`, then `task.mode_changed`). It ran once.
fn mode_it_ran_in(daemon: &Daemon, marker: &str) -> String {
    let events = daemon.events();
    let started: Vec<_> = events
        .iter()
        .enumerate()
        .filter(|(_, e)| {
            e["kind"] == "turn.started" && e["payload"]["consigne"].to_string().contains(marker)
        })
        .map(|(at, _)| at)
        .collect();
    assert_eq!(started.len(), 1, "{events:?}");
    events[..started[0]]
        .iter()
        .rev()
        .find_map(|e| match e["kind"].as_str() {
            Some("task.mode_changed") => e["payload"]["to"].as_str(),
            Some("task.created") => e["payload"]["permissionMode"].as_str(),
            _ => None,
        })
        .unwrap()
        .to_owned()
}

/// The last session journaled for Claude Code.
fn journaled_session_of(daemon: &Daemon) -> String {
    sessions(daemon).pop().unwrap()
}

/// A task in Plan whose first turn crashed its engine, then a message admitted (journaled with
/// an idempotency key) and the daemon killed as Claude Code starts for it, before the message
/// starts. Returns the Plan session.
fn plan_task_with_an_admitted_message(setup: &Setup) -> String {
    setup.switch("text_turns");
    setup.switch("crash_once");
    let mut first = Daemon::start(setup);
    let mut start = turn("claude", "First turn");
    for (key, value) in [
        ("repo", json!(setup.repo)),
        ("placement", json!("worktree")),
        ("permissionMode", json!("plan")),
        ("system", Value::Null),
        ("systemDigest", Value::Null),
    ] {
        start[key] = value;
    }
    first.call("harness_start", start);
    first.ended(1);
    let plan = journaled_session(&first);
    // Admitted (journaled), then the daemon dies as the engine starts for it.
    setup.switch("kill_daemon");
    first.call(
        "harness_send",
        json!({ "taskId": TASK, "consigne": "MARKER-ADMITTED", "attachments": [],
                "model": null, "effort": null, "fast": null, "idempotencyKey": "admis" }),
    );
    let deadline = Instant::now() + WAIT;
    while first.child.try_wait().unwrap().is_none() {
        assert!(Instant::now() < deadline, "the daemon was not killed");
        std::thread::sleep(Duration::from_millis(50));
    }
    drop(first);
    plan
}

#[cfg(target_os = "linux")]
mod borrowed_cli {
    use super::*;
    use std::fs;

    const FIRST: &str = "fixture-initial-credential";
    const SECOND: &str = "fixture-renewed-credential";
    const REFRESH: &str = "fixture-private-refresh";
    const ORIGINAL: &str = "fixture-original@example.test";

    fn credentials(token: &str, expires_in: u128) -> String {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis();
        json!({"claudeAiOauth":{
            "accessToken": token, "refreshToken": REFRESH, "expiresAt": (now + expires_in) as u64,
            "subscriptionType": "max",
        }})
        .to_string()
    }

    fn configure(setup: &Setup) -> PathBuf {
        write_file(&setup.data, Flag::EngineSandbox, Some(true)).unwrap();
        let python = orcharness_kernel_python::find_python().unwrap();
        let owned = setup.data.join("claude-cli");
        fs::create_dir_all(&owned).unwrap();
        // The script itself is the only program grant. Keep the stream peer in it.
        let peer =
            include_str!("../../engine-claude/tests/fake_claude.py").replace('\'', "'\"'\"'");
        let home = setup.dir.path().join("isolated-user");
        let account = home.join(".claude");
        fs::create_dir_all(&account).unwrap();
        fs::write(
            account.join(".credentials.json"),
            credentials(FIRST, 7_200_000),
        )
        .unwrap();
        fs::write(account.join("identity"), ORIGINAL).unwrap();
        fs::write(account.join("renewed"), credentials(SECOND, 7_200_000)).unwrap();
        executable(
            &setup.claude,
            format!(
                r#"#!/bin/sh
case "$1 $2 $3" in
  "--version  ") printf '%s (Claude Code)\n' '{version}'; exit 0 ;;
  "auth status --json")
    if [ -n "$CLAUDE_CONFIG_DIR" ] || ! [ -r '{home}/.claude/.credentials.json' ]; then
      echo '{{"loggedIn":false}}'
    else
      IFS= read -r address < '{home}/.claude/identity' || true
      printf '{{"loggedIn":true,"email":"%s","orgId":"example-org","subscriptionType":"max"}}\n' "$address"
    fi
    exit 0 ;;
  "auth status --text")
    test -z "$CLAUDE_CONFIG_DIR" && test -w '{home}/.claude/.credentials.json' || exit 4
    cat '{home}/.claude/renewed' > '{home}/.claude/.credentials.json' || exit 5
    echo renewed >> '{home}/renewals'
    echo '{refresh}' >&2
    exit 0 ;;
esac
case "$CLAUDE_CONFIG_DIR" in
  '{owned}'|'{owned}'/*) ;;
  *) exit 6 ;;
esac
! test -r '{home}/.claude/.credentials.json' || exit 6
case "$CLAUDE_CODE_OAUTH_TOKEN" in
  '{first}') echo initial >> "$CLAUDE_CONFIG_DIR/tokens-observed" ;;
  '{second}') echo renewed >> "$CLAUDE_CONFIG_DIR/tokens-observed" ;;
  *) exit 7 ;;
esac
FAKE_LOG="$CLAUDE_CONFIG_DIR/claude.log" FAKE_SIGNED_IN=1 FAKE_TURN=tool exec '{python}' -c '{peer}' "$@"
"#,
                version = orcharness_kernel_engine_claude::CLAUDE_VERSION,
                home = home.display(),
                owned = owned.display(),
                python = python.display(),
                first = FIRST,
                second = SECOND,
                refresh = REFRESH
            ),
        );
        home
    }

    #[test]
    fn renewal_of_a_borrowed_cli_keeps_the_native_conversation_inside_the_sandbox() {
        let Some(setup) = Setup::new() else {
            return;
        };
        let home = configure(&setup);
        let daemon = Daemon::start_with_home(&setup, Some(&home));
        let mut start = turn("claude", "Conversation marker before renewal");
        start["repo"] = json!(setup.repo);
        start["placement"] = json!("worktree");
        start["instance"] = json!("claude-cli");
        start["permissionMode"] = json!("auto");
        daemon.call("harness_start", start);
        daemon.finished(1);
        let session = journaled_session(&daemon);

        fs::write(
            home.join(".claude/.credentials.json"),
            credentials(FIRST, 10_000),
        )
        .unwrap();
        send(&daemon, "Conversation marker after renewal");
        daemon.finished(2);
        let restart = &daemon.kinds("task.engine_restarted")[0];
        assert_eq!(restart["resume"], "native");
        assert_eq!(journaled_session(&daemon), session);
        assert_eq!(
            fs::read_to_string(home.join("renewals")).unwrap(),
            "renewed\n"
        );

        let owned = setup.data.join("claude-cli");
        let managed = fs::read_dir(owned)
            .unwrap()
            .filter_map(Result::ok)
            .map(|entry| entry.path())
            .find(|path| path.join("tokens-observed").is_file())
            .unwrap();
        let observed = fs::read_to_string(managed.join("tokens-observed")).unwrap();
        assert_eq!(observed, "initial\nrenewed\n");
        let log = fs::read_to_string(managed.join("claude.log")).unwrap();
        let resumed = log
            .lines()
            .map(|line| serde_json::from_str::<Value>(line).unwrap())
            .find(|e| e["resumed"] == session)
            .unwrap();
        assert_eq!(
            resumed["history"],
            json!(["Conversation marker before renewal"])
        );
        let journal = serde_json::to_string(&daemon.events()).unwrap();
        for marker in [FIRST, SECOND, REFRESH, ORIGINAL] {
            assert!(
                !journal.contains(marker) && !log.contains(marker),
                "private fixture value escaped"
            );
        }
        assert!(!home.join(".claude/projects").exists());

        // The provider instance is unchanged, but Claude's borrowed subscription is another.
        let other = "fixture-other@example.test";
        fs::write(home.join(".claude/identity"), other).unwrap();
        fs::write(
            home.join(".claude/.credentials.json"),
            credentials(FIRST, 7_200_000),
        )
        .unwrap();
        send(&daemon, "This message must never reach the other account");
        let until = Instant::now() + WAIT;
        let failure = loop {
            let failures = daemon.kinds("task.engine_restart_failed");
            if let Some(failure) = failures.into_iter().next() {
                break failure;
            }
            assert!(Instant::now() < until, "the account change was not refused");
            std::thread::sleep(Duration::from_millis(10));
        };
        assert!(failure["error"]
            .as_str()
            .unwrap()
            .contains("CLI account changed"));
        assert_eq!(daemon.kinds("turn.started").len(), 2);
        assert_eq!(daemon.kinds("engine.claude.resume").len(), 1);
        assert_eq!(fs::read_to_string(managed.join("claude.log")).unwrap(), log);
        assert!(!serde_json::to_string(&daemon.events())
            .unwrap()
            .contains(other));
    }
}
