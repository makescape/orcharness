//! The agent process: JSON-RPC 2.0, one message per line on its stdio. Requests go
//! both ways; what arrives while orcharness waits for an answer is kept for later, in order.
//! The calls of orcharness's MCP server ([`crate::bridge`]) arrive on the same channel,
//! so the engine waits on one thing.
use crate::bridge::McpCall;
use orcharness_kernel_core::engine_exit::{masked_tail, EngineExit};
use serde_json::{json, Value};
use std::collections::VecDeque;
use std::io::{BufRead, BufReader, Read, Write};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const MAX_LINE: usize = 64 * 1024 * 1024;
const STDERR_TAIL: usize = 8 * 1024;
const STDERR_SETTLE: Duration = Duration::from_millis(200);

/// Failure to launch the ACP process or exchange a JSON-RPC message.
#[derive(Debug, thiserror::Error)]
pub enum RpcError {
    /// The configured agent executable could not be started.
    #[error("ACP agent not found or not executable: {0}")]
    Spawn(std::io::Error),
    /// The agent's stream closed, with its last diagnostic when available.
    #[error("ACP agent stopped: {0}")]
    Closed(String),
    /// The agent did not answer the outstanding request within its time budget.
    #[error("{what}: timed out after {seconds} s")]
    Timeout {
        /// Requested operation.
        what: String,
        /// Length of the waiting period in seconds.
        seconds: u64,
        /// Request to reconcile if a delayed response arrives.
        id: Value,
    },
    /// The agent answered with a JSON-RPC error.
    #[error("{what}: {message}")]
    Remote {
        /// Operation whose response carried the error.
        what: String,
        /// Diagnostic from the JSON-RPC error.
        message: String,
    },
    /// Writing or flushing the agent's request stream failed.
    #[error("writing to the ACP agent: {0}")]
    Write(std::io::Error),
}

/// What the engine waits for.
pub enum Incoming {
    /// A message of the agent: request, notification or response.
    Line(Value),
    /// The agent's input stream closed, with a reason when known.
    Closed(String),
    /// A `tools/call` of orcharness's MCP server.
    Call(McpCall),
}

/// Owns the ACP child and queues its RPC messages alongside MCP bridge calls.
pub struct AgentProcess {
    child: Child,
    stdin: ChildStdin,
    incoming: Receiver<Incoming>,
    queued: VecDeque<Incoming>,
    stderr: Arc<Mutex<String>>,
    stderr_done: Receiver<()>,
    closed: Option<String>,
    next_id: u64,
}

