//! JSON-RPC client for `codex app-server` (one JSON object per line on stdio,
//! without the `jsonrpc` field). Responses are matched by id; notifications
//! and server requests received meanwhile are queued for `next_message`.
use orcharness_kernel_core::engine_exit::{masked_tail, EngineExit};
use orcharness_kernel_core::harness::AgentDeadline;
use serde_json::{json, Value};
use std::collections::{HashMap, VecDeque};
use std::io::{BufRead, BufReader, Read, Write};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

const MAX_LINE: usize = 64 * 1024 * 1024;
const STDERR_TAIL: usize = 8 * 1024;
const STDERR_SETTLE: Duration = Duration::from_millis(200);

/// Failure to prepare or run app-server, or to complete an RPC exchange.
#[derive(Debug, thiserror::Error)]
pub enum ClientError {
    #[error(
        "codex not found or not executable ({0}): install Codex CLI or set ORCHARNESS_KERNEL_CODEX"
    )]
    /// The configured Codex executable could not be started.
    Spawn(std::io::Error),
    /// The app-server command or its local setup could not be prepared.
    #[error("preparing codex: {0}")]
    Setup(std::io::Error),
    /// The server stream ended before the pending exchange completed.
    #[error("app-server stopped: {0}")]
    Closed(String),
    /// No response arrived before the request's timeout.
    #[error("{method}: timed out after {seconds} s")]
    Timeout {
        /// Method whose request did not receive a response.
        method: String,
        /// Time allowed for the response, in seconds.
        seconds: u64,
    },
    /// The app-server returned an error response to the request.
    #[error("{method}: error {code}: {message}")]
    Rpc {
        /// Method whose request failed.
        method: String,
        /// Numeric error code returned by app-server.
        code: i64,
        /// Diagnostic from the app-server response.
        message: String,
    },
    /// Writing or flushing the app-server's input stream failed.
    #[error("writing to app-server: {0}")]
    Write(std::io::Error),
    /// The operator stopped the exchange or its overall deadline elapsed.
    #[error("{0}")]
    Control(String),
}

/// Unsolicited traffic arriving from Codex while the client waits.
#[derive(Debug, Clone, PartialEq)]
pub enum Message {
    /// A server update that requires no reply.
    Notification {
        /// Notification method name.
        method: String,
        /// Parameters supplied with the notification.
        params: Value,
    },
    /// The server waits for `respond` / `respond_error` with this id.
    Request {
        /// Server-supplied ID echoed in the response.
        id: Value,
        /// Method the app-server is asking the harness to perform.
        method: String,
        /// Arguments supplied with the request.
        params: Value,
    },
}

enum Incoming {
    Response { id: Value, outcome: Outcome },
    Message(Message),
    Closed(String),
}

type Outcome = Result<Value, (i64, String)>;

/// Who waits, by its id, for the answer to a request made beside the owner of the server
/// ([`SideRequests`]): the reader hands it over instead of queueing it.
#[derive(Default)]
struct Replies {
    asked: u64,
    waiting: HashMap<String, mpsc::Sender<Outcome>>,
}

/// Requests to a running server from another thread, while its owner reads nothing of it.
#[derive(Clone)]
pub(crate) struct SideRequests {
    stdin: Arc<Mutex<ChildStdin>>,
    replies: Arc<Mutex<Replies>>,
}

fn locked<T>(shared: &Mutex<T>) -> MutexGuard<'_, T> {
    shared
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

impl SideRequests {
    /// As [`AppServer::request`]; nothing else the server sends is taken from its owner.
    pub(crate) fn request(
        &self,
        method: &str,
        params: Value,
        timeout: Duration,
    ) -> Result<Value, ClientError> {
        let (sender, answer) = mpsc::channel();
        let id = {
            let mut replies = locked(&self.replies);
            replies.asked += 1;
            // Never one of the owner's, which are numbers.
            let id = format!("side-{}", replies.asked);
            replies.waiting.insert(id.clone(), sender);
            id
        };
        let sent = write_line(
            &self.stdin,
            &json!({ "id": id, "method": method, "params": params }),
        );
        let answered = sent.map(|()| answer.recv_timeout(timeout));
        locked(&self.replies).waiting.remove(&id);
        match answered? {
            Ok(outcome) => outcome.map_err(|(code, message)| ClientError::Rpc {
                method: method.into(),
                code,
                message,
            }),
            Err(RecvTimeoutError::Timeout) => Err(ClientError::Timeout {
                method: method.into(),
                seconds: timeout.as_secs(),
            }),
            Err(RecvTimeoutError::Disconnected) => {
                Err(ClientError::Closed("reader stopped".into()))
            }
        }
    }
}

