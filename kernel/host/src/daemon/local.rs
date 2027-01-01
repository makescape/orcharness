//! `orcharness-kerneld`, the daemon of this machine (DEV-ESC-46): the harness out of the window,
//! with the sandbox of the machine (Seatbelt, AppContainer, Landlock), never the `host`
//! backend of `orcharness-kernel-server`.
//!
//! The window starts it as its own executable with [`ARG`] (`orcharness-kerneld` the binary does
//! the same, for the tests and a machine without window): one build, one set of
//! features, nothing more to ship. Its socket, lock and log are in the data directory,
//! private to the user, and it listens on no port.
//!
//! [`LOCK`] keeps one harness per data directory: a window that opens its harness in
//! its own process shares it ([`hold_in_process`]), the daemon takes it alone, so the
//! two never run tasks on the same journal.
#[cfg(unix)]
use super::client::{Client, CALL_LIMIT};
use super::instance;
#[cfg(unix)]
use orcharness_rpc::methods::{SERVER_SHUTDOWN_FOR_UPDATE, SERVER_VERSION};
#[cfg(unix)]
use serde_json::json;
use serde_json::Value;
use std::ffi::OsString;
use std::fs::File;
use std::path::{Path, PathBuf};
#[cfg(unix)]
use std::sync::Arc;
use std::time::Duration;
#[cfg(unix)]
use std::time::Instant;

/// The argument that makes the app's executable the daemon.
pub const ARG: &str = "--orcharness-kerneld";
/// The argument that makes the daemon serve whoever started it, on its standard
/// streams, instead of a socket: a call per line on stdin, answers and events on
/// stdout, the log on stderr, and its end when stdin closes.
pub const STDIO_ARG: &str = "--stdio";
/// The argument that makes the daemon print the RPC protocol it speaks
/// ([`orcharness_rpc::PROTOCOL_VERSION`]) and exit 0, in any position, before any other
/// work: no data folder, lock, log or network. What a client checks a candidate with.
pub const RPC_PROTOCOL_ARG: &str = "--rpc-protocol";

/// Whether `args` hold [`RPC_PROTOCOL_ARG`], wherever.
pub fn rpc_protocol_asked<A: AsRef<std::ffi::OsStr>>(args: &[A]) -> bool {
    args.iter().any(|arg| arg.as_ref() == RPC_PROTOCOL_ARG)
}

/// The answer to [`RPC_PROTOCOL_ARG`], on stdout.
pub fn print_rpc_protocol() {
    println!("{}", orcharness_rpc::PROTOCOL_VERSION);
}
/// Name of the local daemon's socket in the data directory.
pub const SOCKET: &str = "orcharness-kerneld.sock";
// Keep the shared lock name so older daemons cannot open the same data in parallel.
/// Shared instance-lock name used by this and older daemons.
pub const LOCK: &str = "termorch-kerneld.lock";
/// Name of the local daemon's log file.
pub const LOG: &str = "orcharness-kerneld.log";
/// Who answers, in the errors the window shows.
pub const PEER: &str = "the orcharness-kerneld daemon";

/// Long enough for a first start that opens the journal and the back office.
const START_TIMEOUT: Duration = Duration::from_secs(15);
/// The wait for a replaced daemon to give its socket back.
#[cfg(unix)]
const EXIT_TIMEOUT: Duration = Duration::from_secs(40);
const HELD: &str = "the harness of This PC is already open, in a orcharness window without daemon mode or by a orcharness-kerneld that is starting: close it, then try again";
/// Diagnostic when an in-process harness cannot take the daemon's data lock.
pub const IN_PROCESS_REFUSED: &str = "the orcharness-kerneld daemon already holds the harness of This PC: turn on \"orcharness-kerneld daemon\" in Settings → Development, or stop it first";
/// Diagnostic for clients asking for a local daemon on Windows.
pub const UNSUPPORTED: &str = "the orcharness-kerneld daemon does not run on Windows yet: it would need a named pipe restricted to the user there. The harness stays in the window";

/// Returns the socket path for this data directory.
pub fn socket(data: &Path) -> PathBuf {
    data.join(SOCKET)
}

