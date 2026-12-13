//! Where indexes live: `<data>/index/<repo>/<commit>/`, shared by every task
//! of a repository (their worktrees share the objects). A build holds a lock
//! between processes, writes into a temporary directory and renames it into
//! place; old commits are removed, keeping the most recent ones.
use super::build::{self, BuildError};
use super::format::{FormatError, Index};
use std::fs::File;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::time::{Duration, SystemTime};

/// Indexes kept per repository.
const KEEP: usize = 3;
/// A temporary build directory older than this belongs to a dead process.
const STALE_BUILD: Duration = Duration::from_secs(3600);

/// FNV-1a: stable across Rust versions, unlike the std hasher.
fn fnv(text: &[u8]) -> u64 {
    text.iter().fold(0xcbf29ce484222325, |h, b| {
        (h ^ *b as u64).wrapping_mul(0x100000001b3)
    })
}

fn is_commit_id(commit: &str) -> bool {
    matches!(commit.len(), 40 | 64) && commit.bytes().all(|b| b.is_ascii_hexdigit())
}

fn mkdir(path: &Path) -> std::io::Result<()> {
    orcharness_kernel_platform::private_dir(path)
}

/// Root of the on-disk index store with separate namespaces per Git repository.
pub struct Store {
    dir: PathBuf,
}

/// Held while building: the flock lives as long as the file descriptor, and
/// ends when it is dropped or when the process dies.
pub struct BuildLock(#[allow(dead_code)] File);

impl Store {
    /// Targets the given directory without building any indexes.
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Self { dir: dir.into() }
    }

    /// Directory of a repository, from its common git directory.
    pub fn repo_dir(&self, common_dir: &Path) -> PathBuf {
        let key = fnv(common_dir.as_os_str().as_encoded_bytes());
        self.dir.join(format!("{key:016x}"))
    }

    /// Opens the index under the given repository cache directory, or returns `None` if absent.
    pub fn open(&self, repo: &Path, commit: &str) -> Result<Option<Index>, FormatError> {
        let dir = repo.join(commit);
        if !dir.is_dir() {
            return Ok(None);
        }
        let index = Index::open(&dir)?;
        if index.meta.commit != commit {
            return Err(FormatError::Corrupt(format!(
                "index of {} filed as {commit}",
                index.meta.commit
            )));
        }
        Ok(Some(index))
    }

    /// `None` if another process holds the lock (it is building the same index).
    pub fn try_lock(&self, repo: &Path, commit: &str) -> std::io::Result<Option<BuildLock>> {
        mkdir(repo)?;
        let file = orcharness_kernel_platform::private_file(
            std::fs::OpenOptions::new()
                .write(true)
                .create(true)
                .truncate(false),
        )
        .open(repo.join(format!("{commit}.lock")))?;
        match file.try_lock() {
            Ok(()) => Ok(Some(BuildLock(file))),
            Err(std::fs::TryLockError::WouldBlock) => Ok(None),
            Err(std::fs::TryLockError::Error(error)) => Err(error),
        }
    }

    /// Builds and publishes the index of `commit`; the caller holds the lock.
    pub fn build(
        &self,
        _lock: &BuildLock,
        repo: &Path,
        worktree: &Path,
        commit: &str,
        max_text_bytes: u64,
        cancel: &AtomicBool,
    ) -> Result<Index, BuildError> {
        if !is_commit_id(commit) {
            return Err(BuildError::Format(FormatError::Corrupt(format!(
                "not a commit id: {commit}"
            ))));
        }
        let target = repo.join(commit);
        if target.is_dir() {
            // Damaged or from another version: replaced by a fresh build.
            std::fs::remove_dir_all(&target).map_err(FormatError::from)?;
        }
        let nanos = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let temporary = repo.join(format!(".tmp-{commit}-{}-{nanos}", std::process::id()));
        mkdir(&temporary).map_err(FormatError::from)?;
        let built = build::build(worktree, commit, &temporary, max_text_bytes, cancel);
        let published = built.and_then(|_| match std::fs::rename(&temporary, &target) {
            Ok(()) => Ok(()),
            // Published meanwhile by a process that lost its lock file to a
            // cleanup: that index is as good as ours.
            Err(_) if target.is_dir() => {
                let _ = std::fs::remove_dir_all(&temporary);
                Ok(())
            }
            Err(e) => Err(FormatError::from(e).into()),
        });
        if let Err(error) = published {
            let _ = std::fs::remove_dir_all(&temporary);
            return Err(error);
        }
        self.collect(repo, commit);
        Ok(Index::open(&target)?)
    }

    /// Removes old indexes of the repository and abandoned builds.
    fn collect(&self, repo: &Path, keep_commit: &str) {
        let Ok(entries) = std::fs::read_dir(repo) else {
            return;
        };
        let mut published = Vec::new();
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            let modified = entry
                .metadata()
                .and_then(|m| m.modified())
                .unwrap_or(SystemTime::UNIX_EPOCH);
            if name.starts_with(".tmp-") {
                if modified.elapsed().is_ok_and(|age| age > STALE_BUILD) {
                    let _ = std::fs::remove_dir_all(entry.path());
                }
            } else if is_commit_id(&name) && name != keep_commit {
                published.push((modified, entry.path(), name));
            }
        }
        published.sort_by_key(|p| std::cmp::Reverse(p.0));
        for (_, path, name) in published.into_iter().skip(KEEP - 1) {
            let _ = std::fs::remove_dir_all(&path);
            let _ = std::fs::remove_file(repo.join(format!("{name}.lock")));
        }
    }
}
