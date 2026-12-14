//! The built harness package, installed as Codescape installs it, runs a full turn: Claude
//! through the packaged SDK bridge and Codex, each with a `run_code` call, against scripted
//! agents (`fake_claude.py`, `daemon_codex.py`), so no model runs. The packaged
//! `orcharness-bash` (macOS and Linux) answers its identity flags and `harness_status` over
//! `--stdio`, then exits when its stdin closes: no turn, no engine.
//!
//!   ORCHARNESS_KERNEL_PACKAGE=<archive .tar.gz | package folder> \
//!     cargo test -p orcharness-kernel-host --test package_smoke
//!
//! Without `ORCHARNESS_KERNEL_PACKAGE` it is skipped (`ORCHARNESS_KERNEL_CONTRACT_REQUIRED=1` forbids that):
//! the unit and engine tests cover the checkout, this one covers what is shipped. 0.2.0 passed
//! every test and hung every Claude turn, because none of them ran the packaged bridge behind
//! the packaged daemon (see `docs/agents/release.md`).
#![cfg(unix)]
#[path = "../../cli/tests/support/executable.rs"]
mod executable_fixture;

use orcharness_kernel_host::daemon::local::{self, Connection};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, Receiver};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const PACKAGE_ENV: &str = "ORCHARNESS_KERNEL_PACKAGE";
const FAKE_CLAUDE: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../engine-claude/tests/fake_claude.py"
);
const FAKE_CODEX: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/tests/fixtures/daemon_codex.py"
);
const BRIDGE: &str = "bin/orcharness-kernel-claude-sdk";
const BASH: &str = "bin/orcharness-bash";
/// The whole cycle of one test, from the daemon's start to its exit and that of every process
/// it started: a turn that hangs (0.2.0) fails here instead of waiting for the engine's own
/// 15-minute limit, and no step (RPC, turn, shutdown, exit) waits beyond it.
const CYCLE: Duration = Duration::from_secs(180);
/// After the cycle, or a failure: the wait for the killed process tree to be gone.
const KILL_WAIT: Duration = Duration::from_secs(10);

/// The package under test, or why the test is skipped.
fn package() -> Option<PathBuf> {
    let package = std::env::var_os(PACKAGE_ENV).map(PathBuf::from);
    if package.is_none() {
        orcharness_kernel_sandbox::testing::skip(format_args!(
            "{PACKAGE_ENV} missing: bun scripts-package.ts --archive, then {PACKAGE_ENV}=<archive>"
        ));
    }
    package
}

/// The package, its interpreter for the scripted agents, or why the test is skipped.
fn ready() -> Option<(PathBuf, PathBuf)> {
    let package = package()?;
    orcharness_kernel_sandbox::testing::backend_or_skip()?;
    let Some(python) = orcharness_kernel_python::find_python() else {
        orcharness_kernel_sandbox::testing::skip(
            "the scripted agents are Python 3 scripts, not found here",
        );
        return None;
    };
    Some((package, python))
}