/// Returns the instance lock path for this data directory.
pub fn lock(data: &Path) -> PathBuf {
    data.join(LOCK)
}

/// The build of this executable. A harness package bakes it in (`ORCHARNESS_KERNEL_BUILD_ID` at
/// compile time, the same string as its manifest's `version`), so the window that
/// installed the package recognizes its daemon whatever the file's copy date. Otherwise
/// its version, size and date: a window and the daemon it started are the same file,
/// so a different answer means another build.
pub fn build_id() -> String {
    if let Some(baked) = option_env!("ORCHARNESS_KERNEL_BUILD_ID").filter(|id| !id.is_empty()) {
        return baked.to_owned();
    }
    let stamp = std::env::current_exe()
        .and_then(std::fs::metadata)
        .map(|meta| {
            let date = meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map_or(0, |d| d.as_nanos());
            format!("{:x}.{date:x}", meta.len())
        })
        .unwrap_or_default();
    format!("{}+{stamp}", orcharness_kernel_core::VERSION)
}

/// The lock a window holds while its harness runs in its own process, or `None`
/// while `orcharness-kerneld` runs on these data. Kept for the life of that harness.
pub fn hold_in_process(data: &Path) -> Result<Option<File>, String> {
    orcharness_kernel_platform::private_dir(data).map_err(|e| e.to_string())?;
    instance::try_share(&lock(data)).map_err(|e| e.to_string())
}

/// What the command line asks of the daemon.
#[derive(Debug, PartialEq, Eq)]
struct Options {
    /// The data directory, else the window's default.
    data: PathBuf,
    /// [`STDIO_ARG`]: the standard streams instead of the socket.
    stdio: bool,
}

/// `[--orcharness-kerneld] [--stdio] [--data <dossier>]`.
fn options(args: impl IntoIterator<Item = OsString>) -> Result<Options, String> {
    let mut args = args.into_iter().peekable();
    if args.peek().is_some_and(|a| a == ARG) {
        args.next();
    }
    let (mut data, mut stdio) = (None, false);
    while let Some(arg) = args.next() {
        match arg.to_str() {
            Some(STDIO_ARG) => stdio = true,
            Some("--data") => {
                let dir = args.next().ok_or("--data expects a folder")?;
                let dir = PathBuf::from(dir);
                if !dir.is_absolute() {
                    return Err(format!(
                        "--data expects an absolute path: {}",
                        dir.display()
                    ));
                }
                data = Some(dir);
            }
            _ => {
                return Err(format!(
                    "unknown argument: {arg:?} (--stdio, --data <folder>)"
                ))
            }
        }
    }
    Ok(Options {
        data: data.unwrap_or_else(crate::default_data_dir),
        stdio,
    })
}

/// `orcharness-kerneld --factory-reset <resume|finish> [--completed] --data <folder>`: the offline
/// half of a factory reset, for a window whose harness is an installed package and no
/// longer in its own process. Answers JSON on stdout: `resume` the report (and, when no
/// phase ran yet and `--completed` is absent, the reset itself), `finish` `null`.
pub const RESET_ARG: &str = "--factory-reset";

/// Parses an out-of-process factory reset request and runs its selected phase.
pub fn factory_reset_command(args: &[OsString]) -> Result<Value, String> {
    let mut args = args.iter();
    let step = args
        .next()
        .and_then(|a| a.to_str())
        .ok_or("--factory-reset expects resume or finish")?
        .to_owned();
    let (mut completed, mut data) = (false, None);
    while let Some(arg) = args.next() {
        match arg.to_str() {
            Some("--completed") => completed = true,
            Some("--data") => {
                let dir = PathBuf::from(args.next().ok_or("--data expects a folder")?);
                if !dir.is_absolute() {
                    return Err(format!(
                        "--data expects an absolute path: {}",
                        dir.display()
                    ));
                }
                data = Some(dir);
            }
            _ => return Err(format!("unknown argument: {arg:?}")),
        }
    }
    // Never a default here: a reset names the data it erases.
    let data = data.ok_or("--factory-reset expects --data <folder>")?;
    match step.as_str() {
        "resume" => {
            let report = crate::reset::resume(&data)?;
            let report = if report.phases_done.is_empty() && !completed {
                crate::HarnessHost::open(data.clone()).factory_reset(
                    orcharness_rpc::reset::FactoryReset {
                        data_dir: data.display().to_string(),
                    },
                )?
            } else {
                report
            };
            serde_json::to_value(report).map_err(|e| e.to_string())
        }
        "finish" => crate::reset::finish(&data).map(|()| Value::Null),
        other => Err(format!(
            "--factory-reset expects resume or finish, not {other}"
        )),
    }
}

