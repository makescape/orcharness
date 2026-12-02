//! A daemon's side of the lines: one thread per client and per call, the calls of
//! [`crate::rpc`], plus what belongs to a connection (`subscribe`) or to the daemon
//! (`server_version`, `server_shutdown`).
//!
//! The clients come on a Unix socket, or there is a single one on the daemon's own
//! standard streams ([`Daemon::serve_stdio`]): the only way in on Windows, where the
//! process that started the daemon is its window and its end is the daemon's.
use super::gate::{Gate, BUSY};
use super::outbox::Outbox;
use super::STARTS_WORK;
use crate::rpc::{dispatch, dispatch_client, Request, Response};
use crate::HarnessHost;
use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Read, Write};
#[cfg(unix)]
use std::net::Shutdown;
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
#[cfg(unix)]
use std::os::unix::net::{UnixListener, UnixStream};
#[cfg(unix)]
use std::path::Path;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;
use termorcharness_rpc::methods::{
    SERVER_METHODS, SERVER_SHUTDOWN, SERVER_SHUTDOWN_FOR_UPDATE, SERVER_VERSION, SUBSCRIBE,
};
use termorcharness_rpc::Event;

/// A writer stuck on a client that reads nothing ends instead of living on.
const WRITE_TIMEOUT: Duration = Duration::from_secs(30);
/// Lines a client may fall behind by before it is dropped: some seconds of deltas.
#[cfg(unix)]
const QUEUE: usize = 1024;
/// The same for the single client of the standard streams, which cannot come back:
/// far more room, since falling behind there ends the daemon.
const STDIO_QUEUE: usize = 16 * 1024;
/// How often a daemon looks for its socket ([`Daemon::watch_socket`]).
#[cfg(unix)]
const SOCKET_CHECK: Duration = Duration::from_secs(1);
/// Milliseconds between two looks instead of [`SOCKET_CHECK`]: tests shorten it.
#[cfg(unix)]
const SOCKET_CHECK_ENV: &str = "TERMORCHARNESSD_SOCKET_CHECK_MS";

#[cfg(unix)]
fn socket_check() -> Duration {
    std::env::var(SOCKET_CHECK_ENV)
        .ok()
        .and_then(|ms| ms.parse().ok())
        .map_or(SOCKET_CHECK, Duration::from_millis)
}

/// How long a shutdown waits for a start already in flight.
const SHUTDOWN_WAIT: Duration = Duration::from_secs(30);
/// As long as a write may take, so a slow answer is not taken for a lost one.
const FLUSH_TIMEOUT: Duration = Duration::from_secs(35);
const UNANSWERED: &str = "arrêt abandonné : la réponse n’a pas pu être envoyée";

/// A writer whose every write is timed: once one has waited longer than its limit, a
/// watchdog calls `stalled`. The standard streams have no write timeout of their own.
struct Watched<W> {
    inner: W,
    /// When the write in progress started, in ms since `epoch`; 0 between writes.
    since: Arc<std::sync::atomic::AtomicU64>,
    epoch: std::time::Instant,
}

impl<W: Write> Watched<W> {
    fn spawn(inner: W, limit: Duration, stalled: impl Fn() + Send + 'static) -> Self {
        let since = Arc::new(std::sync::atomic::AtomicU64::new(0));
        let epoch = std::time::Instant::now();
        let watched = Arc::clone(&since);
        std::thread::spawn(move || loop {
            std::thread::sleep(Duration::from_millis(500));
            let started = watched.load(std::sync::atomic::Ordering::SeqCst);
            let now = epoch.elapsed().as_millis() as u64;
            if started != 0 && now.saturating_sub(started) > limit.as_millis() as u64 {
                stalled();
                return;
            }
        });
        Self {
            inner,
            since,
            epoch,
        }
    }

    fn timed<T>(&mut self, write: impl FnOnce(&mut W) -> std::io::Result<T>) -> std::io::Result<T> {
        let now = (self.epoch.elapsed().as_millis() as u64).max(1);
        self.since.store(now, std::sync::atomic::Ordering::SeqCst);
        let result = write(&mut self.inner);
        self.since.store(0, std::sync::atomic::Ordering::SeqCst);
        result
    }
}

