//! Claude Code `-p` over stream-json: one JSON object per line on stdio,
//! tagged by `type`. Control requests go both ways (`control_request` /
//! `control_response`, matched by `request_id`).
use serde_json::{json, Value};
use std::collections::VecDeque;
use std::io::{BufRead, BufReader, Read, Write};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const MAX_LINE: usize = 64 * 1024 * 1024;
const STDERR_TAIL: usize = 8 * 1024;
/// How long the bridge gets to stop its Claude Code session after `shutdown`.
const SHUTDOWN_GRACE: Duration = Duration::from_secs(2);
/// How long an end of stream waits for the last stderr lines, read by another thread.
const STDERR_SETTLE: Duration = Duration::from_millis(200);

#[derive(Debug, thiserror::Error)]
pub enum StreamError {
    #[error(
        "claude not found or not executable ({0}): install Claude Code or set ORCHARNESS_KERNEL_CLAUDE"
    )]
    Spawn(std::io::Error),
    #[error(
        "Claude Agent SDK bridge not found or not executable ({0}): reinstall orcharness or set \
         ORCHARNESS_KERNEL_CLAUDE_SDK; to go back to `claude -p`, turn off the claude.sdk flag (claude.sdk=off){hint}",
        hint = bridge_loader_hint(.0)
    )]
    SpawnBridge(std::io::Error),
    #[error("Claude Code stopped: {0}")]
    Closed(String),
    #[error("{what}: timed out after {seconds} s")]
    Timeout { what: String, seconds: u64 },
    #[error("{what}: {message}")]
    Control { what: String, message: String },
    #[error("writing to Claude Code: {0}")]
    Write(std::io::Error),
    /// The wait was given up on: the running turn was stopped (`control_watched`).
    #[error("{0}")]
    Stopped(String),
}

fn bridge_loader_hint(error: &std::io::Error) -> &'static str {
    if cfg!(target_os = "linux") && error.kind() == std::io::ErrorKind::NotFound {
        "; if the file exists, also check its interpreter or ELF loader and the libraries it needs"
    } else {
        ""
    }
}

enum Incoming {
    Line(Value),
    Closed(String),
}

pub struct ClaudeProcess {
    tree: bool,
    child: Child,
    stdin: ChildStdin,
    incoming: Receiver<Incoming>,
    queued: VecDeque<Value>,
    stderr: Arc<Mutex<String>>,
    /// Set once stderr reached its end: the tail then holds the process's last words.
    stderr_done: Arc<AtomicBool>,
    /// The child's status has been collected: its pid and group id may belong to anyone now.
    reaped: bool,
    closed: Option<String>,
    next_id: u64,
    /// How long a bridge gets to exit after `shutdown` when this is dropped.
    shutdown_grace: Duration,
    /// The secrets its environment carries (the CLI's access token, a key): masked in
    /// everything of its stderr that leaves this process.
    secrets: Vec<orcharness_kernel_core::engine_env::SecretValue>,
}

/// Masks known secret values in a stream read in pieces: a value cut between two reads
/// is held back (at most its length less one byte) until the next one completes it.
pub(crate) struct Masker {
    secrets: Vec<orcharness_kernel_core::engine_env::SecretValue>,
    carry: Vec<u8>,
}

impl Masker {
    pub(crate) fn new(secrets: Vec<orcharness_kernel_core::engine_env::SecretValue>) -> Self {
        let secrets = secrets
            .into_iter()
            .filter(|s| s.expose().len() >= 8)
            .collect();
        Self {
            secrets,
            carry: Vec::new(),
        }
    }

    fn mask(&self, bytes: Vec<u8>) -> Vec<u8> {
        let mut bytes = bytes;
        for secret in &self.secrets {
            let needle = secret.expose().as_bytes();
            let mut out = Vec::with_capacity(bytes.len());
            let mut at = 0;
            while at < bytes.len() {
                if bytes[at..].starts_with(needle) {
                    out.extend_from_slice(orcharness_kernel_core::engine_exit::REDACTED.as_bytes());
                    at += needle.len();
                } else {
                    out.push(bytes[at]);
                    at += 1;
                }
            }
            bytes = out;
        }
        bytes
    }