/// The daemon itself, until the process ends: `args` without the program name.
pub fn run(args: impl IntoIterator<Item = OsString>) -> Result<(), String> {
    let args: Vec<OsString> = args.into_iter().collect();
    // Before anything else, whichever entry led here (`orcharness-kerneld`, the app's
    // `--orcharness-kerneld`): this flag reads nothing and writes nothing.
    if rpc_protocol_asked(&args) {
        print_rpc_protocol();
        return Ok(());
    }
    if orcharness_kernel_sandbox::HOST_BUILD {
        return Err("orcharness-kerneld is built with the host backend of orcharness-kernel-sandbox: it needs the machine's sandbox".into());
    }
    if std::env::var_os(orcharness_kernel_sandbox::SANDBOX_ENV)
        .is_some_and(|v| v == orcharness_kernel_sandbox::HOST)
    {
        return Err(format!(
            "orcharness-kerneld does not run outside the sandbox: remove {}={}",
            orcharness_kernel_sandbox::SANDBOX_ENV,
            orcharness_kernel_sandbox::HOST
        ));
    }
    let options = options(args)?;
    if options.stdio {
        serve_stdio(&options.data)
    } else {
        serve(&options.data)
    }
}

/// The sandbox as the log line says it: the backend, and why it is partial.
fn sandbox_label() -> String {
    let backend = orcharness_kernel_sandbox::backend().unwrap_or("none");
    match orcharness_kernel_sandbox::partial_reason() {
        Some(reason) => format!("{backend}, {reason}"),
        None => backend.to_owned(),
    }
}

/// The host of the only daemon on `data`.
fn opened(data: &Path) -> crate::HarnessHost {
    let host = crate::HarnessHost::open(data.to_path_buf());
    if let Err(error) = orcharness_kernel_git::keep_settings_beneath(data) {
        eprintln!("orcharness-kerneld: {}: {error}", data.display());
    }
    host
}

/// The daemon of whoever started it, on its standard streams, until stdin ends.
fn serve_stdio(data: &Path) -> Result<(), String> {
    // First, before any thread or child: none may read a call or write among the answers.
    let (input, output) = orcharness_kernel_platform::stdio::take().map_err(|e| e.to_string())?;
    orcharness_kernel_platform::private_dir(data).map_err(|e| e.to_string())?;
    // Held until exit, alone: no window's own harness nor other daemon on these data.
    let Some(_instance) = instance::claim(&lock(data), || false, START_TIMEOUT, HELD)? else {
        return Err(HELD.into());
    };
    refuse_bash_data(data)?;
    eprintln!(
        "orcharness-kerneld {}: stdio (sandbox: {})",
        build_id(),
        sandbox_label()
    );
    let host = opened(data);
    host.prepare_python_env_in_background();
    let result = super::Daemon::without_socket(host, build_id()).serve_stdio(input, output);
    crate::reset::gate::release_on_exit();
    result
}