impl<W: Write> Write for Watched<W> {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.timed(|inner| inner.write(bytes))
    }
    fn flush(&mut self) -> std::io::Result<()> {
        self.timed(|inner| inner.flush())
    }
}

pub struct Daemon {
    host: HarnessHost,
    gate: Gate,
    /// Answered to `server_version`: the build, so a newer window may replace it.
    version: String,
    /// Removed at shutdown, so the next start does not find a dead socket. `None`
    /// for the daemon of the standard streams.
    socket: Option<PathBuf>,
    /// The factory reset calls under way, each from its start until its answer is
    /// written: a reset moves the data folder, socket included, and
    /// [`Daemon::watch_socket`] must not take that for a removed folder. Each call
    /// releases its own hold only, so a call refused beside another one under way
    /// never lets the watcher back during the other's purge.
    resetting: AtomicUsize,
}

/// Binds `path` for this user only: 0600, in a directory that is already private.
/// A socket left by a dead daemon is removed first; only the lock holder calls this.
#[cfg(unix)]
pub fn bind(path: &Path) -> std::io::Result<UnixListener> {
    let _ = std::fs::remove_file(path);
    let listener = UnixListener::bind(path)?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    Ok(listener)
}

/// The outbox of a client: closing it shuts the connection, so the window reloads.
#[cfg(unix)]
pub fn outbox_of(stream: &UnixStream) -> std::io::Result<Outbox> {
    super::widen_buffers(stream);
    let out = stream.try_clone()?;
    let control = stream.try_clone()?;
    out.set_write_timeout(Some(WRITE_TIMEOUT))?;
    Ok(Outbox::spawn(out, QUEUE, move || {
        let _ = control.shutdown(Shutdown::Both);
    }))
}

impl Daemon {
    pub fn new(host: HarnessHost, version: String, socket: PathBuf) -> Arc<Self> {
        Arc::new(Self {
            host,
            gate: Gate::default(),
            version,
            socket: Some(socket),
            resetting: AtomicUsize::new(0),
        })
    }

    /// A daemon without socket, for [`Daemon::serve_stdio`].
    pub fn without_socket(host: HarnessHost, version: String) -> Arc<Self> {
        Arc::new(Self {
            host,
            gate: Gate::default(),
            version,
            socket: None,
            resetting: AtomicUsize::new(0),
        })
    }

    /// Serves the single client of `input` and `output` until `input` ends: the
    /// process that started the daemon closed it, or died. The caller then exits,
    /// which ends the kernels and the engines as a killed daemon does. A client that
    /// reads nothing, or too slowly for too long, ends the process the same way: it
    /// has no other connection to come back on, and the journal keeps what it missed.
    pub fn serve_stdio(
        self: &Arc<Self>,
        input: impl Read,
        output: impl Write + Send + 'static,
    ) -> Result<(), String> {
        let client = self
            .host
            .ready_ref()
            .and_then(|ready| ready.reset.client())?;
        // A client that stops reading may leave a write blocked with nothing more queued: the
        // watchdog ends the process once one write has waited too long, so the data lock goes.
        let output = Watched::spawn(output, WRITE_TIMEOUT, || std::process::exit(1));
        let out = Outbox::spawn(output, STDIO_QUEUE, || std::process::exit(1));
        self.read(input, &out, &Arc::new(client));
        Ok(())
    }

    /// Its socket gone (its data folder removed, a test's temporary one among them), no
    /// window can ever reach this daemon again: it exits, and its kernels and engines see
    /// their pipes close, instead of running on with nobody to answer. Only the daemon
    /// removes its own socket otherwise, right before it exits (`instance::claim`), and a
    /// factory reset moves it with the data folder until its answer is sent.
    #[cfg(unix)]
    pub fn watch_socket(self: &Arc<Self>) {
        let Some(path) = self.socket.clone() else {
            return;
        };
        let daemon = Arc::clone(self);
        let check = socket_check();
        std::thread::spawn(move || loop {
            std::thread::sleep(check);
            let gone = std::fs::symlink_metadata(&path)
                .is_err_and(|error| error.kind() == std::io::ErrorKind::NotFound);
            // Read after the look: the reset raises it before it moves the socket.
            if gone && daemon.resetting.load(Ordering::SeqCst) == 0 {
                eprintln!("termorcharnessd : socket {} disparu, arrêt", path.display());
                std::process::exit(0);
            }
        });
    }

