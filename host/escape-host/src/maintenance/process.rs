//! A command of the machine run with bounds: no stdin, its own process group, killed
//! with that group at the deadline, and only the end of what it prints kept. Never a
//! shell: the program and its arguments are given apart.
use std::io::{self, Read};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

/// How long the pipes may stay open once the command is over: a descendant that kept
/// them is stopped with the group after this.
const DRAIN: Duration = Duration::from_secs(2);

/// The last bytes a stream printed.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(crate) struct Tail {
    pub bytes: Vec<u8>,
    /// More was printed than `bytes` keeps.
    pub truncated: bool,
}

impl Tail {
    pub(crate) fn text(&self) -> String {
        String::from_utf8_lossy(&self.bytes).into_owned()
    }
}

/// How a command ended.
#[derive(Debug)]
pub(crate) struct Ran {
    /// `None` when it was killed at the deadline.
    pub status: Option<ExitStatus>,
    pub stdout: Tail,
    pub stderr: Tail,
}

impl Ran {
    pub(crate) fn timed_out(&self) -> bool {
        self.status.is_none()
    }

    pub(crate) fn succeeded(&self) -> bool {
        self.status.is_some_and(|status| status.success())
    }
}

/// Keeps the last `max` bytes of `reader`.
fn tail_of(mut reader: impl Read, max: usize) -> Tail {
    let mut tail = Tail::default();
    let mut buffer = [0u8; 8192];
    loop {
        match reader.read(&mut buffer) {
            Ok(0) => break,
            Ok(read) => {
                tail.bytes.extend_from_slice(&buffer[..read]);
                if tail.bytes.len() > max {
                    let excess = tail.bytes.len() - max;
                    tail.bytes.drain(..excess);
                    tail.truncated = true;
                }
            }
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(_) => break,
        }
    }
    tail
}

/// Stops the command and whatever it started in its group.
fn kill_group(child: &mut Child) {
    #[cfg(unix)]
    // SAFETY: a signal to the group this child leads (`process_group(0)` below).
    unsafe {
        libc::killpg(child.id() as libc::pid_t, libc::SIGKILL);
    }
    let _ = child.kill();
}

/// Runs `command` without stdin, kills its group after `timeout`, and keeps the last
/// `max` bytes of each stream.
pub(crate) fn run(mut command: Command, timeout: Duration, max: usize) -> io::Result<Ran> {
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(unix)]
    std::os::unix::process::CommandExt::process_group(&mut command, 0);
    let mut child = command.spawn()?;
    let (sender, received) = mpsc::channel();
    let streams = [
        child
            .stdout
            .take()
            .map(|r| Box::new(r) as Box<dyn Read + Send>),
        child
            .stderr
            .take()
            .map(|r| Box::new(r) as Box<dyn Read + Send>),
    ];
    for (index, stream) in streams.into_iter().enumerate() {
        let sender = sender.clone();
        std::thread::spawn(move || {
            let tail = stream.map(|r| tail_of(r, max)).unwrap_or_default();
            let _ = sender.send((index, tail));
        });
    }
    drop(sender);
    let deadline = Instant::now() + timeout;
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break Some(status);
        }
        if Instant::now() >= deadline {
            kill_group(&mut child);
            let _ = child.wait();
            break None;
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    let (mut stdout, mut stderr) = (Tail::default(), Tail::default());
    let (mut drained, mut killed) = (0, status.is_none());
    let mut until = Instant::now() + DRAIN;
    while drained < 2 {
        match received.recv_timeout(until.saturating_duration_since(Instant::now())) {
            Ok((index, tail)) => {
                *if index == 0 { &mut stdout } else { &mut stderr } = tail;
                drained += 1;
            }
            Err(mpsc::RecvTimeoutError::Timeout) if !killed => {
                // A descendant holds the pipes past the command's end: it goes too.
                kill_group(&mut child);
                killed = true;
                until = Instant::now() + DRAIN;
            }
            // Out of the group (`setsid`): what it printed so far is lost, not the call.
            Err(_) => break,
        }
    }
    Ok(Ran {
        status,
        stdout,
        stderr,
    })
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    fn sh(script: &str) -> Command {
        let mut command = Command::new("/bin/sh");
        command.args(["-c", script]);
        command
    }

    #[test]
    fn only_the_end_of_the_output_is_kept() {
        let ran = run(
            sh("printf 'abcdef'; printf 'xy' >&2"),
            Duration::from_secs(5),
            3,
        )
        .unwrap();
        assert!(ran.succeeded());
        assert_eq!(ran.stdout.text(), "def");
        assert!(ran.stdout.truncated);
        assert_eq!(
            (ran.stderr.text().as_str(), ran.stderr.truncated),
            ("xy", false)
        );
    }

    #[test]
    fn stdin_is_closed() {
        let ran = run(sh("cat; echo fin"), Duration::from_secs(5), 64).unwrap();
        assert_eq!(ran.stdout.text(), "fin\n");
    }

    /// The command and what it started in its group are killed at the deadline.
    #[test]
    fn the_group_is_killed_at_the_deadline() {
        let dir = tempfile::tempdir().unwrap();
        let mark = dir.path().join("survived");
        let script = format!("(sleep 2; touch '{}') & sleep 30", mark.display());
        let started = Instant::now();
        let ran = run(sh(&script), Duration::from_millis(300), 64).unwrap();
        assert!(ran.timed_out() && !ran.succeeded());
        assert!(started.elapsed() < Duration::from_secs(5));
        std::thread::sleep(Duration::from_millis(2500));
        assert!(!mark.exists(), "un descendant a survécu");
    }

    /// A descendant that keeps the pipes open does not hold the call.
    #[test]
    fn a_descendant_holding_the_pipes_does_not_hold_the_call() {
        let started = Instant::now();
        let ran = run(sh("sleep 30 & echo prêt"), Duration::from_secs(10), 64).unwrap();
        assert!(ran.succeeded());
        assert!(started.elapsed() < Duration::from_secs(8));
    }
}