#[cfg(unix)]
fn serve(data: &Path) -> Result<(), String> {
    use std::os::unix::net::UnixStream;
    // Shared by every project, it outlives the folder it was started from. Once that one is
    // deleted, `claude auth status` fails there, and says that nobody is signed in. Relative data
    // are found from that folder only: made absolute, their socket could be too long to bind.
    if data.is_absolute() {
        std::env::set_current_dir("/").map_err(|e| e.to_string())?;
    }
    orcharness_kernel_platform::private_dir(data).map_err(|e| e.to_string())?;
    let path = socket(data);
    // Held until exit: only its holder removes a dead socket and binds.
    let answers = || UnixStream::connect(&path).is_ok();
    let Some(_instance) = instance::claim(&lock(data), answers, START_TIMEOUT, HELD)? else {
        eprintln!(
            "orcharness-kerneld: a daemon already answers on {}",
            path.display()
        );
        return Ok(());
    };
    refuse_bash_data(data)?;
    eprintln!(
        "orcharness-kerneld {}: {} (sandbox: {})",
        build_id(),
        path.display(),
        sandbox_label()
    );
    let (host, listener) = open_and_bind(
        &path,
        Duration::from_secs(2),
        || {
            let host = opened(data);
            host.ready_ref()?;
            Ok(host)
        },
        super::bind,
    )?;
    host.prepare_python_env_in_background();
    watch_pid();
    super::Daemon::new(host, build_id(), path).listen(listener);
    Ok(())
}

/// Give startup errors time to reach the launcher before it connects. During
/// longer recovery, queue connections well before START_TIMEOUT, but serve
/// nothing until the host is ready. The instance lock covers both operations.
#[cfg(unix)]
fn open_and_bind<H, L: Send>(
    path: &Path,
    grace: Duration,
    open: impl FnOnce() -> Result<H, String>,
    bind: impl FnOnce(&Path) -> std::io::Result<L> + Send,
) -> Result<(H, L), String> {
    use std::sync::mpsc::{self, RecvTimeoutError};
    std::thread::scope(|scope| {
        let (done, wait) = mpsc::channel();
        let binding = std::thread::Builder::new()
            .spawn_scoped(scope, move || match wait.recv_timeout(grace) {
                Ok(true) | Err(RecvTimeoutError::Timeout) => Some(bind(path)),
                Ok(false) | Err(RecvTimeoutError::Disconnected) => None,
            })
            .map_err(|e| e.to_string())?;
        let host = open();
        let _ = done.send(host.is_ok());
        let listener = binding
            .join()
            .map_err(|_| "socket binding thread panicked")?;
        if host.is_err() && matches!(listener, Some(Ok(_))) {
            // Recovery failed after the socket was already visible.
            if let Err(error) = std::fs::remove_file(path) {
                eprintln!("orcharness-kerneld: {}: {error}", path.display());
            }
        }
        let host = host?;
        let listener = listener
            .ok_or("socket binding cancelled during startup")?
            .map_err(|e| e.to_string())?;
        Ok((host, listener))
    })
}

fn refuse_bash_data(data: &Path) -> Result<(), String> {
    match std::fs::symlink_metadata(data.join("orcharness-bash.data")) {
        Ok(_) => Err("choose a Kernel data directory separate from Orcharness Bash".into()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(format!(
            "cannot identify the harness data directory: {error}"
        )),
    }
}

/// A process whose end ends this daemon too, by its pid: tests name theirs, so that a
/// daemon they start through [`start`] (out of their process group, without a parent
/// death signal) never outlives them, whatever becomes of its data folder.
#[cfg(unix)]
pub const WATCH_PID_ENV: &str = "ORCHARNESS_KERNELD_WATCH_PID";

#[cfg(unix)]
fn watch_pid() {
    let Some(pid) = std::env::var(WATCH_PID_ENV)
        .ok()
        .and_then(|pid| pid.parse::<libc::pid_t>().ok())
        .filter(|pid| *pid > 0)
    else {
        return;
    };
    std::thread::spawn(move || loop {
        // SAFETY: signal 0 sends nothing, it only asks whether the process exists.
        let gone = unsafe { libc::kill(pid, 0) } != 0
            && std::io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH);
        // A zombie still has a PID until its parent collects the exit status.
        // The comm field in /proc may itself contain spaces, ')' or non-UTF8.
        #[cfg(target_os = "linux")]
        let gone = gone
            || std::fs::read(format!("/proc/{pid}/stat")).is_ok_and(|stat| {
                stat.rsplit(|&byte| byte == b')')
                    .next()
                    .is_some_and(|tail| matches!(tail, [b' ', b'Z' | b'X', b' ', ..]))
            });
        if gone {
            eprintln!("orcharness-kerneld: process {pid} ended, stopping");
            super::serve::exit_after_cleanups();
        }
        std::thread::sleep(Duration::from_millis(200));
    });
}

