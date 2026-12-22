//! The single tool exposed to the model: run a bash command in the workdir.

use std::collections::VecDeque;
use std::io::Read;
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

/// Upper bound for `--max-output-bytes`: the capture keeps no more.
pub const MAX_OUTPUT_BYTES: usize = 2 * CAPTURE_HALF;

/// Names, in the sandbox, the file that counts the seconds the user took to answer cards.
pub const WAITED: &str = "ORCHARNESS_BASH_WAITED";

/// The seconds that file counts (`proxy::Waits`), zero before the first card, and two more
/// while a card is open: a reader late by less than that still finds time to add.
pub fn waited(file: Option<&Path>) -> Duration {
    let (seconds, open) = counted(file);
    seconds + Duration::from_secs(2 * u64::from(open))
}

/// Where a reader starts counting: the seconds alone. Started while a card is open, it gets
/// the two seconds ahead as the card goes on.
pub fn waited_since(file: Option<&Path>) -> Duration {
    counted(file).0
}

fn counted(file: Option<&Path>) -> (Duration, bool) {
    let count = file.and_then(|file| std::fs::read_to_string(file).ok());
    let count = count.unwrap_or_default();
    let mut words = count.split_whitespace();
    let seconds = words.next().and_then(|seconds| seconds.parse().ok());
    (
        Duration::from_secs(seconds.unwrap_or(0)),
        words.next() == Some("1"),
    )
}

pub struct Output {
    /// Head and tail of the output; `dropped` bytes between them were lost.
    pub text: String,
    pub dropped: usize,
    /// Byte offset of the gap in the UTF-8 text, before redaction.
    pub gap: usize,
    pub complete: bool,
    pub exit_code: Option<i32>,
    pub timed_out: bool,
    pub duration: Duration,
    /// The background wrapper showed its log cut (`sandbox::BACKGROUND`).
    pub cut: bool,
}

/// Process groups started during a task. Background processes outlive their
/// `bash` call (servers the model starts) but not the task: dropping this
/// kills every group, so the next trial does not find them still running.
#[derive(Default)]
pub struct Groups(Vec<u32>);

impl Groups {
    /// Forget the groups without killing them: their processes are over and
    /// their ids may already name another user's process.
    pub fn forget(mut self) {
        self.0.clear();
    }

    /// The group of the last command run.
    pub fn last(&self) -> Option<u32> {
        self.0.last().copied()
    }
}

impl Drop for Groups {
    fn drop(&mut self) {
        kill_groups(&self.0);
    }
}

/// `env` is added to the allowlisted variables (proxy, placeholder tokens).
pub fn run(
    command: &str,
    workdir: &Path,
    timeout: Duration,
    env: &[(String, String)],
    groups: &mut Groups,
) -> std::io::Result<Output> {
    run_io(command, workdir, timeout, env, groups, Input::Closed)
}

pub enum Input<'a> {
    Closed,
    /// Closing stdin requests cancellation from the Docker supervisor.
    Stop(&'a Path),
    Bytes(Vec<u8>),
}