    /// Serves every client until the process ends.
    #[cfg(unix)]
    pub fn listen(self: &Arc<Self>, listener: UnixListener) {
        for stream in listener.incoming().flatten() {
            let daemon = Arc::clone(self);
            // Register synchronously: a reset cannot miss an accepted connection.
            let Ok(client) = self.host.ready_ref().and_then(|ready| ready.reset.client()) else {
                continue;
            };
            std::thread::spawn(move || daemon.serve(stream, Arc::new(client)));
        }
    }

    #[cfg(unix)]
    fn serve(self: Arc<Self>, stream: UnixStream, client: Arc<crate::reset::gate::Client>) {
        let Ok(out) = outbox_of(&stream) else {
            return;
        };
        self.read(stream, &out, &client);
    }

    /// The calls of one client, a line each, until its end of the connection closes.
    fn read(
        self: &Arc<Self>,
        input: impl Read,
        out: &Outbox,
        client: &Arc<crate::reset::gate::Client>,
    ) {
        for line in BufReader::new(input).lines() {
            let Ok(line) = line else { return };
            let Ok(request) = serde_json::from_str::<Request>(&line) else {
                continue;
            };
            // A call may wait on an engine: it never blocks the next one.
            let (daemon, out) = (Arc::clone(self), out.clone());
            let client = Arc::clone(client);
            std::thread::spawn(move || daemon.handle(&out, request, &client));
        }
    }

    fn remove_socket(&self) {
        if let Some(socket) = &self.socket {
            let _ = std::fs::remove_file(socket);
        }
    }

    fn handle(&self, out: &Outbox, request: Request, client: &crate::reset::gate::Client) {
        let outcome = match request.method.as_str() {
            SERVER_VERSION => Ok(json!(self.version)),
            SERVER_METHODS => Ok(termorcharness_rpc::methods::declared()),
            // The newest window takes the events; the journal repairs what another missed.
            SUBSCRIBE => {
                let sink = out.clone();
                self.host
                    .subscribe(move |update| {
                        sink.send(&Event {
                            event: json!(update),
                        })
                    })
                    .and_then(|snapshot| serde_json::to_value(snapshot).map_err(|e| e.to_string()))
            }
            SERVER_SHUTDOWN | SERVER_SHUTDOWN_FOR_UPDATE => self.shutdown(out, request.id),
            "harness_factory_reset" => return self.factory_reset(out, request, client),
            method if STARTS_WORK.contains(&method) => self
                .gate
                .enter()
                .and_then(|_work| dispatch(&self.host, method, request.params)),
            method => dispatch_client(&self.host, method, request.params, client),
        };
        out.send(&Response::of(request.id, outcome));
    }

    /// The successful reset reply must reach the desktop before this daemon exits.
    fn factory_reset(&self, out: &Outbox, request: Request, client: &crate::reset::gate::Client) {
        self.resetting.fetch_add(1, Ordering::SeqCst);
        let outcome = self.reset(request.params, client).and_then(|(report, _reservation)| {
            if !out.send(&Response::of(request.id, Ok(report))) || !out.flush(FLUSH_TIMEOUT) {
                return Err("réinitialisation effectuée mais réponse non envoyée : redémarre termorcharness pour reprendre".into());
            }
            self.remove_socket();
            std::process::exit(0);
        });
        // Refused or failed: its answer written first, then this call's hold released; a
        // socket gone from there on ends the daemon again once no other reset holds it.
        out.send(&Response::of(request.id, outcome));
        out.flush(FLUSH_TIMEOUT);
        self.resetting.fetch_sub(1, Ordering::SeqCst);
    }

