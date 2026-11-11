//! JSON-RPC client for `codex app-server` (one JSON object per line on stdio,
//! without the `jsonrpc` field). Responses are matched by id; notifications
//! and server requests received meanwhile are queued for `next_message`.
use serde_json::{json, Value};
use std::collections::VecDeque;
use std::io::{BufRead, BufReader, Read, Write};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const MAX_LINE: usize = 64 * 1024 * 1024;
const STDERR_TAIL: usize = 8 * 1024;

#[derive(Debug, thiserror::Error)]
pub enum ClientError {
    #[error(
        "codex introuvable ou non exécutable ({0}) : installer Codex CLI ou définir ESCAPE_CODEX"
    )]
    Spawn(std::io::Error),
    #[error("préparation de codex : {0}")]
    Setup(std::io::Error),
    #[error("app-server arrêté : {0}")]
    Closed(String),
    #[error("{method} : délai de {seconds} s dépassé")]
    Timeout { method: String, seconds: u64 },
    #[error("{method} : erreur {code} : {message}")]
    Rpc {
        method: String,
        code: i64,
        message: String,
    },
    #[error("écriture vers app-server : {0}")]
    Write(std::io::Error),
}

#[derive(Debug, Clone, PartialEq)]
pub enum Message {
    Notification {
        method: String,
        params: Value,
    },
    /// The server waits for `respond` / `respond_error` with this id.
    Request {
        id: Value,
        method: String,
        params: Value,
    },
}

enum Incoming {
    Response {
        id: Value,
        outcome: Result<Value, (i64, String)>,
    },
    Message(Message),
    Closed(String),
}

pub struct AppServer {
    child: Child,
    stdin: ChildStdin,
    incoming: Receiver<Incoming>,
    queued: VecDeque<Message>,
    next_id: i64,
    stderr: Arc<Mutex<String>>,
    closed: Option<String>,
    /// Signed in with the login of the Codex CLI, see `auth::borrow_cli_login`.
    pub(crate) borrowed_login: bool,
}

fn classify(line: &str) -> Incoming {
    let Ok(value) = serde_json::from_str::<Value>(line) else {
        return Incoming::Closed(format!(
            "ligne JSON invalide : {}",
            line.chars().take(200).collect::<String>()
        ));
    };
    let id = value.get("id").cloned();
    let method = value
        .get("method")
        .and_then(Value::as_str)
        .map(str::to_owned);
    let params = value.get("params").cloned().unwrap_or(Value::Null);
    match (id, method) {
        (Some(id), Some(method)) => Incoming::Message(Message::Request { id, method, params }),
        (None, Some(method)) => Incoming::Message(Message::Notification { method, params }),
        (Some(id), None) => {
            let outcome = match value.get("error") {
                Some(error) => Err((
                    error.get("code").and_then(Value::as_i64).unwrap_or(0),
                    error
                        .get("message")
                        .and_then(Value::as_str)
                        .unwrap_or("erreur sans message")
                        .to_owned(),
                )),
                None => Ok(value.get("result").cloned().unwrap_or(Value::Null)),
            };
            Incoming::Response { id, outcome }
        }
        (None, None) => Incoming::Closed("message sans id ni méthode".into()),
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
        });

        let (sender, incoming) = mpsc::channel();
        std::thread::spawn(move || {
            let mut reader = BufReader::new(stdout);
            let mut line = String::new();
            loop {
                line.clear();
                match reader.by_ref().take(MAX_LINE as u64).read_line(&mut line) {
                    Ok(0) => {
                        let _ = sender.send(Incoming::Closed("fin de flux".into()));
                        return;
                    }
                    Ok(_) if !line.ends_with('\n') && line.len() >= MAX_LINE => {
                        let _ = sender.send(Incoming::Closed("ligne de plus de 64 Mio".into()));
                        return;
                    }
                    Ok(_) if line.trim().is_empty() => {}
                    Ok(_) => {
                        let message = classify(line.trim_end());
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
            stdin,
            incoming,
            queued: VecDeque::new(),
            next_id: 0,
            stderr,
            closed: None,
            borrowed_login: false,
        })
    }

    pub fn borrows_cli_login(&self) -> bool {
        self.borrowed_login
    }

    pub fn stderr_tail(&self) -> String {
        self.stderr
            .lock()
            .map(|t| t.trim().to_owned())
            .unwrap_or_default()
    }

    /// How the process ended, `None` while it runs (DEV-ESC-100).
    pub fn exit(&mut self) -> Option<escape_core::engine::EngineExit> {
        let stderr = self.stderr_tail();
        escape_core::engine::EngineExit::of_child(&mut self.child, self.closed.as_deref(), &stderr)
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
        let mut line = serde_json::to_vec(message).expect("JSON values serialize");
        line.push(b'\n');
        self.stdin
            .write_all(&line)
            .and_then(|_| self.stdin.flush())
            .map_err(ClientError::Write)
    }

    pub fn notify(&mut self, method: &str, params: Value) -> Result<(), ClientError> {
        let mut message = json!({ "method": method });
        if !params.is_null() {
            message["params"] = params;
        }
        self.write(&message)
    }

    pub fn respond(&mut self, id: &Value, result: Value) -> Result<(), ClientError> {
        self.write(&json!({ "id": id, "result": result }))
    }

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
            let wait = deadline.saturating_duration_since(Instant::now());
            match self.incoming.recv_timeout(wait) {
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
                    return Err(self.closed_error("lecteur arrêté"))
                }
            }
        }
    }

    /// Next notification or server request; `Ok(None)` on timeout.
    pub fn next_message(&mut self, timeout: Duration) -> Result<Option<Message>, ClientError> {
        if let Some(message) = self.queued.pop_front() {
            return Ok(Some(message));
        }
        if let Some(reason) = &self.closed {
            return Err(self.closed_error(&reason.clone()));
        }
        let deadline = Instant::now() + timeout;
        loop {
            match self
                .incoming
                .recv_timeout(deadline.saturating_duration_since(Instant::now()))
            {
                Ok(Incoming::Message(message)) => return Ok(Some(message)),
                Ok(Incoming::Response { .. }) => {}
                Ok(Incoming::Closed(reason)) => {
                    self.closed = Some(reason.clone());
                    return Err(self.closed_error(&reason));
                }
                Err(RecvTimeoutError::Timeout) => return Ok(None),
                Err(RecvTimeoutError::Disconnected) => {
                    return Err(self.closed_error("lecteur arrêté"))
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

    #[test]
    fn lines_are_classified_by_id_and_method() {
        assert!(matches!(
            classify(r#"{"id":3,"result":{"ok":true}}"#),
            Incoming::Response { outcome: Ok(_), .. }
        ));
        assert!(matches!(
            classify(r#"{"id":3,"error":{"code":-32600,"message":"non"}}"#),
            Incoming::Response {
                outcome: Err((-32600, _)),
                ..
            }
        ));
        assert!(matches!(
            classify(r#"{"id":"s1","method":"item/tool/call","params":{}}"#),
            Incoming::Message(Message::Request { .. })
        ));
        assert!(matches!(
            classify(r#"{"method":"turn/completed","params":{}}"#),
            Incoming::Message(Message::Notification { .. })
        ));
        assert!(matches!(classify("pas du json"), Incoming::Closed(_)));
    }
}
