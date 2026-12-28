//! Whether a turn of a task runs now, in this process or another one: each holds a share of
//! the task's lock for as long as it runs, and the system releases it with the process, however
//! that one ends. The journal alone cannot tell a turn that runs from one a stop of the
//! application cut.
use std::fs::{File, OpenOptions, TryLockError};
use std::path::Path;
use std::time::{Duration, Instant};

/// In the scratch directory of the task, outside what its kernel may write.
const FILE: &str = "turn.lock";
/// The time another process may take to look at a turn, or to take it back.
const WAIT: Duration = Duration::from_secs(10);

/// Held by a turn that runs, or by whoever makes sure that none does.
pub(in crate::harness) struct TurnLock(File);

impl Drop for TurnLock {
    fn drop(&mut self) {
        // A forked child can still hold a copy of the descriptor until exec.
        let _ = self.0.unlock();
    }
}

fn open(scratch: &Path) -> std::io::Result<File> {
    OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(scratch.join(FILE))
}

fn locked(file: File, locked: Result<(), TryLockError>) -> std::io::Result<Option<TurnLock>> {
    match locked {
        Ok(()) => Ok(Some(TurnLock(file))),
        Err(TryLockError::WouldBlock) => Ok(None),
        Err(TryLockError::Error(error)) => Err(error),
    }
}

/// `None` while a turn of the task runs; else none starts until it is dropped. An error: this
/// system cannot tell.
pub(in crate::harness) fn none_runs(scratch: &Path) -> std::io::Result<Option<TurnLock>> {
    let file = open(scratch)?;
    let taken = file.try_lock();
    locked(file, taken)
}

/// For a turn that starts. It never waits for another turn, whose share is its own: only for
/// whoever holds [`none_runs`]. `None`: a system without such locks, where a turn runs all the
/// same and is never said to be over.
pub(super) fn runs(scratch: &Path) -> Result<Option<TurnLock>, &'static str> {
    let deadline = Instant::now() + WAIT;
    loop {
        let shared = open(scratch).and_then(|file| {
            let taken = file.try_lock_shared();
            locked(file, taken)
        });
        match shared {
            Ok(Some(lock)) => return Ok(Some(lock)),
            Err(_) => return Ok(None),
            Ok(None) if Instant::now() >= deadline => {
                return Err("another process is taking back a turn of this session");
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(10)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_turn_is_over_only_once_nothing_runs_it() {
        let dir = tempfile::tempdir().unwrap();
        let first = runs(dir.path()).unwrap().unwrap();
        // The same task driven twice, as a former harness still ending its turn: no refusal.
        let second = runs(dir.path()).unwrap().unwrap();
        assert!(none_runs(dir.path()).unwrap().is_none());
        drop(first);
        assert!(none_runs(dir.path()).unwrap().is_none());
        drop(second);
        let none = none_runs(dir.path()).unwrap().unwrap();
        let late = std::thread::scope(|scope| {
            let late = scope.spawn(|| runs(dir.path()).unwrap().is_some());
            std::thread::sleep(Duration::from_millis(100));
            assert!(!late.is_finished(), "it waits for the end of the change");
            drop(none);
            late.join().unwrap()
        });
        assert!(late);
    }
}
