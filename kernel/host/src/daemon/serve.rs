//! A daemon's side of the lines: one thread per client and per call, the calls of
//! [`crate::rpc`], plus what belongs to a connection (`subscribe`) or to the daemon
//! (`server_version`, `server_shutdown`).
//!
//! The clients come on a Unix socket, or there is a single one on the daemon's own
//! standard streams ([`Daemon::serve_stdio`]): the only way in on Windows, where the
//! process that started the daemon is its window and its end is the daemon's.
use super::gate::{Gate, Reservation, BUSY};
use super::outbox::Outbox;
use super::STARTS_WORK;
use crate::reset::UpdateReservation;
use crate::rpc::{dispatch_client, dispatch_on_connection, Request, Response};
use crate::HarnessHost;
use orcharness_rpc::methods::{
    SERVER_METHODS, SERVER_SHUTDOWN, SERVER_SHUTDOWN_FOR_UPDATE, SERVER_VERSION, SUBSCRIBE,
};
use orcharness_rpc::Event;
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
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// A writer stuck on a client that reads nothing ends instead of living on.
const WRITE_TIMEOUT: Duration = Duration::from_secs(30);
/// Lines a client may fall behind by before it is dropped: some seconds of deltas.
#[cfg(unix)]
const QUEUE: usize = 1024;
/// The same for the single client of the standard streams, which cannot come back:
/// far more room, since falling behind there ends the daemon.
const STDIO_QUEUE: usize = 16 * 1024;
/// How long a shutdown waits for a start already in flight.
const SHUTDOWN_WAIT: Duration = Duration::from_secs(30);
/// Enough for a killed installer to be reaped and its preparation to unwind.
const PYTHON_STOP_WAIT: Duration = Duration::from_secs(2);
/// As long as a write may take, so a slow answer is not taken for a lost one.
const FLUSH_TIMEOUT: Duration = Duration::from_secs(35);
const UNANSWERED: &str = "stop abandoned: the answer could not be sent";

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

/// Serves one harness to daemon clients and coordinates shutdown.
pub struct Daemon {
    host: HarnessHost,
    gate: Gate,
    /// Claimed in wire order, before a reset can be passed to another thread.
    resetting: std::sync::Mutex<bool>,
    /// Answered to `server_version`: the build, so a newer window may replace it.
    version: String,
    /// Removed at shutdown, so the next start does not find a dead socket. `None`
    /// for the daemon of the standard streams.
    socket: Option<PathBuf>,
}

