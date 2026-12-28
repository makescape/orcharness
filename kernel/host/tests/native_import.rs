//! A session that goes on in a conversation of the machine's own Claude Code or Codex
//! (`nativeImport` of `harness_start`), through real daemons that stop and start again. The
//! scripted Claude Code (`fake_claude.py`) keeps its sessions as Claude Code does, and writes
//! in one as soon as it loads it; the scripted Codex (`fake_app_server.py`) forgets each thread
//! with its process, as Codex does with an ephemeral one. No model runs, and no conversation of
//! the user is read (the daemon's home is a folder of the test).
// The local daemon refuses to start when the server feature enables the SSH host backend.
#![cfg(all(unix, not(feature = "server")))]
use orcharness_kernel_core::flags::{write_file, Flag};
use orcharness_kernel_host::daemon::client::{Client, CALL_LIMIT};
use orcharness_kernel_host::daemon::local;
use orcharness_kernel_sandbox::testing::{backend_or_skip, skip};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const KERNELD: &str = env!("CARGO_BIN_EXE_orcharness-kerneld");
const FAKE_CLAUDE: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../engine-claude/tests/fake_claude.py"
);
const FAKE_CODEX: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../engine-codex/tests/fake_app_server.py"
);
const SOURCE: &str = "b5e86387-c62b-4f07-9d59-c199316e9574";
const WORD: &str = "Keep the word APRICOT.";
const WAIT: Duration = Duration::from_secs(20);
/// The head of the recap a reopened task's engine reads (`resume/recap.rs`).
const RECAP: &str = "below is what the journal kept of it";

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
        let mut child = Command::new(KERNELD)
            .arg(local::STDIO_ARG)
            .arg("--data")
            .arg(&setup.data)
            .env("HOME", setup.home())
            .env("ORCHARNESS_KERNEL_CLAUDE", setup.path("claude"))
            .env("ORCHARNESS_KERNEL_CODEX", setup.path("codex"))
            .env_remove("CODEX_HOME")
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

    fn ask(&self, method: &str, params: Value) -> Result<Value, String> {
        self.client
            .call(method, params, CALL_LIMIT)
            .map_err(|error| error.to_string())
    }

    fn call(&self, method: &str, params: Value) -> Value {
        self.ask(method, params)
            .unwrap_or_else(|error| panic!("{method}: {error}"))
    }

    fn payloads(&self, task: &str, kind: &str) -> Vec<Value> {
        let events = self.call("harness_journal", json!({ "limit": 500, "taskId": task }));
        let mut events: Vec<Value> = events.as_array().unwrap().clone();
        events.sort_by_key(|event| event["seq"].as_i64());
        let kept = events.into_iter().filter(|event| event["kind"] == kind);
        kept.map(|event| event["payload"].clone()).collect()
    }

    fn task(&self, task: &str) -> Value {
        let snapshot = self.call("subscribe", Value::Null);
        let tasks = snapshot["tasks"].as_array().cloned().unwrap_or_default();
        let found = tasks.into_iter().find(|view| view["taskId"] == task);
        found.unwrap_or_default()
    }

    fn until(&self, task: &str, state: &str) -> Value {
        let deadline = Instant::now() + WAIT;
        loop {
            let view = self.task(task);
            if view["state"] == state {
                return view;
            }
            assert!(Instant::now() < deadline, "{task} never {state}: {view}");
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    /// Until `count` turns of the task finished, and it waits for the next message.
    fn finished(&self, task: &str, count: usize) {
        let deadline = Instant::now() + WAIT;
        while self.payloads(task, "turn.finished").len() < count {
            let failed = self.payloads(task, "turn.failed");
            assert!(failed.is_empty(), "{failed:?}");
            assert!(Instant::now() < deadline, "turn {count} never finished");
            std::thread::sleep(Duration::from_millis(50));
        }
        self.until(task, "idle");
    }

    /// Ends by its standard input, as when its window goes away.
    fn end(mut self) {
        self.input.0.lock().unwrap().take();
        self.gone();
    }

    fn gone(&mut self) {
        let deadline = Instant::now() + WAIT;
        while self.child.try_wait().unwrap().is_none() {
            assert!(
                Instant::now() < deadline,
                "orcharness-kerneld does not stop"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

/// A home with one Claude conversation, the project it was held in, and the scripted CLI.
struct Setup {
    dir: tempfile::TempDir,
    data: PathBuf,
}

impl Setup {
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
        write_file(&data, Flag::ClaudeSdk, Some(false)).unwrap();
        let setup = Self { data, dir };
        for folder in ["project/src", "elsewhere", "home/.claude"] {
            std::fs::create_dir_all(setup.path(folder)).unwrap();
        }
        let script = format!(
            "#!/bin/sh\n\
             if [ \"$1\" = --version ]; then echo '{version} (Claude Code)'; exit 0; fi\n\
             [ -f '{root}/resume_fail' ] && export FAKE_RESUME_FAIL=1\n\
             if [ \"$1\" = -p ] && [ -f '{root}/kill_daemon' ]; then\n\
             rm '{root}/kill_daemon'; export FAKE_KILL_PID=$PPID\n\
             fi\n\
             FAKE_LOG='{root}/claude.log' FAKE_SIGNED_IN=1 FAKE_TURN=stream FAKE_FOR=0.2 \
             FAKE_ORG=org-1 FAKE_CLI_HOME=\"$HOME/.claude\" FAKE_CLAUDE_VERSION='{version}' \
             exec '{python}' '{FAKE_CLAUDE}' \"$@\"\n",
            version = orcharness_kernel_engine_claude::CLAUDE_VERSION,
            root = setup.dir.path().display(),
            python = python.display(),
        );
        let codex = format!(
            "#!/bin/sh\n\
             if [ \"$1\" = --version ]; then echo 'codex-cli {version}'; exit 0; fi\n\
             [ -f '{root}/resume_fail' ] && export FAKE_INJECT_FAIL=1\n\
             FAKE_LOG='{root}/codex.log' FAKE_SIGNED_IN=1 FAKE_TURN=tool FAKE_VERSION='{version}' \
             FAKE_OWNER=\"$(cat '{root}/codex-owner')\" exec '{python}' '{FAKE_CODEX}' \"$@\"\n",
            version = orcharness_kernel_engine_codex::CODEX_VERSION,
            root = setup.dir.path().display(),
            python = python.display(),
        );
        for (name, script) in [("claude", script), ("codex", codex)] {
            std::fs::write(setup.path(name), script).unwrap();
            let mode = std::fs::Permissions::from_mode(0o700);
            std::fs::set_permissions(setup.path(name), mode).unwrap();
        }
        setup.sign_in("person-1");
        setup.converse(&[setup.owner("person-1"), setup.said("project", WORD)]);
        Some(setup)
    }

    fn path(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }

    fn home(&self) -> PathBuf {
        self.path("home")
    }

    fn sign_in(&self, account: &str) {
        let profile = json!({ "oauthAccount": { "accountUuid": account,
            "organizationUuid": "org-1", "emailAddress": "someone@example.test" } });
        std::fs::write(self.home().join(".claude.json"), profile.to_string()).unwrap();
    }

    fn source(&self) -> PathBuf {
        let folder = self.home().join(".claude/projects/-project");
        folder.join(format!("{SOURCE}.jsonl"))
    }

    fn owner(&self, account: &str) -> Value {
        json!({ "type": "session-owner", "accountUuid": account, "organizationUuid": "org-1",
            "sessionId": SOURCE })
    }

    fn said(&self, folder: &str, text: &str) -> Value {
        json!({ "type": "user", "sessionId": SOURCE, "cwd": self.path(folder),
            "message": { "role": "user", "content": text } })
    }

    fn converse(&self, rows: &[Value]) {
        std::fs::create_dir_all(self.source().parent().unwrap()).unwrap();
        let text: String = rows.iter().map(|row| format!("{row}\n")).collect();
        std::fs::write(self.source(), text).unwrap();
    }

    fn revision(&self) -> String {
        let bytes = std::fs::read(self.source()).unwrap();
        format!("{:x}", Sha256::digest(bytes))
    }

    fn conversation(&self) -> Value {
        json!({ "provider": "claude", "externalId": SOURCE, "revision": self.revision() })
    }

    fn check(&self, daemon: &Daemon, conversation: Value) -> Value {
        let asked = json!({ "repo": self.path("project"), "engine": "claude", "account": "cli",
            "nativeImport": conversation });
        daemon.call("harness_native_import_check", asked)
    }

    /// `harness_start` in the conversation, as a client sends it after the check.
    fn start(&self, daemon: &Daemon, task: &str, key: &str) -> Value {
        let mut conversation = self.conversation();
        let checked = self.check(daemon, conversation.clone());
        let binding = checked["accountBinding"].as_str().map(str::to_owned);
        conversation["accountBinding"] = json!(binding.unwrap_or("0".repeat(64)));
        json!({ "taskId": task, "repo": self.path("project"), "engine": "claude",
            "account": "cli", "placement": "folder", "permissionMode": "auto",
            "consigne": "Which word?", "attachments": [], "idempotencyKey": key,
            "nativeImport": conversation })
    }

    fn log(&self) -> Vec<Value> {
        let text = std::fs::read_to_string(self.path("claude.log")).unwrap_or_default();
        text.lines()
            .filter_map(|line| serde_json::from_str(line).ok())
            .collect()
    }

    fn logged(&self, key: &str) -> Vec<Value> {
        let log = self.log().into_iter();
        log.filter(|entry| entry.get(key).is_some()).collect()
    }

    /// The messages the scripted Claude Code received, but the request for a title.
    fn prompts(&self) -> Vec<String> {
        let received = self.logged("received").into_iter();
        received
            .filter(|entry| entry["received"]["type"] == "user")
            .filter_map(|entry| Some(entry["received"]["message"]["content"].as_str()?.to_owned()))
            .collect()
    }

    /// The sessions kept in the CLI's history, the imported conversation aside.
    fn sessions(&self) -> Vec<PathBuf> {
        let folders = std::fs::read_dir(self.home().join(".claude/projects")).unwrap();
        let files = folders
            .flatten()
            .flat_map(|folder| std::fs::read_dir(folder.path()).unwrap().flatten());
        let kept = files.map(|file| file.path());
        kept.filter(|path| *path != self.source()).collect()
    }
}

fn message(task: &str, text: &str) -> Value {
    json!({ "taskId": task, "engine": "claude", "account": "cli", "consigne": text,
        "attachments": [], "attended": true })
}

fn refusal(answer: &Value) -> &str {
    let refused = &answer["nativeImportRefused"];
    assert!(
        !refused["reason"].as_str().unwrap_or_default().is_empty(),
        "{answer}"
    );
    refused["code"].as_str().unwrap()
}

fn exists(path: &Path) -> bool {
    path.exists()
}

#[test]
fn a_conversation_goes_on_once_across_repeats_and_restarts_and_stays_untouched() {
    let Some(setup) = Setup::new() else { return };
    let before = setup.revision();
    let daemon = Daemon::start(&setup);
    let status = daemon.call("harness_status", Value::Null);
    assert_eq!(status["nativeImportProtocol"], 1);
    let providers = &status["nativeImportProviders"];
    assert_eq!(
        (&providers[0]["provider"], &providers[0]["resumable"]),
        (&json!("claude"), &json!(true))
    );
    assert_eq!(providers[1]["provider"], "codex");

    let checked = setup.check(&daemon, setup.conversation());
    assert_eq!(checked["status"], "ready", "{checked}");
    assert_eq!(checked["origin"], json!(setup.path("project")));
    assert!(!checked.to_string().contains("example.test"));

    let start = setup.start(&daemon, "desk-one-1", "key-a");
    let first = daemon.call("harness_start", start.clone());
    assert_eq!(first["taskId"], "desk-one-1", "{first}");
    assert_eq!(daemon.call("harness_start", start.clone()), first);
    daemon.finished("desk-one-1", 1);
    assert_eq!(daemon.call("harness_start", start.clone()), first);
    // The harness's copy was read, and the session is a new one.
    let forked = setup.logged("forked");
    assert_eq!(forked.len(), 1);
    assert_eq!(forked[0]["history"], json!([WORD]));
    let copy = PathBuf::from(forked[0]["forked"].as_str().unwrap());
    assert!(copy.starts_with(&setup.data) || copy.starts_with(setup.data.canonicalize().unwrap()));
    let session = forked[0]["session"].clone();
    let adopted = daemon.payloads("desk-one-1", "engine.claude.adopted");
    assert_eq!(
        adopted,
        [json!({ "sessionId": session, "externalId": SOURCE })]
    );
    assert_eq!(
        daemon.payloads("desk-one-1", "task.adopted")[0]["externalId"],
        SOURCE
    );
    // Another key for the same conversation: its session is named.
    let other = daemon.call("harness_start", setup.start(&daemon, "desk-two-2", "key-b"));
    assert_eq!(refusal(&other), "already_adopted");
    assert_eq!(other["nativeImportRefused"]["taskId"], "desk-one-1");
    let checked = setup.check(&daemon, setup.conversation());
    assert_eq!(
        (&checked["code"], &checked["taskId"]),
        (&json!("already_adopted"), &json!("desk-one-1"))
    );
    daemon.end();

    let daemon = Daemon::start(&setup);
    assert_eq!(daemon.call("harness_start", start), first);
    let other = daemon.call("harness_start", setup.start(&daemon, "desk-two-2", "key-b"));
    assert_eq!(refusal(&other), "already_adopted");
    assert_eq!(setup.prompts().len(), 1, "one message, one turn");
    // Reopened in another mode: in the same session, whose history is whole.
    let mut again = message("desk-one-1", "And now?");
    again["permissionMode"] = json!("full");
    daemon.call("harness_resume", again);
    daemon.finished("desk-one-1", 2);
    let resumed = setup.logged("resumed");
    assert_eq!(resumed.len(), 1);
    assert_eq!(resumed[0]["resumed"], session);
    assert_eq!(resumed[0]["history"].as_array().unwrap()[0], WORD);
    assert_eq!(resumed[0]["history"].as_array().unwrap().len(), 2);
    assert_eq!(setup.logged("forked").len(), 1);
    let last = daemon.payloads("desk-one-1", "engine.claude.resume");
    assert_eq!(last[0]["sessionId"], session);
    assert_eq!(setup.revision(), before, "the original was only read");

    // Only its own engine and account can read it.
    let mut switched = message("desk-one-1", "Elsewhere");
    switched["account"] = json!("default");
    let error = daemon.ask("harness_send", switched).unwrap_err();
    assert!(error.contains("in an imported conversation"), "{error}");

    // Deleted, it leaves the original alone, and free.
    assert_eq!(setup.sessions().len(), 1);
    daemon.call("harness_close", json!({ "taskId": "desk-one-1" }));
    daemon.until("desk-one-1", "closed");
    daemon.call("harness_delete", json!({ "taskId": "desk-one-1" }));
    assert!(setup.sessions().is_empty() && !exists(&copy));
    assert_eq!(setup.revision(), before);
    assert_eq!(
        setup.check(&daemon, setup.conversation())["status"],
        "ready"
    );
}

#[test]
fn each_refusal_has_its_reason_starts_nothing_and_frees_the_key() {
    let Some(setup) = Setup::new() else { return };
    let daemon = Daemon::start(&setup);
    let start = setup.start(&daemon, "desk-one-1", "key");
    let code = |start: Value| refusal(&daemon.call("harness_start", start)).to_owned();
    let with = |field: &str, value: Value| {
        let mut other = start.clone();
        other["nativeImport"][field] = value;
        other
    };
    assert_eq!(
        code(with("revision", json!("0".repeat(64)))),
        "source_changed"
    );
    let gone = "00000000-c62b-4f07-9d59-c199316e9574";
    assert_eq!(code(with("externalId", json!(gone))), "not_found");
    assert_eq!(code(with("provider", json!("codex"))), "engine_unsupported");
    // Checked with one account, sent with another.
    let binding = with("accountBinding", json!("1".repeat(64)));
    assert_eq!(code(binding), "other_account");
    let unchecked = daemon.ask("harness_start", with("accountBinding", Value::Null));
    assert!(unchecked
        .unwrap_err()
        .contains("harness_native_import_check"));
    let mut elsewhere = start.clone();
    elsewhere["repo"] = json!(setup.path("elsewhere"));
    assert_eq!(code(elsewhere), "other_project");

    setup.sign_in("person-2");
    assert_eq!(code(start.clone()), "other_account");
    setup.sign_in("person-1");
    // A message added in the CLI since the import.
    let original = std::fs::read(setup.source()).unwrap();
    setup.converse(&[
        setup.owner("person-1"),
        setup.said("project", WORD),
        setup.said("project", "More."),
    ]);
    assert_eq!(code(start.clone()), "source_changed");
    setup.converse(&[setup.said("project", WORD)]);
    let checked = setup.check(&daemon, setup.conversation());
    assert_eq!(checked["code"], "account_unverified", "{checked}");
    std::fs::write(setup.source(), original).unwrap();

    let sessions = daemon.call("harness_sessions", Value::Null);
    assert_eq!(sessions, json!([]), "nothing was started");
    let known = daemon.call(
        "harness_start_admission",
        json!({ "idempotencyKey": "key" }),
    );
    assert_eq!(known["admitted"], false);
    assert!(setup.prompts().is_empty() && setup.logged("forked").is_empty());
    // The very same request, once nothing opposes it any more.
    assert_eq!(daemon.call("harness_start", start)["taskId"], "desk-one-1");
    daemon.finished("desk-one-1", 1);
}

#[test]
fn a_host_that_dies_before_the_message_left_gives_the_conversation_to_the_next_start() {
    let Some(setup) = Setup::new() else { return };
    let before = setup.revision();
    let mut daemon = Daemon::start(&setup);
    let start = setup.start(&daemon, "desk-one-1", "key-a");
    // Its engine loads the conversation, and the host dies before the first message.
    std::fs::write(setup.path("kill_daemon"), "").unwrap();
    let _ = daemon.ask("harness_start", start.clone());
    daemon.gone();
    drop(daemon);
    assert!(setup.prompts().is_empty());

    let daemon = Daemon::start(&setup);
    let known = daemon.call(
        "harness_start_admission",
        json!({ "idempotencyKey": "key-a" }),
    );
    assert_eq!(
        (&known["state"], &known["turnStarted"]),
        (&json!("interrupted"), &json!(false))
    );
    let error = daemon.ask("harness_start", start).unwrap_err();
    assert!(error.contains("stopped before its first turn"), "{error}");
    let second = daemon.call("harness_start", setup.start(&daemon, "desk-two-2", "key-b"));
    assert_eq!(second["taskId"], "desk-two-2", "{second}");
    daemon.finished("desk-two-2", 1);
    // The first one lost it: it says so, rather than start an empty conversation.
    let reopened = daemon.ask("harness_resume", message("desk-one-1", "Which word?"));
    let error = reopened.unwrap_err();
    assert!(error.contains("another session goes on"), "{error}");
    assert_eq!(setup.prompts().len(), 1);
    assert_eq!(setup.revision(), before);
}

#[test]
fn a_session_cut_before_its_first_message_reopens_in_the_conversation() {
    let Some(setup) = Setup::new() else { return };
    let mut daemon = Daemon::start(&setup);
    let start = setup.start(&daemon, "desk-one-1", "key-a");
    std::fs::write(setup.path("kill_daemon"), "").unwrap();
    let _ = daemon.ask("harness_start", start);
    daemon.gone();
    drop(daemon);
    let daemon = Daemon::start(&setup);
    daemon.call("harness_resume", message("desk-one-1", "Which word?"));
    daemon.finished("desk-one-1", 1);
    let forked = setup.logged("forked");
    assert_eq!(forked.last().unwrap()["history"], json!([WORD]));
    assert_eq!(setup.prompts().len(), 1);
    let other = daemon.call("harness_start", setup.start(&daemon, "desk-two-2", "key-b"));
    assert_eq!(refusal(&other), "already_adopted");
}

#[test]
fn a_conversation_that_does_not_load_is_said_and_never_summarized() {
    let Some(setup) = Setup::new() else { return };
    let before = setup.revision();
    std::fs::write(setup.path("resume_fail"), "").unwrap();
    let daemon = Daemon::start(&setup);
    daemon.call("harness_start", setup.start(&daemon, "desk-one-1", "key-a"));
    let failed = daemon.until("desk-one-1", "failed");
    let error = failed["error"].as_str().unwrap();
    assert!(error.contains("could not be resumed"), "{error}");
    assert!(
        setup.prompts().is_empty(),
        "no message without its conversation"
    );

    // Nothing was sent: the next start may have it.
    std::fs::remove_file(setup.path("resume_fail")).unwrap();
    daemon.call("harness_start", setup.start(&daemon, "desk-two-2", "key-b"));
    daemon.finished("desk-two-2", 1);
    daemon.end();

    // Its own session refused at a reopening: the session stays closed, and says why.
    std::fs::write(setup.path("resume_fail"), "").unwrap();
    let daemon = Daemon::start(&setup);
    daemon.call("harness_resume", message("desk-two-2", "And now?"));
    let closed = daemon.until("desk-two-2", "closed");
    let error = closed["error"].as_str().unwrap();
    assert!(error.contains("no summary takes"), "{error}");
    assert_eq!(setup.prompts().len(), 1);
    std::fs::remove_file(setup.path("resume_fail")).unwrap();
    // Refused, the message is the client's to send again: nothing of it went anywhere.
    daemon.call("harness_resume", message("desk-two-2", "Still there?"));
    daemon.finished("desk-two-2", 2);
    let prompts = setup.prompts();
    assert_eq!(prompts.len(), 2, "{prompts:?}");
    assert!(prompts[1].ends_with("Still there?"), "{prompts:?}");
    let launches = setup.logged("argv");
    let recap = |launch: &Value| launch.to_string().contains(RECAP);
    assert!(!launches.iter().any(recap));
    assert_eq!(setup.revision(), before);
}

#[test]
fn a_prepared_session_gives_way_and_a_turn_taken_back_leaves_the_conversation() {
    let Some(setup) = Setup::new() else { return };
    let daemon = Daemon::start(&setup);
    let start = setup.start(&daemon, "desk-one-1", "key-a");
    // The window prepares a session as it opens: an empty one, which cannot serve.
    daemon.call(
        "harness_prepare",
        json!({ "taskId": "desk-one-1", "repo": setup.path("project"), "engine": "claude",
            "account": "cli", "placement": "folder", "permissionMode": "auto" }),
    );
    // Not shown until its first message: its engine is ready once the journal says so.
    let deadline = Instant::now() + WAIT;
    while daemon.payloads("desk-one-1", "session.prepared").is_empty() {
        assert!(Instant::now() < deadline, "never prepared");
        std::thread::sleep(Duration::from_millis(50));
    }
    daemon.call("harness_start", start);
    daemon.finished("desk-one-1", 1);
    assert_eq!(setup.logged("forked")[0]["history"], json!([WORD]));

    // Without that turn, its session no longer holds: another starts from the conversation as
    // it was imported, never from a summary alone.
    daemon.call("harness_undo_turn", json!({ "taskId": "desk-one-1" }));
    daemon.call("harness_send", message("desk-one-1", "Another way"));
    daemon.finished("desk-one-1", 2);
    let forked = setup.logged("forked");
    assert_eq!(forked.len(), 2);
    assert_eq!(forked[1]["history"], json!([WORD]));
    assert_ne!(forked[0]["session"], forked[1]["session"]);
}

/// The scripted Codex and one conversation of its CLI, held in the project.
struct Codex(Setup);

impl Codex {
    fn new() -> Option<Self> {
        let codex = Self(Setup::new()?);
        codex.sign_in("workspace/person");
        std::fs::create_dir_all(codex.source().parent().unwrap()).unwrap();
        let said = |role: &str, text: &str| json!({ "type": "response_item", "payload": Self::item(role, text) });
        let rows = [
            json!({ "type": "session_meta", "payload": { "id": SOURCE,
                "cwd": codex.0.path("project"), "creator_account_id": "workspace",
                "creator_user_id": "person" } }),
            said("developer", "rules of the CLI"),
            said("user", WORD),
        ];
        let text: String = rows.iter().map(|row| format!("{row}\n")).collect();
        std::fs::write(codex.source(), text).unwrap();
        Some(codex)
    }

    fn item(role: &str, text: &str) -> Value {
        json!({ "type": "message", "role": role,
            "content": [{ "type": "input_text", "text": text }] })
    }

    fn sign_in(&self, owner: &str) {
        std::fs::write(self.0.path("codex-owner"), owner).unwrap();
    }

    fn source(&self) -> PathBuf {
        let day = self.0.home().join(".codex/sessions/2026/12/28");
        day.join(format!("rollout-2026-12-28T00-00-00-{SOURCE}.jsonl"))
    }

    fn check(&self, daemon: &Daemon) -> Value {
        let revision = format!(
            "{:x}",
            Sha256::digest(std::fs::read(self.source()).unwrap())
        );
        let asked = json!({ "repo": self.0.path("project"), "engine": "codex", "account": "default",
            "nativeImport": { "provider": "codex", "externalId": SOURCE, "revision": revision } });
        let checked = daemon.call("harness_native_import_check", asked.clone());
        json!({ "answer": checked, "asked": asked })
    }

    fn start(&self, daemon: &Daemon, task: &str, key: &str) -> Value {
        let checked = self.check(daemon);
        let mut conversation = checked["asked"]["nativeImport"].clone();
        let binding = checked["answer"]["accountBinding"].as_str();
        conversation["accountBinding"] = json!(binding.unwrap_or(&"0".repeat(64)));
        json!({ "taskId": task, "repo": self.0.path("project"), "engine": "codex",
            "account": "default", "placement": "folder", "permissionMode": "full",
            "consigne": "Which word?", "attachments": [], "idempotencyKey": key,
            "nativeImport": conversation })
    }

    fn message(task: &str, text: &str) -> Value {
        let mut message = message(task, text);
        message["engine"] = json!("codex");
        message["account"] = json!("default");
        message
    }

    /// What the scripted Codex was asked with `method`, over all its processes.
    fn asked(&self, method: &str) -> Vec<Value> {
        let log = std::fs::read_to_string(self.0.path("codex.log")).unwrap_or_default();
        let frames = log
            .lines()
            .filter_map(|l| serde_json::from_str::<Value>(l).ok());
        let asked = frames.filter(|frame| frame["received"]["method"] == method);
        asked
            .map(|frame| frame["received"]["params"].clone())
            .collect()
    }

    /// The messages it was given, title requests aside: they inject nothing.
    fn said(&self) -> Vec<String> {
        let turns = self.asked("turn/start").into_iter();
        let said = turns.map(|turn| turn["input"][0]["text"].as_str().unwrap().to_owned());
        said.filter(|text| {
            ["Which word?", "And now?", "Still there?"]
                .iter()
                .any(|t| text.ends_with(t))
        })
        .collect()
    }
}

#[test]
fn a_codex_conversation_goes_on_once_and_each_new_thread_starts_from_it() {
    let Some(codex) = Codex::new() else { return };
    let original = std::fs::read(codex.source()).unwrap();
    let daemon = Daemon::start(&codex.0);
    let providers = &daemon.call("harness_status", Value::Null)["nativeImportProviders"];
    assert_eq!(
        providers[1],
        json!({ "provider": "codex", "resumable": true })
    );
    let checked = codex.check(&daemon)["answer"].clone();
    assert_eq!(checked["status"], "ready", "{checked}");

    let start = codex.start(&daemon, "desk-one-1", "key-a");
    let first = daemon.call("harness_start", start.clone());
    assert_eq!(first["taskId"], "desk-one-1", "{first}");
    daemon.finished("desk-one-1", 1);
    assert_eq!(daemon.call("harness_start", start), first);
    let given = codex.asked("thread/inject_items");
    assert_eq!(given.len(), 1, "one message, one thread");
    let items = given[0]["items"].as_array().unwrap();
    assert_eq!(items[0], Codex::item("user", WORD));
    // Then what the harness says of the task, its mode among it: no turn of its own yet.
    let notes = items[1].to_string();
    assert!(
        items.len() == 2 && notes.contains("Full access"),
        "{items:?}"
    );
    assert!(!notes.contains(RECAP), "{notes}");
    assert_eq!(codex.said().len(), 1);
    assert_eq!(
        daemon.payloads("desk-one-1", "engine.codex.adopted")[0],
        json!({ "sessionId": "T1", "externalId": SOURCE })
    );
    // One session at a time, whatever the key.
    let other = daemon.call("harness_start", codex.start(&daemon, "desk-two-2", "key-b"));
    assert_eq!(refusal(&other), "already_adopted");
    assert_eq!(other["nativeImportRefused"]["taskId"], "desk-one-1");
    daemon.end();

    // Another process, where Codex has nothing left of the thread: the conversation, word for
    // word, then what the task did since.
    let daemon = Daemon::start(&codex.0);
    daemon.call("harness_resume", Codex::message("desk-one-1", "And now?"));
    daemon.finished("desk-one-1", 2);
    let given = codex.asked("thread/inject_items");
    assert_eq!(given.len(), 2);
    let items = given[1]["items"].as_array().unwrap();
    assert_eq!(items.len(), 2, "{items:?}");
    assert_eq!(items[0], Codex::item("user", WORD));
    let recap = items[1]["content"][0]["text"].as_str().unwrap();
    assert!(
        recap.contains(RECAP) && recap.contains("Which word?"),
        "{recap}"
    );
    for start in codex.asked("thread/start") {
        assert!(!start["developerInstructions"].to_string().contains(RECAP));
    }
    // Other context limits take another thread, which starts from it too.
    let mut wider = Codex::message("desk-one-1", "Still there?");
    wider["model"] = json!("gpt-test");
    wider["modelContext"] = json!({ "window": 872_000 });
    daemon.call("harness_send", wider);
    daemon.finished("desk-one-1", 3);
    assert_eq!(
        daemon
            .payloads("desk-one-1", "engine.codex.context_changed")
            .len(),
        1
    );
    let given = codex.asked("thread/inject_items");
    let items = given.last().unwrap()["items"].as_array().unwrap();
    assert_eq!(items[0], Codex::item("user", WORD));
    assert!(items[1].to_string().contains("And now?"), "{items:?}");
    let last = codex.asked("thread/start").pop().unwrap();
    assert_eq!(last["config"]["model_context_window"], 872_000);
    assert_eq!(codex.said().len(), 3);
    assert_eq!(std::fs::read(codex.source()).unwrap(), original);

    // Another engine or account cannot read it.
    let error = daemon
        .ask("harness_send", message("desk-one-1", "Elsewhere"))
        .unwrap_err();
    assert!(error.contains("in an imported conversation"), "{error}");

    let copies = codex.0.data.join("native-imports/desk-one-1");
    assert!(copies.exists());
    daemon.call("harness_close", json!({ "taskId": "desk-one-1" }));
    daemon.until("desk-one-1", "closed");
    daemon.call("harness_delete", json!({ "taskId": "desk-one-1" }));
    assert!(!copies.exists());
    assert_eq!(std::fs::read(codex.source()).unwrap(), original);
    assert_eq!(codex.check(&daemon)["answer"]["status"], "ready");
}

#[test]
fn a_codex_conversation_of_another_account_or_that_does_not_load_sends_nothing() {
    let Some(codex) = Codex::new() else { return };
    let daemon = Daemon::start(&codex.0);
    let start = codex.start(&daemon, "desk-one-1", "key-a");
    for (owner, code) in [
        ("another/person", "other_account"),
        ("workspace/another", "other_account"),
        // As the oldest version the harness runs, with no borrowed token to say who it is.
        ("workspace", "account_unverified"),
        ("", "account_unverified"),
    ] {
        codex.sign_in(owner);
        assert_eq!(codex.check(&daemon)["answer"]["code"], code, "{owner:?}");
        assert_eq!(refusal(&daemon.call("harness_start", start.clone())), code);
    }
    codex.sign_in("workspace/person");
    assert!(codex.asked("thread/inject_items").is_empty());

    std::fs::write(codex.0.path("resume_fail"), "").unwrap();
    daemon.call("harness_start", start);
    let failed = daemon.until("desk-one-1", "failed");
    let error = failed["error"].as_str().unwrap();
    assert!(error.contains("no summary takes"), "{error}");
    assert!(codex.said().is_empty());
    // Nothing was sent: the next start may have it, and keeps it through a refused reopening.
    std::fs::remove_file(codex.0.path("resume_fail")).unwrap();
    daemon.call("harness_start", codex.start(&daemon, "desk-two-2", "key-b"));
    daemon.finished("desk-two-2", 1);
    daemon.end();
    codex.sign_in("workspace/another");
    let daemon = Daemon::start(&codex.0);
    daemon.call("harness_resume", Codex::message("desk-two-2", "And now?"));
    let closed = daemon.until("desk-two-2", "closed");
    let error = closed["error"].as_str().unwrap();
    assert!(error.contains("another ChatGPT account"), "{error}");
    assert_eq!(codex.said().len(), 1);
    codex.sign_in("workspace/person");
    daemon.call(
        "harness_resume",
        Codex::message("desk-two-2", "Still there?"),
    );
    daemon.finished("desk-two-2", 2);
    assert_eq!(codex.said().len(), 2);
}