/// The package unpacked (or copied) into `dir`, every file checked against `harness.json` as
/// the installer checks it. Returns the folder and its manifest.
fn install(package: &Path, dir: &Path) -> (PathBuf, Value) {
    let root = dir.join("package");
    std::fs::create_dir_all(&root).unwrap();
    if package.is_dir() {
        // The manifest, then every file it lists: what the archive holds, no more.
        let listed: Value =
            serde_json::from_slice(&std::fs::read(package.join("harness.json")).unwrap()).unwrap();
        let listed = listed["files"].as_object().expect("harness.json: files");
        for path in std::iter::once("harness.json").chain(listed.keys().map(String::as_str)) {
            let to = root.join(path);
            std::fs::create_dir_all(to.parent().unwrap()).unwrap();
            std::fs::copy(package.join(path), &to)
                .unwrap_or_else(|e| panic!("{} : {e}", package.join(path).display()));
        }
    } else {
        let archive =
            std::fs::File::open(package).unwrap_or_else(|e| panic!("{} : {e}", package.display()));
        tar::Archive::new(flate2::read::GzDecoder::new(archive))
            .unpack(&root)
            .unwrap_or_else(|e| panic!("{} : {e}", package.display()));
    }
    let manifest: Value =
        serde_json::from_slice(&std::fs::read(root.join("harness.json")).unwrap()).unwrap();
    let files = manifest["files"].as_object().expect("harness.json: files");
    assert!(
        files.contains_key("bin/orcharness-kerneld") && files.contains_key(BRIDGE),
        "{manifest}"
    );
    // The licence, the notice and the text of the one bundled file under another licence
    // travel with every copy; each is read and hashed with the others below.
    for notice in ["LICENSE", "NOTICE", "LICENSE.models-dev"] {
        assert!(files.contains_key(notice), "{notice} : {manifest}");
    }
    for (path, entry) in files {
        let file = root.join(path);
        let bytes = std::fs::read(&file).unwrap_or_else(|e| panic!("{path} : {e}"));
        let digest = format!("{:x}", Sha256::digest(&bytes));
        assert_eq!(entry["sha256"].as_str(), Some(digest.as_str()), "{path}");
        if entry["executable"] == true {
            let mode = std::fs::metadata(&file).unwrap().permissions().mode();
            assert_ne!(mode & 0o100, 0, "{path} is not executable ({mode:o})");
        }
    }
    (root, manifest)
}

/// Data of a daemon under test: no Python environment download, and the engine unconfined
/// because the scripted agents live in this checkout, which the engine profile denies (as in
/// `orcharness-kerneld.rs`). The kernel stays in the machine's sandbox.
fn offline_data(dir: &Path) -> PathBuf {
    use orcharness_kernel_core::flags::{write_file, Flag};
    let data = dir.join("data");
    std::fs::create_dir_all(&data).unwrap();
    write_file(&data, Flag::PythonEnv, Some(false)).unwrap();
    write_file(&data, Flag::EngineSandbox, Some(false)).unwrap();
    data
}

/// `claude` for the daemon: the scripted CLI, signed in, with its settings in the script since
/// the engine's environment is cleared. Each start records its parent's command line, which
/// tells the SDK bridge that started it.
fn claude(dir: &Path, python: &Path) -> PathBuf {
    let script = dir.join("claude");
    let version = orcharness_kernel_engine_claude::CLAUDE_VERSION;
    executable_fixture::write(
        &script,
        format!(
            "#!/bin/sh\n\
             ps -o args= -p \"$PPID\" >> '{parents}'\n\
             if [ \"$1\" = --version ]; then echo '{version} (Claude Code)'; exit 0; fi\n\
             FAKE_LOG='{log}' FAKE_SIGNED_IN=1 FAKE_TURN=tool FAKE_CLAUDE_VERSION='{version}' \
             exec '{python}' '{FAKE_CLAUDE}' \"$@\"\n",
            parents = dir.join("claude-parents").display(),
            log = dir.join("claude.log").display(),
            python = python.display(),
        ),
        0o700,
    );
    script
}

/// `codex` for the daemon: the scripted app-server, its turn a `run_code` that writes a file.
fn codex(dir: &Path, python: &Path) -> PathBuf {
    let script = dir.join("codex");
    executable_fixture::write(
        &script,
        format!(
            "#!/bin/sh\nexec '{}' '{FAKE_CODEX}' FAKE_VERSION={} FAKE_TURN=tool 'FAKE_LOG={}' \"$@\"\n",
            python.display(),
            orcharness_kernel_engine_codex::CODEX_VERSION,
            dir.join("codex.log").display()
        ),
        0o700,
    );
    script
}

/// One end for every step of a test; each step waits only for what is left.
struct Deadline {
    at: Instant,
    limit: Duration,
}

impl Deadline {
    fn new(limit: Duration) -> Self {
        Self {
            at: Instant::now() + limit,
            limit,
        }
    }