/// Exits once the stdio MCP servers a stop left to end aside got their whole shutdown
/// sequence (bounded): one that ignores the end of its input, and what it started,
/// would otherwise outlive the daemon.
pub(crate) fn exit_after_cleanups() -> ! {
    use orcharness_kernel_core::mcp::{finish_cleanups, EXIT_CLEANUP_LIMIT};
    finish_cleanups(EXIT_CLEANUP_LIMIT);
    crate::reset::gate::release_on_exit();
    std::process::exit(0);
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
    /// Creates a daemon for this host and records the socket it owns.
    pub fn new(host: HarnessHost, version: String, socket: PathBuf) -> Arc<Self> {
        Arc::new(Self {
            host,
            gate: Gate::default(),
            resetting: std::sync::Mutex::default(),
            version,
            socket: Some(socket),
        })
    }

    /// A daemon without socket, for [`Daemon::serve_stdio`].
    pub fn without_socket(host: HarnessHost, version: String) -> Arc<Self> {
        Arc::new(Self {
            host,
            gate: Gate::default(),
            resetting: std::sync::Mutex::default(),
            version,
            socket: None,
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
        // EOF stops this dedicated daemon, including the Python installer.
        let ready = self.host.ready_ref()?;
        ready.harness.shutdown_session_titles();
        ready.reset.stop_python(Instant::now() + PYTHON_STOP_WAIT)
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
        let disconnected = Arc::new(AtomicBool::new(false));
        for line in BufReader::new(input).lines() {
            let Ok(line) = line else { break };
            let Ok(request) = serde_json::from_str::<Request>(&line) else {
                continue;
            };
            if request.method == "harness_factory_reset" {
                let mut busy = self.resetting.lock().unwrap_or_else(|p| p.into_inner());
                if *busy {
                    // Queue the refusal here, before the successful reset can
                    // flush this connection and terminate all worker threads.
                    out.send(&Response::of(
                        request.id,
                        Err("a reset is already running".into()),
                    ));
                    continue;
                }
                *busy = true;
            }
            // A call may wait on an engine: it never blocks the next one.
            let (daemon, out) = (Arc::clone(self), out.clone());
            let client = Arc::clone(client);
            let disconnected = disconnected.clone();
            std::thread::spawn(move || daemon.handle(&out, request, &client, disconnected));
        }
        disconnected.store(true, Ordering::SeqCst);
        self.host.cancel_disconnected_logins(&disconnected);
        if let Ok(ready) = self.host.ready_ref() {
            ready
                .hub
                .unsubscribe(std::ptr::from_ref(client.as_ref()) as usize);
            ready.client_servers.leave(&disconnected);
        }
    }

    fn remove_socket(&self) {
        if let Some(socket) = &self.socket {
            let _ = std::fs::remove_file(socket);
        }
    }

    fn handle(
        &self,
        out: &Outbox,
        request: Request,
        client: &crate::reset::gate::Client,
        disconnected: Arc<AtomicBool>,
    ) {
        let outcome = match request.method.as_str() {
            SERVER_VERSION => Ok(json!(self.version)),
            SERVER_METHODS => Ok(orcharness_rpc::methods::declared()),
            // Every connection gets the events, its own subscription replaced when it
            // subscribes again. Its key is its client's address, unique while it is connected.
            SUBSCRIBE => {
                let sink = out.clone();
                let params = if request.params.is_null() {
                    Ok(orcharness_rpc::session::SessionList::default())
                } else {
                    serde_json::from_value(request.params).map_err(crate::rpc::invalid_params)
                };
                params.and_then(|params| {
                    let client_key = std::ptr::from_ref(client) as usize;
                    let connection = Arc::clone(&disconnected);
                    let result = self
                        .host
                        .subscribe_with_archived(
                            client_key,
                            params.include_archived.unwrap_or_default(),
                            move |update| {
                                !connection.load(Ordering::SeqCst)
                                    && sink.send(&Event {
                                        event: json!(update),
                                    })
                            },
                        )
                        .and_then(|snapshot| {
                            serde_json::to_value(snapshot).map_err(|e| e.to_string())
                        });
                    if disconnected.load(Ordering::SeqCst) {
                        if let Ok(ready) = self.host.ready_ref() {
                            ready.hub.unsubscribe(client_key);
                        }
                    }
                    result
                })
            }
            // It holds servers for as long as it is connected.
            orcharness_rpc::methods::MCP_SERVE => self.host.ready_ref().and_then(|ready| {
                let sink = out.clone();
                let send = move |event| sink.send(&Event { event });
                ready
                    .client_servers
                    .serve(request.params, send, disconnected)
            }),
            orcharness_rpc::methods::MCP_REPLY => self
                .host
                .ready_ref()
                .and_then(|ready| ready.client_servers.reply(request.params)),
            SERVER_SHUTDOWN => self.shutdown(out, request.id, false),
            SERVER_SHUTDOWN_FOR_UPDATE => self.shutdown(out, request.id, true),
            "harness_factory_reset" => return self.factory_reset(out, request, client),
            method if STARTS_WORK.contains(&method) => self.gate.enter().and_then(|_work| {
                dispatch_on_connection(&self.host, method, request.params, Some(disconnected))
            }),
            method => dispatch_client(&self.host, method, request.params, client),
        };
        out.send(&Response::of(request.id, outcome));
    }

    /// The successful reset reply must reach the desktop before this daemon exits.
    fn factory_reset(&self, out: &Outbox, request: Request, client: &crate::reset::gate::Client) {
        let outcome = self
            .reset(request.params, client)
            .and_then(|(report, _reservation)| {
                let _reset = self.resetting.lock().unwrap_or_else(|p| p.into_inner());
                if !out.send(&Response::of(request.id, Ok(report))) || !out.flush(FLUSH_TIMEOUT) {
                    return Err(
                        "reset done but answer not sent: restart orcharness to go on".into(),
                    );
                }
                self.host.ready_ref()?.harness.shutdown_session_titles();
                self.remove_socket();
                exit_after_cleanups();
            });
        out.send(&Response::of(request.id, outcome));
        *self.resetting.lock().unwrap_or_else(|p| p.into_inner()) = false;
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
    fn shutdown(&self, out: &Outbox, id: u64, for_update: bool) -> Result<Value, String> {
        let _reservations = self.prepare_shutdown(for_update)?;
        // The client must receive the reply before the daemon exits.
        if !out.send(&Response::of(id, Ok(Value::Null))) || !out.flush(FLUSH_TIMEOUT) {
            return Err(UNANSWERED.into());
        }
        self.host.ready_ref()?.harness.shutdown_session_titles();
        self.remove_socket();
        // Exit without joining background threads. Kernels see their pipe close
        // and end their process group; engines and stdio MCP servers see the end of
        // their stdin; MCP servers a stop left to end aside end first.
        exit_after_cleanups();
    }

    fn prepare_shutdown(
        &self,
        for_update: bool,
    ) -> Result<(Reservation<'_>, UpdateReservation), String> {
        let reservations = self.reserve_shutdown(for_update)?;
        if !for_update {
            self.host
                .ready_ref()?
                .reset
                .stop_python(Instant::now() + PYTHON_STOP_WAIT)?;
        }
        Ok(reservations)
    }

    fn reserve_shutdown(
        &self,
        for_update: bool,
    ) -> Result<(Reservation<'_>, UpdateReservation), String> {
        // Reserved before the check, so no start slips between it and the exit.
        let reservation = self.gate.reserve(SHUTDOWN_WAIT)?;
        // Job wakes enter the host directly, outside the RPC gate.
        let host_reservation = self.host.ready_ref()?.reset.reserve_stop(for_update)?;
        if self.host.has_running_tasks()? {
            return Err(BUSY.into());
        }
        Ok((reservation, host_reservation))
    }
}

#[cfg(test)]
mod shutdown_tests {
    use super::*;
    use std::sync::mpsc::channel;

    #[cfg(unix)]
    #[test]
    fn only_closing_the_client_that_started_a_provider_login_cancels_it() {
        let root = tempfile::tempdir().unwrap();
        let host = HarnessHost::open(root.path().join("data"));
        *host.ready_ref().unwrap().reset_login.lock().unwrap() = Some(|_, login| {
            login.set_device_code("https://accounts.x.ai/device", "TEST-123");
            let deadline = Instant::now() + Duration::from_secs(5);
            while !login.is_cancelled() && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(5));
            }
            assert!(login.is_cancelled());
            login.set_url("https://accounts.x.ai/late");
            assert!(login.url().is_none());
            Ok(crate::accounts::LoginEnd::Cancelled)
        });
        let daemon = Daemon::new(host, "test".into(), root.path().join("test.sock"));
        let open = || {
            let (server, window) = UnixStream::pair().unwrap();
            let client = daemon.host.ready_ref().unwrap().reset.client().unwrap();
            let server_daemon = daemon.clone();
            let reading = std::thread::spawn(move || server_daemon.serve(server, Arc::new(client)));
            (window, reading)
        };
        let (mut owner, reading) = open();
        let params = json!({"provider":"grok","loginMethod":"device"});
        writeln!(
            owner,
            "{}",
            json!({"id":1, "method":"harness_login", "params":params})
        )
        .unwrap();
        let code = || {
            daemon
                .host
                .login_device_code("grok", &Default::default())
                .unwrap()
        };
        let deadline = Instant::now() + Duration::from_secs(3);
        while code().is_none() {
            assert!(
                Instant::now() < deadline,
                "login never published the device code"
            );
            std::thread::sleep(Duration::from_millis(5));
        }
        let (other, second) = open();
        drop(other);
        second.join().unwrap();
        assert!(code().is_some());
        drop(owner);
        reading.join().unwrap();
        let deadline = Instant::now() + Duration::from_secs(2);
        while daemon.host.provider_busy("grok").unwrap() {
            assert!(
                Instant::now() < deadline,
                "orphan login kept its reservation"
            );
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(code().is_none());
        // A request thread may run only after the connection already closed.
        let result = dispatch_on_connection(
            &daemon.host,
            "harness_login",
            params,
            Some(Arc::new(AtomicBool::new(true))),
        )
        .unwrap();
        assert_eq!(result, json!("cancelled"));
        assert!(!daemon.host.provider_busy("grok").unwrap());
    }

    /// It closes its side and reads until the end: the daemon keeps nothing of its connection.
    #[cfg(unix)]
    #[test]
    fn a_client_that_held_servers_reads_the_end_of_its_connection() {
        use orcharness_kernel_core::mcp::ClientServers;

        let root = tempfile::tempdir().unwrap();
        let host = HarnessHost::open(root.path().join("data"));
        let daemon = Daemon::new(host, "test".into(), root.path().join("test.sock"));
        let offer = |server: &str| {
            let (stream, mut window) = UnixStream::pair().unwrap();
            let client = daemon.host.ready_ref().unwrap().reset.client().unwrap();
            let serving = daemon.clone();
            std::thread::spawn(move || serving.serve(stream, Arc::new(client)));
            let params = json!({ "servers": [server] });
            let request = json!({ "id": 1, "method": "harness_mcp_serve", "params": params });
            writeln!(window, "{request}").unwrap();
            window
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            let mut answer = String::new();
            let mut lines = BufReader::new(window.try_clone().unwrap());
            lines.read_line(&mut answer).unwrap();
            assert!(answer.contains("\"protocol\":1"), "{answer}");
            window
        };
        let leave = |mut window: UnixStream| {
            window.shutdown(Shutdown::Write).unwrap();
            let mut rest = Vec::new();
            let ended = window.read_to_end(&mut rest);
            assert!(ended.is_ok(), "never the end: {ended:?}");
        };
        let held = || daemon.host.ready_ref().unwrap().client_servers.names();
        leave(offer("window"));
        assert!(held().is_empty());

        // The first of two leaves: what the second offered since stays.
        let (first, second) = (offer("window"), offer("browser"));
        leave(first);
        assert_eq!(held(), ["browser"]);
        // An offer read once its connection ended takes nobody's place.
        let ended = Arc::new(AtomicBool::new(true));
        let servers = &daemon.host.ready_ref().unwrap().client_servers;
        let late = servers.serve(json!({ "servers": ["late"] }), |_| true, ended);
        assert!(late.is_err());
        assert_eq!(held(), ["browser"]);
        leave(second);
        assert!(held().is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn closing_a_client_during_mcp_login_releases_its_callback_port() {
        use std::net::TcpListener;

        let dir = tempfile::tempdir().unwrap();
        let host = HarnessHost::open(dir.path().join("data"));
        let authorization = TcpListener::bind("127.0.0.1:0").unwrap();
        let callback = TcpListener::bind("127.0.0.1:0").unwrap();
        let callback_address = callback.local_addr().unwrap();
        drop(callback);
        let base = format!("http://{}", authorization.local_addr().unwrap());
        host.add_mcp_server(
            "slow",
            &json!({
                "type": "remote",
                "url": format!("{base}/mcp"),
                "oauth": {
                    "client_id": "synthetic",
                    "callback_port": callback_address.port(),
                    "auth_server_metadata_url": format!("{base}/metadata"),
                },
            }),
        )
        .unwrap();

        let daemon = Daemon::new(host, "test".into(), dir.path().join("test.sock"));
        let client = daemon.host.ready_ref().unwrap().reset.client().unwrap();
        let (server, mut window) = UnixStream::pair().unwrap();
        let daemon_server = daemon.clone();
        let reading = std::thread::spawn(move || daemon_server.serve(server, Arc::new(client)));
        writeln!(
            window,
            "{}",
            json!({
                "id": 1, "method": "harness_mcp_login", "params": { "name": "slow" },
            })
        )
        .unwrap();

        authorization.set_nonblocking(true).unwrap();
        let accept = |until| loop {
            match authorization.accept() {
                Ok((stream, _)) => break Some(stream),
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {}
                Err(error) => panic!("fake OAuth server: {error}"),
            }
            if Instant::now() >= until {
                break None;
            }
            std::thread::sleep(Duration::from_millis(5));
        };
        let mut probe = accept(Instant::now() + Duration::from_secs(5)).unwrap();
        assert!(
            TcpListener::bind(callback_address).is_err(),
            "the start owns the callback port"
        );
        drop(window);
        reading.join().unwrap();

        // Let an uncancellable start finish discovery. Its callback would stay bound.
        let _ = probe.write_all(
            b"HTTP/1.1 401 Unauthorized\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
        );
        drop(probe);
        if let Some(mut metadata) = accept(Instant::now() + Duration::from_millis(500)) {
            let body = json!({
                "issuer": base,
                "authorization_endpoint": format!("{base}/authorize"),
                "token_endpoint": format!("{base}/token"),
                "response_types_supported": ["code"],
            })
            .to_string();
            let _ = write!(metadata,
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
        }
        let deadline = Instant::now() + Duration::from_secs(2);
        while TcpListener::bind(callback_address).is_err() {
            assert!(
                Instant::now() < deadline,
                "the disconnected client's callback is still bound"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    #[cfg(unix)]
    #[test]
    fn plain_shutdown_reaps_the_installer_and_the_next_preparation_succeeds() {
        use orcharness_kernel_python::python_env::{prepare, Index, Recipe};
        use std::fs;
        use std::process::Command;

        let root = tempfile::tempdir().unwrap();
        let base = root.path().join("python3");
        fs::write(&base, r#"#!/bin/sh
set -eu
case "$3" in
    -c) printf '%s\n' '{"implementation":"cpython","version":"3.11.0","minor":"3.11","machine":"test","inVenv":false}' ;;
    venv) mkdir -p "$4/bin"; ln -s "$0" "$4/bin/python3" ;;
    pip)
        control=$(dirname "$(readlink "$0")")
        printf '%s\n' "$PWD" > "$control/work"
        if [ -f "$control/slow" ]; then
            sleep 10 &
            printf '%s\n' "$$" "$!" > "$control/pids.tmp"
            mv "$control/pids.tmp" "$control/pids"
            wait
        fi
        ;;
    *) printf '[]\n' ;;
esac
"#).unwrap();
        fs::set_permissions(&base, fs::Permissions::from_mode(0o700)).unwrap();
        fs::write(root.path().join("slow"), "").unwrap();
        let recipe = Recipe {
            lock: "",
            packages: &[],
            index: Index::Wheels(root.path().into()),
            timeout: Duration::from_secs(10),
        };
        let data = root.path().join("data");
        let daemon = Daemon::without_socket(HarnessHost::open(data.clone()), "test".into());
        let machine = &daemon.host.ready_ref().unwrap().reset;
        let (send, outcome) = channel();
        let (job_data, job_base, job_recipe) = (data.clone(), base.clone(), recipe.clone());
        machine
            .spawn("python-env", move |_| {
                send.send(prepare(&job_data, &job_base, &job_recipe))
                    .unwrap();
            })
            .unwrap();

        let began = Instant::now();
        let pids = loop {
            if let Ok(pids) = fs::read_to_string(root.path().join("pids")) {
                break pids;
            }
            assert!(
                began.elapsed() < Duration::from_secs(5),
                "fake installer did not start"
            );
            std::thread::sleep(Duration::from_millis(10));
        };
        let old_work = fs::read_to_string(root.path().join("work")).unwrap();
        let _shutdown = daemon.prepare_shutdown(false).unwrap();
        assert!(outcome
            .try_recv()
            .unwrap()
            .unwrap_err()
            .to_string()
            .contains("interrupted"));
        let (installer, descendant) = pids.trim().split_once('\n').unwrap();
        let pid = installer.parse::<libc::pid_t>().unwrap();
        // SAFETY: signal zero checks whether the fake installer's PID exists.
        assert_eq!(unsafe { libc::kill(pid, 0) }, -1);
        assert_eq!(
            std::io::Error::last_os_error().raw_os_error(),
            Some(libc::ESRCH)
        );
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            // The orphan may remain as a zombie until PID 1 reaps it.
            let status = Command::new("/bin/ps")
                .args(["-o", "stat=", "-p", descendant])
                .output()
                .unwrap();
            let state = String::from_utf8_lossy(&status.stdout);
            if state.trim().is_empty() || state.trim_start().starts_with('Z') {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "installer descendant still running: {state}"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
        fs::remove_file(root.path().join("slow")).unwrap();
        let prepared = prepare(&data, &base, &recipe).unwrap();
        assert!(prepared.installed);
        assert!(prepared.env.python.is_file());
        assert_ne!(
            fs::read_to_string(root.path().join("work")).unwrap(),
            old_work
        );
        orcharness_kernel_python::python_env::remove(&prepared.env.dir).unwrap();
    }

    #[test]
    fn plain_shutdown_is_admitted_while_python_preparation_is_running() {
        let root = tempfile::tempdir().unwrap();
        let host = HarnessHost::open(root.path().join("data"));
        let daemon = Daemon::without_socket(host, "test".into());
        let machine = &daemon.host.ready_ref().unwrap().reset;
        let (release, wait) = channel::<()>();
        machine
            .spawn("python-env", move |_| {
                let _ = wait.recv();
            })
            .unwrap();

        let update_error = daemon.reserve_shutdown(true).err().unwrap();
        assert!(update_error.contains("Python"), "{update_error}");
        let _reservations = daemon.reserve_shutdown(false).unwrap();
        assert!(daemon.gate.enter().is_err());
        assert!(machine.enter().is_err());
        drop(release);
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
            data.join("orcharness-kerneld.sock"),
        );
        let ready = daemon.host.ready_ref().unwrap();
        let caller = ready.reset.client().unwrap();
        let _other = ready.reset.client().unwrap();
        let login = crate::accounts::Login::default();
        let login = Arc::new(login);
        ready.logins.lock().unwrap().insert(
            "claude:default".into(),
            crate::logins::AccountOp::SignIn(Arc::clone(&login)),
        );
        let error = daemon
            .reset(json!({"dataDir": data}), &caller)
            .err()
            .unwrap();
        assert!(error.contains("1 other client(s) connected"), "{error}");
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
        let daemon = Daemon::new(host, "test".into(), data.join("orcharness-kerneld.sock"));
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
                    Arc::new(AtomicBool::new(false)),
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