#[cfg(not(unix))]
fn serve(_data: &Path) -> Result<(), String> {
    Err(format!(
        "{UNSUPPORTED}. Without a window: orcharness-kerneld {STDIO_ARG}"
    ))
}

/// In the app's `main`, after the sandbox launcher: the daemon when asked, never the window.
pub fn run_if_asked() {
    let mut args = std::env::args_os().skip(1).peekable();
    if args.peek().is_none_or(|a| a != ARG) {
        return;
    }
    let code = match run(args) {
        Ok(()) => 0,
        Err(error) => {
            eprintln!("orcharness-kerneld: {error}");
            1
        }
    };
    use orcharness_kernel_core::mcp::{finish_cleanups, EXIT_CLEANUP_LIMIT};
    finish_cleanups(EXIT_CLEANUP_LIMIT);
    std::process::exit(code);
}

/// Out of the window's process group, its output in [`LOG`]: closing the window, or
/// a Ctrl C in the terminal that started it, leaves it running.
#[cfg(unix)]
pub fn start(exe: &Path, data: &Path) -> Result<(), String> {
    use std::os::unix::process::CommandExt;
    use std::process::{Command, Stdio};
    orcharness_kernel_platform::private_dir(data).map_err(|e| e.to_string())?;
    let log = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(data.join(LOG))
        .map_err(|e| e.to_string())?;
    let errors = log.try_clone().map_err(|e| e.to_string())?;
    let mut child = Command::new(exe)
        .arg(ARG)
        .arg("--data")
        .arg(data)
        .stdin(Stdio::null())
        .stdout(log)
        .stderr(errors)
        .process_group(0)
        .spawn()
        .map_err(|e| format!("orcharness-kerneld does not start: {e}"))?;
    // Reaped when it ends, so a daemon stopped while the window lives leaves no zombie.
    std::thread::spawn(move || child.wait());
    Ok(())
}

/// The socket of the daemon, which is started first if none answers.
#[cfg(unix)]
pub fn reach(exe: &Path, data: &Path) -> Result<std::os::unix::net::UnixStream, String> {
    use std::os::unix::net::UnixStream;
    let path = socket(data);
    if let Ok(stream) = UnixStream::connect(&path) {
        return Ok(stream);
    }
    start(exe, data)?;
    let deadline = Instant::now() + START_TIMEOUT;
    loop {
        match UnixStream::connect(&path) {
            Ok(stream) => return Ok(stream),
            Err(error) if Instant::now() >= deadline => {
                let log = data.join(LOG);
                return Err(format!(
                    "orcharness-kerneld unreachable: {error} (see {})",
                    log.display()
                ));
            }
            Err(_) => std::thread::sleep(Duration::from_millis(50)),
        }
    }
}

/// A connection to a daemon that runs: its client, and the thread reading it.
#[cfg(unix)]
pub struct Connection {
    /// Client sharing the request stream and notification reader for this connection.
    pub client: Arc<Client>,
    stream: std::os::unix::net::UnixStream,
}

#[cfg(unix)]
impl Connection {
    /// `on_event` gets each update, `on_end` once the connection is over.
    pub fn open(
        stream: std::os::unix::net::UnixStream,
        on_event: impl FnMut(Value) + Send + 'static,
        on_end: impl FnOnce() + Send + 'static,
    ) -> Result<Self, String> {
        super::widen_buffers(&stream);
        let input = stream.try_clone().map_err(|e| e.to_string())?;
        let output = stream.try_clone().map_err(|e| e.to_string())?;
        let client = Arc::new(Client::new(input, PEER));
        let reader = Arc::clone(&client);
        std::thread::spawn(move || {
            reader.read(output, on_event);
            on_end();
        });
        Ok(Self { client, stream })
    }

    /// Calls a daemon method with the standard request deadline.
    pub fn call(&self, method: &str, params: Value) -> Result<Value, String> {
        self.client.call(method, params, CALL_LIMIT)
    }

