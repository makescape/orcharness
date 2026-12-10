//! `orcharness-kerneld --stdio` from the outside: the binary on a data directory of its own,
//! reached on its standard streams as a window that started it reaches it. The only
//! way in on Windows, and the same lines as the socket everywhere.
// The local daemon refuses to start when the server feature enables the SSH host backend.
#![cfg(not(feature = "server"))]

use orcharness_kernel_host::daemon::client::{Client, CALL_LIMIT};
use orcharness_kernel_host::daemon::local;
use serde_json::{json, Value};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{channel, Receiver};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const ORCHARNESS_KERNELD: &str = env!("CARGO_BIN_EXE_orcharness-kerneld");
const WAIT: Duration = Duration::from_secs(60);

/// The data of a daemon under test: `orcharness-kerneld` prepares orcharness's Python environment
/// when it opens, a download a test never makes.
fn offline_data(dir: &Path) -> PathBuf {
    use orcharness_kernel_core::flags::{write_file, Flag};
    let data = dir.join("data");
    std::fs::create_dir_all(&data).unwrap();
    write_file(&data, Flag::PythonEnv, Some(false)).unwrap();
    data
}

/// The daemon's stdin, which the test closes as a window that goes away does.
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

/// `orcharness-kerneld --stdio` started by the test, killed if the test ends early.
struct Daemon {
    child: Child,
    input: Input,
    client: Arc<Client>,
    events: Receiver<Value>,
    /// Sent once the daemon closed its stdout.
    ended: Receiver<()>,
}

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Daemon {
    fn start(data: &Path) -> Self {
        let mut child = Command::new(ORCHARNESS_KERNELD)
            .arg(local::STDIO_ARG)
            .arg("--data")
            .arg(data)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let input = Input(Arc::new(Mutex::new(child.stdin.take())));
        let client = Arc::new(Client::new(input.clone(), local::PEER));
        let output = child.stdout.take().unwrap();
        let (sender, events) = channel();
        let (end, ended) = channel();
        let reader = Arc::clone(&client);
        std::thread::spawn(move || {
            reader.read(output, move |event| {
                let _ = sender.send(event);
            });
            let _ = end.send(());
        });
        Self {
            child,
            input,
            client,
            events,
            ended,
        }
    }

    fn call(&self, method: &str, params: Value) -> Result<Value, String> {
        self.client.call(method, params, CALL_LIMIT)
    }

    /// The exit of the daemon, which must come by itself.
    fn exit(&mut self) -> std::process::ExitStatus {
        let deadline = Instant::now() + WAIT;
        loop {
            if let Some(status) = self.child.try_wait().unwrap() {
                return status;
            }
            assert!(
                Instant::now() < deadline,
                "orcharness-kerneld does not stop"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

#[test]
fn a_window_calls_the_daemon_it_started_on_its_standard_streams() {
    let dir = tempfile::tempdir().unwrap();
    let data = offline_data(dir.path());
    let daemon = Daemon::start(&data);

    let version = daemon.call("server_version", Value::Null).unwrap();
    let version = version.as_str().unwrap();
    assert!(
        version.starts_with(&format!("{}+", orcharness_kernel_core::VERSION)),
        "{version}"
    );
    let methods = daemon.call("server_methods", Value::Null).unwrap();
    assert!(methods.to_string().contains("harness_start"), "{methods}");

    let snapshot = daemon.call("subscribe", Value::Null).unwrap();
    assert_eq!(snapshot["tasks"], json!([]), "{snapshot}");
    assert_eq!(snapshot["cards"], json!([]), "{snapshot}");
    let status = daemon.call("harness_status", Value::Null).unwrap();
    assert_eq!(status["available"], true, "{status}");
    assert_ne!(status["sandbox"], "host");
    let engines = daemon.call("harness_engines", Value::Null).unwrap();
    assert!(engines.is_array(), "{engines}");

    // An error is the call's own, in its line, and the next call is answered.
    let refused = daemon.call("harness_no_such_method", Value::Null);
    assert!(refused.is_err(), "{refused:?}");
    assert!(daemon.call("server_version", Value::Null).is_ok());
    // Nothing was pushed: no task ran, and stdout carried answers only.
    assert!(daemon.events.try_iter().next().is_none());

    // No socket and no second harness on these data while it runs.
    assert!(!local::socket(&data).exists());
    assert!(local::hold_in_process(&data).unwrap().is_none());

    // Windows never resets: no reset or host lock beside the data, where the default
    // `C:\orcharness` would have put them at the drive root.
    if cfg!(windows) {
        let beside: Vec<String> = std::fs::read_dir(dir.path())
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|name| name.contains(".reset"))
            .collect();
        assert!(beside.is_empty(), "{beside:?}");
    }
}

#[test]
fn the_daemon_ends_with_its_standard_input() {
    let dir = tempfile::tempdir().unwrap();
    let data = offline_data(dir.path());
    let mut daemon = Daemon::start(&data);
    assert!(daemon.call("harness_status", Value::Null).is_ok());

    // The window is gone: its end of stdin closes.
    drop(daemon.input.0.lock().unwrap().take());
    let status = daemon.exit();
    assert!(status.success(), "{status}");
    daemon.ended.recv_timeout(WAIT).unwrap();
    // The data are free again for a window's own harness.
    let deadline = Instant::now() + WAIT;
    while local::hold_in_process(&data).unwrap().is_none() {
        assert!(Instant::now() < deadline, "lock kept after the exit");
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn an_idle_daemon_stops_when_asked_after_answering() {
    let dir = tempfile::tempdir().unwrap();
    let data = offline_data(dir.path());
    let mut daemon = Daemon::start(&data);
    assert_eq!(daemon.call("server_shutdown", Value::Null), Ok(Value::Null));
    let status = daemon.exit();
    assert!(status.success(), "{status}");
}

#[test]
fn a_second_daemon_on_the_same_data_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let data = offline_data(dir.path());
    let first = Daemon::start(&data);
    assert!(first.call("harness_status", Value::Null).is_ok());

    let second = Command::new(ORCHARNESS_KERNELD)
        .arg(local::STDIO_ARG)
        .arg("--data")
        .arg(&data)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .unwrap();
    assert!(!second.status.success());
    assert!(second.stdout.is_empty());
    let error = String::from_utf8_lossy(&second.stderr);
    assert!(error.contains("already open"), "{error}");
    // The first one never noticed.
    assert!(first.call("harness_status", Value::Null).is_ok());
}
