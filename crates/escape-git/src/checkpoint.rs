//! Checkpoints, snapshots and diffs of a worktree, and the history of a task.

use crate::command::{bare, failed, git};
use crate::worktree::Worktree;
use crate::GitError;
use serde::Serialize;
use std::ffi::OsStr;
use std::path::Path;

/// Reads the history of a task, closed or not: from `dir`, or from `git_dir`
/// for a task whose repository escape keeps. For commits only: it runs no filter,
/// and needs none of the state of a work tree.
pub fn read_history(dir: &Path, git_dir: Option<&Path>, args: &[&str]) -> Result<String, GitError> {
    let mut command = bare(dir, None);
    if let Some(git_dir) = git_dir {
        command.arg(format!("--git-dir={}", git_dir.display()));
    }
    let output = command
        .args(["-c", "core.quotePath=false"])
        .args(args)
        // A read runs nothing: the system's `safe.directory` still has its say.
        .env_remove("GIT_CONFIG_NOSYSTEM")
        .output()
        .map_err(GitError::Spawn)?;
    if !output.status.success() {
        let args: Vec<_> = args.iter().map(std::ffi::OsString::from).collect();
        return Err(failed(&args, &output.stderr));
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

/// `git add -A -- .`, leaving out the files escape cannot read (a task may ship
/// execute-only binaries, mode 111): git refuses the whole add otherwise. They
/// keep the state of the last snapshot. The paths come from git's own errors,
/// so a file that becomes readable again is added at the next snapshot.
pub(crate) fn add_all(dir: &Path, envs: &[(&str, &OsStr)]) -> Result<Vec<String>, GitError> {
    let mut skipped: Vec<String> = Vec::new();
    loop {
        let mut args: Vec<String> = vec!["add".into(), "-A".into(), "--".into(), ".".into()];
        args.extend(
            skipped
                .iter()
                .map(|path| format!(":(exclude,literal){path}")),
        );
        match git(dir, &args, envs) {
            Ok(_) => return Ok(skipped),
            Err(GitError::Failed { command, stderr }) => {
                let unreadable: Vec<String> = unreadable_paths(&stderr)
                    .into_iter()
                    .filter(|path| !skipped.contains(path))
                    .collect();
                if unreadable.is_empty() || skipped.len() > 10_000 {
                    return Err(GitError::Failed { command, stderr });
                }
                skipped.extend(unreadable);
            }
            Err(error) => return Err(error),
        }
    }
}

/// Paths of `error: open("path"): Permission denied` lines of `git add`.
fn unreadable_paths(stderr: &str) -> Vec<String> {
    stderr
        .lines()
        .filter_map(|line| {
            let rest = line.strip_prefix("error: open(\"")?;
            let (path, tail) = rest.split_once("\"):")?;
            tail.trim()
                .eq_ignore_ascii_case("Permission denied")
                .then(|| path.to_string())
        })
        .collect()
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Checkpoint {
    pub commit: String,
    pub parent: String,
    pub unchanged: bool,
    /// `git diff --name-status` between the task base and this checkpoint.
    pub changes: Vec<FileChange>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct FileChange {
    pub status: String,
    pub path: String,
}

pub(crate) const IDENTITY: [(&str, &str); 4] = [
    ("GIT_AUTHOR_NAME", "escape"),
    ("GIT_AUTHOR_EMAIL", "escape@localhost"),
    ("GIT_COMMITTER_NAME", "escape"),
    ("GIT_COMMITTER_EMAIL", "escape@localhost"),
];

/// A commit of the worktree as it was, on no ref yet.
struct Frozen {
    commit: String,
    parent: String,
    /// The checkpoint ref before, `None` while the task has none.
    previous: Option<String>,
    tree: String,
    unchanged: bool,
}

impl Worktree {
    /// Snapshots the whole worktree (tracked + untracked, minus ignored) with a
    /// private index, then advances the checkpoint ref with compare-and-swap.
    pub fn checkpoint(&self, message: &str, scratch: &Path) -> Result<Checkpoint, GitError> {
        let frozen = self.freeze(message, &scratch.join("checkpoint.index"))?;
        let changes = self.diff(&self.base, &frozen.tree)?;
        if frozen.unchanged {
            return Ok(Checkpoint {
                commit: frozen.commit,
                parent: frozen.parent,
                unchanged: true,
                changes,
            });
        }
        // Old value guards against a concurrent writer; an empty old value means "must not exist".
        let expected = frozen.previous.unwrap_or_default();
        git(
            &self.path,
            [
                "update-ref",
                "-m",
                "escape checkpoint",
                &self.checkpoint_ref,
                &frozen.commit,
                &expected,
            ],
            &[],
        )?;
        Ok(Checkpoint {
            commit: frozen.commit,
            parent: frozen.parent,
            unchanged: false,
            changes,
        })
    }

    /// The worktree as it is now, as a commit on the last checkpoint (or the base),
    /// without moving any ref: what another task starts from. The last checkpoint
    /// itself when nothing changed since. `scratch` holds the private index; the
    /// commit stays reachable while a worktree is detached on it.
    pub fn freeze_now(&self, message: &str, scratch: &Path) -> Result<String, GitError> {
        Ok(self.freeze(message, &scratch.join("freeze.index"))?.commit)
    }

    /// The tree of the worktree, and a commit of it on the last checkpoint unless it
    /// is that checkpoint's tree.
    fn freeze(&self, message: &str, index: &Path) -> Result<Frozen, GitError> {
        let _ = std::fs::remove_file(index);
        let env = [("GIT_INDEX_FILE", index.as_os_str())];
        let result = (|| {
            git(&self.path, ["read-tree", &self.base], &env)?;
            add_all(&self.path, &env)?;
            git(&self.path, ["write-tree"], &env)
        })();
        let _ = std::fs::remove_file(index);
        let tree = result?;
        let previous = git(
            &self.path,
            ["rev-parse", "--verify", "--quiet", &self.checkpoint_ref],
            &[],
        )
        .ok();
        let parent = previous.clone().unwrap_or_else(|| self.base.clone());
        let parent_tree = git(
            &self.path,
            ["rev-parse", &format!("{parent}^{{tree}}")],
            &[],
        )?;
        let unchanged = tree == parent_tree;
        let commit = match unchanged {
            true => parent.clone(),
            false => {
                let identity: Vec<(&str, &OsStr)> =
                    IDENTITY.iter().map(|(k, v)| (*k, OsStr::new(*v))).collect();
                git(
                    &self.path,
                    ["commit-tree", &tree, "-p", &parent, "-m", message],
                    &identity,
                )?
            }
        };
        Ok(Frozen {
            commit,
            parent,
            previous,
            tree,
            unchanged,
        })
    }

    /// Tree of the worktree as it is now (tracked + untracked, minus ignored).
    /// `index` is kept between calls: git then rehashes only the files whose
    /// stat changed. It must live out of the kernel's reach.
    pub fn snapshot(&self, index: &Path) -> Result<String, GitError> {
        let env = [("GIT_INDEX_FILE", index.as_os_str())];
        if !index.exists() {
            git(&self.path, ["read-tree", &self.base], &env)?;
        }
        add_all(&self.path, &env)?;
        git(&self.path, ["write-tree"], &env)
    }

    /// Files that differ between two trees (or commits) of this repository.
    pub fn diff(&self, from: &str, to: &str) -> Result<Vec<FileChange>, GitError> {
        let output = git(
            &self.path,
            [
                "diff-tree",
                "-r",
                "--name-status",
                "--no-renames",
                "-z",
                from,
                to,
            ],
            &[],
        )?;
        let mut parts = output.split('\0').filter(|p| !p.is_empty());
        let mut changes = Vec::new();
        while let (Some(status), Some(path)) = (parts.next(), parts.next()) {
            changes.push(FileChange {
                status: status.to_owned(),
                path: path.to_owned(),
            });
        }
        Ok(changes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::init_repo;

    #[test]
    fn snapshots_name_every_change_between_two_moments() {
        let dir = tempfile::tempdir().unwrap();
        let repo = init_repo(dir.path());
        let worktree = Worktree::create(&repo, &dir.path().join("wt"), "t-1", "HEAD").unwrap();
        let index = dir.path().join("cells.index");
        let names = |changes: Vec<FileChange>| -> Vec<(String, String)> {
            changes.into_iter().map(|c| (c.status, c.path)).collect()
        };
        let start = worktree.snapshot(&index).unwrap();
        assert_eq!(worktree.diff(&worktree.base, &start).unwrap(), vec![]);

        std::fs::write(worktree.path.join("README.md"), "un\n").unwrap();
        std::fs::write(worktree.path.join("new.py"), "x = 1\n").unwrap();
        std::fs::create_dir_all(worktree.path.join("ignored")).unwrap();
        std::fs::write(worktree.path.join("ignored/cache"), "x").unwrap();
        let first = worktree.snapshot(&index).unwrap();
        assert_eq!(
            names(worktree.diff(&start, &first).unwrap()),
            [
                ("M".into(), "README.md".into()),
                ("A".into(), "new.py".into())
            ]
        );
        // Same file, same size, rewritten at once: still a change.
        std::fs::write(worktree.path.join("README.md"), "deux\n").unwrap();
        std::fs::remove_file(worktree.path.join("new.py")).unwrap();
        let second = worktree.snapshot(&index).unwrap();
        assert_eq!(
            names(worktree.diff(&first, &second).unwrap()),
            [
                ("M".into(), "README.md".into()),
                ("D".into(), "new.py".into())
            ]
        );
        assert_eq!(
            worktree.snapshot(&index).unwrap(),
            second,
            "nothing changed"
        );
    }

    #[test]
    fn checkpoints_capture_the_worktree_without_touching_the_user_repo() {
        let dir = tempfile::tempdir().unwrap();
        let repo = init_repo(dir.path());
        let head = git(&repo, ["rev-parse", "HEAD"], &[]).unwrap();
        let worktree = Worktree::create(&repo, &dir.path().join("wt"), "t-1", "HEAD").unwrap();
        let scratch = dir.path().join("scratch");
        std::fs::create_dir_all(&scratch).unwrap();

        let empty = worktree.checkpoint("tour 0", &scratch).unwrap();
        assert!(empty.unchanged);

        std::fs::write(worktree.path.join("README.md"), "modifié\n").unwrap();
        std::fs::write(worktree.path.join("new.py"), "x = 1\n").unwrap();
        std::fs::create_dir_all(worktree.path.join("ignored")).unwrap();
        std::fs::write(worktree.path.join("ignored/cache"), "x").unwrap();
        let first = worktree.checkpoint("tour 1", &scratch).unwrap();
        assert!(!first.unchanged);
        assert_eq!(first.parent, head);
        assert_eq!(
            first.changes,
            vec![
                FileChange {
                    status: "M".into(),
                    path: "README.md".into()
                },
                FileChange {
                    status: "A".into(),
                    path: "new.py".into()
                },
            ]
        );
        std::fs::remove_file(worktree.path.join("new.py")).unwrap();
        let second = worktree.checkpoint("tour 2", &scratch).unwrap();
        assert_eq!(second.parent, first.commit);
        assert_eq!(second.changes.len(), 1);

        // The user's checkout is untouched: same HEAD, clean status.
        assert_eq!(git(&repo, ["rev-parse", "HEAD"], &[]).unwrap(), head);
        assert_eq!(git(&repo, ["status", "--porcelain"], &[]).unwrap(), "");
        assert_eq!(
            git(&repo, ["rev-parse", &worktree.checkpoint_ref], &[]).unwrap(),
            second.commit
        );
        worktree.remove().unwrap();
        assert!(!worktree.path.exists());
    }

    #[test]
    fn a_frozen_worktree_is_a_commit_on_no_ref() {
        let dir = tempfile::tempdir().unwrap();
        let repo = init_repo(dir.path());
        let worktree = Worktree::create(&repo, &dir.path().join("wt"), "t-1", "HEAD").unwrap();
        let scratch = dir.path().join("scratch");
        std::fs::create_dir_all(&scratch).unwrap();
        // Nothing changed: the base itself.
        assert_eq!(worktree.freeze_now("gel", &scratch).unwrap(), worktree.base);

        std::fs::write(worktree.path.join("plan.md"), "étapes\n").unwrap();
        let frozen = worktree.freeze_now("gel", &scratch).unwrap();
        assert_ne!(frozen, worktree.base);
        assert_eq!(
            worktree.diff(&worktree.base, &frozen).unwrap(),
            vec![FileChange {
                status: "A".into(),
                path: "plan.md".into()
            }]
        );
        // No checkpoint moved, and another worktree starts from it.
        let reference = ["rev-parse", "--verify", "--quiet", &worktree.checkpoint_ref];
        assert!(git(&repo, reference, &[]).is_err());
        let other = Worktree::create(&repo, &dir.path().join("w2"), "t-2", &frozen).unwrap();
        assert!(other.path.join("plan.md").exists());
        // The checkpoint that follows holds the same tree.
        let checkpoint = worktree.checkpoint("tour 1", &scratch).unwrap();
        let tree = |commit: &str| git(&repo, ["rev-parse", &format!("{commit}^{{tree}}")], &[]);
        assert_eq!(tree(&checkpoint.commit).unwrap(), tree(&frozen).unwrap());
    }
}
