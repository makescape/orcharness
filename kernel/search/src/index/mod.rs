//! Phase 2: trigram index of the task's base commit (flag `search.index`).
//! Built in the background when the task starts; until it is ready, searches
//! scan. A failure or a repository too large leaves the scan in place.
//!
//! - [`trigram`]: trigrams of files and literals
//! - [`plan`]: regex → boolean query over trigrams
//! - [`format`]: the on-disk index, checked on open
//! - [`build`]: index of a commit from its blobs
//! - [`store`]: location, lock between processes, publication, cleanup
pub mod build;
pub mod format;
pub mod plan;
pub mod store;
pub mod trigram;

use crate::reply::IndexState;
use build::BuildError;
use format::{FormatError, Index};
use plan::Query;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use store::Store;

/// Above this much text the repository is scanned, not indexed (bounds the
/// memory of a build: about 600 MiB for the Linux kernel's 1.6 GiB).
pub const DEFAULT_MAX_TEXT_BYTES: u64 = 2 * 1024 * 1024 * 1024;
/// How long to wait for another process building the same index.
const WAIT_FOR_OTHER: Duration = Duration::from_secs(600);

/// Storage location and size budget for persistent search indexes.
#[derive(Debug, Clone)]
pub struct IndexConfig {
    /// `<data>/index`.
    pub store: PathBuf,
    /// Maximum total text bytes indexed for one commit.
    pub max_text_bytes: u64,
}

enum State {
    Building,
    Ready(Arc<Index>),
    TooLarge(u64),
    Failed(String),
}

/// Availability of the base-commit index for a task.
pub enum Status {
    /// A validated index is ready to share with search requests.
    Ready(Arc<Index>),
    /// No index is ready; the state explains why a scan is needed.
    NotReady(IndexState),
}

/// The index of one base commit, as seen by one task.
pub struct IndexHandle {
    state: Arc<Mutex<State>>,
    cancel: Arc<AtomicBool>,
}

fn absent(error: &FormatError) -> bool {
    matches!(error, FormatError::Io(e) if e.kind() == std::io::ErrorKind::NotFound)
}

fn obtain(
    config: &IndexConfig,
    worktree: &Path,
    common_dir: &Path,
    commit: &str,
    cancel: &AtomicBool,
) -> State {
    let store = Store::new(&config.store);
    let repo = store.repo_dir(common_dir);
    let started = Instant::now();
    loop {
        match store.open(&repo, commit) {
            Ok(Some(index)) => return State::Ready(Arc::new(index)),
            Ok(None) => {}
            Err(e) if absent(&e) => {}
            // Damaged or another version: rebuilt below, under the lock.
            Err(FormatError::Corrupt(_) | FormatError::Version(_)) => {}
            Err(e) => return State::Failed(e.to_string()),
        }
        match store.try_lock(&repo, commit) {
            Ok(Some(lock)) => {
                // Someone may have finished between our open and our lock.
                if let Ok(Some(index)) = store.open(&repo, commit) {
                    return State::Ready(Arc::new(index));
                }
                return match store.build(
                    &lock,
                    &repo,
                    worktree,
                    commit,
                    config.max_text_bytes,
                    cancel,
                ) {
                    Ok(index) => State::Ready(Arc::new(index)),
                    Err(BuildError::TooLarge(bytes)) => State::TooLarge(bytes),
                    Err(e) => State::Failed(e.to_string()),
                };
            }
            Ok(None) if started.elapsed() < WAIT_FOR_OTHER && !cancel.load(Ordering::Relaxed) => {
                std::thread::sleep(Duration::from_millis(250));
            }
            Ok(None) => {
                return State::Failed("another process is still building this index".into())
            }
            Err(e) => return State::Failed(e.to_string()),
        }
    }
}

impl IndexHandle {
    /// Opens or builds the index of `commit` in a background thread.
    pub fn start(
        config: IndexConfig,
        worktree: PathBuf,
        common_dir: PathBuf,
        commit: String,
    ) -> Self {
        let state = Arc::new(Mutex::new(State::Building));
        let cancel = Arc::new(AtomicBool::new(false));
        let (shared, stop) = (state.clone(), cancel.clone());
        std::thread::Builder::new()
            .name("orcharness-index".into())
            .spawn(move || {
                let result = obtain(&config, &worktree, &common_dir, &commit, &stop);
                if let Ok(mut state) = shared.lock() {
                    *state = result;
                }
            })
            .map_or_else(
                |e| *state.lock().expect("fresh lock") = State::Failed(e.to_string()),
                |_| {},
            );
        Self { state, cancel }
    }

    /// Returns the index state or a shared handle to a completed index.
    pub fn status(&self) -> Status {
        let Ok(state) = self.state.lock() else {
            return Status::NotReady(IndexState::Failed {
                error: "index lock poisoned".into(),
            });
        };
        match &*state {
            State::Ready(index) => Status::Ready(index.clone()),
            State::Building => Status::NotReady(IndexState::Building),
            State::TooLarge(bytes) => Status::NotReady(IndexState::TooLarge { bytes: *bytes }),
            State::Failed(error) => Status::NotReady(IndexState::Failed {
                error: error.clone(),
            }),
        }
    }

    /// A damaged list found during a search: the index is not used again.
    pub fn fail(&self, error: String) {
        if let Ok(mut state) = self.state.lock() {
            *state = State::Failed(error);
        }
    }

    /// Blocks until the index is ready or given up (tests, CLI).
    pub fn wait(&self, timeout: Duration) -> Status {
        let deadline = Instant::now() + timeout;
        loop {
            let status = self.status();
            if !matches!(status, Status::NotReady(IndexState::Building))
                || Instant::now() >= deadline
            {
                return status;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

impl Drop for IndexHandle {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

/// Ids of the files that may match; `None` means every file.
pub fn candidates(index: &Index, query: &Query) -> Result<Option<Vec<u32>>, FormatError> {
    Ok(match query {
        Query::All => None,
        Query::Tri(t) => Some(index.list(*t)?),
        Query::And(parts) => {
            let mut lists = Vec::new();
            for part in parts {
                if let Some(list) = candidates(index, part)? {
                    lists.push(list);
                }
            }
            lists.sort_by_key(Vec::len);
            let mut lists = lists.into_iter();
            lists
                .next()
                .map(|first| lists.fold(first, |acc, list| intersect(&acc, &list)))
        }
        Query::Or(parts) => {
            let mut out = Vec::new();
            for part in parts {
                match candidates(index, part)? {
                    Some(list) => out.extend(list),
                    None => return Ok(None),
                }
            }
            out.sort_unstable();
            out.dedup();
            Some(out)
        }
    })
}

fn intersect(a: &[u32], b: &[u32]) -> Vec<u32> {
    let (mut i, mut j, mut out) = (0, 0, Vec::new());
    while i < a.len() && j < b.len() {
        match a[i].cmp(&b[j]) {
            std::cmp::Ordering::Less => i += 1,
            std::cmp::Ordering::Greater => j += 1,
            std::cmp::Ordering::Equal => {
                out.push(a[i]);
                i += 1;
                j += 1;
            }
        }
    }
    out
}
