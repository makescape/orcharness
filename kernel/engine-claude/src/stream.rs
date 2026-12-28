//! Claude Code `-p` over stream-json: one JSON object per line on stdio,
//! tagged by `type`. Control requests go both ways (`control_request` /
//! `control_response`, matched by `request_id`).
use serde_json::{json, Value};
use std::collections::VecDeque;
use std::io::{BufRead, BufReader, Read, Write};
use std::process::{Child, Command, Stdio};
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
const WRITE_TIMEOUT: Duration = Duration::from_secs(30);

/// Failure to launch Claude Code or exchange a stream message.
#[derive(Debug, thiserror::Error)]
pub enum StreamError {
    #[error(
        "claude not found or not executable ({0}): install Claude Code or set ORCHARNESS_KERNEL_CLAUDE"
    )]
    /// The configured Claude Code executable could not be started.
    Spawn(std::io::Error),
    #[error(
        "Claude Agent SDK bridge not found or not executable ({0}): reinstall orcharness or set \
         ORCHARNESS_KERNEL_CLAUDE_SDK; to go back to `claude -p`, turn off the claude.sdk flag (claude.sdk=off){hint}",
        hint = bridge_loader_hint(.0)
    )]
    /// The Agent SDK bridge executable could not be started.
    SpawnBridge(std::io::Error),
    /// The stream ended before the requested exchange completed.
    #[error("Claude Code stopped: {0}")]
    Closed(String),
    /// The operation did not complete within its allowed duration.
    #[error("{what}: timed out after {seconds} s")]
    Timeout {
        /// Operation waiting for Claude Code.
        what: String,
        /// Time allowed for that operation, in seconds.
        seconds: u64,
    },
    /// The control request returned an error response.
    #[error("{what}: {message}")]
    Control {
        /// Name of the control operation.
        what: String,
        /// Error message from the reply.
        message: String,
    },
    /// The provider explicitly refused the requested model on startup.
    #[error("{what}: {message}")]
    ModelSelection {
        /// Operation that attempted the selection.
        what: String,
        /// Provider's reason for refusing the selection.
        message: String,
    },
    /// Writing or flushing the child process's input failed.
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

fn keep_diagnostic(tail: &Mutex<String>, text: &str) {
    if let Ok(mut tail) = tail.lock() {
        tail.push_str(text);
        if tail.len() > STDERR_TAIL {
            let cut = tail.len() - STDERR_TAIL;
            let cut = (cut..tail.len())
                .find(|i| tail.is_char_boundary(*i))
                .unwrap_or(0);
            tail.drain(..cut);
        }
    }
}

type WriteRequest = (Vec<u8>, mpsc::Sender<std::io::Result<()>>);

/// Why the stream is closed once a writer gave up on its line.
const WRITE_LOST: &str = "writing to Claude Code timed out";

/// The child's input. Another thread may hold it, to add a message to the turn while its own
/// runs a tool ([`ClaudeProcess::input`]): the lines go one at a time, each whole.
#[derive(Clone)]
pub(crate) struct Input {
    writes: mpsc::SyncSender<WriteRequest>,
    /// Held for as long as a line is written, never past its writer's deadline. True once one
    /// gave up on its line: it may have been partly sent, or still be in the writer's queue.
    lost: Arc<Mutex<bool>>,
}

impl Input {
    /// Whether the line went before `deadline`.
    pub(crate) fn send_until(&self, message: &Value, deadline: Instant) -> std::io::Result<bool> {
        let mut lost = self.lost.lock().unwrap_or_else(|p| p.into_inner());
        if *lost {
            return Err(std::io::ErrorKind::BrokenPipe.into());
        }
        let mut line = json_line(message).into_bytes();
        line.push(b'\n');
        if deadline.saturating_duration_since(Instant::now()).is_zero() {
            return Ok(false);
        }
        let (answer, received) = mpsc::channel();
        self.writes
            .try_send((line, answer))
            .map_err(|_| std::io::Error::from(std::io::ErrorKind::BrokenPipe))?;
        match received.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
            Ok(result) => result.map(|()| true),
            Err(RecvTimeoutError::Disconnected) => Err(std::io::ErrorKind::BrokenPipe.into()),
            Err(RecvTimeoutError::Timeout) => {
                *lost = true;
                Ok(false)
            }
        }
    }

    fn lost(&self) -> bool {
        *self.lost.lock().unwrap_or_else(|p| p.into_inner())
    }
}

/// A running Claude stream with its child process and queued messages.
pub struct ClaudeProcess {
    tree: bool,
    child: Child,
    input: Input,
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
    /// Starts the supplied command with piped streams and collects a redacted diagnostic tail.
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
        let mut stdin = child.stdin.take().expect("stdin piped");
        let (lines, writes) = mpsc::sync_channel::<WriteRequest>(1);
        let input = Input {
            writes: lines,
            lost: Arc::default(),
        };
        std::thread::spawn(move || {
            while let Ok((line, acknowledgement)) = writes.recv() {
                let result = stdin.write_all(&line).and_then(|_| stdin.flush());
                let failed = result.is_err();
                if acknowledgement.send(result).is_err() || failed {
                    return;
                }
            }
        });
        let stdout = child.stdout.take().expect("stdout piped");
        let mut stderr_pipe = child.stderr.take().expect("stderr piped");