    /// The answer's JSON text, for a window that hands it to its WebView as is.
    pub fn call_raw(
        &self,
        method: &str,
        params: Value,
    ) -> Result<Box<serde_json::value::RawValue>, String> {
        self.client.call_raw(method, params, CALL_LIMIT)
    }

    /// Ends this connection only: the daemon and its agents go on.
    pub fn close(&self) {
        let _ = self.stream.shutdown(std::net::Shutdown::Both);
    }
}

/// Whether the daemon kept running another build because it was busy.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Build {
    /// The connected daemon is running the requested build.
    Current,
    /// Replaced once idle, at a later connection.
    Older,
}

/// The daemon of this build: started if none runs, and one of another build replaced
/// unless it is busy, as for a machine reached over SSH; then it is kept.
#[cfg(unix)]
pub fn reach_current(
    exe: &Path,
    data: &Path,
) -> Result<(std::os::unix::net::UnixStream, Build), String> {
    let probe = Connection::open(reach(exe, data)?, |_| {}, || {})?;
    let replacement = request_replacement(|method| probe.call(method, Value::Null));
    probe.close();
    // The probe reads its own socket: the window gets a connection of its own.
    match replacement? {
        Replacement::Current => Ok((reach(exe, data)?, Build::Current)),
        Replacement::Restart => {
            // It removes its socket, then exits; the new one waits for its lock.
            let deadline = Instant::now() + EXIT_TIMEOUT;
            while socket(data).exists() && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(50));
            }
            Ok((reach(exe, data)?, Build::Current))
        }
        Replacement::Keep => Ok((reach(exe, data)?, Build::Older)),
    }
}

#[cfg(unix)]
#[derive(Debug, PartialEq, Eq)]
enum Replacement {
    Current,
    Restart,
    Keep,
}

#[cfg(unix)]
fn request_replacement(
    mut call: impl FnMut(&str) -> Result<Value, String>,
) -> Result<Replacement, String> {
    if call(SERVER_VERSION)? == json!(build_id()) {
        return Ok(Replacement::Current);
    }
    Ok(match call(SERVER_SHUTDOWN_FOR_UPDATE) {
        Ok(_) => Replacement::Restart,
        Err(_) => Replacement::Keep,
    })
}