    /// What can be kept of `bytes`, masked: all but the bytes that may still begin a value,
    /// cut at the start of a UTF-8 character so that each piece decodes on its own.
    pub(crate) fn feed(&mut self, bytes: &[u8]) -> Vec<u8> {
        let mut joined = std::mem::take(&mut self.carry);
        joined.extend_from_slice(bytes);
        let mut masked = self.mask(joined);
        let hold = self
            .secrets
            .iter()
            .map(|s| s.expose().len() - 1)
            .max()
            .unwrap_or(0)
            .min(masked.len());
        let mut cut = masked.len() - hold;
        // The character the cut would split is held back whole: the last byte before the
        // cut that is not a continuation (0b10xxxxxx) announces its length. Invalid bytes
        // (no such byte within reach, or a length that ends before the cut) stay as they are.
        if let Some(start) = (cut.saturating_sub(3)..cut)
            .rev()
            .find(|&i| masked[i] & 0xC0 != 0x80)
        {
            let length = match masked[start] {
                0xC0..=0xDF => 2,
                0xE0..=0xEF => 3,
                0xF0..=0xF7 => 4,
                _ => 1,
            };
            if start + length > cut {
                cut = start;
            }
        }
        self.carry = masked.split_off(cut);
        masked
    }

    /// What was held back, once the stream ended.
    pub(crate) fn finish(&mut self) -> Vec<u8> {
        let carry = std::mem::take(&mut self.carry);
        self.mask(carry)
    }
}

impl ClaudeProcess {
    pub fn spawn(mut command: Command) -> Result<Self, StreamError> {
        let secrets = crate::secret_values(&command);
        let tree = command.get_envs().any(|(k, v)| {
            k == "ORCHARNESS_KERNEL_SDK_BRIDGE" && v == Some(std::ffi::OsStr::new("1"))
        });
        #[cfg(unix)]
        if tree {
            use std::os::unix::process::CommandExt;
            command.process_group(0);
        }
        command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        // With the bridge, the program that failed to start is the bridge, not Claude Code.
        let mut child = command.spawn().map_err(if tree {
            StreamError::SpawnBridge
        } else {
            StreamError::Spawn
        })?;
        let stdin = child.stdin.take().expect("stdin piped");
        let stdout = child.stdout.take().expect("stdout piped");
        let mut stderr_pipe = child.stderr.take().expect("stderr piped");

        let stderr = Arc::new(Mutex::new(String::new()));
        let tail = Arc::clone(&stderr);
        let stderr_done = Arc::new(AtomicBool::new(false));
        let done = Arc::clone(&stderr_done);
        let mut masker = Masker::new(secrets.clone());
        std::thread::spawn(move || {
            let push = |bytes: Vec<u8>| {
                if let Ok(mut tail) = tail.lock() {
                    tail.push_str(&String::from_utf8_lossy(&bytes));
                    if tail.len() > STDERR_TAIL {
                        let cut = tail.len() - STDERR_TAIL;
                        let cut = (cut..tail.len())
                            .find(|i| tail.is_char_boundary(*i))
                            .unwrap_or(0);
                        tail.drain(..cut);
                    }
                }
            };
            let mut buffer = [0u8; 4096];
            while let Ok(n) = stderr_pipe.read(&mut buffer) {
                if n == 0 {
                    break;
                }
                // Masked before it is kept, and so before the tail is cut.
                push(masker.feed(&buffer[..n]));
            }
            push(masker.finish());
            done.store(true, Ordering::Release);
        });

        let (sender, incoming) = mpsc::channel();
        std::thread::spawn(move || {
            let mut reader = BufReader::new(stdout);
            let mut line = String::new();
            loop {
                line.clear();
                let closed = match reader.by_ref().take(MAX_LINE as u64).read_line(&mut line) {
                    Ok(0) => Some("end of stream".to_owned()),
                    Ok(_) if !line.ends_with('\n') && line.len() >= MAX_LINE => {
                        Some("line longer than 64 MiB".to_owned())
                    }
                    Ok(_) if line.trim().is_empty() => None,
                    Ok(_) => match serde_json::from_str::<Value>(line.trim_end()) {
                        Ok(value) => {
                            if sender.send(Incoming::Line(value)).is_err() {
                                return;
                            }
                            None
                        }
                        Err(_) => Some(format!(
                            "invalid JSON line: {}",
                            line.chars().take(200).collect::<String>()
                        )),
                    },
                    Err(error) => Some(error.to_string()),
                };
                if let Some(reason) = closed {
                    let _ = sender.send(Incoming::Closed(reason));
                    return;
                }
            }
        });
        Ok(Self {
            tree,
            child,
            stdin,
            incoming,
            queued: VecDeque::new(),
            stderr,
            stderr_done,
            reaped: false,
            closed: None,
            next_id: 0,
            shutdown_grace: SHUTDOWN_GRACE,
            secrets,
        })
    }