/// The reader's end of [`Replies`]. Gone with it, which tells whoever still waits.
struct SideAnswers(Arc<Mutex<Replies>>);

impl SideAnswers {
    /// The message, unless it answers a request made beside the owner.
    fn take(&self, message: Incoming) -> Option<Incoming> {
        let Incoming::Response {
            id: Value::String(id),
            outcome,
        } = message
        else {
            return Some(message);
        };
        // Nobody left: a late answer, dropped as those of the owner's requests are.
        if let Some(waiting) = locked(&self.0).waiting.remove(&id) {
            let _ = waiting.send(outcome);
        }
        None
    }
}

impl Drop for SideAnswers {
    fn drop(&mut self) {
        locked(&self.0).waiting.clear();
    }
}

/// One JSON line, whole, whoever else writes.
fn write_line(stdin: &Mutex<ChildStdin>, message: &Value) -> Result<(), ClientError> {
    let mut line = serde_json::to_vec(message).expect("JSON values serialize");
    line.push(b'\n');
    let mut stdin = locked(stdin);
    stdin
        .write_all(&line)
        .and_then(|()| stdin.flush())
        .map_err(ClientError::Write)
}

/// Running Codex child with its JSON-RPC stream, reply queue and account state.
pub struct AppServer {
    child: Child,
    stdin: Input,
    replies: Arc<Mutex<Replies>>,
    deadline: Option<AgentDeadline>,
    incoming: Receiver<Incoming>,
    queued: VecDeque<Message>,
    next_id: i64,
    stderr: Arc<Mutex<String>>,
    stderr_done: Arc<AtomicBool>,
    closed: Option<String>,
    /// Signed in with the login of the Codex CLI, see `auth::borrow_cli_login`.
    pub(crate) borrowed_login: Option<crate::auth::CliLogin>,
}

type WriteRequest = (Vec<u8>, mpsc::Sender<std::io::Result<()>>);

enum Input {
    Direct(Arc<Mutex<ChildStdin>>),
    Bounded(mpsc::Sender<WriteRequest>),
}

