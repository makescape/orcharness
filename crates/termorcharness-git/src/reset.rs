//! Factory-reset cleanup through a known common Git directory, never a task checkout.
use crate::command::git_direct;
use crate::GitError;
use std::path::Path;

/// Removes only registrations below the recorded termorcharness worktree root and termorcharness's
/// recorded task checkpoint refs. Does not remove worktree files or prune unrelated entries.
pub fn reset_repository(
    common: &Path,
    worktrees: &Path,
    tasks: &std::collections::BTreeSet<String>,
) -> Result<(), GitError> {
    for task in tasks {
        crate::validate_task_id(task)?;
    }
    if std::fs::symlink_metadata(worktrees).is_ok_and(|meta| meta.file_type().is_symlink()) {
        return Err(GitError::Failed {
            command: "factory reset".into(),
            stderr: "racine des worktrees remplacée par un lien : nettoyage ignoré".into(),
        });
    }
    let worktrees =
        termorcharness_platform::canonicalize(worktrees).unwrap_or_else(|_| worktrees.to_owned());
    let meta = std::fs::symlink_metadata(common).map_err(GitError::Spawn)?;
    if !meta.is_dir() || meta.file_type().is_symlink() {
        return Err(GitError::Failed {
            command: "factory reset".into(),
            stderr: "dossier Git remplacé : nettoyage ignoré".into(),
        });
    }
    let actual = crate::common_dir(common)?;
    if actual != common || !common.is_absolute() || common.starts_with(&worktrees) {
        return Err(GitError::Failed {
            command: "factory reset".into(),
            stderr: "dossier Git non confirmé ; nettoyage ignoré".into(),
        });
    }
    let registrations = common.join("worktrees");
    match std::fs::symlink_metadata(&registrations) {
        Ok(meta) if !meta.is_dir() || meta.file_type().is_symlink() => {
            return Err(GitError::Failed {
                command: "factory reset".into(),
                stderr: "enregistrements remplacés par un lien : nettoyage ignoré".into(),
            })
        }
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(GitError::Spawn(e)),
        _ => {}
    }
    match std::fs::read_dir(&registrations) {
        Ok(entries) => {
            for entry in entries {
                let entry = entry.map_err(GitError::Spawn)?;
                if !entry.file_type().map_err(GitError::Spawn)?.is_dir() {
                    continue;
                }
                let pointer = std::fs::read_to_string(entry.path().join("gitdir"))
                    .map_err(GitError::Spawn)?;
                let pointer = Path::new(pointer.trim());
                let Some(owner) = pointer
                    .parent()
                    .filter(|_| pointer.file_name().is_some_and(|n| n == ".git"))
                else {
                    continue;
                };
                let owner = termorcharness_platform::canonicalize(owner)
                    .unwrap_or_else(|_| owner.to_owned());
                if owner.parent() == Some(worktrees.as_path())
                    && owner.file_name().is_some_and(|id| {
                        id.to_str()
                            .is_some_and(|id| crate::validate_task_id(id).is_ok())
                    })
                {
                    std::fs::remove_dir_all(entry.path())
                        .map_err(|e| GitError::Remove(entry.path(), e))?;
                }
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(GitError::Spawn(e)),
    }
    for task in tasks {
        let reference = format!("refs/termorcharness/checkpoints/{task}");
        git_direct(common, ["update-ref", "-d", &reference], &[])?;
        for name in ["before", "after", "from", "to"] {
            let reference = format!("refs/termorcharness/apply/{task}/{name}");
            git_direct(common, ["update-ref", "-d", &reference], &[])?;
        }
        crate::remove::remove_plan_commits(common, task)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{command::git_direct, tests::init_repo, Worktree};

    #[test]
    fn reset_preserves_other_data_dir_worktrees_and_checkpoint_refs_in_shared_repo() {
        let root = tempfile::tempdir().unwrap();
        let repo = init_repo(root.path());
        let data = root.path().join("data");
        let worktrees = data.join("worktrees");
        std::fs::create_dir_all(&worktrees).unwrap();
        let path = worktrees.join("reset-task");
        let task = Worktree::create(&repo, &path, "reset-task", "HEAD").unwrap();
        let other_data = root.path().join("other-data");
        let other = other_data.join("worktrees/other-task");
        std::fs::create_dir_all(other.parent().unwrap()).unwrap();
        let other_task = Worktree::create(&repo, &other, "other-task", "HEAD").unwrap();
        let scratch = data.join("scratch");
        std::fs::create_dir_all(&scratch).unwrap();
        std::fs::write(path.join("new.txt"), "keep until quarantine").unwrap();
        task.checkpoint("reset", &scratch).unwrap();
        std::fs::write(other.join("other.txt"), "other profile").unwrap();
        other_task.checkpoint("other reset", &scratch).unwrap();
        let other_ref = git_direct(
            &repo,
            ["rev-parse", "refs/termorcharness/checkpoints/other-task"],
            &[],
        )
        .unwrap();
        let head = git_direct(&repo, ["rev-parse", "HEAD"], &[]).unwrap();
        let common = crate::common_dir(&repo).unwrap();
        // A rewritten .git in the task must never be consulted by reset.
        std::fs::write(path.join(".git"), "gitdir: /nonexistent-untrusted\n").unwrap();
        reset_repository(&common, &worktrees, &["reset-task".into()].into()).unwrap();
        reset_repository(&common, &worktrees, &["reset-task".into()].into()).unwrap();
        assert_eq!(
            std::fs::read_to_string(path.join("new.txt")).unwrap(),
            "keep until quarantine"
        );
        let refs = git_direct(
            &common,
            [
                "for-each-ref",
                "--format=%(refname)",
                "refs/termorcharness/checkpoints/",
            ],
            &[],
        )
        .unwrap();
        assert_eq!(refs.trim(), "refs/termorcharness/checkpoints/other-task");
        assert_eq!(
            git_direct(
                &repo,
                ["rev-parse", "refs/termorcharness/checkpoints/other-task"],
                &[]
            )
            .unwrap(),
            other_ref
        );
        let list = git_direct(&common, ["worktree", "list", "--porcelain"], &[]).unwrap();
        // Git prints `C:/x` on Windows.
        let listed = |path: &Path| list.contains(&path.to_str().unwrap().replace('\\', "/"));
        assert!(!listed(&path), "{list}");
        assert!(listed(&other), "{list}");
        assert_eq!(git_direct(&repo, ["rev-parse", "HEAD"], &[]).unwrap(), head);
        assert!(git_direct(&repo, ["status", "--porcelain"], &[])
            .unwrap()
            .is_empty());
    }
}
