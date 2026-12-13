//! How an engine's process ended (DEV-ESC-100), as [`crate::engine::Engine::exited`]
//! reports it, and how many restarts a session allows for it.
//!
//! An engine's process may quit between two turns or during one: a crash, a kill, an
//! update of its program, the machine asleep, out of memory. The host then starts a new
//! one for the next turn, from a recap of the journal, within [`RestartBudget`]. What the
//! process wrote last on stderr is kept redacted: the journal and the window read it.
use serde::Serialize;
use std::collections::VecDeque;
use std::process::{Child, ExitStatus};
use std::time::{Duration, Instant};

/// Restarts allowed in [`RESTART_WINDOW`], as for the kernel: beyond, none until the
/// oldest leaves the window.
pub const MAX_RESTARTS: usize = 3;
/// Rolling interval used to decide whether automatic restart is still allowed.
pub const RESTART_WINDOW: Duration = Duration::from_secs(5 * 60);

/// How long a process whose output closed gets to exit before orcharness stops it.
const EXIT_GRACE: Duration = Duration::from_secs(2);
/// Lines of stderr kept, and the longest one.
const STDERR_LINES: usize = 5;
const STDERR_LINE_MAX: usize = 300;

/// How an engine's process ended.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EngineExit {
    /// Child process exit code, absent when it ended by signal or could not be collected.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub code: Option<i32>,
    /// The signal that ended it (Unix).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub signal: Option<i32>,
    /// The last lines it wrote on stderr, redacted.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub stderr: String,
    /// What orcharness saw: its output closing, or why orcharness stopped it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// Orcharness stopped it for a cap (the task's budget, the time limit of a turn): its
    /// restart is not a crash and does not count against [`RestartBudget`].
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub cap: bool,
}

impl EngineExit {
    /// Orcharness stopped the process itself, for `reason`; `cap` when for a cap.
    pub fn stopped(reason: &str, cap: bool) -> Self {
        Self {
            reason: Some(first_line(reason)),
            cap,
            ..Self::default()
        }
    }

    /// How `child` ended, `None` while it runs. `closed`: why its output stopped, if it
    /// did; such a process gets [`EXIT_GRACE`] to exit, then is killed, since nothing
    /// can reach it any more. `stderr`: what it wrote last there, redacted here.
    pub fn of_child(child: &mut Child, closed: Option<&str>, stderr: &str) -> Option<Self> {
        let status = match closed {
            None => child.try_wait().ok()??,
            Some(_) => {
                let deadline = Instant::now() + EXIT_GRACE;
                loop {
                    match child.try_wait() {
                        Ok(Some(status)) => break status,
                        Ok(None) if Instant::now() < deadline => {
                            std::thread::sleep(Duration::from_millis(20));
                        }
                        // Still there without a way to talk to it, or unknowable: stopped.
                        _ => {
                            let _ = child.kill();
                            break child.wait().ok()?;
                        }
                    }
                }
            }
        };
        let mut exit = Self::of_status(status, stderr);
        exit.reason = closed.map(first_line);
        Some(exit)
    }

    fn of_status(status: ExitStatus, stderr: &str) -> Self {
        #[cfg(unix)]
        let signal = std::os::unix::process::ExitStatusExt::signal(&status);
        #[cfg(not(unix))]
        let signal = None;
        Self {
            code: status.code(),
            signal,
            stderr: stderr_tail(stderr),
            ..Self::default()
        }
    }

    /// For the model, in English: `exit code 3`, `signal 9`.
    pub fn status(&self) -> String {
        match (self.code, self.signal) {
            (Some(code), _) => format!("exit code {code}"),
            (None, Some(signal)) => format!("signal {signal}"),
            (None, None) if self.reason.is_some() => "stopped".to_owned(),
            (None, None) => "unknown exit status".to_owned(),
        }
    }

    /// For the window and the errors, in French: `code 3`, `signal 9`, why orcharness stopped
    /// it, and its last line on stderr.
    pub fn summary(&self) -> String {
        let mut parts = Vec::new();
        if let Some(code) = self.code {
            parts.push(format!("code {code}"));
        }
        if let Some(signal) = self.signal {
            parts.push(format!("signal {signal}"));
        }
        if let Some(reason) = &self.reason {
            parts.push(reason.clone());
        }
        if let Some(line) = self.stderr.lines().last() {
            parts.push(line.to_owned());
        }
        match parts.is_empty() {
            true => "unknown cause".to_owned(),
            false => parts.join(" · "),
        }
    }
}

fn first_line(text: &str) -> String {
    let line = text.lines().next().unwrap_or_default().trim();
    cut(&orcharness_kernel_store::redact::redact(line))
}

fn cut(line: &str) -> String {
    match line.char_indices().nth(STDERR_LINE_MAX) {
        Some((at, _)) => format!("{}…", &line[..at]),
        None => line.to_owned(),
    }
}

/// What a masked value becomes.
pub use orcharness_kernel_store::redact::REDACTED;

/// [`stderr_tail`] with each of `values` masked first: what a program wrote last on
/// stderr, short, without the secrets it was given in its environment (a value under
/// 8 bytes is not masked, as everywhere else). For an error message.
pub fn masked_tail(stderr: &str, values: &[&str]) -> String {
    let mut text = stderr.to_owned();
    for value in values.iter().filter(|v| v.len() >= 8) {
        text = text.replace(value, orcharness_kernel_store::redact::REDACTED);
    }
    stderr_tail(&text)
}