fn classify(line: &[u8]) -> Option<Incoming> {
    let value = serde_json::from_slice::<Value>(line).ok()?;
    let id = value.get("id").cloned();
    let method = value
        .get("method")
        .and_then(Value::as_str)
        .map(str::to_owned);
    let params = value.get("params").cloned().unwrap_or(Value::Null);
    Some(match (id, method) {
        (Some(id), Some(method)) => Incoming::Message(Message::Request { id, method, params }),
        (None, Some(method)) => Incoming::Message(Message::Notification { method, params }),
        (Some(id), None) => {
            let outcome = match value.get("error") {
                Some(error) => Err((
                    error.get("code").and_then(Value::as_i64).unwrap_or(0),
                    error
                        .get("message")
                        .and_then(Value::as_str)
                        .unwrap_or("error without a message")
                        .to_owned(),
                )),
                None => Ok(value.get("result").cloned().unwrap_or(Value::Null)),
            };
            Incoming::Response { id, outcome }
        }
        (None, None) => Incoming::Closed("message without an id or a method".into()),
    })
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

impl AppServer {
    /// `command` is fully prepared (program, args, env); stdio is taken over here.
    pub fn spawn(mut command: Command) -> Result<Self, ClientError> {
        command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = command.spawn().map_err(ClientError::Spawn)?;
        let stdin = child.stdin.take().expect("stdin piped");
        let stdout = child.stdout.take().expect("stdout piped");
        let mut stderr_pipe = child.stderr.take().expect("stderr piped");

        let stderr = Arc::new(Mutex::new(String::new()));
        let tail = Arc::clone(&stderr);
        let stderr_done = Arc::new(AtomicBool::new(false));
        let done = Arc::clone(&stderr_done);
        std::thread::spawn(move || {
            let mut buffer = [0u8; 4096];
            while let Ok(n) = stderr_pipe.read(&mut buffer) {
                if n == 0 {
                    break;
                }
                keep_diagnostic(&tail, &String::from_utf8_lossy(&buffer[..n]));
            }
            done.store(true, Ordering::Release);
        });

        let (sender, incoming) = mpsc::channel();
        let replies = Arc::<Mutex<Replies>>::default();
        let side = SideAnswers(Arc::clone(&replies));
        let tail = Arc::clone(&stderr);
        std::thread::spawn(move || {
            let mut reader = BufReader::new(stdout);
            let mut line = Vec::new();
            loop {
                line.clear();
                match reader
                    .by_ref()
                    .take(MAX_LINE as u64)
                    .read_until(b'\n', &mut line)
                {
                    Ok(0) => {
                        let _ = sender.send(Incoming::Closed("end of stream".into()));
                        return;
                    }
                    Ok(_) if !line.ends_with(b"\n") && line.len() >= MAX_LINE => {
                        let _ = sender.send(Incoming::Closed("line longer than 64 MiB".into()));
                        return;
                    }
                    Ok(_) if line.iter().all(u8::is_ascii_whitespace) => {}
                    Ok(_) => {
                        let Some(message) = classify(&line) else {
                            let text = masked_tail(&String::from_utf8_lossy(&line), &[]);
                            let notice = format!(
                                "[orcharness] Codex skipped a non-JSON stdout line: {}",
                                text.chars().take(200).collect::<String>()
                            );
                            eprintln!("{notice}");
                            keep_diagnostic(&tail, &format!("{notice}\n"));
                            continue;
                        };
                        let Some(message) = side.take(message) else {
                            continue;
                        };
                        let fatal = matches!(message, Incoming::Closed(_));
                        if sender.send(message).is_err() || fatal {
                            return;
                        }
                    }
                    Err(error) => {
                        let _ = sender.send(Incoming::Closed(error.to_string()));
                        return;
                    }
                }
            }
        });
        Ok(Self {
            child,
            stdin: Input::Direct(Arc::new(Mutex::new(stdin))),
            replies,
            deadline: None,
            incoming,
            queued: VecDeque::new(),
            next_id: 0,
            stderr,
            stderr_done,
            closed: None,
            borrowed_login: None,
        })
    }

    pub(crate) fn set_deadline(&mut self, deadline: AgentDeadline) -> Result<(), ClientError> {
        deadline.remaining().map_err(ClientError::Control)?;
        let (send, receive) = mpsc::channel::<WriteRequest>();
        if let Input::Direct(stdin) = std::mem::replace(&mut self.stdin, Input::Bounded(send)) {
            std::thread::Builder::new()
                .name("orcharness-codex-bounded-input".into())
                .spawn(move || {
                    while let Ok((line, answer)) = receive.recv() {
                        let mut stdin = locked(&stdin);
                        let result = stdin.write_all(&line).and_then(|_| stdin.flush());
                        let failed = result.is_err();
                        let _ = answer.send(result);
                        if failed {
                            break;
                        }
                    }
                })
                .map_err(ClientError::Setup)?;
        }
        self.deadline = Some(deadline);
        Ok(())
    }

    fn recv<T>(
        &self,
        receiver: &Receiver<T>,
        until: Instant,
    ) -> Result<Result<T, RecvTimeoutError>, ClientError> {
        let Some(control) = self.deadline.as_ref() else {
            // `recv_timeout` of zero still takes a queued frame: a server that keeps the queue
            // ready would hold the wait past `until`.
            let wait = until.saturating_duration_since(Instant::now());
            if wait.is_zero() {
                return Ok(Err(RecvTimeoutError::Timeout));
            }
            return Ok(receiver.recv_timeout(wait));
        };
        loop {
            let remaining = control.remaining().map_err(ClientError::Control)?;
            let wait = until.saturating_duration_since(Instant::now());
            if wait.is_zero() {
                return Ok(Err(RecvTimeoutError::Timeout));
            }
            match receiver.recv_timeout(wait.min(remaining).min(Duration::from_millis(50))) {
                Err(RecvTimeoutError::Timeout) => {}
                result => return Ok(result),
            }
        }
    }

    /// Whether this server session was initialized with the borrowed CLI login.
    pub fn borrows_cli_login(&self) -> bool {
        self.borrowed_login.is_some()
    }

    /// Returns the retained diagnostic tail from app-server's standard error.
    pub fn stderr_tail(&self) -> String {
        self.stderr
            .lock()
            .map(|t| t.trim().to_owned())
            .unwrap_or_default()
    }

    /// How the process ended, `None` while it runs (DEV-ESC-100).
    pub fn exit(&mut self) -> Option<EngineExit> {
        let mut exit = EngineExit::of_child(&mut self.child, self.closed.as_deref(), "")?;
        // The stderr reader may still have the final lines after the child exits.
        let deadline = Instant::now() + STDERR_SETTLE;
        while !self.stderr_done.load(Ordering::Acquire) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
        }
        exit.stderr = masked_tail(&self.stderr_tail(), &[]);
        Some(exit)
    }

    fn closed_error(&self, reason: &str) -> ClientError {
        let tail = self.stderr_tail();
        let tail: String = tail
            .lines()
            .rev()
            .take(5)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect::<Vec<_>>()
            .join("\n");
        ClientError::Closed(if tail.is_empty() {
            reason.to_owned()
        } else {
            format!("{reason}\n{tail}")
        })
    }

    fn write(&mut self, message: &Value) -> Result<(), ClientError> {
        if let Some(reason) = &self.closed {
            return Err(self.closed_error(&reason.clone()));
        }
        match &self.stdin {
            Input::Direct(stdin) => write_line(stdin, message),
            Input::Bounded(writer) => {
                let mut line = serde_json::to_vec(message).expect("JSON values serialize");
                line.push(b'\n');
                let control = self
                    .deadline
                    .as_ref()
                    .expect("bounded writer has a deadline");
                let remaining = control.remaining().map_err(ClientError::Control)?;
                let (reply, answer) = mpsc::channel();
                writer
                    .send((line, reply))
                    .map_err(|_| self.closed_error("writer stopped"))?;
                self.recv(&answer, Instant::now() + remaining)?
                    .map_err(|e| self.closed_error(&e.to_string()))?
                    .map_err(ClientError::Write)
            }
        }
    }

    /// Requests made from another thread; `None` under a deadline, whose writes are bounded,
    /// and once the server stopped.
    pub(crate) fn side_requests(&self) -> Option<SideRequests> {
        match &self.stdin {
            Input::Direct(stdin) if self.closed.is_none() => Some(SideRequests {
                stdin: Arc::clone(stdin),
                replies: Arc::clone(&self.replies),
            }),
            _ => None,
        }
    }

    /// Sends a notification without allocating a request ID.
    pub fn notify(&mut self, method: &str, params: Value) -> Result<(), ClientError> {
        let mut message = json!({ "method": method });
        if !params.is_null() {
            message["params"] = params;
        }
        self.write(&message)
    }

    /// Answers a server request with a successful result.
    pub fn respond(&mut self, id: &Value, result: Value) -> Result<(), ClientError> {
        self.write(&json!({ "id": id, "result": result }))
    }

    /// Rejects a server request with an RPC error code and message.
    pub fn respond_error(
        &mut self,
        id: &Value,
        code: i64,
        message: &str,
    ) -> Result<(), ClientError> {
        self.write(&json!({ "id": id, "error": { "code": code, "message": message } }))
    }

    /// Sends a request and waits for its response, queueing everything else.
    pub fn request(
        &mut self,
        method: &str,
        params: Value,
        timeout: Duration,
    ) -> Result<Value, ClientError> {
        self.next_id += 1;
        let id = self.next_id;
        self.write(&json!({ "id": id, "method": method, "params": params }))?;
        let deadline = Instant::now() + timeout;
        loop {
            match self.recv(&self.incoming, deadline)? {
                Ok(Incoming::Response { id: got, outcome }) if got == json!(id) => {
                    return outcome.map_err(|(code, message)| ClientError::Rpc {
                        method: method.into(),
                        code,
                        message,
                    });
                }
                // A late answer to a request that already timed out.
                Ok(Incoming::Response { .. }) => {}
                Ok(Incoming::Message(message)) => self.queued.push_back(message),
                Ok(Incoming::Closed(reason)) => {
                    self.closed = Some(reason.clone());
                    return Err(self.closed_error(&reason));
                }
                Err(RecvTimeoutError::Timeout) => {
                    return Err(ClientError::Timeout {
                        method: method.into(),
                        seconds: timeout.as_secs(),
                    });
                }
                Err(RecvTimeoutError::Disconnected) => {
                    return Err(self.closed_error("reader stopped"))
                }
            }
        }
    }

    /// Next notification or server request; `Ok(None)` on timeout.
    pub fn next_message(&mut self, timeout: Duration) -> Result<Option<Message>, ClientError> {
        if let Some(control) = &self.deadline {
            control.remaining().map_err(ClientError::Control)?;
        }
        if let Some(message) = self.queued.pop_front() {
            return Ok(Some(message));
        }
        if let Some(reason) = &self.closed {
            return Err(self.closed_error(&reason.clone()));
        }
        let deadline = Instant::now() + timeout;
        loop {
            match self.recv(&self.incoming, deadline)? {
                Ok(Incoming::Message(message)) => return Ok(Some(message)),
                Ok(Incoming::Response { .. }) => {}
                Ok(Incoming::Closed(reason)) => {
                    self.closed = Some(reason.clone());
                    return Err(self.closed_error(&reason));
                }
                Err(RecvTimeoutError::Timeout) => return Ok(None),
                Err(RecvTimeoutError::Disconnected) => {
                    return Err(self.closed_error("reader stopped"))
                }
            }
        }
    }
}