impl AgentProcess {
    /// `sender` and `incoming` are one channel: the bridge holds another sender.
    pub fn spawn(
        mut command: Command,
        sender: Sender<Incoming>,
        incoming: Receiver<Incoming>,
    ) -> Result<Self, RpcError> {
        command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = command.spawn().map_err(RpcError::Spawn)?;
        let stdin = child.stdin.take().expect("stdin piped");
        let stdout = child.stdout.take().expect("stdout piped");
        let mut stderr_pipe = child.stderr.take().expect("stderr piped");
        let stderr = Arc::new(Mutex::new(String::new()));
        let tail = Arc::clone(&stderr);
        let (done, stderr_done) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let mut buffer = [0u8; 4096];
            while let Ok(n) = stderr_pipe.read(&mut buffer) {
                if n == 0 {
                    break;
                }
                if let Ok(mut tail) = tail.lock() {
                    tail.push_str(&String::from_utf8_lossy(&buffer[..n]));
                    if tail.len() > STDERR_TAIL {
                        let cut = tail.len() - STDERR_TAIL;
                        let cut = (cut..tail.len())
                            .find(|i| tail.is_char_boundary(*i))
                            .unwrap_or(0);
                        tail.drain(..cut);
                    }
                }
            }
            let _ = done.send(());
        });
        std::thread::spawn(move || read_lines(stdout, sender));
        Ok(Self {
            child,
            stdin,
            incoming,
            queued: VecDeque::new(),
            stderr,
            stderr_done,
            closed: None,
            next_id: 0,
        })
    }

    /// The agent's process, for what holds its tree (`native::tree`).
    #[cfg(feature = "agy")]
    pub fn child(&self) -> &Child {
        &self.child
    }

    /// How the process ended, `None` while it runs (DEV-ESC-100).
    pub fn exit(&mut self) -> Option<EngineExit> {
        let mut exit = EngineExit::of_child(&mut self.child, self.closed.as_deref(), "")?;
        exit.stderr = self.diagnostic(STDERR_SETTLE);
        Some(exit)
    }

    fn diagnostic(&self, wait: Duration) -> String {
        // The stdout and stderr readers are independent. Wait for the final lines before
        // constructing an error from a stopped agent, within the caller's remaining budget.
        let _ = self.stderr_done.recv_timeout(wait);
        let tail = self.stderr.lock().map(|t| t.clone()).unwrap_or_default();
        masked_tail(&tail, &[])
    }

    fn closed_error(&self, reason: &str, wait: Duration) -> RpcError {
        let tail = self.diagnostic(wait);
        RpcError::Closed(if tail.is_empty() {
            reason.to_owned()
        } else {
            format!("{reason}\n{tail}")
        })
    }

    fn send(&mut self, message: &Value) -> Result<(), RpcError> {
        if let Some(reason) = self.closed.clone() {
            return Err(self.closed_error(&reason, Duration::ZERO));
        }
        let mut line = serde_json::to_vec(message).expect("JSON values serialize");
        line.push(b'\n');
        self.stdin
            .write_all(&line)
            .and_then(|_| self.stdin.flush())
            .map_err(RpcError::Write)
    }

    /// Sends a notification without allocating a request ID.
    pub fn notify(&mut self, method: &str, params: Value) -> Result<(), RpcError> {
        self.send(&json!({ "jsonrpc": "2.0", "method": method, "params": params }))
    }

    /// Sends the result for an incoming request using the agent's original ID.
    pub fn respond(&mut self, id: &Value, result: Value) -> Result<(), RpcError> {
        self.send(&json!({ "jsonrpc": "2.0", "id": id, "result": result }))
    }

    /// Rejects an incoming request with a JSON-RPC code and message.
    pub fn respond_error(&mut self, id: &Value, code: i64, message: &str) -> Result<(), RpcError> {
        self.send(&json!({ "jsonrpc": "2.0", "id": id, "error": {
            "code": code, "message": message,
        } }))
    }

    /// Sends a request without waiting; its answer comes through [`Self::next`].
    pub fn start_request(&mut self, method: &str, params: Value) -> Result<Value, RpcError> {
        self.next_id += 1;
        let id = json!(self.next_id);
        self.send(&json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params }))?;
        Ok(id)
    }

    /// Sends a request and waits for its answer; the rest is kept for [`Self::next`].
    pub fn request(
        &mut self,
        method: &str,
        params: Value,
        timeout: Duration,
    ) -> Result<Value, RpcError> {
        let deadline = Instant::now() + timeout;
        let id = match self.start_request(method, params) {
            Err(RpcError::Write(error)) if error.kind() == std::io::ErrorKind::BrokenPipe => {
                return Err(self.closed_error(
                    &error.to_string(),
                    deadline.saturating_duration_since(Instant::now()),
                ));
            }
            result => result?,
        };
        self.wait_response(method, id, deadline, timeout)
    }

    /// Wait again for a timed-out configuration request before sending a prompt on the
    /// session whose state it can still change.
    pub fn settle_request(
        &mut self,
        method: &str,
        id: Value,
        timeout: Duration,
    ) -> Result<Value, RpcError> {
        if let Some(at) = self.queued.iter().position(|incoming| {
            matches!(incoming, Incoming::Line(message) if is_response(message) && message["id"] == id)
        }) {
            if let Some(Incoming::Line(message)) = self.queued.remove(at) {
                return answer(method, &message);
            }
        }
        self.wait_response(method, id, Instant::now() + timeout, timeout)
    }

    fn wait_response(
        &mut self,
        method: &str,
        id: Value,
        deadline: Instant,
        timeout: Duration,
    ) -> Result<Value, RpcError> {
        loop {
            let wait = deadline.saturating_duration_since(Instant::now());
            let message = match self.incoming.recv_timeout(wait) {
                Ok(Incoming::Line(message)) => message,
                Ok(Incoming::Closed(reason)) => {
                    self.closed = Some(reason.clone());
                    return Err(self.closed_error(
                        &reason,
                        deadline.saturating_duration_since(Instant::now()),
                    ));
                }
                Ok(other) => {
                    self.queued.push_back(other);
                    continue;
                }
                Err(RecvTimeoutError::Timeout) => {
                    return Err(RpcError::Timeout {
                        what: method.into(),
                        seconds: timeout.as_secs(),
                        id,
                    })
                }
                Err(RecvTimeoutError::Disconnected) => {
                    return Err(self.closed_error(
                        "reader stopped",
                        deadline.saturating_duration_since(Instant::now()),
                    ))
                }
            };
            if is_response(&message) && message["id"] == id {
                return answer(method, &message);
            }
            self.queued.push_back(Incoming::Line(message));
        }
    }

    /// Takes out of the queue the `session/update`s of `session` that came while a request
    /// was waited for (what `session/load` replays), and returns their updates in order.
    pub fn drain_updates(&mut self, session: &str) -> Vec<Value> {
        let mut drained = Vec::new();
        self.queued.retain(|incoming| match incoming {
            Incoming::Line(message)
                if message["method"] == "session/update"
                    && message.get("id").is_none()
                    && message["params"]["sessionId"] == session =>
            {
                drained.push(message["params"]["update"].clone());
                false
            }
            _ => true,
        });
        drained
    }

    /// Next message or MCP call; `Ok(None)` on timeout.
    pub fn next(&mut self, timeout: Duration) -> Result<Option<Incoming>, RpcError> {
        if let Some(message) = self.queued.pop_front() {
            return Ok(Some(message));
        }
        if let Some(reason) = self.closed.clone() {
            return Err(self.closed_error(&reason, Duration::ZERO));
        }
        match self.incoming.recv_timeout(timeout) {
            Ok(Incoming::Closed(reason)) => {
                self.closed = Some(reason.clone());
                Err(self.closed_error(&reason, STDERR_SETTLE))
            }
            Ok(other) => Ok(Some(other)),
            Err(RecvTimeoutError::Timeout) => Ok(None),
            Err(RecvTimeoutError::Disconnected) => {
                Err(self.closed_error("reader stopped", STDERR_SETTLE))
            }
        }
    }
}