    fn reset(
        &self,
        params: Value,
        client: &crate::reset::gate::Client,
    ) -> Result<(Value, super::gate::Reservation<'_>), String> {
        let request = serde_json::from_value(params).map_err(crate::rpc::invalid_params)?;
        let (report, reservation) = self.host.reset_from_daemon(request, client, |deadline| {
            // The host has admitted reset, persisted its manifest and cancelled
            // helpers. Both gates and host shutdown share the remaining 30 s.
            self.gate
                .reserve(deadline.saturating_duration_since(std::time::Instant::now()))
        })?;
        let report = serde_json::to_value(report).map_err(|e| e.to_string())?;
        Ok((report, reservation))
    }

    /// Never while agents work: refused, and the daemon goes on.
    fn shutdown(&self, out: &Outbox, id: u64) -> Result<Value, String> {
        // Reserved before the check, so no start slips between it and the exit.
        let _reservation = self.gate.reserve(SHUTDOWN_WAIT)?;
        // Job wakes enter the host directly, outside the RPC gate.
        let _host_reservation = self.host.reserve_update()?;
        if self.host.has_running_tasks()? {
            return Err(BUSY.into());
        }
        // The window starts the new build on this answer: unwritten, the daemon stays.
        if !out.send(&Response::of(id, Ok(Value::Null))) || !out.flush(FLUSH_TIMEOUT) {
            return Err(UNANSWERED.into());
        }
        self.remove_socket();
        // Kernels see their pipe close and end their process group; engines see the
        // end of their stdin.
        std::process::exit(0);
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::io::Read;
    use std::time::Instant;

    #[cfg(not(feature = "server"))]
    #[test]
    fn daemon_reset_refused_for_other_clients_does_not_cancel_helpers() {
        let root = tempfile::tempdir().unwrap();
        let data = root.path().join("data");
        let daemon = Daemon::new(
            HarnessHost::open(data.clone()),
            "test".into(),
            data.join("termorcharnessd.sock"),
        );
        let ready = daemon.host.ready_ref().unwrap();
        let caller = ready.reset.client().unwrap();
        let _other = ready.reset.client().unwrap();
        let (login, _codes) = crate::accounts::Login::new();
        let login = Arc::new(login);
        ready.logins.lock().unwrap().insert(
            "claude:default".into(),
            crate::logins::AccountOp::SignIn(Arc::clone(&login)),
        );
        let error = daemon
            .reset(json!({"dataDir": data}), &caller)
            .err()
            .unwrap();
        assert!(
            error.contains("1 autre(s) client(s) connecté(s)"),
            "{error}"
        );
        assert!(!login.is_cancelled());
        assert!(!ready
            .install_cancelled
            .load(std::sync::atomic::Ordering::Acquire));
        assert!(ready.reset.enter().is_ok());
        assert!(daemon.gate.enter().is_ok());
    }

    #[cfg(not(feature = "server"))]
    #[test]
    fn daemon_reset_cancels_a_login_waiting_for_the_browser_before_draining() {
        let root = tempfile::tempdir().unwrap();
        let data = root.path().join("data");
        let host = HarnessHost::open(data.clone());
        *host.ready_ref().unwrap().reset_login.lock().unwrap() = Some(|data, login| {
            let runtime = data.join("runtime");
            std::fs::create_dir_all(&runtime).unwrap();
            let mut child = std::process::Command::new("/bin/sleep")
                .arg("60")
                .spawn()
                .unwrap();
            std::fs::write(runtime.join("login-child"), child.id().to_string()).unwrap();
            login.set_url("https://claude.ai/login");
            let deadline = Instant::now() + Duration::from_secs(5);
            while !login.is_cancelled() && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(2));
            }
            child.kill().unwrap();
            child.wait().unwrap();
            assert!(login.is_cancelled(), "reset did not cancel browser login");
            // Admission must cover child termination and the final disk write.
            std::fs::write(runtime.join("login-reaped"), "done").unwrap();
            Ok(crate::accounts::LoginEnd::Cancelled)
        });
        let daemon = Daemon::new(host, "test".into(), data.join("termorcharnessd.sock"));
        let client = daemon.host.ready_ref().unwrap().reset.client().unwrap();
        let (server, reader) = UnixStream::pair().unwrap();
        reader
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let out = outbox_of(&server).unwrap();
        std::thread::scope(|scope| {
            let login = scope.spawn(|| {
                daemon.handle(
                    &out,
                    Request {
                        id: 1,
                        method: "harness_login".into(),
                        params: json!({"provider": "claude"}),
                    },
                    &client,
                );
            });
            let deadline = Instant::now() + Duration::from_secs(5);
            while daemon
                .host
                .login_url("claude", &Default::default())
                .ok()
                .flatten()
                .is_none()
            {
                assert!(
                    Instant::now() < deadline,
                    "login never reached browser wait"
                );
                std::thread::sleep(Duration::from_millis(2));
            }
            let pid: libc::pid_t = std::fs::read_to_string(data.join("runtime/login-child"))
                .unwrap()
                .parse()
                .unwrap();
            let began = Instant::now();
            // Exercise the production reset path without exiting the test process.
            let (report, reservation) = daemon.reset(json!({"dataDir": data}), &client).unwrap();
            assert!(began.elapsed() < Duration::from_secs(5));
            assert_eq!(report["phasesDone"].as_array().unwrap().len(), 7);
            assert!(!data.exists());
            assert_eq!(unsafe { libc::kill(pid, 0) }, -1, "login child not reaped");
            assert_eq!(
                daemon.gate.enter().err().as_deref(),
                Some(super::super::gate::STOPPING)
            );
            login.join().unwrap();
            let mut line = String::new();
            BufReader::new(reader).read_line(&mut line).unwrap();
            let response: Value = serde_json::from_str(&line).unwrap();
            assert_eq!(response, json!({"id": 1, "result": "cancelled"}));
            drop(reservation);
        });
    }

    #[test]
    fn a_client_that_reads_nothing_is_disconnected() {
        let (server, mut client) = UnixStream::pair().unwrap();
        let out = outbox_of(&server).unwrap();
        let line = "x".repeat(4 * 1024);
        let began = Instant::now();
        let mut sent = 0;
        while out.send(&line) {
            sent += 1;
            assert!(sent < 100_000, "never disconnected");
        }
        assert!(began.elapsed() < Duration::from_secs(5));
        // The connection is shut: the client reads what was written, then the end.
        let mut rest = Vec::new();
        client.read_to_end(&mut rest).unwrap();
    }

    #[test]
    fn the_socket_is_the_user_s_alone() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("d.sock");
        std::fs::write(&path, b"left by a dead daemon").unwrap();
        let _listener = bind(&path).unwrap();
        let mode = std::fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
        assert!(UnixStream::connect(&path).is_ok());
    }
}

