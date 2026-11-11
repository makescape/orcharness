//! Removing what a deleted task left in a repository.

use crate::command::git_direct;
use crate::worktree::validate_task_id;
use crate::GitError;
use std::ffi::OsStr;
use std::path::Path;

/// Removes the checkpoint ref of a deleted task from escape's own repository of
/// a folder (`git_dir`). Its commits go with git's next garbage collection.
pub fn remove_checkpoints(git_dir: &Path, task_id: &str) -> Result<(), GitError> {
    validate_task_id(task_id)?;
    let checkpoints = format!("refs/escape/checkpoints/{task_id}");
    let known = ["rev-parse", "--verify", "--quiet", checkpoints.as_str()];
    if git_direct(git_dir, known, &[]).is_ok() {
        git_direct(git_dir, ["update-ref", "-d", &checkpoints], &[])?;
    }
    Ok(())
}

/// Removes what a deleted task left in `repo`: the worktree `path` and its
/// checkpoint ref. The commits go with git's next garbage collection; the user's
/// branches, index and working tree stay as they are. A repository moved or gone
/// since has nothing to clean: only the folder is removed.
pub fn remove_task(repo: &Path, path: &Path, task_id: &str) -> Result<(), GitError> {
    validate_task_id(task_id)?;
    let repository = git_direct(repo, ["rev-parse", "--git-dir"], &[]).is_ok();
    if repository {
        // Refused when git no longer knows the folder: it is removed below.
        let _ = git_direct(
            repo,
            [
                OsStr::new("worktree"),
                "remove".as_ref(),
                "--force".as_ref(),
                path.as_os_str(),
            ],
            &[],
        );
    }
    if path.exists() {
        std::fs::remove_dir_all(path).map_err(|e| GitError::Remove(path.to_path_buf(), e))?;
    }
    if repository {
        git_direct(repo, ["worktree", "prune"], &[])?;
        let checkpoints = format!("refs/escape/checkpoints/{task_id}");
        if git_direct(
            repo,
            ["rev-parse", "--verify", "--quiet", &checkpoints],
            &[],
        )
        .is_ok()
        {
            git_direct(repo, ["update-ref", "-d", &checkpoints], &[])?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::command::git;
    use crate::tests::init_repo;
    use crate::worktree::Worktree;

    #[test]
    fn a_removed_task_leaves_its_repository_as_it_was() {
        let dir = tempfile::tempdir().unwrap();
        let repo = init_repo(dir.path());
        let path = dir.path().join("wt");
        let worktree = Worktree::create(&repo, &path, "t-1", "HEAD").unwrap();
        std::fs::write(path.join("new.txt"), "x").unwrap();
        let scratch = dir.path().join("scratch");
        std::fs::create_dir_all(&scratch).unwrap();
        worktree.checkpoint("turn 1", &scratch).unwrap();
        let refs = || git(&repo, ["for-each-ref", "refs/escape"], &[]).unwrap();
        assert!(refs().contains("t-1"));

        remove_task(&repo, &path, "t-1").unwrap();

        assert!(!path.exists());
        assert_eq!(refs(), "");
        let list = git(&repo, ["worktree", "list"], &[]).unwrap();
        assert_eq!(list.lines().count(), 1, "{list}");
        assert_eq!(git(&repo, ["status", "--porcelain"], &[]).unwrap(), "");
        // Asked again, then on a repository gone since: nothing left to do.
        remove_task(&repo, &path, "t-1").unwrap();
        remove_task(&dir.path().join("moved"), &path, "t-1").unwrap();
    }
}