/// For a window without the mode dev `daemon` that finds `orcharness-kerneld` on its data: an
/// idle daemon is stopped and the lock of [`hold_in_process`] taken back; one whose
/// sessions work stays, and the reason says so.
#[cfg(unix)]
pub fn take_back(data: &Path) -> Result<File, String> {
    use std::os::unix::net::UnixStream;
    let stream = UnixStream::connect(socket(data))
        .map_err(|_| format!("{IN_PROCESS_REFUSED} (orcharness-kerneld does not answer)"))?;
    let daemon = Connection::open(stream, |_| {}, || {})?;
    let stopped = daemon.call("server_shutdown", Value::Null);
    daemon.close();
    stopped.map_err(|reason| format!("{IN_PROCESS_REFUSED} ({reason})"))?;
    let deadline = Instant::now() + EXIT_TIMEOUT;
    loop {
        if let Some(lock) = hold_in_process(data)? {
            return Ok(lock);
        }
        if Instant::now() >= deadline {
            return Err(IN_PROCESS_REFUSED.into());
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// Refused here: only a Unix daemon can be stopped and its lock taken back.
#[cfg(not(unix))]
pub fn take_back(_data: &Path) -> Result<File, String> {
    Err(IN_PROCESS_REFUSED.into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn slow_recovery_binds_before_it_finishes_and_failure_leaves_no_socket() {
        let dir = tempfile::tempdir().unwrap();
        let path = socket(dir.path());
        let failed = Err("cannot open journal".to_owned());
        let quick = open_and_bind(
            &path,
            Duration::from_secs(2),
            || failed.clone(),
            |_| -> std::io::Result<()> { panic!("bound before reporting startup failure") },
        );
        assert_eq!(quick, Err("cannot open journal".to_owned()));
        for outcome in [failed, Ok(())] {
            let (bound, wait) = std::sync::mpsc::channel();
            let result = open_and_bind(
                &path,
                Duration::from_millis(10),
                || {
                    wait.recv_timeout(Duration::from_secs(2)).unwrap();
                    outcome.clone()
                },
                |path| {
                    std::fs::write(path, [])?;
                    bound.send(()).unwrap();
                    Ok(())
                },
            );
            assert_eq!(path.exists(), outcome.is_ok());
            assert_eq!(result, outcome.map(|()| ((), ())));
        }
    }

    #[cfg(unix)]
    #[test]
    fn replacing_an_older_build_uses_the_update_shutdown() {
        for (can_update, expected) in [(true, Replacement::Restart), (false, Replacement::Keep)] {
            let mut methods = Vec::new();
            let replacement = request_replacement(|method| {
                methods.push(method.to_owned());
                match method {
                    "server_version" => Ok(json!("older-build")),
                    "server_shutdown_for_update" if can_update => Ok(Value::Null),
                    _ => Err("Python is preparing".into()),
                }
            })
            .unwrap();
            assert_eq!(replacement, expected);
            assert_eq!(methods, ["server_version", "server_shutdown_for_update"]);
        }
    }

    fn args(values: &[&str]) -> Vec<OsString> {
        values.iter().map(OsString::from).collect()
    }

    /// A reset names the data it erases: no default folder, no relative path, no
    /// unknown step, and nothing is touched before the arguments read.
    #[test]
    fn a_factory_reset_command_refuses_unclear_arguments() {
        let root = tempfile::tempdir().unwrap();
        let data = root.path().join("data");
        let data = data.to_str().unwrap();
        for (given, refusal) in [
            (vec![], "expects resume or finish"),
            (vec!["resume"], "expects --data"),
            (vec!["resume", "--data", "relative"], "absolute path"),
            (vec!["purge", "--data", data], "not purge"),
            (
                vec!["finish", "--data", data, "--force"],
                "unknown argument",
            ),
        ] {
            let error = factory_reset_command(&args(&given)).unwrap_err();
            assert!(error.contains(refusal), "{given:?}: {error}");
        }
        assert!(!root.path().join("data").exists());
    }

    #[test]
    fn the_data_directory_is_given_absolute_or_is_the_default() {
        let dir = if cfg!(windows) {
            r"C:\orcharness"
        } else {
            "/tmp/esc"
        };
        let on_socket = |data: PathBuf| Options { data, stdio: false };
        assert_eq!(
            options(args(&[ARG, "--data", dir])),
            Ok(on_socket(PathBuf::from(dir)))
        );
        assert_eq!(
            options(args(&["--data", dir])),
            Ok(on_socket(PathBuf::from(dir)))
        );
        assert!(options(args(&["--data", "relative"])).is_err());
        assert!(options(args(&["--data"])).is_err());
        assert!(options(args(&["--port", "80"])).is_err());
        assert_eq!(
            options(args(&[ARG])),
            Ok(on_socket(crate::default_data_dir()))
        );
    }

    #[test]
    fn the_standard_streams_are_asked_for_beside_the_data_directory() {
        let dir = if cfg!(windows) {
            r"C:\orcharness"
        } else {
            "/tmp/esc"
        };
        for given in [
            vec![ARG, STDIO_ARG, "--data", dir],
            vec!["--data", dir, STDIO_ARG],
        ] {
            let asked = options(args(&given)).unwrap();
            assert_eq!((asked.data, asked.stdio), (PathBuf::from(dir), true));
        }
    }

    #[test]
    fn a_build_names_its_version() {
        let id = build_id();
        assert!(
            id.starts_with(&format!("{}+", orcharness_kernel_core::VERSION)),
            "{id}"
        );
        assert_eq!(id, build_id());
    }

    #[test]
    fn a_window_s_harness_and_the_daemon_exclude_each_other() {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("data");
        let window = hold_in_process(&data).unwrap();
        assert!(window.is_some());
        assert!(instance::try_hold(&lock(&data)).unwrap().is_none());
        drop(window);
        let daemon = instance::claim(&lock(&data), || false, instance::tests::RELEASE, "taken");
        let daemon = daemon.unwrap();
        assert!(daemon.is_some());
        assert!(hold_in_process(&data).unwrap().is_none());
    }
}