pub fn run_io(
    command: &str,
    workdir: &Path,
    timeout: Duration,
    env: &[(String, String)],
    groups: &mut Groups,
    input: Input<'_>,
) -> std::io::Result<Output> {
    let start = Instant::now();
    let counter = std::env::var_os(WAITED).map(std::path::PathBuf::from);
    let before = waited_since(counter.as_deref());
    let mut cmd = Command::new("bash");
    cmd.arg("-c")
        .arg(format!("exec 2>&1\n{command}"))
        .current_dir(workdir)
        .env_clear()
        .stdin(if matches!(input, Input::Closed) {
            Stdio::null()
        } else {
            Stdio::piped()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    crate::os::process_group(&mut cmd);
    for key in ENV_ALLOWLIST {
        if let Ok(value) = std::env::var(key) {
            cmd.env(key, value);
        }
    }
    cmd.envs(env.iter().map(|(k, v)| (k, v)));
    let mut child = cmd.spawn()?;
    let mut control_input = child.stdin.take();
    let stop_file = match input {
        Input::Stop(path) => Some(path),
        Input::Bytes(bytes) => {
            let mut pipe = control_input.take().expect("piped stdin");
            std::thread::spawn(move || {
                use std::io::Write;
                let _ = pipe.write_all(&bytes);
            });
            None
        }
        Input::Closed => None,
    };
    groups.0.push(child.id());
    let buf = Arc::new(Mutex::new(Capture::default()));
    let (done_tx, done_rx) = std::sync::mpsc::channel();
    let mut stdout = child.stdout.take().expect("piped stdout");
    let reader_buf = Arc::clone(&buf);
    std::thread::spawn(move || {
        let mut chunk = [0u8; 8192];
        let eof = loop {
            match stdout.read(&mut chunk) {
                Ok(0) => break true,
                Ok(n) => reader_buf.lock().unwrap().push(&chunk[..n]),
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(_) => break false,
            }
        };
        let _ = done_tx.send(eof);
    });

    let mut deadline = start + timeout;
    let (status, timed_out) = loop {
        if let Some(status) = child.try_wait()? {
            break (Some(status), false);
        }
        if control_input.is_some() && stop_file.is_some_and(Path::exists) {
            drop(control_input.take());
        }
        if Instant::now() >= deadline {
            // The time the user took to answer a card is not the command's.
            deadline = start + timeout + waited(counter.as_deref()).saturating_sub(before);
        }
        if Instant::now() >= deadline {
            kill_groups(&[child.id()]);
            let _ = child.kill();
            break (child.wait().ok(), true);
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    let complete = done_rx
        .recv_timeout(if timed_out {
            Duration::ZERO
        } else {
            DRAIN_GRACE
        })
        .unwrap_or(false);
    let (text, dropped, gap) = buf.lock().unwrap().finish();
    Ok(Output {
        text,
        dropped,
        gap,
        complete,
        exit_code: status.and_then(|s| s.code()),
        timed_out,
        duration: start.elapsed(),
        cut: false,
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

    /// Return head + tail and the number of bytes dropped between them, and
    /// free the buffers. A background process may still hold the pipe: its
    /// reader keeps draining it (closing the pipe would kill the process with
    /// SIGPIPE) but no longer stores anything.
    fn finish(&mut self) -> (String, usize, usize) {
        let dropped = self.dropped;
        let mut head = std::mem::take(&mut self.head);
        let tail = self.tail.make_contiguous();
        let (text, gap) = if dropped > 0 {
            let mut text = String::from_utf8_lossy(&head).into_owned();
            let gap = text.len();
            text.push_str(&String::from_utf8_lossy(tail));
            (text, gap)
        } else {
            head.extend_from_slice(tail);
            (String::from_utf8_lossy(&head).into_owned(), 0)
        };
        *self = Capture {
            finished: true,
            ..Capture::default()
        };
        (text, dropped, gap)
    }
}

/// Kill whole process groups so children of the shell die with them. The
/// helper shell gets an empty environment: it must never see the API key.
fn kill_groups(pgids: &[u32]) {
    if pgids.is_empty() {
        return;
    }
    let targets: Vec<String> = pgids.iter().map(|p| format!("-{p}")).collect();
    let _ = Command::new("bash")
        .args([
            "-c",
            &format!("kill -KILL -- {} 2>/dev/null", targets.join(" ")),
        ])
        .env_clear()
        .stderr(Stdio::null())
        .status();
}

/// Keep the head and the tail of `text` so that the result, omission marker
/// included, fits in `max_bytes`, cutting on char boundaries. `dropped` bytes
/// were already lost between head and tail by the capture.
pub fn truncate(text: &str, dropped: usize, max_bytes: usize) -> String {
    if dropped == 0 && text.len() <= max_bytes {
        return text.to_string();
    }
    // The marker never grows past its size for the whole output.
    let half = max_bytes.saturating_sub(omission(text.len() + dropped).len()) / 2;
    let mut head_end = half.min(text.len());
    while !text.is_char_boundary(head_end) {
        head_end -= 1;
    }
    let mut tail_start = text.len().saturating_sub(half).max(head_end);
    while !text.is_char_boundary(tail_start) {
        tail_start += 1;
    }
    let omitted = tail_start - head_end + dropped;
    format!(
        "{}{}{}",
        &text[..head_end],
        omission(omitted),
        &text[tail_start..]
    )
}

pub fn omission(bytes: usize) -> String {
    format!("\n[... {bytes} bytes omitted ...]\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp() -> std::path::PathBuf {
        std::env::temp_dir()
    }

    /// Running and not a zombie.
    fn alive(pid: &str) -> bool {
        Command::new("ps")
            .args(["-o", "stat=", "-p", pid])
            .output()
            .is_ok_and(|out| {
                let state = String::from_utf8_lossy(&out.stdout);
                !state.trim().is_empty() && !state.trim_start().starts_with('Z')
            })
    }

    fn run1(command: &str, timeout: Duration) -> Output {
        run(command, &tmp(), timeout, &[], &mut Groups::default()).unwrap()
    }

    #[test]
    fn runs_command_and_merges_stderr() {
        let out = run1("echo out; echo err >&2; exit 3", Duration::from_secs(5));
        assert_eq!(out.exit_code, Some(3));
        assert!(out.text.contains("out") && out.text.contains("err"));
        assert!(!out.timed_out);
    }

    #[test]
    fn background_process_survives_the_call_but_not_the_task() {
        let mut groups = Groups::default();
        let cmd = "sleep 300 >/dev/null 2>&1 & echo $!";
        let out = run(cmd, &tmp(), Duration::from_secs(5), &[], &mut groups).unwrap();
        let pid = out.text.trim().to_string();
        let alive = || alive(&pid);
        assert!(alive(), "background process gone after its call");
        drop(groups);
        let start = Instant::now();
        while alive() && start.elapsed() < Duration::from_secs(5) {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(!alive(), "background process outlived the task");
    }

    #[test]
    fn forgotten_groups_are_never_killed() {
        let mut groups = Groups::default();
        let cmd = "sleep 300 >/dev/null 2>&1 & echo $!";
        let out = run(cmd, &tmp(), Duration::from_secs(5), &[], &mut groups).unwrap();
        groups.forget();
        let pid = out.text.trim().to_string();
        let alive = alive(&pid);
        let _ = Command::new("kill").args(["-KILL", &pid]).status();
        assert!(alive, "a forgotten group was killed");
    }

    #[test]
    fn env_is_limited_to_allowlist() {
        let out = run1("env", Duration::from_secs(5));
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
        let out = run1("sleep 30 & sleep 30", Duration::from_millis(300));
        assert!(out.timed_out);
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
        let (text, dropped, gap) = c.finish();
        assert_eq!(gap, CAPTURE_HALF);
        assert!(text.starts_with("START") && text.ends_with("END"));
        assert_eq!(text.len() + dropped, 5 + 600 * 8192 + 3);
        c.push(b"late output from a background process");
        assert!(c.head.is_empty() && c.tail.is_empty() && c.tail.capacity() == 0);
    }

    #[test]
    fn truncate_keeps_head_and_tail_within_budget() {
        let text = format!("HEAD{}TAIL", "x".repeat(1000));
        let out = truncate(&text, 0, 100);
        assert!(out.starts_with("HEAD") && out.ends_with("TAIL"));
        assert!(out.contains("[... 9") && out.contains(" bytes omitted ...]"));
        assert!(out.len() <= 100, "{} bytes", out.len());
        assert_eq!(truncate("short", 0, 100), "short");
    }

    #[test]
    fn truncate_counts_bytes_dropped_by_the_capture() {
        let text = format!("{}{}", "H".repeat(60), "T".repeat(60));
        let out = truncate(&text, 1000, 100);
        let expected = format!(
            "{}\n[... 1050 bytes omitted ...]\n{}",
            "H".repeat(35),
            "T".repeat(35)
        );
        assert_eq!(out, expected);
    }

    #[test]
    fn truncate_respects_utf8() {
        let text = "é".repeat(100);
        let out = truncate(&text, 0, 40);
        assert!(out.contains("omitted") && out.len() <= 40);
    }
}
