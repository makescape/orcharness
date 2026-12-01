//! Removing what a deleted task left in a repository.

use crate::command::{git_direct, git_separate};
use crate::worktree::validate_task_id;
use crate::GitError;
use std::ffi::OsStr;
use std::path::Path;

/// Removes the checkpoint ref of a deleted task from termorcharness's own repository of
/// a folder (`git_dir`). Its commits go with git's next garbage collection.
pub fn remove_checkpoints(git_dir: &Path, task_id: &str) -> Result<(), GitError> {
    validate_task_id(task_id)?;
    let git_dir = termorcharness_platform::canonicalize(git_dir).map_err(GitError::Spawn)?;
    // These commands only touch refs. Override core.worktree for this invocation
    // because the original folder can be gone while its private history remains.
    let git = |args: &[&str]| git_separate(&git_dir, &git_dir, args, &[]);
    let checkpoints = format!("refs/termorcharness/checkpoints/{task_id}");
    git(&["update-ref", "-d", &checkpoints])?;
    for name in ["before", "after", "from", "to"] {
        let reference = format!("refs/termorcharness/apply/{task_id}/{name}");
        git(&["update-ref", "-d", &reference])?;
    }
    remove_plan_refs(task_id, git)
}

/// Removes only the plan commits that earlier versions pinned for the given coordinator.
pub(super) fn remove_plan_commits(repo: &Path, task_id: &str) -> Result<(), GitError> {
    validate_task_id(task_id)?;
    remove_plan_refs(task_id, |args| git_direct(repo, args, &[]))
}

fn remove_plan_refs(
    task_id: &str,
    git: impl Fn(&[&str]) -> Result<String, GitError>,
) -> Result<(), GitError> {
    let prefix = format!("refs/termorcharness/plans/{task_id}/");
    let refs = git(&["for-each-ref", "--format=%(refname)", &prefix])?;
    for reference in refs.lines() {
        if reference.starts_with(&prefix) {
            git(&["update-ref", "--no-deref", "-d", reference])?;
        }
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
        let checkpoints = format!("refs/termorcharness/checkpoints/{task_id}");
        if git_direct(
            repo,
            ["rev-parse", "--verify", "--quiet", &checkpoints],
            &[],
        )
        .is_ok()
        {
            git_direct(repo, ["update-ref", "-d", &checkpoints], &[])?;
        }
        for name in ["before", "after", "from", "to"] {
            let reference = format!("refs/termorcharness/apply/{task_id}/{name}");
            git_direct(repo, ["update-ref", "-d", &reference], &[])?;
        }
        remove_plan_commits(repo, task_id)?;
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
    fn a_plan_pin_survives_pruning_and_only_its_owner_removes_it() {
        let dir = tempfile::tempdir().unwrap();
        let repo = init_repo(dir.path());
        let path = dir.path().join("wt");
        let worktree = Worktree::create(&repo, &path, "plan-owner", "HEAD").unwrap();
        let scratch = dir.path().join("scratch");
        std::fs::create_dir_all(&scratch).unwrap();
        std::fs::write(path.join("only-in-plan.txt"), "frozen").unwrap();
        let commit = worktree.freeze_now("plan base", &scratch).unwrap();
        // Pins as earlier versions wrote them for their automatic plans.
        for owner in ["plan-owner", "plan-owner-other"] {
            let reference = format!("refs/termorcharness/plans/{owner}/{commit}");
            git(
                &repo,
                ["update-ref", reference.as_str(), commit.as_str()],
                &[],
            )
            .unwrap();
        }

        git(&repo, ["gc", "--prune=now"], &[]).unwrap();
        assert_eq!(worktree.commit_of(&commit).unwrap(), commit);
        remove_task(&repo, &path, "plan-owner").unwrap();

        let refs = git(
            &repo,
            [
                "for-each-ref",
                "--format=%(refname)",
                "refs/termorcharness/plans",
            ],
            &[],
        )
        .unwrap();
        assert_eq!(
            refs.trim(),
            format!("refs/termorcharness/plans/plan-owner-other/{commit}")
        );
    }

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
        let images = crate::prepare_apply(
            &repo,
            &worktree.base,
            &worktree.commit_of(&worktree.checkpoint_ref).unwrap(),
        )
        .unwrap();
        crate::pin_apply_images(&repo, "t-1", &images).unwrap();
        crate::pin_apply_commits(
            &repo,
            "t-1",
            &worktree.base,
            &worktree.commit_of(&worktree.checkpoint_ref).unwrap(),
        )
        .unwrap();
        let refs = || git(&repo, ["for-each-ref", "refs/termorcharness"], &[]).unwrap();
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