/// The last [`STDERR_LINES`] non-empty lines, each cut, redacted.
fn stderr_tail(stderr: &str) -> String {
    let lines: Vec<&str> = stderr
        .lines()
        .map(str::trim_end)
        .filter(|l| !l.trim().is_empty())
        .collect();
    let kept = &lines[lines.len().saturating_sub(STDERR_LINES)..];
    let text = kept.iter().map(|l| cut(l)).collect::<Vec<_>>().join("\n");
    orcharness_kernel_store::redact::redact(&text)
}

/// A restart [`RestartBudget::admit`] allows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Restart {
    /// Restarts of this session so far, this one included.
    pub number: u32,
    /// Restarts counted in the window, this one included; 0 after a cap.
    pub recent: usize,
    /// Maximum automatic restarts permitted in the rolling interval.
    pub max: usize,
    /// Length of the restart accounting interval in seconds.
    pub window_secs: u64,
}

/// The restarts of one session's engine: at most [`MAX_RESTARTS`] crashes restarted in
/// [`RESTART_WINDOW`]. A refused restart is not counted: the oldest one leaving the
/// window lets the next message try again.
///
/// - Measures: the engine restarts of one session after an exit that is not a cap, over
///   the window; a stop for a cap (a budget, the turn timeout) is not counted.
/// - Origin: DEV-ESC-100 (08/11/2026), chosen "like 3 kernel crashes in 5 minutes"
///   (`orcharness-kernel-python/src/supervisor.rs`), so that an engine dying at every start
///   cannot loop (`docs/agents/engine-restarts.md`); no measurement is written for them.
/// - At the limit: `task.engine_restart_refused`, the turn is not run, and the message says
///   to retry in a few minutes or to change engine.
/// - Changed: here, for every host.
#[derive(Debug, Default)]
pub struct RestartBudget {
    counted: VecDeque<Instant>,
    total: u32,
}

impl RestartBudget {
    /// One more restart after `exit`, or the number in the window that refuses it.
    pub fn admit(&mut self, exit: &EngineExit, now: Instant) -> Result<Restart, usize> {
        while self
            .counted
            .front()
            .is_some_and(|t| now.duration_since(*t) > RESTART_WINDOW)
        {
            self.counted.pop_front();
        }
        if !exit.cap {
            if self.counted.len() >= MAX_RESTARTS {
                return Err(self.counted.len());
            }
            self.counted.push_back(now);
        }
        self.total += 1;
        Ok(Restart {
            number: self.total,
            recent: if exit.cap { 0 } else { self.counted.len() },
            max: MAX_RESTARTS,
            window_secs: RESTART_WINDOW.as_secs(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn crash() -> EngineExit {
        EngineExit {
            code: Some(1),
            ..EngineExit::default()
        }
    }

    #[test]
    fn three_crashes_restart_in_five_minutes_and_a_cap_does_not_count() {
        let mut budget = RestartBudget::default();
        let start = Instant::now();
        for n in 1..=3 {
            let restart = budget.admit(&crash(), start).unwrap();
            assert_eq!((restart.number, restart.recent), (n, n as usize));
        }
        assert_eq!(budget.admit(&crash(), start), Err(3));
        // A stop for a cap restarts anyway, and is not counted.
        let cap = EngineExit::stopped("budget spent", true);
        let restart = budget.admit(&cap, start).unwrap();
        assert_eq!((restart.number, restart.recent), (4, 0));
        assert_eq!(budget.admit(&crash(), start), Err(3));
        // The oldest leaves the window: one more.
        let later = start + RESTART_WINDOW + Duration::from_secs(1);
        assert_eq!(budget.admit(&crash(), later).unwrap().recent, 1);
    }

    #[test]
    fn the_cause_keeps_the_last_lines_of_stderr_redacted() {
        let mut stderr = String::from("first\n\n");
        for n in 0..8 {
            stderr.push_str(&format!("line {n}\n"));
        }
        stderr.push_str("panic: token sk-ant-api03-abcdefghijklmnopqrstuvwxyz\n");
        let tail = stderr_tail(&stderr);
        assert_eq!(tail.lines().count(), STDERR_LINES);
        assert!(!tail.contains("first") && !tail.contains("sk-ant-api03"));
        assert!(tail.ends_with("panic: token [secret expurgé]"), "{tail}");
        let long = "x".repeat(STDERR_LINE_MAX * 2);
        assert_eq!(stderr_tail(&long).chars().count(), STDERR_LINE_MAX + 1);

        let exit = EngineExit {
            code: Some(3),
            reason: Some("end of stream".into()),
            stderr: tail,
            ..EngineExit::default()
        };
        assert_eq!(
            exit.summary(),
            "code 3 · end of stream · panic: token [secret expurgé]"
        );
        assert_eq!(EngineExit::default().summary(), "unknown cause");
        assert_eq!(exit.status(), "exit code 3");
    }

    #[cfg(unix)]
    #[test]
    fn a_child_is_running_then_ended_by_its_signal() {
        let mut child = std::process::Command::new("sleep")
            .arg("30")
            .spawn()
            .unwrap();
        assert_eq!(EngineExit::of_child(&mut child, None, ""), None);
        child.kill().unwrap();
        child.wait().unwrap();
        let exit = EngineExit::of_child(&mut child, None, "bye\n").unwrap();
        assert_eq!((exit.code, exit.signal), (None, Some(9)));
        assert_eq!(exit.stderr, "bye");

        // Its output closed but it lives on: stopped after the grace.
        let mut stuck = std::process::Command::new("sleep")
            .arg("30")
            .spawn()
            .unwrap();
        let exit = EngineExit::of_child(&mut stuck, Some("end of stream"), "").unwrap();
        assert_eq!(exit.reason.as_deref(), Some("end of stream"));
        assert_eq!(exit.signal, Some(9));
    }
}