impl Drop for AppServer {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn exit_keeps_stderr_after_the_child_ends() {
        let mut command = Command::new("/bin/sh");
        command.args(["-c", "(sleep 0.1; echo late >&2) >/dev/null & exit 3"]);
        let mut server = AppServer::spawn(command).unwrap();
        server.child.wait().unwrap();

        let exit = server.exit().unwrap();
        assert_eq!(exit.code, Some(3));
        assert_eq!(exit.stderr, "late");
    }

    /// A server (here a `sleep` that ends by itself) whose replies keep the queue ready: unrelated
    /// answers already queued when the wait is over are not taken, so `next_message` and
    /// `request` (`turn/start`, `turn/interrupt`) end at their deadline and leave them.
    #[cfg(unix)]
    #[test]
    fn a_ready_queue_does_not_keep_a_wait_past_its_deadline() {
        let mut command = Command::new("/bin/sleep");
        command.arg("10");
        let mut server = AppServer::spawn(command).unwrap();
        let (sender, receiver) = mpsc::channel();
        server.incoming = receiver;
        let unrelated = || Incoming::Response {
            id: json!(-1),
            outcome: Ok(json!({})),
        };
        for _ in 0..1000 {
            sender.send(unrelated()).unwrap();
        }
        assert!(matches!(server.next_message(Duration::ZERO), Ok(None)));
        assert!(server.incoming.try_recv().is_ok(), "the queue was drained");
        let result = server.request("turn/interrupt", json!({}), Duration::ZERO);
        assert!(
            matches!(result, Err(ClientError::Timeout { .. })),
            "{result:?}"
        );
        assert!(server.incoming.try_recv().is_ok(), "the queue was drained");
    }