impl Drop for AgentProcess {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[cfg(all(test, unix))]
mod exit_tests {
    use super::*;

    #[test]
    fn a_start_failure_keeps_stderr_that_reaches_the_reader_after_stdout_closes() {
        let mut command = Command::new("/bin/sh");
        command.args([
            "-c",
            "read line; exec 1>&-; sleep 0.05; echo 'cannot start' >&2; exit 3",
        ]);
        let (sender, incoming) = std::sync::mpsc::channel();
        let mut agent = AgentProcess::spawn(command, sender, incoming).unwrap();
        let error = agent
            .request("initialize", json!({}), Duration::from_secs(5))
            .unwrap_err();
        assert!(error.to_string().contains("cannot start"), "{error}");
    }
}

/// A response: an id and no method.
pub fn is_response(message: &Value) -> bool {
    message.get("method").is_none() && message.get("id").is_some()
}

/// The result of a response, or its error.
pub fn answer(what: &str, message: &Value) -> Result<Value, RpcError> {
    match message.get("error") {
        Some(error) => Err(RpcError::Remote {
            what: what.into(),
            message: error["message"]
                .as_str()
                .unwrap_or("error without a message")
                .to_owned(),
        }),
        None => Ok(message.get("result").cloned().unwrap_or(Value::Null)),
    }
}

/// The agent's stdout, one JSON value per line, until it closes or sends anything else.
fn read_lines(stdout: impl Read, sender: Sender<Incoming>) {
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
}

/// A new channel for [`AgentProcess::spawn`] and the bridge.
pub fn channel() -> (Sender<Incoming>, Receiver<Incoming>) {
    mpsc::channel()
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn exit_keeps_stderr_after_stdout_closes() {
        let mut command = Command::new("/bin/sh");
        command.args(["-c", "(sleep 0.1; echo late >&2) >/dev/null & exit 3"]);
        let (sender, incoming) = channel();
        let mut process = AgentProcess::spawn(command, sender, incoming).unwrap();
        assert!(matches!(
            process.next(Duration::from_secs(2)),
            Err(RpcError::Closed(_))
        ));

        let exit = process.exit().unwrap();
        assert_eq!(exit.code, Some(3));
        assert_eq!(exit.stderr, "late");
    }
}
