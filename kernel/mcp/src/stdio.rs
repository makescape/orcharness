//! Stdio transport: a server process the harness starts, one JSON-RPC message
//! per line on its stdin and stdout. The command comes from a [`Launcher`]
//! given by the harness, which owns how a server starts (a plain process, with the
//! user's rights): this crate never starts a process on its own.
use crate::{await_reply, note_change, transport, Changed, Failure, ServerSpec, Transport, Wait};
use serde_json::Value;
use std::collections::VecDeque;
use std::io::{BufRead, BufReader, Read, Write};
use std::process::{Child, ChildStdin, Command, Stdio as Pipe};
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// Builds the command of a stdio server; an error starts nothing.
pub type Launcher = Arc<dyn Fn(&ServerSpec) -> Result<Launch, String> + Send + Sync>;

/// A stdio server about to start.
pub struct Launch {
    /// Its command.
    pub command: Command,
    /// Kept until its process is there, not until it answers: what allowed the start, which nothing
    /// may take back in between.
    pub held: Option<std::fs::File>,
}

impl From<Command> for Launch {
    fn from(command: Command) -> Self {
        Self {
            command,
            held: None,
        }
    }
}

/// Longest message line kept from a server (a screenshot in base64 fits).
const LINE_LIMIT: u64 = 64 * 1024 * 1024;
/// Last bytes of the server's stderr, quoted when it stops.
const STDERR_TAIL: usize = 2000;
/// Once its stdin is closed, how long a server has to exit on its own (OpenCode's
/// `CLOSE_GRACE`), then how long after SIGTERM before SIGKILL (`FORCE_KILL_AFTER`).
#[cfg(unix)]
pub(crate) const CLOSE_GRACE: Duration = Duration::from_secs(2);
#[cfg(unix)]
pub(crate) const FORCE_KILL_AFTER: Duration = Duration::from_secs(2);

pub(crate) struct StdioServer {
    child: Child,
    /// The thread that owns stdin and writes each line. Taken at drop: once it has
    /// nothing more to write it closes stdin, the server's first sign to stop.
    writer: Option<mpsc::Sender<Line>>,
    inbox: Receiver<Value>,
    stderr: Arc<Mutex<VecDeque<u8>>>,
    /// Closed when stderr ends: its last words are all in.
    stderr_done: Receiver<()>,
}