    /// The time left, or a failure naming the step that ran out of it.
    #[track_caller]
    fn left(&self, step: impl FnOnce() -> String) -> Duration {
        let left = self.at.saturating_duration_since(Instant::now());
        if left.is_zero() {
            panic!(
                "cycle deadline of {} s passed: {}",
                self.limit.as_secs(),
                step()
            );
        }
        left
    }
}

/// A process as `ps` sees it; its start time tells it from a later process with its pid.
type Seen = Arc<Mutex<HashMap<u32, String>>>;

/// `pid -> (ppid, pgid, start time)` of every live, non-zombie process of the machine.
fn processes() -> HashMap<u32, (u32, u32, String)> {
    let out = Command::new("ps")
        .args(["-A", "-o", "pid=,ppid=,pgid=,stat=,lstart="])
        .output()
        .expect("ps");
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter_map(|line| {
            let mut fields = line.split_whitespace();
            let pid = fields.next()?.parse().ok()?;
            let ppid = fields.next()?.parse().ok()?;
            let pgid = fields.next()?.parse().ok()?;
            let stat = fields.next()?;
            let start = fields.collect::<Vec<_>>().join(" ");
            (!stat.starts_with('Z')).then_some((pid, (ppid, pgid, start)))
        })
        .collect()
}

/// Adds to `seen` the daemon's group and every descendant of a process already seen: a child
/// the daemon or the bridge starts in a group or session of its own is still followed, and one
/// left to `launchd` once its parent dies stays known.
fn sample(root: u32, seen: &Seen) {
    let all = processes();
    let mut seen = seen.lock().unwrap();
    seen.entry(root).or_insert_with(|| {
        all.get(&root)
            .map(|(_, _, start)| start.clone())
            .unwrap_or_default()
    });
    loop {
        let before = seen.len();
        for (pid, (ppid, pgid, start)) in &all {
            if *pgid == root || seen.contains_key(ppid) {
                seen.entry(*pid).or_insert_with(|| start.clone());
            }
        }
        if seen.len() == before {
            break;
        }
    }
}

/// The processes of `seen` still alive: same pid and same start time.
fn alive(seen: &Seen) -> Vec<u32> {
    let all = processes();
    seen.lock()
        .unwrap()
        .iter()
        .filter(|(pid, start)| all.get(pid).is_some_and(|(_, _, now)| now == *start))
        .map(|(pid, _)| *pid)
        .collect()
}

/// The packaged daemon, started as Codescape starts it (`<program> --orcharness-kerneld --data`),
/// in a process group of its own. A sampler follows every process it starts; on every way out,
/// [`Drop`] freezes then kills that whole tree and waits for it to be gone.
struct Daemon {
    child: Child,
    data: PathBuf,
    seen: Seen,
    sampling: Arc<AtomicBool>,
}

impl Daemon {
    fn spawn(
        root: &Path,
        manifest: &Value,
        data: &Path,
        agents: &[(&str, &Path)],
        seen: &Seen,
        deadline: &Deadline,
    ) -> Self {
        let program = root.join(
            manifest["launch"]["program"]
                .as_str()
                .expect("launch.program"),
        );
        let log = std::fs::File::create(data.join(local::LOG)).unwrap();
        let mut command = Command::new(&program);
        command
            .arg(local::ARG)
            .arg("--data")
            .arg(data)
            .stdin(Stdio::null())
            .stdout(log.try_clone().unwrap())
            .stderr(log)
            .process_group(0)
            // Out of the test's group: it ends with the test process even when that is killed.
            .env(local::WATCH_PID_ENV, std::process::id().to_string())
            // Only the bridge beside the packaged daemon may answer, never the checkout's.
            .env_remove("ORCHARNESS_KERNEL_CLAUDE_SDK");
        for (key, value) in agents {
            command.env(key, value);
        }
        let child = command
            .spawn()
            .unwrap_or_else(|e| panic!("{} : {e}", program.display()));
        let sampling = Arc::new(AtomicBool::new(true));
        let pid = child.id();
        std::thread::spawn({
            let (seen, sampling) = (Arc::clone(seen), Arc::clone(&sampling));
            move || {
                while sampling.load(Ordering::Relaxed) {
                    sample(pid, &seen);
                    std::thread::sleep(Duration::from_millis(100));
                }
            }
        });
        let daemon = Self {
            child,
            data: data.to_path_buf(),
            seen: Arc::clone(seen),
            sampling,
        };
        while std::os::unix::net::UnixStream::connect(local::socket(data)).is_err() {
            deadline.left(|| {
                format!(
                    "orcharness-kerneld did not open its socket\n{}",
                    daemon.log()
                )
            });
            std::thread::sleep(Duration::from_millis(50));
        }
        daemon
    }

