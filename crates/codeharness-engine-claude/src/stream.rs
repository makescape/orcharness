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
    /// Set once stderr reached its end: the tail then holds the process's last words.
    stderr_done: Arc<AtomicBool>,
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
        let stderr_done = Arc::new(AtomicBool::new(false));
        let done = Arc::clone(&stderr_done);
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
            done.store(true, Ordering::Release);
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
            stderr_done,
            closed: None,
            next_id: 0,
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

    pub fn stderr_tail(&self) -> String {
        self.stderr
            .lock()
            .map(|t| t.trim().to_owned())
            .unwrap_or_default()
    }

    /// How the process ended, `None` while it runs (DEV-ESC-100).
    pub fn exit(&mut self) -> Option<codeharness_core::engine::EngineExit> {
        let stderr = if self.closed.is_some() {
            self.settled_stderr_tail()
        } else {
            self.stderr_tail()
        };
        codeharness_core::engine::EngineExit::of_child(
            &mut self.child,
            self.closed.as_deref(),
            &stderr,
        )
    }

    fn closed_error(&self, reason: &str) -> StreamError {
        let tail = self.settled_stderr_tail();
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
            let deadline = Instant::now() + SHUTDOWN_GRACE;
            while !exited_unreaped(&mut self.child) && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(10));
            }
            #[cfg(unix)]
            // Always, even once the bridge is gone: its Claude Code, in the same group, can
            // outlive it (one that ignores SIGTERM, a bridge stopped past its own grace). The
            // bridge is not reaped yet, so its group id cannot belong to anyone else.
            unsafe {
                libc::kill(-(self.child.id() as i32), libc::SIGKILL);
            }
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

#[cfg(all(test, unix))]
mod shutdown_tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    /// A bridge that leaves a child ignoring SIGTERM, as an SDK whose Claude Code does not
    /// stop, and exits at once on `shutdown`: closing must still leave nothing running.
    #[test]
    fn closing_kills_what_the_bridge_left_behind() {
        let dir = tempfile::tempdir().unwrap();
        let pid_file = dir.path().join("child.pid");
        let bridge = dir.path().join("bridge");
        std::fs::write(
            &bridge,
            format!(
                "#!/bin/sh\n(trap '' TERM; exec sleep 30) &\necho $! > '{}'\nread line\nexit 0\n",
                pid_file.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&bridge, std::fs::Permissions::from_mode(0o755)).unwrap();
        let mut command = Command::new(&bridge);
        command.env("CODEHARNESS_SDK_BRIDGE", "1");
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
        let started = Instant::now();
        drop(process);
        // The bridge exits on `shutdown`: no waiting for the grace period.
        assert!(
            started.elapsed() < Duration::from_secs(1),
            "{:?}",
            started.elapsed()
        );
        let deadline = Instant::now() + Duration::from_secs(2);
        while unsafe { libc::kill(pid, 0) } == 0 {
            assert!(Instant::now() < deadline, "the child survived its bridge");
            std::thread::sleep(Duration::from_millis(10));
        }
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
