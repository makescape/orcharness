//! The copy of the user's own folder that a session works in: a variant of one in place, or a
//! new one asked to work apart from it ([`super::start`]). A linked worktree beside their
//! repository, on no branch, with the files asked for (`git/src/copies.rs`). Its task works in
//! place there, as in any worktree the user would have made, and its kernel reads the
//! repository without a card (`task/linked_git.rs`).
//!
//! `copy` of its `task.created` (`forkedFrom.copy` for a variant) says that the harness made the
//! folder: deleting the session removes it, unless it holds more than it started with, and its
//! release gives the room back (`release.rs`).

use super::variant::{VariantFiles, VariantFork, VariantRefusal, POINT_GONE};
use crate::harness::task::repository::NotTheirs;
use crate::harness::task::{folder_history, unmark_worked, Start, FOLDER_HISTORY};
use crate::harness::{Harness, HarnessError, KernelPython, Task};
use orcharness_kernel_git::{
    remove_checkpoints, remove_copy, remove_cut_copy, Checkout, CopyFiles, CopyHolds, GitError,
    NoCheckout, Worktree,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::{Path, PathBuf};

#[cfg(all(test, unix))]
pub(super) mod tests;

/// Where a copy is, as `task.fork_started` and `forkedFrom` keep it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(in crate::harness) struct Copy {
    /// The git directory of the user's repository.
    pub(in crate::harness) repository: PathBuf,
    /// The checkout it was made from.
    pub(in crate::harness) checkout: PathBuf,
    /// The worktree.
    pub(in crate::harness) root: PathBuf,
    /// Where its session works: the source's folder, in it.
    pub(in crate::harness) folder: PathBuf,
    /// The commit it started at.
    pub(in crate::harness) commit: String,
}

/// A copy that a deleted session left, and why.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeptCopy {
    /// The worktree.
    pub path: PathBuf,
    /// Why.
    pub why: CopyKept,
}

/// Why a copy stays.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CopyKept {
    /// Another session works in it.
    Shared,
    /// It holds more than it started with.
    Holds(CopyHolds),
}

impl std::fmt::Display for CopyKept {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Shared => f.write_str("another session works in it"),
            Self::Holds(more) => more.fmt(f),
        }
    }
}

type Refused = (VariantRefusal, String);

impl Copy {
    /// Of a journaled value, if it has one.
    pub(in crate::harness) fn of(value: &Value) -> Option<Self> {
        serde_json::from_value(value["copy"].clone()).ok()
    }

    /// The copy the task of this `task.created` works in, if the harness made it one.
    pub(in crate::harness) fn of_task(created: &Value) -> Option<Self> {
        Self::of(created).or_else(|| Self::of(&created["forkedFrom"]))
    }

    /// Of `folder` in the user's `checkout`, for the new task `task_id`, started at `commit`.
    pub(super) fn from_checkout(checkout: Checkout, task_id: &str, commit: String) -> Self {
        let root = checkout.place(&format!("kernel-{task_id}"));
        Self {
            folder: checkout.folder_in(&root),
            repository: checkout.repository,
            checkout: checkout.root,
            root,
            commit,
        }
    }

    pub(super) fn taken(&self) -> bool {
        self.root.symlink_metadata().is_ok()
    }

    /// The folder of the user it is the copy of: the project of its session, for what the
    /// user decided there once.
    pub(in crate::harness) fn source(&self) -> PathBuf {
        match self.folder.strip_prefix(&self.root) {
            Ok(inside) if !inside.as_os_str().is_empty() => self.checkout.join(inside),
            _ => self.checkout.clone(),
        }
    }

    /// For the deleted session `task_id`: the copy goes, or stays with what only it holds.
    pub(in crate::harness) fn remove(&self, task_id: &str) -> Result<Option<KeptCopy>, GitError> {
        let kept = remove_copy(&self.repository, &self.root, &self.commit)?;
        // What a release pinned to make the copy again.
        if self.repository.is_dir() {
            remove_checkpoints(&self.repository, task_id)?;
        }
        Ok(kept.map(|more| self.kept(CopyKept::Holds(more))))
    }

    pub(in crate::harness) fn kept(&self, why: CopyKept) -> KeptCopy {
        KeptCopy {
            path: self.root.clone(),
            why,
        }
    }
}

/// Its name says it holds secrets: it stays in the source.
pub(super) fn private(path: &str) -> bool {
    crate::taint::secret_location(path).is_some()
}

/// Why a folder worked in place gives no copy.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NoCopy {
    /// It is in no Git repository, or in one that a session may have made.
    NoRepository,
    /// Its repository has no commit yet.
    NoCommit,
}

fn no_repository(why: &'static str) -> (NoCopy, &'static str) {
    (NoCopy::NoRepository, why)
}

const APPEARED: (NoCopy, &str) = (
    NoCopy::NoRepository,
    "the Git repository of this folder appeared once a session had worked there, and may be of \
     its making",
);

impl Harness {
    /// The user's checkout around `folder`, worked in place or in a folder that is, or why no
    /// copy of it is made. Git is asked about it only once it is known to be the user's.
    pub(in crate::harness) fn copyable_checkout(
        &self,
        folder: &Path,
    ) -> Result<Result<Checkout, (NoCopy, &'static str)>, HarnessError> {
        let root = match self.checkout_of_user(folder)? {
            Ok(root) => root,
            Err(NotTheirs::NoRepository) => {
                return Ok(Err(no_repository("this folder is in no Git repository")))
            }
            Err(NotTheirs::AppearedSince) => return Ok(Err(APPEARED)),
        };
        let checkout =
            match Checkout::around(&root, folder)? {
                Ok(checkout) => checkout,
                Err(NoCheckout::Elsewhere) => {
                    return Ok(Err(no_repository(
                        "the Git repository of this folder keeps its files elsewhere",
                    )))
                }
                Err(NoCheckout::NoCommit) => return Ok(Err((
                    NoCopy::NoCommit,
                    "this repository has no commit yet, which a copy starts from: make a first \
                     one",
                ))),
            };
        // A linked worktree: its repository lies in another checkout, where sessions work too.
        let holder = Some(checkout.repository.as_path())
            .filter(|common| common.ends_with(".git"))
            .and_then(Path::parent)
            .filter(|holder| *holder != checkout.root);
        if let Some(holder) = holder {
            if self.checkout_of_user(holder)?.is_err() {
                return Ok(Err(APPEARED));
            }
        }
        Ok(Ok(checkout))
    }