impl StdioServer {
    /// Starts the server; a failure here is [`Failure::Launch`]: nothing ran. A
    /// `notifications/tools/list_changed` it prints, even between calls, is noted in
    /// `changed`.
    pub(crate) fn spawn(mut command: Command, changed: Changed) -> Result<Self, Failure> {
        command
            .stdin(Pipe::piped())
            .stdout(Pipe::piped())
            .stderr(Pipe::piped());
        // Its own process group, so that stopping it stops what it started too.
        #[cfg(unix)]
        std::os::unix::process::CommandExt::process_group(&mut command, 0);
        let mut child = command
            .spawn()
            .map_err(|e| Failure::Launch(format!("cannot launch: {e}")))?;
        let (Some(stdin), Some(stdout), Some(stderr)) =
            (child.stdin.take(), child.stdout.take(), child.stderr.take())
        else {
            let _ = child.kill();
            let _ = child.wait();
            return Err(Failure::Launch("process pipes missing".into()));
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
                    note_change(&changed, &value);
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
        let (writer, lines) = mpsc::channel::<Line>();
        std::thread::spawn(move || {
            let mut stdin: ChildStdin = stdin;
            for (line, written) in lines {
                let _ = written.send(stdin.write_all(&line).and_then(|()| stdin.flush()));
            }
        });
        Ok(Self {
            child,
            writer: Some(writer),
            inbox,
            stderr: tail,
            stderr_done,
        })
    }

    /// Why the server stopped answering: its exit status and its last words. Still
    /// running past a deadline (`late`), it stays a timeout: a server slow to answer
    /// `auto`'s probe is a legacy one, never relaunched for it.
    fn ended(&mut self, what: &str, late: bool) -> Failure {
        // The reader thread may see the end before the process is reaped.
        let mut status = None;
        for _ in 0..20 {
            match self.child.try_wait() {
                Ok(Some(found)) => {
                    status = Some(found);
                    // Its stderr closes with it, unless a child of its own still holds it.
                    let _ = self.stderr_done.recv_timeout(Duration::from_millis(200));
                    break;
                }
                Ok(None) => std::thread::sleep(Duration::from_millis(10)),
                Err(_) => break,
            }
        }
        let mut message = match &status {
            Some(status) => format!("the stdio server stopped ({status})"),
            None => format!("the stdio server no longer answers: {what}"),
        };
        let tail: Vec<u8> = {
            let tail = self.stderr.lock().unwrap_or_else(|e| e.into_inner());
            tail.iter().copied().collect()
        };
        let tail = String::from_utf8_lossy(&tail);
        if !tail.trim().is_empty() {
            message.push_str(&format!("; stderr: {}", tail.trim()));
        }
        match (status, late) {
            (None, true) => Failure::Timeout(message),
            _ => transport(message),
        }
    }
}

/// One line for the writer thread, and where to say it was written.
type Line = (Vec<u8>, mpsc::Sender<std::io::Result<()>>);

impl Transport for StdioServer {
    fn send(
        &mut self,
        message: &Value,
        id: Option<u64>,
        wait: Wait,
        _headers: &[(String, String)],
    ) -> Result<Option<Value>, Failure> {
        let writer = self.writer.clone();
        let reply = write_line(&writer, message, wait).and_then(|()| match id {
            None => Ok(None),
            Some(id) => await_reply(&self.inbox, id, wait, |answer, wait| {
                write_line(&writer, answer, wait)
            })
            .map(Some),
        });
        match reply {
            Err(Failure::Transport(what)) => Err(self.ended(&what, false)),
            Err(Failure::Timeout(what)) => Err(self.ended(&what, true)),
            other => other,
        }
    }
}

/// Hands `message` to the writer thread and waits until it is written, within `wait`:
/// a server that stops reading holds that thread, never the caller.
fn write_line(
    writer: &Option<mpsc::Sender<Line>>,
    message: &Value,
    wait: Wait,
) -> Result<(), Failure> {
    let mut line = serde_json::to_vec(message).map_err(transport)?;
    line.push(b'\n');
    let (written, done) = mpsc::channel();
    writer
        .as_ref()
        .and_then(|writer| writer.send((line, written)).ok())
        .ok_or_else(|| transport("server input closed"))?;
    match wait.next(&done)? {
        Some(result) => result.map_err(transport),
        None => Err(transport("server input closed")),
    }
}

impl Drop for StdioServer {
    /// As OpenCode stops one (`packages/core/src/mcp/stdio.ts`): stdin closed, a
    /// grace to exit, SIGTERM to its group, SIGKILL once more time passed.
    fn drop(&mut self) {
        // The writer thread closes stdin once it has no more line to write (at once
        // unless a write is blocked: the signals below end that one).
        drop(self.writer.take());
        stop_group(&mut self.child);
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Stops the server and what it started, its whole process group: [`CLOSE_GRACE`]
/// for all of it to end once stdin is closed, then SIGTERM to what is left, then
/// SIGKILL to what is left after [`FORCE_KILL_AFTER`], whether the server itself
/// exited first or not.
#[cfg(unix)]
fn stop_group(child: &mut Child) {
    let Ok(group) = i32::try_from(child.id()) else {
        return;
    };
    // The leader is reaped as soon as it exits, so it never counts as left. Its id
    // stays the group's, never another process's, while a member of the group lives
    // (the kernel keeps an id in use as a group id); once none does, signal 0 finds
    // nothing and nothing more is sent.
    let mut left = || -> bool {
        // SAFETY: signal 0 to the server's own group only checks that a member lives.
        !matches!(child.try_wait(), Ok(Some(_))) || unsafe { libc::kill(-group, 0) } == 0
    };
    let mut gone_within = |wait: Duration| {
        let deadline = std::time::Instant::now() + wait;
        while left() {
            if std::time::Instant::now() >= deadline {
                return false;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        true
    };
    if gone_within(CLOSE_GRACE) {
        return;
    }
    // SAFETY: kill(2) on the server's own group, of which a member lives (above).
    unsafe { libc::kill(-group, libc::SIGTERM) };
    if !gone_within(FORCE_KILL_AFTER) {
        // SAFETY: as above.
        unsafe { libc::kill(-group, libc::SIGKILL) };
    }
}

/// Stdio servers are refused on Windows before anything starts.
#[cfg(not(unix))]
fn stop_group(_: &mut Child) {}