    #[cfg(unix)]
    #[test]
    fn rlm_deadline_includes_a_server_that_never_answers() {
        let mut command = Command::new("/bin/sleep");
        command.arg("10");
        let mut server = AppServer::spawn(command).unwrap();
        server
            .set_deadline(AgentDeadline::with_timeout(
                Duration::from_millis(100),
                Default::default(),
            ))
            .unwrap();
        let started = Instant::now();
        let result = server.request("initialize", json!({}), Duration::from_secs(5));
        assert!(matches!(result, Err(ClientError::Control(_))), "{result:?}");
        assert!(started.elapsed() < Duration::from_secs(2));
    }

    #[cfg(unix)]
    #[test]
    fn rlm_interrupt_unblocks_a_write_to_an_unresponsive_server() {
        let mut command = Command::new("/bin/sleep");
        command.arg("10");
        let mut server = AppServer::spawn(command).unwrap();
        let turn = orcharness_kernel_core::harness::TurnControl::default();
        server
            .set_deadline(AgentDeadline::with_timeout(
                Duration::from_secs(5),
                turn.clone(),
            ))
            .unwrap();
        let canceller = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(100));
            turn.interrupt();
        });
        let started = Instant::now();
        let result = server.notify("turn/input", json!({"data": "x".repeat(2 * 1024 * 1024)}));
        canceller.join().unwrap();
        assert!(matches!(result, Err(ClientError::Control(_))), "{result:?}");
        assert!(started.elapsed() < Duration::from_secs(2));
    }

    /// Its answer goes to the thread that asked, everything else stays with the owner in its
    /// order; a request nobody answers ends at its timeout, and one the server's end cuts at once.
    #[cfg(unix)]
    #[test]
    fn a_side_request_takes_its_answer_alone_from_the_owner() {
        let mut command = Command::new("/bin/sh");
        command.args([
            "-c",
            r#"read line
printf '%s\n' '{"method":"first"}' '{"id":7,"result":"stray"}' '{"id":"side-1","result":{"turnId":"U1"}}' '{"method":"second"}'
read line; read line"#,
        ]);
        let mut server = AppServer::spawn(command).unwrap();
        let side = server.side_requests().unwrap();
        let ask = |timeout| {
            let side = side.clone();
            std::thread::spawn(move || side.request("turn/steer", json!({}), timeout))
                .join()
                .unwrap()
        };
        let answer = ask(Duration::from_secs(10)).unwrap();
        assert_eq!(answer, json!({ "turnId": "U1" }));
        for expected in ["first", "second"] {
            let next = server.next_message(Duration::from_secs(10)).unwrap();
            assert!(
                matches!(&next, Some(Message::Notification { method, .. }) if method == expected),
                "{next:?}"
            );
        }
        let silent = ask(Duration::from_millis(50));
        assert!(
            matches!(silent, Err(ClientError::Timeout { .. })),
            "{silent:?}"
        );
        // The server ends on this one.
        let started = Instant::now();
        assert!(ask(Duration::from_secs(20)).is_err());
        assert!(started.elapsed() < Duration::from_secs(10));
        assert!(server.next_message(Duration::from_secs(5)).is_err());
        assert!(server.side_requests().is_none());
    }

    #[test]
    fn lines_are_classified_by_id_and_method() {
        assert!(matches!(
            classify(br#"{"id":3,"result":{"ok":true}}"#),
            Some(Incoming::Response { outcome: Ok(_), .. })
        ));
        assert!(matches!(
            classify(br#"{"id":3,"error":{"code":-32600,"message":"non"}}"#),
            Some(Incoming::Response {
                outcome: Err((-32600, _)),
                ..
            })
        ));
        assert!(matches!(
            classify(br#"{"id":"s1","method":"item/tool/call","params":{}}"#),
            Some(Incoming::Message(Message::Request { .. }))
        ));
        assert!(matches!(
            classify(br#"{"method":"turn/completed","params":{}}"#),
            Some(Incoming::Message(Message::Notification { .. }))
        ));
        assert!(classify(b"not json").is_none());
    }
}
#[cfg(unix)]
#[test]
fn a_skipped_stdout_line_is_logged_with_at_most_200_characters() {
    let banner = format!("Update available {}", "x".repeat(240));
    let mut command = Command::new("/bin/sh");
    command
        .args([
            "-c",
            r#"printf '%s\n' "$BANNER"; read request; printf '%s\n' '{"id":1,"result":{}}'"#,
        ])
        .env("BANNER", &banner);
    let mut server = AppServer::spawn(command).unwrap();
    server
        .request("initialize", json!({}), Duration::from_secs(5))
        .unwrap();
    let tail = server.stderr_tail();
    let logged = tail.split_once("stdout line: ").unwrap().1;
    assert_eq!(logged, &banner[..200]);
}