        let stderr = Arc::new(Mutex::new(String::new()));
        let tail = Arc::clone(&stderr);
        let stderr_done = Arc::new(AtomicBool::new(false));
        let done = Arc::clone(&stderr_done);
        let mut masker = Masker::new(secrets.clone());
        std::thread::spawn(move || {
            let mut buffer = [0u8; 4096];
            while let Ok(n) = stderr_pipe.read(&mut buffer) {
                if n == 0 {
                    break;
                }
                // Masked before it is kept, and so before the tail is cut.
                keep_diagnostic(&tail, &String::from_utf8_lossy(&masker.feed(&buffer[..n])));
            }
            keep_diagnostic(&tail, &String::from_utf8_lossy(&masker.finish()));
            done.store(true, Ordering::Release);
        });

        let (sender, incoming) = mpsc::channel();
        let tail = Arc::clone(&stderr);
        let masker = Masker::new(secrets.clone());
        std::thread::spawn(move || {
            let mut reader = BufReader::new(stdout);
            let mut line = Vec::new();
            loop {
                line.clear();
                let closed = match reader
                    .by_ref()
                    .take(MAX_LINE as u64)
                    .read_until(b'\n', &mut line)
                {
                    Ok(0) => Some("end of stream".to_owned()),
                    Ok(_) if !line.ends_with(b"\n") && line.len() >= MAX_LINE => {
                        Some("line longer than 64 MiB".to_owned())
                    }
                    Ok(_) if line.iter().all(u8::is_ascii_whitespace) => None,
                    Ok(_) => match serde_json::from_slice::<Value>(&line) {
                        Ok(value) => {
                            if sender.send(Incoming::Line(value)).is_err() {
                                return;
                            }
                            None
                        }
                        Err(_) => {
                            let masked = masker.mask(std::mem::take(&mut line));
                            let text = orcharness_kernel_core::engine_exit::masked_tail(
                                &String::from_utf8_lossy(&masked),
                                &[],
                            );
                            let notice = format!(
                                "[orcharness] Claude skipped a non-JSON stdout line: {}",
                                text.chars().take(200).collect::<String>()
                            );
                            eprintln!("{notice}");
                            keep_diagnostic(&tail, &format!("{notice}\n"));
                            None
                        }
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
            input,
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
    fn settled_stderr_tail(&self, until: Instant) -> String {
        let deadline = (Instant::now() + STDERR_SETTLE).min(until);
        while !self.stderr_done.load(Ordering::Acquire) {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                break;
            }
            std::thread::sleep(left.min(Duration::from_millis(5)));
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
        let until = Instant::now() + limit;
        self.see_lost_input();
        let ended = self.reaped || exited_unreaped(&mut self.child);
        if !ended && self.closed.is_none() {
            return None;
        }
        let ended = ended
            || wait_unreaped(
                &mut self.child,
                until
                    .saturating_duration_since(Instant::now())
                    .min(SHUTDOWN_GRACE),
            );
        #[cfg(unix)]
        if self.tree && !self.reaped {
            // End the group before collecting its leader, while that id is still its own.
            kill_group(&self.child);
        }
        if !ended {
            // The stream has closed and the child used up its grace period.
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
        let stderr = self.settled_stderr_tail(until);
        let mut exit =
            orcharness_kernel_core::engine::EngineExit::of_child(&mut self.child, None, &stderr);
        if let (Some(exit), Some(reason)) = (&mut exit, &self.closed) {
            exit.reason = orcharness_kernel_core::engine::EngineExit::stopped(reason, false).reason;
        }
        self.reaped |= exit.is_some();
        exit
    }

    fn closed_error(&self, reason: &str, until: Instant) -> StreamError {
        // Short and redacted, as the exit's own tail.
        let tail =
            orcharness_kernel_core::engine_exit::masked_tail(&self.settled_stderr_tail(until), &[]);
        StreamError::Closed(if tail.is_empty() {
            reason.to_owned()
        } else {
            format!("{reason}\n{tail}")
        })
    }

    /// Writes and flushes one JSON line to the child.
    pub fn send(&mut self, message: &Value) -> Result<(), StreamError> {
        self.send_before(message, Instant::now() + WRITE_TIMEOUT)
    }

    pub(crate) fn send_before(
        &mut self,
        message: &Value,
        deadline: Instant,
    ) -> Result<(), StreamError> {
        if self.send_until(message, deadline)? {
            Ok(())
        } else {
            Err(StreamError::Closed(
                "writing to Claude Code timed out".into(),
            ))
        }
    }

    /// The caller can give up on the writer at its deadline. After that the input is no
    /// longer usable: the line may have been partly sent, or still be in the writer's queue.
    pub(crate) fn send_until(
        &mut self,
        message: &Value,
        deadline: Instant,
    ) -> Result<bool, StreamError> {
        self.see_lost_input();
        if let Some(reason) = &self.closed {
            return Err(self.closed_error(reason, deadline));
        }
        let sent = self
            .input
            .send_until(message, deadline)
            .map_err(StreamError::Write)?;
        self.see_lost_input();
        Ok(sent)
    }

    /// Its input, for a message added to the running turn from another thread.
    pub(crate) fn input(&self) -> Input {
        self.input.clone()
    }

    /// A line given up on, by whichever thread, closes the stream.
    fn see_lost_input(&mut self) {
        if self.closed.is_none() && self.input.lost() {
            self.closed = Some(WRITE_LOST.into());
        }
    }

    /// Answers a control request with a successful response body.
    pub fn respond(&mut self, request_id: &Value, response: Value) -> Result<(), StreamError> {
        self.respond_before(request_id, response, Instant::now() + WRITE_TIMEOUT)
    }

    pub(crate) fn respond_before(
        &mut self,
        request_id: &Value,
        response: Value,
        deadline: Instant,
    ) -> Result<(), StreamError> {
        self.send_before(
            &json!({ "type": "control_response", "response": {
            "subtype": "success", "request_id": request_id, "response": response,
        } }),
            deadline,
        )
    }

    /// Answers a control request with an error message.
    pub fn respond_error(&mut self, request_id: &Value, error: &str) -> Result<(), StreamError> {
        self.respond_error_before(request_id, error, Instant::now() + WRITE_TIMEOUT)
    }

    pub(crate) fn respond_error_before(
        &mut self,
        request_id: &Value,
        error: &str,
        deadline: Instant,
    ) -> Result<(), StreamError> {
        self.send_before(
            &json!({ "type": "control_response", "response": {
            "subtype": "error", "request_id": request_id, "error": error,
        } }),
            deadline,
        )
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
                    return Err(self.closed_error(&reason, deadline));
                }
                Err(RecvTimeoutError::Timeout) => continue,
                Err(RecvTimeoutError::Disconnected) => {
                    return Err(self.closed_error("reader stopped", deadline))
                }
            };
            if message["type"] == "control_response" && message["response"]["request_id"] == id {
                let response = &message["response"];
                if response["subtype"] == "success" {
                    return Ok(response["response"].clone());
                }
                let message = response["error"]
                    .as_str()
                    .unwrap_or("error without a message")
                    .to_owned();
                return Err(if response["errorKind"] == "model_selection" {
                    StreamError::ModelSelection { what, message }
                } else {
                    StreamError::Control { what, message }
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
        let deadline = Instant::now() + timeout;
        if let Some(message) = self.next_queued() {
            return Ok(Some(message));
        }
        self.see_lost_input();
        if let Some(reason) = &self.closed {
            return Err(self.closed_error(reason, deadline));
        }
        match self.incoming.recv_timeout(timeout) {
            Ok(Incoming::Line(message)) => Ok(Some(message)),
            Ok(Incoming::Closed(reason)) => {
                self.closed = Some(reason.clone());
                Err(self.closed_error(&reason, deadline))
            }
            Err(RecvTimeoutError::Timeout) => Ok(None),
            Err(RecvTimeoutError::Disconnected) => {
                Err(self.closed_error("reader stopped", deadline))
            }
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
            let deadline = Instant::now() + self.shutdown_grace;
            let write_deadline = deadline.min(Instant::now() + Duration::from_millis(50));
            if self.closed.is_none()
                && self
                    .send_until(&json!({"type":"shutdown"}), write_deadline)
                    .unwrap_or(false)
            {
                wait_unreaped(
                    &mut self.child,
                    deadline.saturating_duration_since(Instant::now()),
                );
            }
            // A transport's descendants can outlive it.
            kill_process_tree(&mut self.child);
        } else {
            let _ = self.child.kill();
        }
        let _ = self.child.wait();
    }
}

/// Terminates the process group of a CLI started for a single request.
pub(crate) fn kill_process_tree(child: &mut Child) {
    #[cfg(unix)]
    kill_group(child);
    #[cfg(windows)]
    if !exited_unreaped(child) {
        let executable = std::env::var_os("SystemRoot")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| std::path::PathBuf::from(r"C:\Windows"))
            .join("System32/taskkill.exe");
        let _ = Command::new(executable)
            .args(["/PID", &child.id().to_string(), "/T", "/F"])
            .output();
    }
    let _ = child.kill();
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
        std::thread::sleep(
            deadline
                .saturating_duration_since(Instant::now())
                .min(Duration::from_millis(10)),
        );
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
        let (_dir, process, pid) = bridge(&format!("{STUBBORN_CHILD}exec sleep 30\n"));
        let (answer, received) = mpsc::channel();
        process
            .input
            .writes
            .try_send((vec![b'x'; 4 << 20], answer))
            .unwrap();
        assert!(matches!(
            received.recv_timeout(Duration::from_millis(100)),
            Err(RecvTimeoutError::Timeout)
        ));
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
