//! `orcharness-kernel-server` from the outside (DEV-ESC-86): the binary as `ssh` starts it, on a
//! HOME of its own, reached on its socket as `attach` reaches it, with the scripted ACP
//! agent of `orcharness-kernel-engine-acp` standing in for OpenCode (`ORCHARNESS_KERNEL_OPENCODE`), so no
//! model runs. On a kernel with Landlock it keeps the machine's sandbox: a canary in a
//! secret store of the home (`.ssh`) reads as missing, while the rest of the home stays
//! readable (owner decision of 09/12/2026, #179), and Plan makes the kernel read-only.
//! Without it, or with `ORCHARNESS_KERNEL_SANDBOX=host`, it falls back to the account's rights,
//! says why, and refuses Plan.
//!
//! Its build is the one compiled into it, wherever it is installed, and `attach` starts a
//! daemon that outlives the connection.
//!
//! Linux only, built with `--features server`. In Docker, as a user who is not root,
//! with `--security-opt seccomp=unconfined --security-opt systempaths=unconfined` for
//! Landlock, or without them for the fallback (`docs/agents/remote-hosts.md`).
#![cfg(target_os = "linux")]
#[path = "../../cli/tests/support/executable.rs"]
mod executable_fixture;

use orcharness_kernel_host::daemon::local::Connection;
use serde_json::{json, Value};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

const SERVER: &str = env!("CARGO_BIN_EXE_orcharness-kernel-server");
const FAKE: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../engine-acp/tests/fake_acp.py"
);
const WAIT: Duration = Duration::from_secs(60);

/// What the kernel tries: a canary in a secret store of the home, then a write in its folder, below
/// its root: the partial confinement creates nothing at the root itself (`docs/agents/linux.md`). Each line
/// it prints is joined at run time, so the cell's source in the transcript never
/// matches what the test looks for.
const CELL: &str = "\
try:
    open(CANARY).read()
    print('CANARY', 'READ')
except OSError as error:
    print('CANARY', type(error).__name__)
try:
    open('out/written.txt', 'w').write('x')
    print('WROTE', 'OK')
except OSError as error:
    print('WRITE', type(error).__name__)
";

