//! Stdio transport: a server process the harness starts, one JSON-RPC message
//! per line on its stdin and stdout. The command comes from a [`Launcher`]
//! given by the harness, which wraps it in the sandbox and owns its profile (or,
//! for a server the user unsandboxed, leaves it out): this crate never starts a
//! process on its own.
use crate::{await_reply, transport, Failure, ServerSpec, Transport};
use serde_json::Value;
use std::collections::VecDeque;
use std::io::{BufRead, BufReader, Read, Write};
use std::process::{Child, ChildStdin, Command, Stdio as Pipe};
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// Builds the command of a stdio server, sandboxed unless the user unsandboxed it;
/// an error starts nothing.
pub type Launcher = Arc<dyn Fn(&ServerSpec) -> Result<Command, String> + Send + Sync>;

/// Longest message line kept from a server (a screenshot in base64 fits).
const LINE_LIMIT: u64 = 64 * 1024 * 1024;
/// Last bytes of the server's stderr, quoted when it stops.
const STDERR_TAIL: usize = 2000;

pub(crate) struct StdioServer {
    child: Child,
    stdin: ChildStdin,
    inbox: Receiver<Value>,
    stderr: Arc<Mutex<VecDeque<u8>>>,
    /// Closed when stderr ends: its last words are all in.
    stderr_done: Receiver<()>,
    /// The process was waited for: its id may belong to another one now.
    reaped: bool,
}

impl StdioServer {
    /// Starts the server; a failure here is [`Failure::Launch`]: nothing ran.
    pub(crate) fn spawn(mut command: Command) -> Result<Self, Failure> {
        command
            .stdin(Pipe::piped())
            .stdout(Pipe::piped())
            .stderr(Pipe::piped());
        // Its own process group, so that stopping it stops what it started too.
        #[cfg(unix)]
        std::os::unix::process::CommandExt::process_group(&mut command, 0);
        let mut child = command
            .spawn()
            .map_err(|e| Failure::Launch(format!("lancement impossible : {e}")))?;
        let (Some(stdin), Some(stdout), Some(stderr)) =
            (child.stdin.take(), child.stdout.take(), child.stderr.take())
        else {
            let _ = child.kill();
            let _ = child.wait();
            return Err(Failure::Launch("tubes du process absents".into()));
        };
        let (tx, inbox) = mpsc::channel();
        std::thread::spawn(move || {
            let mut reader = BufReader::new(stdout);
            loop {
                let mut line = Vec::new();
                match reader
                    .by_ref()
                    .take(LINE_LIMIT)
                    .read_until(b'\n', &mut line)
                {
                    Ok(0) | Err(_) => break,
                    // A line cut by the limit: the stream is out of step, give up.
                    Ok(_) if line.last() != Some(&b'\n') => break,
                    Ok(_) => {}
                }
                // Anything that is not JSON-RPC (a stray log line) is skipped.
                if let Ok(value) = serde_json::from_slice::<Value>(&line) {
                    if tx.send(value).is_err() {
                        break;
                    }
                }
            }
        });
        let tail = Arc::new(Mutex::new(VecDeque::new()));
        let sink = tail.clone();
        let (done, stderr_done) = mpsc::channel::<()>();
        std::thread::spawn(move || {
            let _done = done;
            let mut stderr = stderr;
            let mut buffer = [0u8; 4096];
            while let Ok(n @ 1..) = stderr.read(&mut buffer) {
                let mut tail = sink.lock().unwrap_or_else(|e| e.into_inner());
                tail.extend(&buffer[..n]);
                let extra = tail.len().saturating_sub(STDERR_TAIL);
                tail.drain(..extra);
            }
        });
        Ok(Self {
            child,
            stdin,
            inbox,
            stderr: tail,
            stderr_done,
            reaped: false,
        })
    }

    /// Why the server stopped answering: its exit status and its last words.
    fn ended(&mut self, what: &str) -> Failure {
        // The reader thread may see the end before the process is reaped.
        let mut status = None;
        for _ in 0..20 {
            match self.child.try_wait() {
                Ok(Some(found)) => {
                    status = Some(found);
                    self.reaped = true;
                    // Its stderr closes with it, unless a child of its own still holds it.
                    let _ = self.stderr_done.recv_timeout(Duration::from_millis(200));
                    break;
                }
                Ok(None) => std::thread::sleep(Duration::from_millis(10)),
                Err(_) => break,
            }
        }
        let mut message = match &status {
            Some(status) => format!("le serveur stdio s'est arrêté ({status})"),
            None => format!("le serveur stdio ne répond plus : {what}"),
        };
        let tail: Vec<u8> = {
            let tail = self.stderr.lock().unwrap_or_else(|e| e.into_inner());
            tail.iter().copied().collect()
        };
        let tail = String::from_utf8_lossy(&tail);
        if !tail.trim().is_empty() {
            message.push_str(&format!(" ; stderr : {}", tail.trim()));
        }
        match status {
            Some(_) => transport(message),
            None => Failure::Unresponsive(message),
        }
    }
}

fn write_line(stdin: &mut ChildStdin, message: &Value) -> Result<(), Failure> {
    let mut line = serde_json::to_vec(message).map_err(transport)?;
    line.push(b'\n');
    stdin
        .write_all(&line)
        .and_then(|()| stdin.flush())
        .map_err(transport)
}

impl Transport for StdioServer {
    fn send(
        &mut self,
        message: &Value,
        id: Option<u64>,
        timeout: Duration,
    ) -> Result<Option<Value>, Failure> {
        let reply = write_line(&mut self.stdin, message).and_then(|()| match id {
            None => Ok(None),
            Some(id) => await_reply(&self.inbox, id, timeout, |answer| {
                write_line(&mut self.stdin, answer)
            })
            .map(Some),
        });
        match reply {
            Err(Failure::Transport(what)) => Err(self.ended(&what)),
            other => other,
        }
    }
}

impl Drop for StdioServer {
    fn drop(&mut self) {
        // Not once waited for: the group id could then be another process's.
        if !self.reaped {
            stop_group(&self.child);
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Stops what the server started, in its own process group.
#[cfg(unix)]
fn stop_group(child: &Child) {
    if let Ok(pid) = i32::try_from(child.id()) {
        // SAFETY: kill(2) on the server's own process group, created at spawn;
        // its leader is not reaped, so the id is still its own.
        unsafe { libc::kill(-pid, libc::SIGKILL) };
    }
}

/// Stdio servers are refused on Windows before anything starts.
#[cfg(not(unix))]
fn stop_group(_: &Child) {}
