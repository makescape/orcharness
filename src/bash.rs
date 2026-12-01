//! The single tool exposed to the model: run a bash command in the workdir.

use std::collections::VecDeque;
use std::io::Read;
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Environment variables copied into the sandbox. Everything else (API keys,
/// tokens, cloud credentials) is dropped: the child starts from an empty env.
pub const ENV_ALLOWLIST: &[&str] = &["PATH", "HOME", "USER", "LANG", "LC_ALL", "TERM", "TMPDIR"];

/// After the shell exits, how long to wait for background processes that
/// still hold the output pipe before returning what was read so far.
const DRAIN_GRACE: Duration = Duration::from_secs(2);

/// Bytes kept at each end of the raw output, before the final truncation.
const CAPTURE_HALF: usize = 1 << 20;

pub struct Output {
    pub text: String,
    pub exit_code: Option<i32>,
    pub timed_out: bool,
    pub duration: Duration,
}

/// `env` is added to the allowlisted variables (proxy, placeholder tokens).
pub fn run(
    command: &str,
    workdir: &Path,
    timeout: Duration,
    env: &[(String, String)],
) -> std::io::Result<Output> {
    let start = Instant::now();
    let mut cmd = Command::new("bash");
    cmd.arg("-c")
        .arg(format!("exec 2>&1\n{command}"))
        .current_dir(workdir)
        .env_clear()
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .process_group(0);
    for key in ENV_ALLOWLIST {
        if let Ok(value) = std::env::var(key) {
            cmd.env(key, value);
        }
    }
    cmd.envs(env.iter().map(|(k, v)| (k, v)));
    let mut child = cmd.spawn()?;
    let buf = Arc::new(Mutex::new(Capture::default()));
    let (done_tx, done_rx) = std::sync::mpsc::channel();
    let mut stdout = child.stdout.take().expect("piped stdout");
    let reader_buf = Arc::clone(&buf);
    std::thread::spawn(move || {
        let mut chunk = [0u8; 8192];
        while let Ok(n) = stdout.read(&mut chunk) {
            if n == 0 {
                break;
            }
            reader_buf.lock().unwrap().push(&chunk[..n]);
        }
        let _ = done_tx.send(());
    });

    let deadline = start + timeout;
    let (status, timed_out) = loop {
        if let Some(status) = child.try_wait()? {
            break (Some(status), false);
        }
        if Instant::now() >= deadline {
            kill_group(&mut child);
            break (child.wait().ok(), true);
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    let _ = done_rx.recv_timeout(if timed_out {
        Duration::ZERO
    } else {
        DRAIN_GRACE
    });
    let mut text = buf.lock().unwrap().finish();
    if timed_out {
        text.push_str(&format!("\n[timed out after {}s]", timeout.as_secs()));
    }
    Ok(Output {
        text,
        exit_code: status.and_then(|s| s.code()),
        timed_out,
        duration: start.elapsed(),
    })
}

/// Bounded output capture: the first and last `CAPTURE_HALF` bytes are kept
/// while the command runs, so a chatty process cannot exhaust memory.
#[derive(Default)]
struct Capture {
    head: Vec<u8>,
    tail: VecDeque<u8>,
    dropped: usize,
    finished: bool,
}

impl Capture {
    fn push(&mut self, mut bytes: &[u8]) {
        if self.finished {
            return;
        }
        let room = CAPTURE_HALF - self.head.len();
        let n = room.min(bytes.len());
        self.head.extend_from_slice(&bytes[..n]);
        bytes = &bytes[n..];
        self.tail.extend(bytes);
        let excess = self.tail.len().saturating_sub(CAPTURE_HALF);
        self.tail.drain(..excess);
        self.dropped += excess;
    }

    fn text(&self) -> String {
        let mut bytes = self.head.clone();
        if self.dropped > 0 {
            bytes.extend_from_slice(
                format!("\n[... {} bytes dropped ...]\n", self.dropped).as_bytes(),
            );
        }
        bytes.extend(&self.tail);
        String::from_utf8_lossy(&bytes).into_owned()
    }

    /// Return the text and free the buffers. A background process may still
    /// hold the pipe: its reader keeps draining it (closing the pipe would
    /// kill the process with SIGPIPE) but no longer stores anything.
    fn finish(&mut self) -> String {
        let text = self.text();
        *self = Capture {
            finished: true,
            ..Capture::default()
        };
        text
    }
}

/// Kill the whole process group so children of the shell die with it. The
/// helper shell gets an empty environment: it must never see the API key.
fn kill_group(child: &mut std::process::Child) {
    let _ = Command::new("bash")
        .args(["-c", &format!("kill -KILL -- -{}", child.id())])
        .env_clear()
        .stderr(Stdio::null())
        .status();
    let _ = child.kill();
}

/// Keep the head and the tail of `text` so that the result fits in about
/// `max_bytes`, cutting on char boundaries.
pub fn truncate(text: &str, max_bytes: usize) -> String {
    if text.len() <= max_bytes {
        return text.to_string();
    }
    let half = max_bytes / 2;
    let mut head_end = half;
    while !text.is_char_boundary(head_end) {
        head_end -= 1;
    }
    let mut tail_start = text.len() - half;
    while !text.is_char_boundary(tail_start) {
        tail_start += 1;
    }
    let omitted = tail_start - head_end;
    format!(
        "{}\n[... {omitted} bytes omitted ...]\n{}",
        &text[..head_end],
        &text[tail_start..]
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp() -> std::path::PathBuf {
        std::env::temp_dir()
    }

    #[test]
    fn runs_command_and_merges_stderr() {
        let out = run(
            "echo out; echo err >&2; exit 3",
            &tmp(),
            Duration::from_secs(5),
            &[],
        )
        .unwrap();
        assert_eq!(out.exit_code, Some(3));
        assert!(out.text.contains("out") && out.text.contains("err"));
        assert!(!out.timed_out);
    }

    #[test]
    fn env_is_limited_to_allowlist() {
        let out = run("env", &tmp(), Duration::from_secs(5), &[]).unwrap();
        for line in out.text.lines() {
            let name = line.split('=').next().unwrap();
            // bash itself exports PWD, SHLVL and `_`.
            assert!(
                ENV_ALLOWLIST.contains(&name) || ["PWD", "SHLVL", "_"].contains(&name),
                "unexpected env var leaked into sandbox: {name}"
            );
        }
    }

    #[test]
    fn timeout_kills_process_group() {
        let start = Instant::now();
        let out = run(
            "sleep 30 & sleep 30",
            &tmp(),
            Duration::from_millis(300),
            &[],
        )
        .unwrap();
        assert!(out.timed_out);
        assert!(out.text.contains("timed out"));
        assert!(start.elapsed() < Duration::from_secs(5));
    }

    #[test]
    fn capture_is_bounded() {
        let mut c = Capture::default();
        c.push(b"START");
        for _ in 0..600 {
            c.push(&[b'x'; 8192]);
        }
        c.push(b"END");
        assert!(c.head.len() == CAPTURE_HALF && c.tail.len() == CAPTURE_HALF);
        let text = c.text();
        assert!(text.starts_with("START") && text.ends_with("END"));
        assert!(text.contains("bytes dropped"));
        assert_eq!(c.finish(), text);
        c.push(b"late output from a background process");
        assert!(c.head.is_empty() && c.tail.is_empty() && c.tail.capacity() == 0);
    }

    #[test]
    fn truncate_keeps_head_and_tail() {
        let text = format!("HEAD{}TAIL", "x".repeat(1000));
        let out = truncate(&text, 100);
        assert!(out.starts_with("HEAD") && out.ends_with("TAIL"));
        assert!(out.contains("bytes omitted"));
        assert!(out.len() < 200);
        assert_eq!(truncate("short", 100), "short");
    }

    #[test]
    fn truncate_respects_utf8() {
        let text = "é".repeat(100);
        let out = truncate(&text, 15);
        assert!(out.contains("omitted"));
    }
}
