//! The harness on a machine reached over SSH, as T3 Code and Orca put theirs there.
//!
//! `daemon` holds the tasks and listens on a socket of the user's data directory.
//! `attach`, the command run through `ssh`, starts it when needed and bridges stdin
//! and stdout to that socket: SSH is the only way in and its login the only
//! credential, and a dropped connection leaves the agents running.
//!
//! `--version` prints `orcharness-kernel-server <build id>`, the id a package bakes in and
//! writes as its manifest's `version`, and `server_version` answers the same id: a client
//! compares both with what it installed. `--rpc-protocol`, in any position, prints the RPC
//! protocol. Neither makes `~/.orcharness` nor starts anything.
//!
//! The daemon itself (gate, outbox, instance lock, calls) is `orcharness_kernel_host::daemon`,
//! shared with `orcharness-kerneld`. Unix only: on any other system the binary only says so.
//!
//! Its sandbox is the machine's (DEV-ESC-86): Landlock when the kernel has it, as in
//! the Linux app, the binary being its own launcher; otherwise the rights of the
//! account (`host`), and the log and `harness_status` say why.

#[cfg(unix)]
mod server {
    use orcharness_kernel_host::daemon::{bind, instance, local, Daemon};
    use orcharness_kernel_host::HarnessHost;
    use std::os::unix::fs::PermissionsExt;
    use std::os::unix::net::UnixStream;
    use std::os::unix::process::CommandExt;
    use std::path::{Path, PathBuf};
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};

    const START_TIMEOUT: Duration = Duration::from_secs(10);
    const HELD: &str = "another orcharness server is starting without answering";

    fn root() -> PathBuf {
        let home = std::env::var_os("HOME").unwrap_or_else(|| "/tmp".into());
        PathBuf::from(home).join(".orcharness")
    }

    fn socket() -> PathBuf {
        root().join("server.sock")
    }

    fn daemon() -> Result<(), String> {
        // First, before any thread: it may set the variable every child inherits.
        let sandbox = orcharness_kernel_sandbox::settle_server_backend();
        let path = socket();
        // Held until exit: only its holder removes a dead socket and binds.
        let answers = || UnixStream::connect(&path).is_ok();
        let lock = root().join("server.lock");
        let Some(_instance) = instance::claim(&lock, answers, START_TIMEOUT, HELD)? else {
            return Ok(());
        };
        let listener = bind(&path).map_err(|e| e.to_string())?;
        // The log says which sandbox this daemon chose, and why it has none or a partial one.
        let build = local::build_id();
        let host =
            orcharness_kernel_sandbox::host_reason().map(|r| (orcharness_kernel_sandbox::HOST, r));
        let partial = orcharness_kernel_sandbox::partial_reason();
        match host.or(partial.map(|r| (orcharness_kernel_sandbox::LANDLOCK, r))) {
            Some((backend, reason)) => eprintln!(
                "orcharness-kernel-server {build}: {} (sandbox: {backend}, {reason})",
                path.display(),
            ),
            None => eprintln!(
                "orcharness-kernel-server {build}: {} (sandbox: {})",
                path.display(),
                sandbox.unwrap_or("none")
            ),
        }
        let data = root().join("data");
        let host = HarnessHost::open(data.clone());
        if let Err(error) = orcharness_kernel_git::keep_settings_beneath(&data) {
            eprintln!("orcharness-kernel-server: {}: {error}", data.display());
        }
        host.prepare_python_env_in_background();
        Daemon::new(host, build, path).listen(listener);
        Ok(())
    }

    /// Out of the SSH session: its end must not take the tasks with it.
    fn start_daemon(log: &Path) -> Result<(), String> {
        let exe = std::env::current_exe().map_err(|e| e.to_string())?;
        let log = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(log)
            .map_err(|e| e.to_string())?;
        let errors = log.try_clone().map_err(|e| e.to_string())?;
        let mut command = Command::new(exe);
        command
            .arg("daemon")
            .stdin(Stdio::null())
            .stdout(log)
            .stderr(errors)
            .process_group(0);
        command.spawn().map(drop).map_err(|e| e.to_string())
    }

    fn attach() -> Result<(), String> {
        let path = socket();
        let mut stream = UnixStream::connect(&path);
        if stream.is_err() {
            start_daemon(&root().join("server.log"))?;
            let deadline = Instant::now() + START_TIMEOUT;
            while stream.is_err() && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(50));
                stream = UnixStream::connect(&path);
            }
        }
        let stream = stream.map_err(|e| format!("orcharness server unreachable: {e}"))?;
        let mut from_server = stream.try_clone().map_err(|e| e.to_string())?;
        std::thread::spawn(move || {
            let _ = std::io::copy(&mut from_server, &mut std::io::stdout());
            std::process::exit(0);
        });
        let mut to_server = stream;
        let _ = std::io::copy(&mut std::io::stdin(), &mut to_server);
        Ok(())
    }

    pub fn main() {
        // The kernels and engines of the daemon are launched through this very binary.
        orcharness_kernel_sandbox::run_launcher_if_asked();
        // Then, before `~/.orcharness` exists: what a client asks of a file it just copied.
        let args: Vec<_> = std::env::args_os().skip(1).collect();
        if local::rpc_protocol_asked(&args) {
            local::print_rpc_protocol();
            return;
        }
        match args.as_slice() {
            [arg] if arg == "--version" => {
                println!("orcharness-kernel-server {}", local::build_id());
                return;
            }
            [arg] if arg == "version" => {
                println!("{}", local::build_id());
                return;
            }
            _ => {}
        }
        let command = args
            .first()
            .and_then(|arg| arg.to_str())
            .unwrap_or_default();
        if command == "terminal-login" {
            let outcome = args
                .get(1)
                .ok_or_else(|| std::io::Error::other("login socket missing"))
                .and_then(|path| {
                    orcharness_kernel_host::engine_setup::run_terminal_login(Path::new(path))
                });
            if let Err(error) = outcome {
                eprintln!("orcharness-kernel-server: {error}");
                std::process::exit(1);
            }
            return;
        }
        let root = root();
        let prepared = std::fs::create_dir_all(&root)
            .and_then(|()| std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o700)));
        let outcome = prepared
            .map_err(|e| e.to_string())
            .and_then(|()| match command {
                "attach" => attach(),
                "daemon" => daemon(),
                other => Err(format!(
                    "unknown command: {other:?} (attach, daemon, version, --version, --rpc-protocol)"
                )),
            });
        if let Err(error) = outcome {
            eprintln!("orcharness-kernel-server: {error}");
            std::process::exit(1);
        }
    }
}

#[cfg(unix)]
fn main() {
    orcharness_kernel_platform::start_with_no_signal_blocked();
    server::main();
}

/// Still built by `cargo clippy --features server` on Windows; the release targets Linux.
#[cfg(not(unix))]
fn main() {
    eprintln!("orcharness-kernel-server: this server only runs on Linux");
    std::process::exit(1);
}
