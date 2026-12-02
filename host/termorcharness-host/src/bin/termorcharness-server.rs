//! The harness on a machine reached over SSH, as T3 Code and Orca put theirs there.
//!
//! `daemon` holds the tasks and listens on a socket of the user's data directory.
//! `attach`, the command run through `ssh`, starts it when needed and bridges stdin
//! and stdout to that socket: SSH is the only way in and its login the only
//! credential, and a dropped connection leaves the agents running.
//!
//! The daemon itself (gate, outbox, instance lock, calls) is `termorcharness_host::daemon`,
//! shared with `termorcharnessd`. Unix only: on any other system the binary only says so.
//!
//! Its sandbox is the machine's (DEV-ESC-86): Landlock when the kernel has it, as in
//! the Linux app, the binary being its own launcher; otherwise the rights of the
//! account (`host`), and the log and `harness_status` say why.

#[cfg(unix)]
mod server {
    use std::os::unix::fs::PermissionsExt;
    use std::os::unix::net::UnixStream;
    use std::os::unix::process::CommandExt;
    use std::path::{Path, PathBuf};
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};
    use termorcharness_host::daemon::{bind, instance, Daemon};
    use termorcharness_host::HarnessHost;

    const START_TIMEOUT: Duration = Duration::from_secs(10);
    const HELD: &str = "un autre serveur termorcharness démarre sans répondre";

    fn root() -> PathBuf {
        let home = std::env::var_os("HOME").unwrap_or_else(|| "/tmp".into());
        PathBuf::from(home).join(".termorcharness")
    }

    fn socket() -> PathBuf {
        root().join("server.sock")
    }

    /// The directory `~/.termorcharness/runtime/<version>` it was installed in names its build.
    fn version() -> String {
        std::env::current_exe()
            .ok()
            .and_then(|exe| Some(exe.parent()?.file_name()?.to_string_lossy().into_owned()))
            .unwrap_or_default()
    }

    fn daemon() -> Result<(), String> {
        // First, before any thread: it may set the variable every child inherits.
        let sandbox = termorcharness_sandbox::settle_server_backend();
        let path = socket();
        // Held until exit: only its holder removes a dead socket and binds.
        let answers = || UnixStream::connect(&path).is_ok();
        let lock = root().join("server.lock");
        let Some(_instance) = instance::claim(&lock, answers, START_TIMEOUT, HELD)? else {
            return Ok(());
        };
        let listener = bind(&path).map_err(|e| e.to_string())?;
        // The log says which sandbox this daemon chose, and why it has none or a partial one.
        let host = termorcharness_sandbox::host_reason().map(|r| (termorcharness_sandbox::HOST, r));
        let partial = termorcharness_sandbox::partial_reason();
        match host.or(partial.map(|r| (termorcharness_sandbox::LANDLOCK, r))) {
            Some((backend, reason)) => eprintln!(
                "termorcharness-server {} : {} (sandbox : {backend}, {reason})",
                version(),
                path.display(),
            ),
            None => eprintln!(
                "termorcharness-server {} : {} (sandbox : {})",
                version(),
                path.display(),
                sandbox.unwrap_or("aucun")
            ),
        }
        let host = HarnessHost::open(root().join("data"));
        host.prepare_python_env_in_background();
        Daemon::new(host, version(), path).listen(listener);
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
        let stream = stream.map_err(|e| format!("serveur termorcharness injoignable : {e}"))?;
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
        termorcharness_sandbox::run_launcher_if_asked();
        let root = root();
        let prepared = std::fs::create_dir_all(&root)
            .and_then(|()| std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o700)));
        let command = std::env::args().nth(1).unwrap_or_default();
        let outcome = prepared
            .map_err(|e| e.to_string())
            .and_then(|()| match command.as_str() {
                "attach" => attach(),
                "daemon" => daemon(),
                "version" => {
                    println!("{}", version());
                    Ok(())
                }
                other => Err(format!(
                    "commande inconnue : {other:?} (attach, daemon, version)"
                )),
            });
        if let Err(error) = outcome {
            eprintln!("termorcharness-server : {error}");
            std::process::exit(1);
        }
    }
}

#[cfg(unix)]
fn main() {
    termorcharness_platform::start_with_no_signal_blocked();
    server::main();
}

/// Still built by `cargo clippy --features server` on Windows; the release targets Linux.
#[cfg(not(unix))]
fn main() {
    eprintln!("termorcharness-server : ce serveur ne tourne que sous Linux");
    std::process::exit(1);
}
