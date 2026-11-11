//! Files that may differ from the indexed commit: they are read directly, the
//! index answers for the others. A superset is always safe; missing a changed
//! file is not, so every doubt falls back to asking git.
//!
//! - [`git`]: `git diff` + untracked files, always exact (≈ 240 ms on Linux)
//! - [`watch`]: FSEvents since the task started, synced by a cookie file
pub mod git;
pub mod watch;

use escape_git::GitError;
use std::collections::BTreeSet;
use std::path::PathBuf;
use watch::Watch;

#[derive(Debug, Default)]
pub struct Changes {
    pub paths: BTreeSet<String>,
    /// `watch` or `git`.
    pub from: &'static str,
}

pub struct Overlay {
    root: PathBuf,
    base: String,
    watch: Option<Watch>,
}

impl Overlay {
    /// `cookies`: private directory for the watch barrier; `None`, or a
    /// watcher that cannot start, leaves git as the only source.
    pub fn new(root: PathBuf, base: String, cookies: Option<PathBuf>) -> Self {
        let watch = cookies.and_then(|dir| Watch::start(&root, &dir).ok());
        if let Some(watch) = &watch {
            watch.prime(root.clone(), base.clone());
        }
        Self { root, base, watch }
    }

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
