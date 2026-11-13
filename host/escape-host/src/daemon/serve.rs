//! A daemon's side of the socket: one thread per client and per call, the calls of
//! [`crate::rpc`], plus what belongs to a connection (`subscribe`) or to the daemon
//! (`server_version`, `server_shutdown`).
use super::gate::{Gate, BUSY};
use super::outbox::Outbox;
use super::STARTS_WORK;
use crate::rpc::{dispatch, Request, Response};
use crate::HarnessHost;
use escape_rpc::methods::{SERVER_SHUTDOWN, SERVER_VERSION, SUBSCRIBE};
use escape_rpc::Event;
use serde_json::{json, Value};
use std::io::{BufRead, BufReader};
use std::net::Shutdown;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

/// A writer stuck on a client that reads nothing ends instead of living on.
const WRITE_TIMEOUT: Duration = Duration::from_secs(30);
/// Lines a client may fall behind by before it is dropped: some seconds of deltas.
const QUEUE: usize = 1024;
/// How long a shutdown waits for a start already in flight.
const SHUTDOWN_WAIT: Duration = Duration::from_secs(30);
/// As long as a write may take, so a slow answer is not taken for a lost one.
const FLUSH_TIMEOUT: Duration = Duration::from_secs(35);
const UNANSWERED: &str = "arrêt abandonné : la réponse n’a pas pu être envoyée";

pub struct Daemon {
    host: HarnessHost,
    gate: Gate,
    /// Answered to `server_version`: the build, so a newer window may replace it.
    version: String,
    /// Removed at shutdown, so the next start does not find a dead socket.
    socket: PathBuf,
}

/// Binds `path` for this user only: 0600, in a directory that is already private.
/// A socket left by a dead daemon is removed first; only the lock holder calls this.
pub fn bind(path: &Path) -> std::io::Result<UnixListener> {
    let _ = std::fs::remove_file(path);
    let listener = UnixListener::bind(path)?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    Ok(listener)
}

/// The outbox of a client: closing it shuts the connection, so the window reloads.
pub fn outbox_of(stream: &UnixStream) -> std::io::Result<Outbox> {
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
            socket,
        })
    }

    /// Serves every client until the process ends.
    pub fn listen(self: &Arc<Self>, listener: UnixListener) {
        // Flag `schedules` off: nothing starts, nothing is read.
        crate::schedules::spawn(Arc::clone(self));
        for stream in listener.incoming().flatten() {
            let daemon = Arc::clone(self);
            std::thread::spawn(move || daemon.serve(stream));
        }
    }

    fn serve(self: Arc<Self>, stream: UnixStream) {
        let Ok(out) = outbox_of(&stream) else {
            return;
        };
        for line in BufReader::new(stream).lines() {
            let Ok(line) = line else { return };
            let Ok(request) = serde_json::from_str::<Request>(&line) else {
                continue;
            };
            // A call may wait on an engine: it never blocks the next one.
            let (daemon, out) = (Arc::clone(&self), out.clone());
            std::thread::spawn(move || daemon.handle(&out, request));
        }
    }

    fn handle(&self, out: &Outbox, request: Request) {
        let outcome = match request.method.as_str() {
            SERVER_VERSION => Ok(json!(self.version)),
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
            SERVER_SHUTDOWN => self.shutdown(out, request.id),
            method if STARTS_WORK.contains(&method) => self
                .gate
                .enter()
                .and_then(|_work| dispatch(&self.host, method, request.params)),
            method => dispatch(&self.host, method, request.params),
        };
        out.send(&Response::of(request.id, outcome));
    }

    /// Never while agents work: refused, and the daemon goes on.
    fn shutdown(&self, out: &Outbox, id: u64) -> Result<Value, String> {
        // Reserved before the check, so no start slips between it and the exit.
        let _reservation = self.gate.reserve(SHUTDOWN_WAIT)?;
        if self.host.has_running_tasks()? {
            return Err(BUSY.into());
        }
        // The window starts the new build on this answer: unwritten, the daemon stays.
        if !out.send(&Response::of(id, Ok(Value::Null))) || !out.flush(FLUSH_TIMEOUT) {
            return Err(UNANSWERED.into());
        }
        let _ = std::fs::remove_file(&self.socket);
        // Kernels see their pipe close and end their process group; engines see the
        // end of their stdin.
        std::process::exit(0);
    }
}

/// A schedule starts its tasks through the gate, as a window's call does.
impl crate::schedules::Place for Daemon {
    fn host(&self) -> &HarnessHost {
        &self.host
    }

    fn start_task(&self, params: Value) -> Result<Value, String> {
        self.gate
            .enter()
            .and_then(|_work| dispatch(&self.host, "harness_start", params))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Read;
    use std::time::Instant;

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