    /// The user's checkout around the folder `created` works in, or why it has no variant.
    fn users_checkout_of(
        &self,
        created: &Value,
    ) -> Result<Result<Checkout, Refused>, HarnessError> {
        let folder = Path::new(created["worktree"].as_str().unwrap_or_default());
        if !folder.is_dir() {
            return Ok(Err((
                VariantRefusal::SourceMissing,
                "the folder of this session is gone".into(),
            )));
        }
        Ok(self
            .copyable_checkout(folder)?
            .map_err(|(code, why)| match code {
                NoCopy::NoRepository => (
                    VariantRefusal::NoRepository,
                    format!(
                        "{why}: a variant needs a copy of the folder, which only Git makes here"
                    ),
                ),
                NoCopy::NoCommit => (VariantRefusal::NoCommit, why.into()),
            }))
    }

    /// The untracked files a variant of `created` can take along, private ones aside, or why it
    /// has none. Reads the folder alone.
    pub(super) fn copyable(
        &self,
        created: &Value,
    ) -> Result<Result<Vec<String>, Refused>, HarnessError> {
        let checkout = match self.users_checkout_of(created)? {
            Ok(checkout) => checkout,
            Err(refused) => return Ok(Err(refused)),
        };
        let mut untracked = checkout.untracked()?;
        untracked.retain(|path| !path.ends_with('/') && !private(path));
        Ok(Ok(untracked))
    }

    /// The copy for the variant `asked` of a session in the folder of the user, and the commit
    /// it starts at. Reads the folder; writes nothing but Git objects no ref holds yet.
    pub(super) fn select_copy(
        &self,
        source: &str,
        created: &Value,
        asked: &VariantFork,
        point: Option<&str>,
    ) -> Result<Result<(Copy, CopyFiles), Refused>, HarnessError> {
        let text = |name: &str| Path::new(created[name].as_str().unwrap_or_default());
        let (folder, git_dir) = (text("worktree"), text("gitDir"));
        let checkout = match self.users_checkout_of(created)? {
            Ok(checkout) => checkout,
            Err(refused) => return Ok(Err(refused)),
        };
        let message = format!("orcharness {} · files of {source}", asked.task_id);
        let files = match (&asked.files, point) {
            (VariantFiles::Keep { untracked }, _) => {
                let present = checkout.untracked()?;
                let gone = |path: &&String| !present.contains(path) || path.ends_with('/');
                if let Some(path) = untracked.iter().find(gone) {
                    return Ok(Err((
                        VariantRefusal::UntrackedChanged,
                        format!("{path} is not an untracked file of this session any more"),
                    )));
                }
                let scratch = self.scratch(&asked.task_id)?;
                checkout.now(untracked, &private, &message, &scratch)
            }
            (VariantFiles::FromPoint, point) => {
                let base = created["base"].as_str().unwrap_or_default();
                let history = Worktree::reopen_in_place(folder, git_dir, source, base)?;
                let Some(point) = point.filter(|point| history.commit_of(point).is_ok()) else {
                    return Ok(Err((VariantRefusal::CheckpointMissing, POINT_GONE.into())));
                };
                let scratch = self.scratch(&asked.task_id)?;
                checkout.at(&history, point, &private, &message, &scratch)
            }
        };
        let files = files.map_err(|error| HarnessError::Fork(error.to_string()))?;
        let copy = Copy::from_checkout(checkout, &asked.task_id, files.commit.clone());
        Ok(Ok((copy, files)))
    }

    /// Makes the copy, then the task that works in it.
    pub(super) fn fork_copy(
        &self,
        copy: &Copy,
        task_id: &str,
        python: KernelPython,
        start: Start,
    ) -> Result<Task, HarnessError> {
        let user = self.user_rules(start.engine())?;
        let checkout = match Checkout::around(&copy.checkout, &copy.checkout)? {
            Ok(checkout) => checkout,
            Err(_) => {
                return Err(HarnessError::Fork(
                    "the repository changed meanwhile".into(),
                ))
            }
        };
        checkout.add(&copy.root, &copy.commit)?;
        self.start_in_folder(&copy.folder, task_id, python, user, start)
    }

    /// Removes what a stop left of a copy no task owns; not what someone else put there.
    pub(super) fn clear_cut_copy(&self, copy: &Copy) -> Result<(), HarnessError> {
        if !remove_cut_copy(&copy.repository, &copy.root, &copy.commit)? {
            return Err(HarnessError::Fork(format!(
                "{} is taken: move it away, or ask again for another session",
                copy.root.display()
            )));
        }
        let data = &self.config.data_dir;
        let history = folder_history(data, &copy.folder)?;
        let _history = FOLDER_HISTORY.lock().unwrap_or_else(|p| p.into_inner());
        orcharness_kernel_git::forget_separate(&history);
        match std::fs::remove_dir_all(&history) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e.into()),
            _ => {}
        }
        Ok(unmark_worked(data, &history)?)
    }
}