    fn log(&self) -> String {
        std::fs::read_to_string(self.data.join(local::LOG)).unwrap_or_default()
    }

    fn window(&self) -> (Connection, Receiver<Value>) {
        let (sender, updates) = channel();
        let stream = std::os::unix::net::UnixStream::connect(local::socket(&self.data)).unwrap();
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

    /// `server_shutdown`, then the daemon's clean exit and that of every process it started,
    /// all within the cycle.
    fn shut_down(mut self, window: &Connection, deadline: &Deadline) {
        call(&self, window, deadline, "server_shutdown", Value::Null);
        loop {
            if let Some(status) = self.child.try_wait().unwrap() {
                assert!(status.success(), "{status}\n{}", self.log());
                break;
            }
            deadline.left(|| format!("orcharness-kerneld does not exit\n{}", self.log()));
            std::thread::sleep(Duration::from_millis(50));
        }
        self.sampling.store(false, Ordering::Relaxed);
        sample(self.child.id(), &self.seen);
        loop {
            let left = alive(&self.seen);
            if left.is_empty() {
                break;
            }
            deadline.left(|| format!("processes outlive orcharness-kerneld: {left:?}"));
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}

impl Drop for Daemon {
    /// Freezes the tree first, so that nothing it starts meanwhile escapes, then kills it and
    /// waits for it; never panics, the caller checks [`alive`] where it matters.
    fn drop(&mut self) {
        self.sampling.store(false, Ordering::Relaxed);
        let root = self.child.id();
        for _ in 0..3 {
            sample(root, &self.seen);
            for pid in alive(&self.seen) {
                unsafe { libc::kill(pid as libc::pid_t, libc::SIGSTOP) };
            }
        }
        for pid in alive(&self.seen) {
            unsafe { libc::kill(pid as libc::pid_t, libc::SIGKILL) };
        }
        unsafe { libc::killpg(root as libc::pid_t, libc::SIGKILL) };
        let _ = self.child.kill();
        let _ = self.child.wait();
        let until = Instant::now() + KILL_WAIT;
        while !alive(&self.seen).is_empty() && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}

/// An RPC that waits only for what is left of the cycle.
fn call(
    daemon: &Daemon,
    window: &Connection,
    deadline: &Deadline,
    method: &str,
    params: Value,
) -> Value {
    let limit = deadline.left(|| method.to_owned());
    window
        .client
        .call(method, params, limit)
        .unwrap_or_else(|e| {
            panic!(
                "{method} : {e}\n--- orcharness-kerneld.log ---\n{}",
                daemon.log()
            )
        })
}

fn work_folder(dir: &Path) -> PathBuf {
    let folder = dir.join("work");
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(folder.join("a.txt"), "a\n").unwrap();
    folder
}

/// Starts `engine`'s turn and waits for it to end idle; any error or failed state ends the test
/// with what the daemon and the agent said. Returns the transcript.
fn turn(
    daemon: &Daemon,
    window: &Connection,
    updates: &Receiver<Value>,
    deadline: &Deadline,
    engine: &str,
    folder: &Path,
    agent_log: &Path,
) -> Value {
    let task = format!("desk-package-smoke-{engine}");
    let explain = |what: &str| {
        format!(
            "{what}\n--- orcharness-kerneld.log ---\n{}\n--- {} ---\n{}",
            daemon.log(),
            agent_log.display(),
            std::fs::read_to_string(agent_log).unwrap_or_default()
        )
    };
    call(
        daemon,
        window,
        deadline,
        "harness_start",
        json!({
            "taskId": task,
            "repo": folder,
            "engine": engine,
            "placement": "folder",
            "permissionMode": "auto",
            "consigne": "Add.",
            "attachments": [],
        }),
    );
    let mut started = false;
    loop {
        for update in updates.try_iter() {
            assert!(
                update["type"] != "error" && update["state"] != "failed",
                "{}",
                explain(&update.to_string())
            );
            if update["type"] == "status" && update["taskId"] == task.as_str() {
                started |= update["state"] == "running";
                if started && update["state"] == "idle" {
                    let transcript = call(
                        daemon,
                        window,
                        deadline,
                        "harness_transcript",
                        json!({ "taskId": task }),
                    );
                    // An engine that stops ends the turn idle too, with this notice.
                    assert!(
                        !transcript.to_string().contains("\"turn.failed\""),
                        "{}",
                        explain(&format!("the {engine} turn failed: {transcript}"))
                    );
                    return transcript;
                }
            }
        }
        deadline.left(|| explain(&format!("the {engine} turn of the package did not end")));
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// One Claude session on the installed package, from the daemon's start to the exit of every
/// process it started, within `limit`. `prepare` may alter the installed copy (a broken bridge).
fn claude_cycle(
    package: &Path,
    python: &Path,
    limit: Duration,
    seen: &Seen,
    prepare: impl FnOnce(&Path),
) {
    let dir = tempfile::tempdir().unwrap();
    let (root, manifest) = install(package, dir.path());
    prepare(&root);
    let data = offline_data(dir.path());
    let claude = claude(dir.path(), python);
    let deadline = Deadline::new(limit);
    let daemon = Daemon::spawn(
        &root,
        &manifest,
        &data,
        &[("ORCHARNESS_KERNEL_CLAUDE", &claude)],
        seen,
        &deadline,
    );
    let (window, updates) = daemon.window();
    call(&daemon, &window, &deadline, "subscribe", Value::Null);
    // What Codescape's probe asks: the daemon started is the build the manifest names.
    assert_eq!(
        call(&daemon, &window, &deadline, "server_version", Value::Null),
        manifest["version"]
    );
    // And it speaks the RPC protocol the manifest announces: orcli refuses any other, and
    // a package or a daemon that announces none.
    let announced =
        call(&daemon, &window, &deadline, "harness_status", Value::Null)["rpcProtocol"].clone();
    assert!(
        announced.is_u64(),
        "harness_status: rpcProtocol {announced}"
    );
    assert!(
        manifest["rpcProtocol"].is_u64(),
        "harness.json: rpcProtocol {}",
        manifest["rpcProtocol"]
    );
    assert_eq!(announced, manifest["rpcProtocol"]);

    let folder = work_folder(dir.path());
    let log = dir.path().join("claude.log");
    let transcript = turn(
        &daemon, &window, &updates, &deadline, "claude", &folder, &log,
    );
    // The kernel ran the cell (`3 + 5`) and its output reached the model's answer.
    assert!(transcript.to_string().contains("total 8"), "{transcript}");
    let tool = std::fs::read_to_string(&log)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .find_map(|entry| entry.get("tool_answer").cloned())
        .expect("run_code never reached the kernel");
    assert_ne!(
        tool["response"]["mcp_response"]["result"]["isError"], true,
        "{tool}"
    );
    // The CLI ran under the packaged bridge, not the checkout's.
    let bridge = root.join(BRIDGE);
    let parents = std::fs::read_to_string(dir.path().join("claude-parents")).unwrap();
    assert!(
        parents
            .lines()
            .any(|line| line.starts_with(&*bridge.to_string_lossy())),
        "no launch by {}:\n{parents}",
        bridge.display()
    );
    daemon.shut_down(&window, &deadline);
}

#[test]
fn the_packaged_claude_bridge_runs_a_turn_with_run_code() {
    let Some((package, python)) = ready() else {
        return;
    };
    claude_cycle(&package, &python, CYCLE, &Seen::default(), |_| {});
}

/// The 0.2.0 shape: a bridge that never reads its input and never exits, with a child of its
/// own. The cycle fails within its limit, and no process of the tree outlives the test.
#[test]
fn a_bridge_that_hangs_fails_within_the_cycle_and_leaves_no_process() {
    let Some((package, python)) = ready() else {
        return;
    };
    let limit = Duration::from_secs(20);
    let seen = Seen::default();
    let pids = tempfile::tempdir().unwrap();
    let (bridge_pid, child_pid) = (pids.path().join("bridge"), pids.path().join("child"));
    let started = Instant::now();
    let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        claude_cycle(&package, &python, limit, &seen, |root| {
            let bridge = root.join(BRIDGE);
            std::fs::remove_file(&bridge).unwrap();
            executable_fixture::write(
                &bridge,
                format!(
                    "#!/bin/sh\necho $$ > '{}'\nsleep 600 &\necho $! > '{}'\nwait\n",
                    bridge_pid.display(),
                    child_pid.display()
                ),
                0o700,
            );
            // Its metadata names it, or the daemon would pass it over before it hangs.
            let metadata = root.join("bin/bridge.json");
            let mut described: Value =
                serde_json::from_str(&std::fs::read_to_string(&metadata).unwrap()).unwrap();
            described["sha256"] =
                format!("{:x}", Sha256::digest(std::fs::read(&bridge).unwrap())).into();
            std::fs::write(&metadata, described.to_string()).unwrap();
        })
    }));
    let elapsed = started.elapsed();
    let failure = outcome.expect_err("a hung bridge passed the smoke test");
    let message = failure
        .downcast_ref::<String>()
        .cloned()
        .or_else(|| failure.downcast_ref::<&str>().map(|s| s.to_string()))
        .unwrap_or_default();
    assert!(
        elapsed < limit + KILL_WAIT + Duration::from_secs(5),
        "{elapsed:?} : {message}"
    );
    // The hung bridge and its child were followed, and are gone.
    for file in [&bridge_pid, &child_pid] {
        let pid: u32 = std::fs::read_to_string(file)
            .unwrap_or_else(|e| panic!("{} : {e} ; {message}", file.display()))
            .trim()
            .parse()
            .unwrap();
        assert!(
            seen.lock().unwrap().contains_key(&pid),
            "{pid} never followed: {message}"
        );
    }
    assert_eq!(alive(&seen), Vec::<u32>::new(), "{message}");
}

#[test]
fn the_packaged_daemon_runs_a_codex_turn_with_run_code() {
    let Some((package, python)) = ready() else {
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    let (root, manifest) = install(&package, dir.path());
    let data = offline_data(dir.path());
    let codex = codex(dir.path(), &python);
    let deadline = Deadline::new(CYCLE);
    let seen = Seen::default();
    let daemon = Daemon::spawn(
        &root,
        &manifest,
        &data,
        &[("ORCHARNESS_KERNEL_CODEX", &codex)],
        &seen,
        &deadline,
    );
    let (window, updates) = daemon.window();
    call(&daemon, &window, &deadline, "subscribe", Value::Null);

    let folder = work_folder(dir.path());
    let log = dir.path().join("codex.log");
    turn(
        &daemon, &window, &updates, &deadline, "codex", &folder, &log,
    );
    assert_eq!(
        std::fs::read_to_string(folder.join("hello.txt")).unwrap(),
        "bonjour\n"
    );
    daemon.shut_down(&window, &deadline);
}

/// The packaged `orcharness-bash`, as a client that offers it starts it: its identity flags
/// answer without data, and `--data <new folder> --stdio` answers `harness_status` on its
/// standard streams, creates no socket and exits once its stdin closes. No turn, no engine.
#[test]
fn the_packaged_bash_harness_answers_on_its_standard_streams() {
    let Some(package) = package() else {
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    let (root, manifest) = install(&package, dir.path());
    let Some(entry) = manifest["files"].get(BASH) else {
        orcharness_kernel_sandbox::testing::skip(format_args!(
            "the package pins no {BASH} (Windows, or built before macOS shipped it)"
        ));
        return;
    };
    assert_eq!(entry["executable"], true, "{BASH}: {entry}");
    let bash = root.join(BASH);
    let answer = |flag: &str| {
        let reply = Command::new(&bash)
            .arg(flag)
            .stdin(Stdio::null())
            .output()
            .unwrap_or_else(|e| panic!("{} : {e}", bash.display()));
        assert!(
            reply.status.success(),
            "{BASH} {flag}: {}\n{}",
            reply.status,
            String::from_utf8_lossy(&reply.stderr)
        );
        String::from_utf8_lossy(&reply.stdout).trim().to_owned()
    };
    let version = answer("--version");
    assert!(version.starts_with("orcharness-bash "), "{version}");
    assert_eq!(answer("--harness-id"), "orcharness-bash");
    assert_eq!(
        answer("--rpc-protocol"),
        manifest["rpcProtocol"].to_string()
    );

    let data = dir.path().join("bash-data");
    let deadline = Deadline::new(Duration::from_secs(60));
    let log = std::fs::File::create(dir.path().join("orcharness-bash.log")).unwrap();
    let mut child = Command::new(&bash)
        .arg("--data")
        .arg(&data)
        .arg("--stdio")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(log)
        .spawn()
        .unwrap_or_else(|e| panic!("{} : {e}", bash.display()));
    // Killed on every way out; a no-op once it has exited.
    struct Kill<'a>(&'a mut Child);
    impl Drop for Kill<'_> {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
    let mut input = child.stdin.take().unwrap();
    let output = child.stdout.take().unwrap();
    let guard = Kill(&mut child);
    let explain = |what: String| {
        format!(
            "{what}\n--- orcharness-bash.log ---\n{}",
            std::fs::read_to_string(dir.path().join("orcharness-bash.log")).unwrap_or_default()
        )
    };
    let (sender, lines) = channel();
    std::thread::spawn(move || {
        for line in BufReader::new(output).lines().map_while(Result::ok) {
            if sender.send(line).is_err() {
                break;
            }
        }
    });

    writeln!(
        input,
        "{}",
        json!({"id": 1, "method": "harness_status", "params": null})
    )
    .unwrap();
    input.flush().unwrap();
    let status = loop {
        let left = deadline.left(|| explain("no harness_status answer".into()));
        let line = lines
            .recv_timeout(left)
            .unwrap_or_else(|e| panic!("{}", explain(format!("harness_status: {e}"))));
        let frame: Value = serde_json::from_str(&line)
            .unwrap_or_else(|_| panic!("{}", explain(format!("not a JSON line: {line}"))));
        // Events may come first; the answer carries the request's id.
        if frame.get("event").is_none() {
            assert_eq!(frame["id"], 1, "{}", explain(frame.to_string()));
            assert!(
                frame.get("error").is_none(),
                "{}",
                explain(frame.to_string())
            );
            break frame["result"].clone();
        }
    };
    assert_eq!(status["rpcProtocol"], manifest["rpcProtocol"], "{status}");
    assert_eq!(status["version"], version.as_str(), "{status}");
    assert!(!local::socket(&data).exists(), "--stdio created a socket");

    drop(input);
    loop {
        if let Some(exit) = guard.0.try_wait().unwrap() {
            assert!(exit.success(), "{}", explain(exit.to_string()));
            break;
        }
        deadline.left(|| explain("orcharness-bash did not exit when its stdin closed".into()));
        std::thread::sleep(Duration::from_millis(50));
    }
    // Its stdout closed with it: the reader saw the end.
    assert!(
        matches!(
            lines.recv_timeout(deadline.left(|| explain("stdout still open".into()))),
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected)
        ),
        "{}",
        explain("a line after harness_status, or stdout still open".into())
    );
}
