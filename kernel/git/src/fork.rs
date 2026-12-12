//! A new task started from a checkpoint of another: a worktree of the same
//! repository at that checkpoint, or a new folder holding its files.

use crate::command::{git, git_direct, git_separate};
use crate::worktree::Worktree;
use crate::GitError;
use std::path::Path;

impl Worktree {
    /// Remove only the checkpoint ref this unpublished fork pinned originally.
    pub fn unpin_fork(&self, checkpoint: &str) -> Result<(), GitError> {
        git_direct(
            &self.repo,
            ["update-ref", "-d", &self.checkpoint_ref, checkpoint],
            &[],
        )
        .map(drop)
    }

    /// A detached worktree of `repo` at `at`, a checkpoint of another task, for
    /// `task_id`. Its base stays `base`, the commit of the project that task
    /// started from, an ancestor of `at`: the changes of the fork are counted
    /// from the project, as the other task's were, and its checkpoint ref
    /// starts at `at`.
    pub fn fork(
        repo: &Path,
        path: &Path,
        task_id: &str,
        base: &str,
        at: &str,
    ) -> Result<Self, GitError> {
        let base = git_direct(
            repo,
            [
                "rev-parse",
                "--verify",
                "--end-of-options",
                &format!("{base}^{{commit}}"),
            ],
            &[],
        )?;
        let at = git_direct(
            repo,
            [
                "rev-parse",
                "--verify",
                "--end-of-options",
                &format!("{at}^{{commit}}"),
            ],
            &[],
        )?;
        match git_direct(repo, ["merge-base", "--is-ancestor", &base, &at], &[]) {
            Ok(_) => {}
            Err(GitError::Failed { stderr, .. }) if stderr.is_empty() => {
                return Err(GitError::Failed {
                    command: "fork".into(),
                    stderr: format!("{at} does not start from {base}"),
                });
            }
            Err(error) => return Err(error),
        }
        let mut worktree = Self::create(repo, path, task_id, &at)?;
        worktree.base = base;
        // Empty old value: a ref left by an earlier task of this id is not taken over.
        let started = git(
            &worktree.path,
            [
                "update-ref",
                "-m",
                "orcharness fork",
                &worktree.checkpoint_ref,
                &at,
                "",
            ],
            &[],
        );
        if let Err(error) = started {
            let _ = worktree.remove();
            return Err(error);
        }
        Ok(worktree)
    }
}

/// Writes the files of `commit`, from orcharness's repository `git_dir`, into the
/// empty folder `dest`, with a private `index`. Nothing of git is left in `dest`.
pub fn export_tree(
    git_dir: &Path,
    commit: &str,
    dest: &Path,
    index: &Path,
) -> Result<(), GitError> {
    let mut entries = std::fs::read_dir(dest).map_err(GitError::Spawn)?;
    if entries.next().is_some() {
        return Err(GitError::Failed {
            command: "export".into(),
            stderr: format!("{} is not empty", dest.display()),
        });
    }
    let _ = std::fs::remove_file(index);
    let env = [("GIT_INDEX_FILE", index.as_os_str())];
    let written = git_separate(dest, git_dir, ["read-tree", "--reset", "-u", commit], &env);
    let _ = std::fs::remove_file(index);
    written.map(drop)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::init_repo;

    #[test]
    fn a_fork_starts_at_the_checkpoint_and_counts_from_the_project() {
        let dir = tempfile::tempdir().unwrap();
        let repo = init_repo(dir.path());
        let head = git(&repo, ["rev-parse", "HEAD"], &[]).unwrap();
        let source = Worktree::create(&repo, &dir.path().join("wt-1"), "t-1", "HEAD").unwrap();
        let scratch = dir.path().join("scratch");
        std::fs::create_dir_all(&scratch).unwrap();
        std::fs::write(source.path.join("a.txt"), "a\n").unwrap();
        let first = source.checkpoint("tour 1", &scratch).unwrap();
        std::fs::write(source.path.join("b.txt"), "b\n").unwrap();
        source.checkpoint("tour 2", &scratch).unwrap();

        let fork = Worktree::fork(
            &repo,
            &dir.path().join("wt-2"),
            "t-2",
            &source.base,
            &first.commit,
        )
        .unwrap();
        assert_eq!(fork.base, source.base);
        assert!(fork.path.join("a.txt").exists());
        assert!(!fork.path.join("b.txt").exists());
        let start = fork.checkpoint("départ", &scratch).unwrap();
        assert!(start.unchanged);
        assert_eq!(start.commit, first.commit);
        assert_eq!(start.changes.len(), 1, "a.txt, since the project");

        // Same id again: refused, nothing taken over.
        assert!(Worktree::fork(
            &repo,
            &dir.path().join("wt-3"),
            "t-2",
            &source.base,
            &first.commit
        )
        .is_err());
        // A base the checkpoint does not start from.
        let other = Worktree::fork(&repo, &dir.path().join("wt-4"), "t-4", &first.commit, &head);
        assert!(other.is_err());
        assert_eq!(git(&repo, ["rev-parse", "HEAD"], &[]).unwrap(), head);
        assert_eq!(git(&repo, ["status", "--porcelain"], &[]).unwrap(), "");
    }

    #[test]
    fn a_checkpoint_of_a_folder_lands_in_an_empty_folder_only() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("folder");
        std::fs::create_dir_all(folder.join("sub")).unwrap();
        std::fs::write(folder.join("sub/n.txt"), "n\n").unwrap();
        let history = dir.path().join("history");
        let task = Worktree::in_place(&folder, &history, "t-1").unwrap();
        let dest = dir.path().join("copy");
        std::fs::create_dir_all(&dest).unwrap();
        let index = dir.path().join("export.index");

        export_tree(&history, &task.base, &dest, &index).unwrap();
        assert_eq!(
            std::fs::read_to_string(dest.join("sub/n.txt")).unwrap(),
            "n\n"
        );
        assert!(!dest.join(".git").exists());
        assert!(!index.exists());
        assert!(export_tree(&history, &task.base, &dest, &index).is_err());
    }
}
