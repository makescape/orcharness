//! A comparison is optional. Its caller owns the deadline, never a Git call
//! or the filesystem. Only the caller can publish a completed observation.

use std::io::{self, Read};
use std::process::{Child, Command, Output, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread;
use std::time::{Duration, Instant};

const BUDGET: Duration = Duration::from_millis(750);
const CHECK_STOP: Duration = Duration::from_millis(20);

#[derive(Default)]
pub(crate) struct Observation {
    pub(crate) stopped: AtomicBool,
    // At most one command for this observation. The worker reaps it, even
    // when the waiting turn has already been released.
    child: Mutex<Option<Child>>,
}

impl Observation {
    /// Managed checkouts also bound the Git child, but they must wait for
    /// its exit before releasing the project lock and the sealed settings.
    pub(crate) fn managed(mut git: Command, stop: &AtomicBool, limit: usize) -> io::Result<Output> {
        let observation = Self::default();
        let deadline = Instant::now() + Duration::from_secs(8);
        thread::scope(|scope| {
            let (send, receive) = mpsc::sync_channel(1);
            let operation = &observation;
            thread::Builder::new().spawn_scoped(scope, move || {
                let result = operation.collect(&mut git, limit);
                let _ = send.send(result);
            })?;
            while !stop.load(Ordering::Acquire) && Instant::now() < deadline {
                match receive.recv_timeout(CHECK_STOP) {
                    Ok(result) => return result,
                    Err(mpsc::RecvTimeoutError::Timeout) => continue,
                    Err(mpsc::RecvTimeoutError::Disconnected) => break,
                }
            }
            observation.stopped.store(true, Ordering::Release);
            if let Some(child) = observation.child.lock().unwrap().as_mut() {
                crate::os::kill_group(child.id());
            }
            Err(io::ErrorKind::Interrupted.into())
        })
    }

    /// The caller moves one of the daemon's limited reservations into the
    /// worker. A stalled filesystem read thus still consumes its slot.
    pub(crate) fn read<T: Send + 'static>(
        stop: &AtomicBool,
        work: impl FnOnce(&Self) -> Option<T> + Send + 'static,
    ) -> Option<T> {
        if stop.load(Ordering::Acquire) {
            return None;
        }
        let deadline = Instant::now() + BUDGET;
        let reading = Arc::new(Self::default());
        let worker = Arc::clone(&reading);
        let (send, receive) = mpsc::sync_channel(1);
        thread::Builder::new()
            .name("turn observation".into())
            .spawn(move || {
                let _ = send.send(work(&worker));
            })
            .ok()?;
        while !stop.load(Ordering::Acquire) {
            let Some(left) = deadline.checked_duration_since(Instant::now()) else {
                break;
            };
            match receive.recv_timeout(left.min(CHECK_STOP)) {
                Ok(value) if !stop.load(Ordering::Acquire) && Instant::now() <= deadline => {
                    return value;
                }
                Err(mpsc::RecvTimeoutError::Timeout) => continue,
                _ => break,
            }
        }
        reading.stopped.store(true, Ordering::Release);
        if let Some(child) = reading.child.lock().unwrap().as_mut() {
            let _ = child.kill();
        }
        None
    }

    /// The regular sealed Git command, with the same arguments and settings.
    /// No lock is held over spawn, pipe reads or wait.
    pub(super) fn output(&self, git: &mut Command, limit: usize) -> io::Result<Output> {
        self.collect(git.stdin(Stdio::null()), limit)
    }

    fn collect(&self, git: &mut Command, limit: usize) -> io::Result<Output> {
        let cancelled = || self.stopped.load(Ordering::Acquire);
        if cancelled() {
            return Err(io::ErrorKind::Interrupted.into());
        }
        let mut child = git.stdout(Stdio::piped()).stderr(Stdio::null()).spawn()?;
        let stdout = child.stdout.take().expect("piped output");
        *self.child.lock().unwrap() = Some(child);
        let mut bytes = Vec::new();
        // Cover a stop that landed between spawn and registration.
        let read = if cancelled() {
            Err(io::ErrorKind::Interrupted.into())
        } else {
            stdout.take(limit as u64 + 1).read_to_end(&mut bytes)
        };
        let mut child = self.child.lock().unwrap().take().expect("registered Git");
        let result = read.and_then(|_| {
            if bytes.len() > limit {
                return Err(io::ErrorKind::InvalidData.into());
            }
            while !cancelled() {
                if let Some(status) = child.try_wait()? {
                    return Ok(Output {
                        status,
                        stdout: bytes,
                        stderr: Vec::new(),
                    });
                }
                thread::sleep(Duration::from_millis(1));
            }
            Err(io::ErrorKind::Interrupted.into())
        });
        if result.is_err() {
            let _ = child.kill();
        }
        // On success try_wait has already reaped Git and wait uses that status.
        child.wait()?;
        result
    }
}