    /// The stderr tail once its reader has caught up, waiting at most [`STDERR_SETTLE`]:
    /// stdout and stderr are read by two threads, and the end of stdout can arrive before
    /// the last stderr lines (a bridge's fatal diagnostic).
    fn settled_stderr_tail(&self) -> String {
        let deadline = Instant::now() + STDERR_SETTLE;
        while !self.stderr_done.load(Ordering::Acquire) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
        }
        self.stderr_tail()
    }

    /// Whether its environment carries `secret`: compared in memory, never shown.
    pub(crate) fn carries(&self, secret: &orcharness_kernel_core::engine_env::SecretValue) -> bool {
        self.secrets.contains(secret)
    }

    /// What it wrote last on stderr, the secrets of its environment masked.
    pub fn stderr_tail(&self) -> String {
        let mut tail = self
            .stderr
            .lock()
            .map(|t| t.trim().to_owned())
            .unwrap_or_default();
        for secret in self
            .secrets
            .iter()
            .map(|s| s.expose())
            .filter(|s| s.len() >= 8)
        {
            tail = tail.replace(secret, orcharness_kernel_core::engine_exit::REDACTED);
        }
        tail
    }

    /// How the process ended, `None` while it runs (DEV-ESC-100).
    pub fn exit(&mut self) -> Option<orcharness_kernel_core::engine::EngineExit> {
        self.exit_within(SHUTDOWN_GRACE)
    }

    /// [`Self::exit`], giving a bridge whose output closed at most `limit` to exit before it
    /// is ended: what is left of a deadline.
    pub fn exit_within(
        &mut self,
        limit: Duration,
    ) -> Option<orcharness_kernel_core::engine::EngineExit> {
        // Only the Unix branch below may learn more about the process.
        #[cfg_attr(not(unix), allow(unused_mut))]
        let mut ended = self.reaped || exited_unreaped(&mut self.child);
        #[cfg(unix)]
        if self.tree && !self.reaped {
            if !ended && self.closed.is_none() {
                // Running, its stream open: nothing to learn yet, and nothing below may collect
                // it (it could end in between, and be collected before its group is ended).
                return None;
            }
            // About to be collected below (or killed then collected, once its stream closed):
            // its group goes first, while that id is still its own, so no Claude Code outlives it.
            if !ended {
                ended = wait_unreaped(&mut self.child, limit.min(SHUTDOWN_GRACE));
            }
            kill_group(&self.child);
        }
        let stderr = if ended || self.closed.is_some() {
            self.settled_stderr_tail()
        } else {
            self.stderr_tail()
        };
        let exit = orcharness_kernel_core::engine::EngineExit::of_child(
            &mut self.child,
            self.closed.as_deref(),
            &stderr,
        );
        self.reaped |= exit.is_some();
        exit
    }

    fn closed_error(&self, reason: &str) -> StreamError {
        // Short and redacted, as the exit's own tail.
        let tail =
            orcharness_kernel_core::engine_exit::masked_tail(&self.settled_stderr_tail(), &[]);
        StreamError::Closed(if tail.is_empty() {
            reason.to_owned()
        } else {
            format!("{reason}\n{tail}")
        })
    }

    pub fn send(&mut self, message: &Value) -> Result<(), StreamError> {
        if let Some(reason) = &self.closed {
            return Err(self.closed_error(&reason.clone()));
        }
        let mut line = json_line(message).into_bytes();
        line.push(b'\n');
        self.stdin
            .write_all(&line)
            .and_then(|_| self.stdin.flush())
            .map_err(StreamError::Write)
    }

    /// [`Self::send`] that never blocks past `deadline`: `false` when the child did not take
    /// the whole line by then. A line left half written would corrupt the stream, so the
    /// stream is then closed: every later send fails and the engine stops the process.
    pub(crate) fn send_until(
        &mut self,
        message: &Value,
        deadline: Instant,
    ) -> Result<bool, StreamError> {
        if let Some(reason) = &self.closed {
            return Err(self.closed_error(&reason.clone()));
        }
        let mut line = json_line(message).into_bytes();
        line.push(b'\n');
        #[cfg(unix)]
        {
            use std::os::fd::AsRawFd;
            let fd = self.stdin.as_raw_fd();
            // SAFETY: `fd` is this child's stdin, open for the life of `self`.
            let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
            if flags < 0 || unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) } < 0
            {
                return self.send(message).map(|()| true);
            }
            let mut written = 0;
            let sent = loop {
                // SAFETY: the slice is valid for its length.
                let n = unsafe {
                    libc::write(fd, line[written..].as_ptr().cast(), line.len() - written)
                };
                if n > 0 {
                    written += n as usize;
                    if written == line.len() {
                        break Ok(true);
                    }
                    continue;
                }
                let error = std::io::Error::last_os_error();
                if n < 0 && error.kind() != std::io::ErrorKind::WouldBlock {
                    break Err(StreamError::Write(error));
                }
                if Instant::now() >= deadline {
                    break Ok(false);
                }
                std::thread::sleep(Duration::from_millis(5));
            };
            // SAFETY: as above; the flags read before are put back.
            unsafe { libc::fcntl(fd, libc::F_SETFL, flags) };
            if !matches!(sent, Ok(true)) && written > 0 {
                self.closed = Some("writing to Claude Code cut off".into());
            }
            sent
        }
        #[cfg(not(unix))]
        {
            // No non-blocking pipe write on Windows here: the write may block, as before.
            let _ = deadline;
            self.send(message).map(|()| true)
        }
    }

    pub fn respond(&mut self, request_id: &Value, response: Value) -> Result<(), StreamError> {
        self.send(&json!({ "type": "control_response", "response": {
            "subtype": "success", "request_id": request_id, "response": response,
        } }))
    }

    pub fn respond_error(&mut self, request_id: &Value, error: &str) -> Result<(), StreamError> {
        self.send(&json!({ "type": "control_response", "response": {
            "subtype": "error", "request_id": request_id, "error": error,
        } }))
    }

    /// Sends a control request and waits for its response; everything else
    /// received meanwhile is queued for `next`. Control requests from Claude
    /// that arrive meanwhile are queued too, so `on_request` answers them in
    /// place: Claude may need them (MCP handshake) before it answers us.
    pub fn control(
        &mut self,
        request: Value,
        timeout: Duration,
        on_request: &mut dyn FnMut(&mut Self, &Value) -> Result<bool, StreamError>,
    ) -> Result<Value, StreamError> {
        self.control_watched(request, timeout, on_request, &mut || Ok(()))
    }

    /// [`Self::control`], whose wait also asks `watch` every
    /// [`orcharness_kernel_core::engine::STOP_POLL`] and gives up with [`StreamError::Stopped`]
    /// on the reason it returns: a turn stopped while Claude Code starts. Its answer, if it
    /// comes later, is read as any stray frame.
    pub fn control_watched(
        &mut self,
        request: Value,
        timeout: Duration,
        on_request: &mut dyn FnMut(&mut Self, &Value) -> Result<bool, StreamError>,
        watch: &mut dyn FnMut() -> Result<(), String>,
    ) -> Result<Value, StreamError> {
        self.next_id += 1;
        let id = format!("orcharness-{}", self.next_id);
        let what = request["subtype"].as_str().unwrap_or("control").to_owned();
        let deadline = Instant::now() + timeout;
        let message = json!({ "type": "control_request", "request_id": id, "request": request });
        if !self.send_until(&message, deadline)? {
            return Err(StreamError::Timeout {
                what,
                seconds: timeout.as_secs(),
            });
        }
        loop {
            watch().map_err(StreamError::Stopped)?;
            let wait = deadline.saturating_duration_since(Instant::now());
            if wait.is_zero() {
                return Err(StreamError::Timeout {
                    what,
                    seconds: timeout.as_secs(),
                });
            }
            let slice = wait.min(orcharness_kernel_core::engine::STOP_POLL);
            let message = match self.incoming.recv_timeout(slice) {
                Ok(Incoming::Line(message)) => message,
                Ok(Incoming::Closed(reason)) => {
                    self.closed = Some(reason.clone());
                    return Err(self.closed_error(&reason));
                }
                Err(RecvTimeoutError::Timeout) => continue,
                Err(RecvTimeoutError::Disconnected) => {
                    return Err(self.closed_error("reader stopped"))
                }
            };
            if message["type"] == "control_response" && message["response"]["request_id"] == id {
                let response = &message["response"];
                if response["subtype"] == "success" {
                    return Ok(response["response"].clone());
                }
                return Err(StreamError::Control {
                    what,
                    message: response["error"]
                        .as_str()
                        .unwrap_or("error without a message")
                        .to_owned(),
                });
            }
            if message["type"] == "control_request" && on_request(self, &message)? {
                continue;
            }
            self.queued.push_back(message);
        }
    }

    /// Next message; `Ok(None)` on timeout.
    pub fn next(&mut self, timeout: Duration) -> Result<Option<Value>, StreamError> {
        if let Some(message) = self.next_queued() {
            return Ok(Some(message));
        }
        if let Some(reason) = &self.closed {
            return Err(self.closed_error(&reason.clone()));
        }
        match self.incoming.recv_timeout(timeout) {
            Ok(Incoming::Line(message)) => Ok(Some(message)),
            Ok(Incoming::Closed(reason)) => {
                self.closed = Some(reason.clone());
                Err(self.closed_error(&reason))
            }
            Err(RecvTimeoutError::Timeout) => Ok(None),
            Err(RecvTimeoutError::Disconnected) => Err(self.closed_error("reader stopped")),
        }
    }

    /// Frames already read while waiting for a control response.
    pub fn next_queued(&mut self) -> Option<Value> {
        self.queued.pop_front()
    }

    /// Ends the process as dropping it does, giving a bridge at most `limit` to exit after
    /// its `shutdown`: what is left of a deadline that also bounded what came before.
    pub fn close_within(mut self, limit: Duration) {
        self.shutdown_grace = limit.min(SHUTDOWN_GRACE);
    }
}

