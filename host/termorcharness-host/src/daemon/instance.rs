//! One daemon per data directory, for its whole life, and never beside a harness that
//! the app opened in its own process on the same data.
use std::fs::{File, OpenOptions, TryLockError};
use std::path::Path;
use std::time::{Duration, Instant};

fn open(path: &Path) -> std::io::Result<File> {
    OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(path)
}

/// The held lock, or `None` while another process holds it. Released at exit.
pub fn try_hold(path: &Path) -> std::io::Result<Option<File>> {
    let file = open(path)?;
    match file.try_lock() {
        Ok(()) => Ok(Some(file)),
        Err(TryLockError::WouldBlock) => Ok(None),
        Err(TryLockError::Error(error)) => Err(error),
    }
}

/// The lock shared with other holders, or `None` while a daemon holds it alone.
/// Several windows may share it: only the daemon is refused beside them.
pub fn try_share(path: &Path) -> std::io::Result<Option<File>> {
    let file = open(path)?;
    match file.try_lock_shared() {
        Ok(()) => Ok(Some(file)),
        Err(TryLockError::WouldBlock) => Ok(None),
        Err(TryLockError::Error(error)) => Err(error),
    }
}

/// The instance lock, or `None` once `answers` says another daemon is there. One
/// that is starting or exiting still holds it for a moment, so it is retried until
/// `wait`; then `held` says who may be holding it.
pub fn claim(
    lock: &Path,
    answers: impl Fn() -> bool,
    wait: Duration,
    held: &str,
) -> Result<Option<File>, String> {
    let deadline = Instant::now() + wait;
    loop {
        if answers() {
            return Ok(None);
        }
        if let Some(file) = try_hold(lock).map_err(|e| e.to_string())? {
            return Ok(Some(file));
        }
        if Instant::now() >= deadline {
            return Err(held.into());
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// A lock let go may stay held a moment: another test of this process that spawns
    /// a kernel forks (`pre_exec`), and the child keeps every descriptor until its `exec`.
    /// A daemon meets the same and `claim` retries; so does a test that takes it back.
    pub(crate) const RELEASE: Duration = Duration::from_secs(5);

    #[test]
    fn a_second_daemon_does_not_get_the_lock() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("server.lock");
        let held = try_hold(&path).unwrap();
        assert!(held.is_some());
        assert!(try_hold(&path).unwrap().is_none());
        drop(held);
        assert!(claim(&path, || false, RELEASE, "pris").unwrap().is_some());
    }

    #[test]
    fn windows_share_the_lock_and_keep_a_daemon_out() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("termorcharnessd.lock");
        let first = try_share(&path).unwrap();
        let second = try_share(&path).unwrap();
        assert!(first.is_some() && second.is_some());
        assert!(try_hold(&path).unwrap().is_none());
        let refused = claim(&path, || false, Duration::from_millis(60), "ouvert");
        assert_eq!(refused.err().as_deref(), Some("ouvert"));
        drop((first, second));
        let daemon = claim(&path, || false, RELEASE, "ouvert").unwrap();
        assert!(daemon.is_some());
        // And a window that opens once the daemon runs leaves its harness closed.
        assert!(try_share(&path).unwrap().is_none());
    }

    #[test]
    fn a_daemon_that_answers_is_not_claimed() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("termorcharnessd.lock");
        let held = try_hold(&path).unwrap();
        let claimed = claim(&path, || true, Duration::ZERO, "ouvert").unwrap();
        assert!(claimed.is_none());
        drop(held);
    }
}
