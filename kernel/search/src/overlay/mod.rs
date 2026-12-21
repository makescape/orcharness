//! Files that may differ from the indexed commit: they are read directly, the
//! index answers for the others. A superset is always safe; missing a changed
//! file is not, so every doubt falls back to asking git.
//!
//! - [`git`]: `git diff` + untracked files, always exact (≈ 240 ms on Linux)
//! - [`watch`]: FSEvents since the task started, synced by a cookie file
pub mod git;
pub mod watch;

use orcharness_kernel_git::GitError;
use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};
use watch::Watch;

// A platform watcher can stall while its event loop starts. Keep at most one
// such startup in flight and use the exact Git fallback on timeout.
static WATCH_STARTING: AtomicBool = AtomicBool::new(false);
const WATCH_START_TIMEOUT: Duration = Duration::from_secs(1);

fn bounded_start<T: Send + 'static>(
    starting: &'static AtomicBool,
    timeout: Duration,
    start: impl FnOnce() -> T + Send + 'static,
) -> Option<T> {
    let deadline = Instant::now() + timeout;
    while starting
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_err()
    {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return None;
        }
        std::thread::sleep(remaining.min(Duration::from_millis(5)));
    }
    let (send, receive) = std::sync::mpsc::sync_channel(1);
    let spawn = std::thread::Builder::new()
        .name("orcharness-kernel-search-watch-start".into())
        .spawn(move || {
            struct Starting(&'static AtomicBool);
            impl Drop for Starting {
                fn drop(&mut self) {
                    self.0.store(false, Ordering::Release);
                }
            }
            let _starting = Starting(starting);
            let _ = send.send(start());
        });
    if spawn.is_err() {
        starting.store(false, Ordering::Release);
        return None;
    }
    receive
        .recv_timeout(deadline.saturating_duration_since(Instant::now()))
        .ok()
}

/// Paths that may differ from the indexed base tree.
#[derive(Debug, Default)]
pub struct Changes {
    /// Repository-relative paths to scan directly for current content.
    pub paths: BTreeSet<String>,
    /// `watch` or `git`.
    pub from: &'static str,
}

/// Tracks worktree changes using a filesystem watcher with a Git fallback.
pub struct Overlay {
    root: PathBuf,
    base: String,
    watch: Option<Watch>,
}

impl Overlay {
    /// `cookies`: private directory for the watch barrier; `None`, or a
    /// watcher that cannot start within one second, leaves git as the only
    /// source. A stuck platform startup cannot block other tasks indefinitely.
    pub fn new(root: PathBuf, base: String, cookies: Option<PathBuf>) -> Self {
        let watch = cookies.and_then(|dir| {
            let watch_root = root.clone();
            bounded_start(&WATCH_STARTING, WATCH_START_TIMEOUT, move || {
                Watch::start(&watch_root, &dir).ok()
            })
            .flatten()
        });
        if let Some(watch) = &watch {
            watch.prime(root.clone(), base.clone());
        }
        Self { root, base, watch }
    }

    /// Whether the overlay has a filesystem watcher.
    pub fn watching(&self) -> bool {
        self.watch.is_some()
    }

    /// The git baseline of the watch is ready: the first search will not wait for git.
    pub fn primed(&self) -> bool {
        self.watch.as_ref().is_some_and(Watch::primed)
    }

    /// `base_files`: sorted paths of the indexed commit.
    pub fn changes(&self, base_files: &[String]) -> Result<Changes, GitError> {
        match &self.watch {
            Some(watch) => watch.changes(&self.root, &self.base, base_files),
            None => Ok(Changes {
                paths: git::changes(&self.root, &self.base)?,
                from: "git",
            }),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;

    #[test]
    fn a_stalled_watcher_start_falls_back_without_spawning_more_starts() {
        let starting = Box::leak(Box::new(AtomicBool::new(false)));
        let (entered, ready) = mpsc::channel();
        let (release, blocked) = mpsc::channel();
        let result = bounded_start(starting, Duration::from_millis(30), move || {
            entered.send(()).unwrap();
            blocked.recv().unwrap();
            1
        });
        assert_eq!(result, None);
        ready.recv_timeout(Duration::from_secs(5)).unwrap();
        assert!(starting.load(Ordering::Acquire));
        assert_eq!(
            bounded_start(starting, Duration::from_millis(30), || 2),
            None
        );
        release.send(()).unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        while starting.load(Ordering::Acquire) {
            assert!(
                Instant::now() < deadline,
                "watch startup did not release its slot"
            );
            std::thread::yield_now();
        }
        assert_eq!(
            bounded_start(starting, Duration::from_secs(5), || 3),
            Some(3)
        );
    }
}