impl Drop for ClaudeProcess {
    fn drop(&mut self) {
        // A collected bridge already had its group ended (`exit`): its ids may be anyone's now.
        if self.tree && !self.reaped {
            // Never blocks: a bridge that stopped reading gets no grace period at all.
            if self.closed.is_none()
                && send_without_blocking(&mut self.stdin, &json!({"type":"shutdown"}))
            {
                wait_unreaped(&mut self.child, self.shutdown_grace);
            }
            #[cfg(unix)]
            // Always, even once the bridge is gone: its Claude Code, in the same group, can
            // outlive it (one that ignores SIGTERM, a bridge stopped past its own grace).
            kill_group(&self.child);
            #[cfg(windows)]
            if !exited_unreaped(&mut self.child) {
                let executable = std::env::var_os("SystemRoot")
                    .map(std::path::PathBuf::from)
                    .unwrap_or_else(|| std::path::PathBuf::from("C:\\Windows"))
                    .join("System32/taskkill.exe");
                let _ = Command::new(executable)
                    .args(["/PID", &self.child.id().to_string(), "/T", "/F"])
                    .output();
            }
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Waits up to `limit` for the child to exit, without reaping it; whether it did.
fn wait_unreaped(child: &mut Child, limit: Duration) -> bool {
    let deadline = Instant::now() + limit;
    loop {
        if exited_unreaped(child) {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// SIGKILL to the child's whole process group. Only while the child is not reaped: its
/// group id is then still its own (a zombie leader keeps it).
#[cfg(unix)]
fn kill_group(child: &Child) {
    unsafe {
        libc::kill(-(child.id() as i32), libc::SIGKILL);
    }
}

/// One frame written at once or not at all: `true` once delivered. On Unix the pipe is made
/// non-blocking first, so a child that stopped reading cannot hold the caller (a short frame is
/// written whole or refused, never cut). Elsewhere, a plain write.
fn send_without_blocking(stdin: &mut ChildStdin, message: &Value) -> bool {
    let mut line = json_line(message).into_bytes();
    line.push(b'\n');
    #[cfg(unix)]
    {
        use std::os::fd::AsRawFd;
        let fd = stdin.as_raw_fd();
        let written = unsafe {
            let flags = libc::fcntl(fd, libc::F_GETFL);
            if flags < 0 || libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) < 0 {
                return false;
            }
            libc::write(fd, line.as_ptr().cast(), line.len())
        };
        written == line.len() as isize
    }
    #[cfg(not(unix))]
    {
        stdin.write_all(&line).and_then(|_| stdin.flush()).is_ok()
    }
}

/// Whether the child has exited, without reaping it on Unix (`WNOWAIT`): its process
/// group id stays its own until [`Child::wait`]. An error reads as exited.
#[cfg(unix)]
fn exited_unreaped(child: &mut Child) -> bool {
    let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
    let status = unsafe {
        libc::waitid(
            libc::P_PID,
            child.id() as libc::id_t,
            &mut info,
            libc::WEXITED | libc::WNOHANG | libc::WNOWAIT,
        )
    };
    if status != 0 {
        return true;
    }
    // With WNOHANG, a child still running leaves the structure zeroed.
    #[cfg(any(target_os = "linux", target_os = "android"))]
    let pid = unsafe { info.si_pid() };
    #[cfg(not(any(target_os = "linux", target_os = "android")))]
    let pid = info.si_pid;
    pid != 0
}

#[cfg(windows)]
fn exited_unreaped(child: &mut Child) -> bool {
    child.try_wait().ok().flatten().is_some()
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;

    /// A child that never reads its input: a control request too large for the pipe cannot
    /// block past its timeout, and the stream is then closed (its line half written).
    #[test]
    fn a_control_request_to_a_child_that_never_reads_ends_at_its_timeout() {
        // `sleep` itself, no shell in between: dropping the process kills and reaps it.
        let mut command = Command::new("sleep");
        command.arg("30");
        let mut process = ClaudeProcess::spawn(command).unwrap();
        let (done, ended) = std::sync::mpsc::channel();
        let writer = std::thread::spawn(move || {
            let big = "x".repeat(4 << 20);
            let started = Instant::now();
            let answer = process.control(
                json!({ "subtype": "interrupt", "pad": big }),
                Duration::from_millis(300),
                &mut |_, _| Ok(false),
            );
            let _ = done.send((answer.is_err(), started.elapsed(), process.closed.is_some()));
            drop(process);
        });
        let (failed, took, closed) = ended
            .recv_timeout(Duration::from_secs(5))
            .expect("the write blocked past its timeout");
        // The child is killed and reaped before the test returns.
        writer.join().unwrap();
        assert!(failed && closed);
        assert!(took < Duration::from_secs(2), "{took:?}");
    }

    /// A bridge that closed its output and keeps running: how it ended is read within the
    /// time given, never the 2 s of its usual grace.
    #[test]
    fn a_bridge_that_closed_its_output_is_settled_within_the_time_left() {
        let mut command = Command::new("sh");
        command
            .args(["-c", "exec 1>&-; sleep 30"])
            .env("ORCHARNESS_KERNEL_SDK_BRIDGE", "1");
        let mut process = ClaudeProcess::spawn(command).unwrap();
        assert!(
            process.next(Duration::from_secs(5)).is_err(),
            "its output closed"
        );
        let started = Instant::now();
        let exit = process.exit_within(Duration::from_millis(200));
        assert!(exit.is_some());
        assert!(
            started.elapsed() < Duration::from_secs(1),
            "{:?}",
            started.elapsed()
        );
    }

    #[test]
    fn a_missing_bridge_interpreter_includes_an_actionable_hint() {
        let dir = tempfile::tempdir().unwrap();
        let bridge = dir.path().join("bridge");
        crate::executable_fixture::write(&bridge, "#!/definitely-absent-interpreter\n", 0o755);
        let mut command = Command::new(&bridge);
        command.env("ORCHARNESS_KERNEL_SDK_BRIDGE", "1");
        let error = match ClaudeProcess::spawn(command) {
            Err(StreamError::SpawnBridge(error)) => StreamError::SpawnBridge(error),
            _ => panic!("expected a bridge spawn error"),
        };
        assert!(error.to_string().contains("ELF loader"));

        let mut missing = Command::new(dir.path().join("missing"));
        missing.env("ORCHARNESS_KERNEL_SDK_BRIDGE", "1");
        assert!(matches!(
            ClaudeProcess::spawn(missing),
            Err(StreamError::SpawnBridge(_))
        ));

        let mut missing_cwd = Command::new(&bridge);
        missing_cwd
            .env("ORCHARNESS_KERNEL_SDK_BRIDGE", "1")
            .current_dir(dir.path().join("missing"));
        assert!(matches!(
            ClaudeProcess::spawn(missing_cwd),
            Err(StreamError::SpawnBridge(_))
        ));
    }
}

#[cfg(all(test, unix))]
mod shutdown_tests {
    use super::*;

    /// A fake bridge running `script`, with `$PID_FILE` where it writes its child's pid.
    fn bridge(script: &str) -> (tempfile::TempDir, ClaudeProcess, i32) {
        let dir = tempfile::tempdir().unwrap();
        let pid_file = dir.path().join("child.pid");
        let program = dir.path().join("bridge");
        crate::executable_fixture::write(
            &program,
            format!("#!/bin/sh\nPID_FILE='{}'\n{script}", pid_file.display()),
            0o755,
        );
        let mut command = Command::new(&program);
        command.env("ORCHARNESS_KERNEL_SDK_BRIDGE", "1");
        let process = ClaudeProcess::spawn(command).unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        let pid = loop {
            if let Some(pid) = std::fs::read_to_string(&pid_file)
                .ok()
                .and_then(|text| text.trim().parse::<i32>().ok())
            {
                break pid;
            }
            assert!(
                Instant::now() < deadline,
                "the fake bridge never started its child"
            );
            std::thread::sleep(Duration::from_millis(10));
        };
        (dir, process, pid)
    }

    fn gone_soon(pid: i32) {
        let deadline = Instant::now() + Duration::from_secs(2);
        while unsafe { libc::kill(pid, 0) } == 0 {
            assert!(Instant::now() < deadline, "the child survived its bridge");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// A child that ignores SIGTERM, as an SDK whose Claude Code does not stop.
    const STUBBORN_CHILD: &str = "(trap '' TERM; exec sleep 30) &\necho $! > \"$PID_FILE\"\n";

    /// The bridge exits at once on `shutdown`: closing must still leave nothing running.
    #[test]
    fn closing_kills_what_the_bridge_left_behind() {
        let (_dir, process, pid) = bridge(&format!("{STUBBORN_CHILD}read line\nexit 0\n"));
        let started = Instant::now();
        drop(process);
        assert!(
            started.elapsed() < Duration::from_secs(1),
            "{:?}",
            started.elapsed()
        );
        gone_soon(pid);
    }

    /// A bridge that ended on its own is found by `exit`, which collects it: its group must be
    /// ended before, while the id is its own, and dropping it afterwards kills nothing more.
    #[test]
    fn a_bridge_found_ended_takes_its_group_with_it() {
        let (_dir, mut process, pid) = bridge(&format!("{STUBBORN_CHILD}exit 0\n"));
        let deadline = Instant::now() + Duration::from_secs(5);
        let exit = loop {
            if let Some(exit) = process.exit() {
                break exit;
            }
            assert!(Instant::now() < deadline, "the bridge never ended");
            std::thread::sleep(Duration::from_millis(10));
        };
        assert_eq!(exit.code, Some(0));
        gone_soon(pid);
        assert!(process.reaped);
        drop(process);
    }

    /// A bridge that stopped reading, its stdin full: closing cannot block on `shutdown`.
    #[test]
    fn a_bridge_that_stopped_reading_is_killed_at_once() {
        use std::os::fd::AsRawFd;
        let (_dir, process, pid) = bridge(&format!("{STUBBORN_CHILD}exec sleep 30\n"));
        let fd = process.stdin.as_raw_fd();
        unsafe {
            libc::fcntl(
                fd,
                libc::F_SETFL,
                libc::fcntl(fd, libc::F_GETFL) | libc::O_NONBLOCK,
            );
            let chunk = [b'x'; 4096];
            while libc::write(fd, chunk.as_ptr().cast(), chunk.len()) > 0 {}
        }
        let started = Instant::now();
        drop(process);
        assert!(
            started.elapsed() < Duration::from_secs(1),
            "{:?}",
            started.elapsed()
        );
        gone_soon(pid);
    }
}

/// One JSON line for a Node reader. JSON allows U+2028 and U+2029 raw inside a string, but
/// Node's `readline` (Claude Code, the SDK bridge) also ends a line on them: a tool output
/// holding one cut the frame in two and stopped the session (Terminal-Bench,
/// live-database-cutover, 20/11/2026). Escaped, the value is the same.
pub(crate) fn json_line(message: &Value) -> String {
    serde_json::to_string(message)
        .expect("JSON values serialize")
        .replace('\u{2028}', "\\u2028")
        .replace('\u{2029}', "\\u2029")
}

#[cfg(test)]
mod json_line_tests {
    use super::json_line;
    use serde_json::{json, Value};

    #[test]
    fn line_separators_are_escaped_and_the_value_is_kept() {
        let message = json!({"output": "a\u{2028}b\u{2029}c\né"});
        let line = json_line(&message);
        assert!(!line.contains('\u{2028}') && !line.contains('\u{2029}') && !line.contains('\n'));
        assert!(line.contains("\\u2028") && line.contains("\\u2029"));
        assert_eq!(serde_json::from_str::<Value>(&line).unwrap(), message);
    }
}

#[cfg(test)]
mod masking_tests {
    use super::{ClaudeProcess, Masker, STDERR_TAIL};
    use orcharness_kernel_core::engine_env::SecretValue;

    const TOKEN: &str = "fake-token-0123456789-abcdef";

    #[test]
    fn a_secret_cut_between_two_reads_is_masked_whole() {
        let mut masker = Masker::new(vec![SecretValue::new(TOKEN.into())]);
        let mut out = masker.feed(format!("before {}", &TOKEN[..10]).as_bytes());
        out.extend(masker.feed(format!("{} after", &TOKEN[10..]).as_bytes()));
        out.extend(masker.finish());
        let text = String::from_utf8(out).unwrap();
        assert_eq!(
            text,
            format!(
                "before {} after",
                orcharness_kernel_core::engine_exit::REDACTED
            )
        );
    }

    /// The held-back bytes would split `é` in two: each piece must still decode whole.
    #[test]
    fn a_held_back_cut_never_splits_a_character() {
        let mut masker = Masker::new(vec![SecretValue::new("12345678".into())]);
        let first = masker.feed("éabcdef".as_bytes());
        let rest = masker.finish();
        let first = String::from_utf8(first).expect("first piece is whole UTF-8");
        let rest = String::from_utf8(rest).expect("held-back piece is whole UTF-8");
        assert_eq!(format!("{first}{rest}"), "éabcdef");
    }

    /// No secret to hold back for: a character cut between two reads still decodes whole.
    #[test]
    fn a_character_cut_between_two_reads_decodes_whole_without_secrets() {
        let mut masker = Masker::new(Vec::new());
        let bytes = "é".as_bytes();
        let first = masker.feed(&bytes[..1]);
        let second = masker.feed(&bytes[1..]);
        assert!(first.is_empty());
        assert_eq!(String::from_utf8(second).unwrap(), "é");
        assert!(masker.finish().is_empty());
    }

    /// An invalid byte after a whole character: the character is not taken apart with it.
    #[test]
    fn an_invalid_byte_leaves_the_whole_character_before_it_intact() {
        let mut masker = Masker::new(vec![SecretValue::new("12345678".into())]);
        let mut input = "😀".as_bytes().to_vec();
        input.push(0x80);
        input.extend_from_slice(b"abcdef");
        let mut out = masker.feed(&input);
        assert_eq!(out, "😀".as_bytes());
        out.extend(masker.finish());
        assert_eq!(String::from_utf8_lossy(&out), "😀\u{FFFD}abcdef");
    }

    /// The token is written in two pieces (two reads), and the 8 KiB cut of the tail
    /// falls inside it: no piece of it is left in what the process is said to have written.
    #[cfg(unix)]
    #[test]
    fn a_secret_straddling_a_read_and_the_tail_cut_leaves_no_piece() {
        let mut command = std::process::Command::new("/bin/sh");
        command
            .args([
                "-c",
                r#"printf '%s' "$FILLER$P1" >&2; sleep 0.3; printf '%s' "$P2$SUFFIX" >&2; exit 3"#,
            ])
            .env("CLAUDE_CODE_OAUTH_TOKEN", TOKEN)
            .env("FILLER", "x".repeat(100))
            .env("P1", &TOKEN[..10])
            .env("P2", &TOKEN[10..])
            .env("SUFFIX", "z".repeat(STDERR_TAIL - 5));
        let mut process = ClaudeProcess::spawn(command).unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        let exit = loop {
            if let Some(exit) = process.exit() {
                break exit;
            }
            assert!(std::time::Instant::now() < deadline, "never ended");
            std::thread::sleep(std::time::Duration::from_millis(20));
        };
        let tail = process.stderr_tail();
        for piece in [&TOKEN[..10], &TOKEN[TOKEN.len() - 5..], "0123456789"] {
            assert!(!tail.contains(piece), "{piece} left");
            assert!(!exit.stderr.contains(piece), "{piece} left");
        }
        assert!(tail.ends_with('z'));
    }
}