#[cfg(test)]
mod watched_tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::mpsc::{channel, Receiver};

    /// Blocks every write until told, as a pipe nobody reads.
    struct Stuck(Receiver<()>);

    impl Write for Stuck {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            let _ = self.0.recv();
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn a_write_that_waits_too_long_trips_the_watchdog_and_a_prompt_one_does_not() {
        let (release, stuck) = channel();
        let tripped = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&tripped);
        let mut out = Watched::spawn(Stuck(stuck), Duration::from_millis(300), move || {
            flag.store(true, Ordering::SeqCst)
        });
        let writer = std::thread::spawn(move || out.write_all(b"x"));
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while !tripped.load(Ordering::SeqCst) {
            assert!(std::time::Instant::now() < deadline, "watchdog never fired");
            std::thread::sleep(Duration::from_millis(20));
        }
        release.send(()).unwrap();
        writer.join().unwrap().unwrap();

        let quiet = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&quiet);
        let mut out = Watched::spawn(Vec::new(), Duration::from_millis(300), move || {
            flag.store(true, Ordering::SeqCst)
        });
        for _ in 0..50 {
            out.write_all(b"line\n").unwrap();
        }
        std::thread::sleep(Duration::from_millis(1200));
        assert!(!quiet.load(Ordering::SeqCst));
    }
}