#[cfg(test)]
mod tests {
    use super::Observation;
    use crate::changes;
    use std::os::fd::OwnedFd;
    use std::os::unix::net::UnixStream;
    use std::process::Stdio;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::mpsc;
    use std::time::{Duration, Instant};

    #[test]
    fn a_slow_git_read_must_not_hold_the_engine() {
        let folder = tempfile::tempdir().unwrap();
        let (input, keep_open) = UnixStream::pair().unwrap();
        // Real Git has a valid input stream but cannot finish until EOF.
        let (release, wait) = mpsc::channel::<()>();
        let feeder = std::thread::spawn(move || {
            let _ = wait.recv_timeout(Duration::from_secs(3));
            drop(keep_open);
        });
        let start = Instant::now();
        let mut git = changes::git(folder.path());
        git.args(["config", "--no-includes", "--file", "-", "-z", "--list"])
            .stdin(Stdio::from(OwnedFd::from(input)));
        let (reaped, exit) = mpsc::channel();
        let result = Observation::read(&AtomicBool::new(false), move |o| {
            let result = o.collect(&mut git, changes::MAX_PATCH);
            let _ = reaped.send(result.is_err());
            result.ok()
        });
        let elapsed = start.elapsed();
        // Keep stdin open until the worker has reaped Git, so the end of
        // the input cannot accidentally make this assertion pass.
        let stopped = exit.recv_timeout(Duration::from_secs(1));
        let _ = release.send(());
        feeder.join().unwrap();
        assert_eq!(stopped, Ok(true));
        assert!(elapsed < Duration::from_secs(2), "Git took {elapsed:?}");
        assert!(result.is_none(), "late inventory must be discarded");
    }

    #[test]
    fn cancellation_drops_late_answers_without_releasing_the_workers_slot_early() {
        let stop = AtomicBool::new(false);
        let reservation = Arc::new(());
        let active = Arc::clone(&reservation);
        let (started, ready) = mpsc::channel();
        let (release, stalled) = mpsc::channel();
        let (exited, done) = mpsc::channel();
        std::thread::scope(|s| {
            let reply = s.spawn(|| {
                Observation::read(&stop, move |o| {
                    started.send(()).unwrap();
                    let _ = stalled.recv_timeout(Duration::from_secs(3));
                    drop(active);
                    let _ = exited.send(o.stopped.load(Ordering::Acquire));
                    Some(42)
                })
            });
            ready.recv_timeout(Duration::from_secs(2)).unwrap();
            stop.store(true, Ordering::Release);
            assert_eq!(reply.join().unwrap(), None);
            assert_eq!(Arc::strong_count(&reservation), 2);
            release.send(()).unwrap();
            assert!(done.recv_timeout(Duration::from_secs(2)).unwrap());
        });
        assert_eq!(Arc::strong_count(&reservation), 1);
    }

    #[test]
    fn successful_and_oversize_git_outputs_reap_their_children() {
        let folder = tempfile::tempdir().unwrap();
        let reading = Observation::default();
        for limit in [0, 4096] {
            let mut git = changes::git(folder.path());
            let result = reading.output(git.arg("--version"), limit);
            if limit == 0 {
                assert_eq!(result.unwrap_err().kind(), std::io::ErrorKind::InvalidData);
            } else {
                let output = result.unwrap();
                assert!(output.status.success());
                assert!(output.stdout.starts_with(b"git version"));
            }
            assert!(reading.child.lock().unwrap().is_none());
        }
    }
}
