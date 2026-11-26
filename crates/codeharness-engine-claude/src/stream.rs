//! Claude Code `-p` over stream-json: one JSON object per line on stdio,
//! tagged by `type`. Control requests go both ways (`control_request` /
//! `control_response`, matched by `request_id`).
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
pub enum StreamError {
    #[error(
        "claude introuvable ou non exécutable ({0}) : installer Claude Code ou définir CODEHARNESS_CLAUDE"
    )]
    Spawn(std::io::Error),
    #[error(
        "pont Claude Agent SDK introuvable ou non exécutable ({0}) : réinstaller codeharness ou définir \
         CODEHARNESS_CLAUDE_SDK ; pour revenir à `claude -p`, désactiver le flag claude.sdk (claude.sdk=off){hint}",
        hint = bridge_loader_hint(.0)
    )]
    SpawnBridge(std::io::Error),
    #[error("Claude Code arrêté : {0}")]
    Closed(String),
    #[error("{what} : délai de {seconds} s dépassé")]
    Timeout { what: String, seconds: u64 },
    #[error("{what} : {message}")]
    Control { what: String, message: String },
    #[error("écriture vers Claude Code : {0}")]
    Write(std::io::Error),
}

fn bridge_loader_hint(error: &std::io::Error) -> &'static str {
    if cfg!(target_os = "linux") && error.kind() == std::io::ErrorKind::NotFound {
        "; si le fichier existe, vérifier aussi son interpréteur ou son chargeur ELF et les bibliothèques requises"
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
    closed: Option<String>,
    next_id: u64,
}

impl ClaudeProcess {
    pub fn spawn(mut command: Command) -> Result<Self, StreamError> {
        let tree = command
            .get_envs()
            .any(|(k, v)| k == "CODEHARNESS_SDK_BRIDGE" && v == Some(std::ffi::OsStr::new("1")));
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
                let closed = match reader.by_ref().take(MAX_LINE as u64).read_line(&mut line) {
                    Ok(0) => Some("fin de flux".to_owned()),
                    Ok(_) if !line.ends_with('\n') && line.len() >= MAX_LINE => {
                        Some("ligne de plus de 64 Mio".to_owned())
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
                            "ligne JSON invalide : {}",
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
            closed: None,
            next_id: 0,
        })
    }

    pub fn stderr_tail(&self) -> String {
        self.stderr
            .lock()
            .map(|t| t.trim().to_owned())
            .unwrap_or_default()
    }

    /// How the process ended, `None` while it runs (DEV-ESC-100).
    pub fn exit(&mut self) -> Option<codeharness_core::engine::EngineExit> {
        let stderr = self.stderr_tail();
        codeharness_core::engine::EngineExit::of_child(
            &mut self.child,
            self.closed.as_deref(),
            &stderr,
        )
    }

    fn closed_error(&self, reason: &str) -> StreamError {
        let tail = self.stderr_tail();
        let lines: Vec<&str> = tail.lines().collect();
        let tail = lines[lines.len().saturating_sub(5)..].join("\n");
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
        self.next_id += 1;
        let id = format!("codeharness-{}", self.next_id);
        let what = request["subtype"].as_str().unwrap_or("contrôle").to_owned();
        self.send(&json!({ "type": "control_request", "request_id": id, "request": request }))?;
        let deadline = Instant::now() + timeout;
        loop {
            let wait = deadline.saturating_duration_since(Instant::now());
            if wait.is_zero() {
                return Err(StreamError::Timeout {
                    what,
                    seconds: timeout.as_secs(),
                });
            }
            let message = match self.incoming.recv_timeout(wait) {
                Ok(Incoming::Line(message)) => message,
                Ok(Incoming::Closed(reason)) => {
                    self.closed = Some(reason.clone());
                    return Err(self.closed_error(&reason));
                }
                Err(RecvTimeoutError::Timeout) => {
                    return Err(StreamError::Timeout {
                        what,
                        seconds: timeout.as_secs(),
                    })
                }
                Err(RecvTimeoutError::Disconnected) => {
                    return Err(self.closed_error("lecteur arrêté"))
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
                        .unwrap_or("erreur sans message")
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
            Err(RecvTimeoutError::Disconnected) => Err(self.closed_error("lecteur arrêté")),
        }
    }

    /// Frames already read while waiting for a control response.
    pub fn next_queued(&mut self) -> Option<Value> {
        self.queued.pop_front()
    }
}

impl Drop for ClaudeProcess {
    fn drop(&mut self) {
        if self.tree {
            let _ = self.send(&json!({"type":"shutdown"}));
            let deadline = Instant::now() + Duration::from_secs(2);
            loop {
                if self.child.try_wait().ok().flatten().is_some() {
                    return;
                }
                if Instant::now() >= deadline {
                    break;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            #[cfg(unix)]
            // The child is still live and leads a group created by this spawn.
            unsafe {
                libc::kill(-(self.child.id() as i32), libc::SIGKILL);
            }
            #[cfg(windows)]
            {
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

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn a_missing_bridge_interpreter_includes_an_actionable_hint() {
        let dir = tempfile::tempdir().unwrap();
        let bridge = dir.path().join("bridge");
        std::fs::write(&bridge, "#!/definitely-absent-interpreter\n").unwrap();
        std::fs::set_permissions(&bridge, std::fs::Permissions::from_mode(0o755)).unwrap();
        let mut command = Command::new(&bridge);
        command.env("CODEHARNESS_SDK_BRIDGE", "1");
        let error = match ClaudeProcess::spawn(command) {
            Err(StreamError::SpawnBridge(error)) => StreamError::SpawnBridge(error),
            _ => panic!("expected a bridge spawn error"),
        };
        assert!(error.to_string().contains("chargeur ELF"));

        let mut missing = Command::new(dir.path().join("missing"));
        missing.env("CODEHARNESS_SDK_BRIDGE", "1");
        assert!(matches!(
            ClaudeProcess::spawn(missing),
            Err(StreamError::SpawnBridge(_))
        ));

        let mut missing_cwd = Command::new(&bridge);
        missing_cwd
            .env("CODEHARNESS_SDK_BRIDGE", "1")
            .current_dir(dir.path().join("missing"));
        assert!(matches!(
            ClaudeProcess::spawn(missing_cwd),
            Err(StreamError::SpawnBridge(_))
        ));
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