/// `orcharness-kernel-server daemon` on its HOME, killed if the test ends early.
struct Server {
    child: Child,
    home: PathBuf,
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Server {
    fn log(&self) -> String {
        std::fs::read_to_string(self.home.join("server.log")).unwrap_or_default()
    }
}

fn until(what: &str, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + WAIT;
    while !done() {
        assert!(Instant::now() < deadline, "{what}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// A HOME with orcharness's data: no Python environment to download, and the engine
/// sandbox as `engine_sandbox` says.
fn home(dir: &Path, name: &str, engine_sandbox: bool) -> PathBuf {
    use orcharness_kernel_core::flags::{write_file, Flag};
    let home = dir.join(name);
    let data = home.join(".orcharness").join("data");
    std::fs::create_dir_all(&data).unwrap();
    write_file(&data, Flag::PythonEnv, Some(false)).unwrap();
    write_file(&data, Flag::EngineSandbox, Some(engine_sandbox)).unwrap();
    std::fs::create_dir_all(home.join(".ssh")).unwrap();
    std::fs::write(canary(&home), "secret\n").unwrap();
    home
}

/// The canary: in `.ssh`, a secret store the kernel never reads, whatever it may read of
/// the rest of the home (#179, #217).
fn canary(home: &Path) -> PathBuf {
    home.join(".ssh").join("canary.txt")
}

/// The scripted agent as OpenCode, running `CELL` once per turn.
fn agent(dir: &Path, python: &Path, canary: &Path) -> PathBuf {
    let code = dir.join("cell.py");
    std::fs::write(
        &code,
        format!("CANARY = {:?}\n{CELL}", canary.display().to_string()),
    )
    .unwrap();
    let script = dir.join("opencode");
    executable_fixture::write(
        &script,
        format!(
            "#!/bin/sh\nexec '{}' '{FAKE}' FAKE_NAME=OpenCode FAKE_VERSION={} FAKE_TURN=code '{}' \"$@\"\n",
            python.display(),
            orcharness_kernel_engine_acp::opencode::OPENCODE_VERSION,
            format_args!("FAKE_CODE={}", code.display()),
        ),
        0o755,
    );
    script
}

fn spawn(home: &Path, agent: &Path, sandbox: Option<&str>) -> Server {
    spawn_with(home, agent, sandbox, &[])
}

fn spawn_with(home: &Path, agent: &Path, sandbox: Option<&str>, env: &[(&str, &str)]) -> Server {
    let log = std::fs::File::create(home.join("server.log")).unwrap();
    let mut command = Command::new(SERVER);
    command
        .arg("daemon")
        .env("HOME", home)
        .env("ORCHARNESS_KERNEL_OPENCODE", agent)
        .env_remove("ORCHARNESS_KERNEL_SANDBOX")
        .envs(env.iter().copied())
        .stdin(Stdio::null())
        .stdout(log.try_clone().unwrap())
        .stderr(log);
    if let Some(sandbox) = sandbox {
        command.env("ORCHARNESS_KERNEL_SANDBOX", sandbox);
    }
    let server = Server {
        child: command.spawn().unwrap(),
        home: home.to_path_buf(),
    };
    let socket = home.join(".orcharness").join("server.sock");
    until("orcharness-kernel-server did not open its socket", || {
        UnixStream::connect(&socket).is_ok()
    });
    server
}

#[test]
fn remote_acp_login_inherits_only_the_services_allowed_variables_in_the_terminal() {
    let dir = tempfile::tempdir().unwrap();
    let home = home(dir.path(), "home", false);
    let agent = dir.path().join("opencode");
    executable_fixture::write(
        &agent,
        "#!/bin/sh\nprintf '%s\\n' \"$*\" \"$HTTPS_PROXY\" \"$CURL_CA_BUNDLE\" \"$NODE_OPTIONS\" \"$TERM\"\n",
        0o755,
    );
    for (node_options, passed) in [
        ("--use-system-ca", "--use-system-ca"),
        ("--use-system-ca --require /synthetic-preload", ""),
    ] {
        let proxy = "https://proxy.invalid:443";
        let ca = "/fake/ca bundle";
        let server = spawn_with(
            &home,
            &agent,
            Some("host"),
            &[
                ("HTTPS_PROXY", proxy),
                ("CURL_CA_BUNDLE", ca),
                ("NODE_OPTIONS", node_options),
            ],
        );
        let window = connect(&server);
        let offer = || {
            window
                .call(
                    "harness_engine_login_terminal",
                    json!({"engine": "opencode"}),
                )
                .unwrap()
        };
        let first = offer();
        let second = offer();
        assert_ne!(first["script"], second["script"]);
        for login in [first, second] {
            let script = login["script"].as_str().unwrap();
            let contents = std::fs::read_to_string(script).unwrap();
            for value in [proxy, ca, node_options] {
                assert!(!contents.contains(value) && !login.to_string().contains(value));
            }
            let terminal = || {
                Command::new("/bin/sh")
                    .arg(script)
                    .env_clear()
                    .env("TERM", "vt100")
                    .output()
                    .unwrap()
            };
            let out = terminal();
            assert!(
                out.status.success(),
                "{}",
                String::from_utf8_lossy(&out.stderr)
            );
            let stdout = String::from_utf8(out.stdout).unwrap();
            assert_eq!(
                stdout.lines().collect::<Vec<_>>(),
                ["auth login --standalone", proxy, ca, passed, "vt100"]
            );
            assert!(!terminal().status.success(), "login must only run once");
        }
        window.call("server_shutdown", Value::Null).unwrap();
        drop((window, server));
    }
}

fn connect(server: &Server) -> Connection {
    let socket = server.home.join(".orcharness").join("server.sock");
    Connection::open(UnixStream::connect(socket).unwrap(), |_| {}, || {}).unwrap()
}

fn folder(dir: &Path, name: &str) -> PathBuf {
    let folder = dir.join(name);
    std::fs::create_dir_all(folder.join("out")).unwrap();
    std::fs::write(folder.join("a.txt"), "a\n").unwrap();
    folder
}

fn start(window: &Connection, task: &str, folder: &Path, mode: &str) -> Result<Value, String> {
    window.call(
        "harness_start",
        json!({
            "taskId": task,
            "repo": folder,
            "engine": "opencode",
            "placement": "folder",
            "permissionMode": mode,
            "consigne": "Work.",
            "attachments": [],
        }),
    )
}

/// The reply of the task's first turn, once it is over.
fn reply(window: &Connection, task: &str) -> String {
    until("the turn did not end", || {
        let snapshot = window.call("subscribe", Value::Null).unwrap();
        snapshot["tasks"]
            .as_array()
            .unwrap()
            .iter()
            .any(|t| t["taskId"] == task && t["state"] == "idle")
    });
    window
        .call("harness_transcript", json!({ "taskId": task }))
        .unwrap()
        .to_string()
}

fn ready() -> Option<PathBuf> {
    let python = orcharness_kernel_python::find_python();
    if python.is_none() {
        orcharness_kernel_sandbox::testing::skip(
            "the scripted agent is a Python 3 script, not found here",
        );
    }
    python
}

#[test]
fn orcharness_kernel_server_keeps_landlock_or_says_why_it_runs_without_sandbox() {
    let Some(python) = ready() else { return };
    let dir = tempfile::tempdir().unwrap();

    // The engine sandbox follows `engine_sandboxed`, as in the Linux app.
    let home = home(dir.path(), "home", true);
    let agent = agent(dir.path(), &python, &canary(&home));
    let server = spawn(&home, &agent, None);
    let window = connect(&server);
    let status = window.call("harness_status", Value::Null).unwrap();
    assert_eq!(status["available"], true, "{status}");
    if status["sandbox"] == "host" {
        // No Landlock here: the account's rights, and the Linux app's diagnosis.
        let reason = status["sandboxReason"].as_str().unwrap_or_default();
        assert!(reason.starts_with("Linux"), "{status}");
        assert_eq!(status["engineSandbox"], false, "{status}");
        assert!(server.log().contains(reason), "{}", server.log());
        let refused = start(
            &window,
            "desk-esc86-plan-host",
            &folder(dir.path(), "plan"),
            "plan",
        );
        assert!(refused.is_err_and(|e| e.contains("Plan")));
        orcharness_kernel_sandbox::testing::skip(format_args!(
            "Landlock missing, fallback checked ({reason}): confinement not checked"
        ));
        return;
    }
    assert_eq!(status["sandbox"], "landlock", "{status}");
    // Without user namespaces, Landlock alone: said partial, with its cause. A secret
    // store is then unreadable rather than hidden.
    let partial = status["sandboxReason"].as_str().map(str::to_owned);
    match &partial {
        Some(reason) => {
            assert!(reason.contains("partial confinement"), "{status}");
            assert!(server.log().contains(reason.as_str()), "{}", server.log());
        }
        None => assert!(
            server.log().contains("(sandbox: landlock)"),
            "{}",
            server.log()
        ),
    }
    let canary = if partial.is_some() {
        "CANARY PermissionError"
    } else {
        "CANARY FileNotFoundError"
    };
    assert_eq!(status["engineSandbox"], true, "{status}");
    window.call("server_shutdown", Value::Null).unwrap();
    drop((window, server));

    // What follows checks the kernel's confinement alone: the engine sandbox off for the
    // scripted agent, the kernel still isolated.
    let data = home.join(".orcharness").join("data");
    orcharness_kernel_core::flags::write_file(
        &data,
        orcharness_kernel_core::flags::Flag::EngineSandbox,
        Some(false),
    )
    .unwrap();
    let server = spawn(&home, &agent, None);
    let window = connect(&server);

    // Auto: the kernel writes in its folder and cannot see outside it.
    let work = folder(dir.path(), "auto");
    start(&window, "desk-esc86-auto", &work, "auto").unwrap();
    let auto = reply(&window, "desk-esc86-auto");
    assert!(auto.contains(canary), "{auto}");
    assert!(auto.contains("WROTE OK"), "{auto}");
    assert!(work.join("out/written.txt").exists());

    // Plan, refused on `host`: here the kernel is read-only.
    let plan = folder(dir.path(), "plan");
    start(&window, "desk-esc86-plan", &plan, "plan").unwrap();
    let read_only = reply(&window, "desk-esc86-plan");
    assert!(read_only.contains(canary), "{read_only}");
    assert!(read_only.contains("WRITE PermissionError"), "{read_only}");
    assert!(!plan.join("out/written.txt").exists());

    window.call("server_shutdown", Value::Null).unwrap();
}

#[test]
fn orcharness_kernel_server_asked_for_host_runs_with_the_account_rights_and_refuses_plan() {
    let Some(python) = ready() else { return };
    let dir = tempfile::tempdir().unwrap();
    let home = home(dir.path(), "home", true);
    let agent = agent(dir.path(), &python, &canary(&home));
    let server = spawn(&home, &agent, Some("host"));
    let window = connect(&server);
    let status = window.call("harness_status", Value::Null).unwrap();
    assert_eq!(status["sandbox"], "host", "{status}");
    assert!(
        status["sandboxReason"]
            .as_str()
            .is_some_and(|r| r.contains("ORCHARNESS_KERNEL_SANDBOX=host")),
        "{status}"
    );
    assert_eq!(status["engineSandbox"], false, "{status}");
    assert!(
        server
            .log()
            .contains("(sandbox: host, ORCHARNESS_KERNEL_SANDBOX=host"),
        "{}",
        server.log()
    );

    let refused = start(
        &window,
        "desk-esc86-plan-asked",
        &folder(dir.path(), "plan"),
        "plan",
    );
    assert!(refused.is_err_and(|e| e.contains("Plan")));

    // Nothing confines the kernel: it reads the canary, as the account would.
    let work = folder(dir.path(), "auto");
    start(&window, "desk-esc86-host", &work, "auto").unwrap();
    let auto = reply(&window, "desk-esc86-host");
    assert!(auto.contains("CANARY READ"), "{auto}");
    window.call("server_shutdown", Value::Null).unwrap();
}

/// A rule that stops at Auto is nothing without the sandbox: the `host` backend, asked for or
/// fallen back to, starts no turn in any mode, and says so before a message is kept.
#[cfg(feature = "policy-fixture")]
#[test]
fn the_host_backend_is_refused_by_policy() {
    let Some(python) = ready() else { return };
    let dir = tempfile::tempdir().unwrap();
    let home = home(dir.path(), "ruled", false);
    let agent = agent(dir.path(), &python, &canary(&home));
    let rules = dir.path().join("rules").join("policy.json");
    std::fs::create_dir(rules.parent().unwrap()).unwrap();
    let auto = r#"{"schema": 1, "organization": "Example", "maxMode": "auto"}"#;
    std::fs::write(&rules, auto).unwrap();
    // Rules somebody else may write are no rules, and the umask of a group gives them that right.
    for (path, mode) in [(rules.parent().unwrap(), 0o700), (&rules, 0o600)] {
        let mode = std::os::unix::fs::PermissionsExt::from_mode(mode);
        std::fs::set_permissions(path, mode).unwrap();
    }
    let variable = ("ORCHARNESS_POLICY_FIXTURE", rules.to_str().unwrap());
    let server = spawn_with(&home, &agent, Some("host"), &[variable]);
    let window = connect(&server);
    let folder = folder(dir.path(), "ruled-project");
    for (mode, value) in [("auto", "sandbox=host"), ("full", "full")] {
        let error = start(&window, "desk-ruled", &folder, mode).unwrap_err();
        assert!(error.starts_with("policy:maxMode: "), "{error}");
        assert!(error.contains(value), "{error}");
    }
    assert!(!folder.join("out/written.txt").exists());
}

/// The server where a package puts it, `bin/`, which named its build before.
fn installed(dir: &Path) -> PathBuf {
    let bin = dir.join("package").join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let program = bin.join("orcharness-kernel-server");
    std::fs::copy(SERVER, &program).unwrap();
    program
}

/// What `program args` prints with `home` as its HOME, once it succeeded in silence.
fn printed(program: &Path, args: &[&str], home: &Path) -> String {
    let output = Command::new(program)
        .args(args)
        .env("HOME", home)
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(output.status.success(), "{args:?}: {output:?}");
    assert!(output.stderr.is_empty(), "{args:?}: {output:?}");
    String::from_utf8(output.stdout).unwrap().trim_end().into()
}

#[test]
fn the_version_and_protocol_flags_answer_from_the_binary_and_touch_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("home");
    std::fs::create_dir(&home).unwrap();
    let program = installed(dir.path());

    let build = printed(&program, &["version"], &home);
    assert!(
        build.starts_with(concat!(env!("CARGO_PKG_VERSION"), "+")),
        "{build}"
    );
    assert_eq!(
        printed(&program, &["--version"], &home),
        format!("orcharness-kernel-server {build}")
    );
    for args in [&["--rpc-protocol"][..], &["attach", "--rpc-protocol"]] {
        assert_eq!(
            printed(&program, args, &home),
            orcharness_rpc::PROTOCOL_VERSION.to_string()
        );
    }
    assert_eq!(std::fs::read_dir(&home).unwrap().count(), 0);
}

/// Ends the daemon `attach` started, which is nobody's child, whatever the test's outcome.
struct Detached(PathBuf);

impl Drop for Detached {
    fn drop(&mut self) {
        if let Ok(stream) = UnixStream::connect(&self.0) {
            if let Ok(window) = Connection::open(stream, |_| {}, || {}) {
                let _ = window.call("server_shutdown", Value::Null);
            }
        }
    }
}

#[test]
fn attach_starts_a_daemon_of_its_build_that_outlives_the_connection() {
    use std::io::{BufRead, BufReader, Write};
    let dir = tempfile::tempdir().unwrap();
    let home = home(dir.path(), "home", false);
    let program = installed(dir.path());
    let socket = home.join(".orcharness").join("server.sock");
    let _daemon = Detached(socket.clone());

    let mut attach = Command::new(&program)
        .arg("attach")
        .env("HOME", &home)
        .env("ORCHARNESS_KERNEL_SANDBOX", "host")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = attach.stdin.take().unwrap();
    let mut lines = BufReader::new(attach.stdout.take().unwrap()).lines();
    let mut call = |id: u64, method: &str| -> Value {
        let request = json!({"id": id, "method": method, "params": null});
        writeln!(input, "{request}").unwrap();
        loop {
            let line = lines.next().expect("attach ended").unwrap();
            let message: Value = serde_json::from_str(&line).unwrap();
            if message["id"] == id {
                return message["result"].clone();
            }
        }
    };
    let status = call(1, "harness_status");
    assert_eq!(
        status["rpcProtocol"],
        orcharness_rpc::PROTOCOL_VERSION,
        "{status}"
    );
    assert_eq!(
        call(2, "server_version"),
        printed(&program, &["version"], &home)
    );

    // The connection ends, as a lost SSH session does: the daemon still answers.
    drop(input);
    assert!(attach.wait().unwrap().success());
    let window = Connection::open(UnixStream::connect(&socket).unwrap(), |_| {}, || {}).unwrap();
    assert_eq!(
        window.call("harness_status", Value::Null).unwrap()["available"],
        true
    );
}
