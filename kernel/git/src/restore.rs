//! Bringing the folder of a task back to one of its checkpoints, after a
//! checkpoint of the folder as it is: the way back is itself a checkpoint.

use crate::checkpoint::{add_all, FileChange, IDENTITY};
use crate::command::git;
use crate::worktree::Worktree;
use crate::GitError;
use serde::Serialize;
use std::ffi::OsStr;
use std::path::Path;

/// What a restore did to the folder of a task.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Restored {
    /// The checkpoint ref now: the tree of the target, on top of the backup.
    pub commit: String,
    /// Files the restore wrote or removed (backup → target).
    pub files: Vec<FileChange>,
    /// What differs from the task base now, as a checkpoint says it.
    pub changes: Vec<FileChange>,
}

fn refused(reason: String) -> GitError {
    GitError::Failed {
        command: "restore".into(),
        stderr: reason,
    }
}

impl Worktree {
    /// The commit `name` stands for in the repository of the task.
    pub fn commit_of(&self, name: &str) -> Result<String, GitError> {
        git(
            &self.path,
            [
                "rev-parse",
                "--verify",
                "--quiet",
                "--end-of-options",
                &format!("{name}^{{commit}}"),
            ],
            &[],
        )
        .map_err(|_| refused(format!("{name} is not a commit of this task")))
    }

    /// The tree of a revision in this task's own repository.
    pub fn tree_of(&self, name: &str) -> Result<String, GitError> {
        git(
            &self.path,
            [
                "rev-parse",
                "--verify",
                "--end-of-options",
                &format!("{name}^{{tree}}"),
            ],
            &[],
        )
    }

    /// Brings the folder back to `target`, a commit of the task's history (the
    /// base or an ancestor of `backup`). `backup` is the checkpoint just taken
    /// of the folder as it is: the checkpoint ref must point at it, or be absent
    /// with `backup` the base. Files of `target` are written, files `backup` has
    /// and `target` has not are removed, ignored files stay. The checkpoint ref
    /// then moves to a commit of the target's tree on top of `backup`: the next
    /// checkpoint, the diff and « Appliquer » start from what the folder holds.
    ///
    /// Refused with nothing changed when the folder no longer matches `backup`
    /// (something wrote in it since) or `target` is not in the history. Git
    /// writes the files one by one: a failure while it does leaves the folder
    /// partly restored, and `backup` brings it back.
    pub fn restore(
        &self,
        target: &str,
        backup: &str,
        message: &str,
        scratch: &Path,
    ) -> Result<Restored, GitError> {
        let target = self.commit_of(target)?;
        let backup = self.commit_of(backup)?;
        let head = self.commit_of(&self.checkpoint_ref).ok();
        if head.as_deref().unwrap_or(&self.base) != backup {
            return Err(refused(format!(
                "{} is no longer the task's last checkpoint",
                short(&backup)
            )));
        }
        let in_history = git(
            &self.path,
            ["merge-base", "--is-ancestor", &target, &backup],
            &[],
        );
        match in_history {
            Ok(_) => {}
            // Exit 1 and nothing said: not an ancestor.
            Err(GitError::Failed { stderr, .. }) if stderr.is_empty() => {
                return Err(refused(format!(
                    "{} is not in this task's history",
                    short(&target)
                )));
            }
            Err(error) => return Err(error),
        }
        let (backup_tree, target_tree) = (self.tree_of(&backup)?, self.tree_of(&target)?);
        let files = self.diff(&backup, &target)?;
        let changes = self.diff(&self.base, &target)?;

        let index = scratch.join("restore.index");
        let _ = std::fs::remove_file(&index);
        let env = [("GIT_INDEX_FILE", index.as_os_str())];
        let result = (|| {
            // The index of the folder as `backup` saw it, with the stat of each
            // file: git then rewrites only what the target changes.
            git(&self.path, ["read-tree", &backup], &env)?;
            add_all(&self.path, &env)?.check_target(&self.path, &backup, &target)?;
            let now = git(&self.path, ["write-tree"], &env)?;
            if now != backup_tree {
                return Err(refused(
                    "the folder changed since the backup checkpoint: nothing is done".into(),
                ));
            }
            // From the index to the target: what the backup has and the target
            // has not is removed, the rest written.
            git(&self.path, ["read-tree", "--reset", "-u", &target], &env)
        })();
        let _ = std::fs::remove_file(&index);
        result?;

        let commit = if target_tree == backup_tree {
            backup.clone()
        } else {
            let identity: Vec<(&str, &OsStr)> =
                IDENTITY.iter().map(|(k, v)| (*k, OsStr::new(*v))).collect();
            let commit = git(
                &self.path,
                ["commit-tree", &target_tree, "-p", &backup, "-m", message],
                &identity,
            )?;
            // Compare-and-swap on the backup; an absent ref must stay absent until now.
            let expected = head.unwrap_or_default();
            git(
                &self.path,
                [
                    "update-ref",
                    "-m",
                    "orcharness restore",
                    &self.checkpoint_ref,
                    &commit,
                    &expected,
                ],
                &[],
            )?;
            commit
        };
        Ok(Restored {
            commit,
            files,
            changes,
        })
    }
}

fn short(commit: &str) -> &str {
    commit.get(..12).unwrap_or(commit)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::init_repo;

    fn read(path: &Path) -> Option<String> {
        std::fs::read_to_string(path).ok()
    }

    #[test]
    fn a_restore_brings_the_files_back_and_is_undone_by_its_backup() {
        let dir = tempfile::tempdir().unwrap();
        let repo = init_repo(dir.path());
        let head = git(&repo, ["rev-parse", "HEAD"], &[]).unwrap();
        let worktree = Worktree::create(&repo, &dir.path().join("wt"), "t-1", "HEAD").unwrap();
        let scratch = dir.path().join("scratch");
        std::fs::create_dir_all(&scratch).unwrap();
        let wt = &worktree.path;

        std::fs::write(wt.join("a.txt"), "un\n").unwrap();
        let first = worktree.checkpoint("tour 1", &scratch).unwrap();
        std::fs::write(wt.join("a.txt"), "deux\n").unwrap();
        std::fs::create_dir_all(wt.join("src/deep")).unwrap();
        std::fs::write(wt.join("src/deep/b.txt"), "b\n").unwrap();
        std::fs::remove_file(wt.join("README.md")).unwrap();
        worktree.checkpoint("tour 2", &scratch).unwrap();
        // Changed after the last turn, and an ignored file: the backup keeps the
        // first, the restore leaves the second.
        std::fs::write(wt.join("c.txt"), "c\n").unwrap();
        std::fs::create_dir_all(wt.join("ignored")).unwrap();
        std::fs::write(wt.join("ignored/cache"), "x").unwrap();

        let backup = worktree.checkpoint("sauvegarde", &scratch).unwrap();
        let restored = worktree
            .restore(&first.commit, &backup.commit, "retour", &scratch)
            .unwrap();
        assert_eq!(read(&wt.join("a.txt")).as_deref(), Some("un\n"));
        assert_eq!(read(&wt.join("README.md")).as_deref(), Some("bonjour\n"));
        assert!(!wt.join("c.txt").exists());
        assert!(!wt.join("src").exists(), "emptied folders go too");
        assert_eq!(read(&wt.join("ignored/cache")).as_deref(), Some("x"));
        let names: Vec<&str> = restored.changes.iter().map(|c| c.path.as_str()).collect();
        assert_eq!(names, ["a.txt"]);
        assert_eq!(restored.files.len(), 4, "{:?}", restored.files);
        // The ref says what the folder holds, after the backup.
        assert_eq!(
            worktree.commit_of(&worktree.checkpoint_ref).unwrap(),
            restored.commit
        );
        assert_eq!(
            git(wt, ["rev-parse", &format!("{}^", restored.commit)], &[]).unwrap(),
            backup.commit
        );
        assert!(worktree.checkpoint("après", &scratch).unwrap().unchanged);

        // The backup undoes the restore.
        let again = worktree.checkpoint("sauvegarde 2", &scratch).unwrap();
        worktree
            .restore(&backup.commit, &again.commit, "retour", &scratch)
            .unwrap();
        assert_eq!(read(&wt.join("a.txt")).as_deref(), Some("deux\n"));
        assert_eq!(read(&wt.join("src/deep/b.txt")).as_deref(), Some("b\n"));
        assert_eq!(read(&wt.join("c.txt")).as_deref(), Some("c\n"));
        assert!(!wt.join("README.md").exists());

        // The user's checkout did not move.
        assert_eq!(git(&repo, ["rev-parse", "HEAD"], &[]).unwrap(), head);
        assert_eq!(git(&repo, ["status", "--porcelain"], &[]).unwrap(), "");
        assert_eq!(read(&repo.join("README.md")).as_deref(), Some("bonjour\n"));
    }

    #[test]
    fn a_restore_refuses_a_stale_backup_or_a_foreign_commit_and_changes_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let repo = init_repo(dir.path());
        let worktree = Worktree::create(&repo, &dir.path().join("wt"), "t-1", "HEAD").unwrap();
        let scratch = dir.path().join("scratch");
        std::fs::create_dir_all(&scratch).unwrap();
        let wt = &worktree.path;
        std::fs::write(wt.join("a.txt"), "un\n").unwrap();
        let first = worktree.checkpoint("tour 1", &scratch).unwrap();
        std::fs::write(wt.join("a.txt"), "deux\n").unwrap();
        let backup = worktree.checkpoint("sauvegarde", &scratch).unwrap();

        // Written after the backup: refused, the file stays.
        std::fs::write(wt.join("a.txt"), "trois\n").unwrap();
        let error = worktree
            .restore(&first.commit, &backup.commit, "retour", &scratch)
            .unwrap_err();
        assert!(error.to_string().contains("changed"), "{error}");
        assert_eq!(read(&wt.join("a.txt")).as_deref(), Some("trois\n"));
        let backup = worktree.checkpoint("sauvegarde", &scratch).unwrap();

        // Not the last checkpoint.
        let error = worktree
            .restore(&first.commit, &first.commit, "retour", &scratch)
            .unwrap_err();
        assert!(error.to_string().contains("last checkpoint"), "{error}");

        // A commit outside the task's history, and a name that is none.
        let identity: Vec<(&str, &OsStr)> =
            IDENTITY.iter().map(|(k, v)| (*k, OsStr::new(*v))).collect();
        let tree = git(&repo, ["write-tree"], &[]).unwrap();
        let foreign = git(&repo, ["commit-tree", &tree, "-m", "à part"], &identity).unwrap();
        let error = worktree
            .restore(&foreign, &backup.commit, "retour", &scratch)
            .unwrap_err();
        assert!(error.to_string().contains("history"), "{error}");
        assert!(worktree
            .restore("absent", &backup.commit, "retour", &scratch)
            .is_err());
        assert_eq!(read(&wt.join("a.txt")).as_deref(), Some("trois\n"));
        assert_eq!(
            worktree.commit_of(&worktree.checkpoint_ref).unwrap(),
            backup.commit
        );
    }

    #[test]
    fn a_folder_worked_in_place_comes_back_without_any_git_in_it() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("folder");
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join("notes.txt"), "v1\n").unwrap();
        let task = Worktree::in_place(&folder, &dir.path().join("history"), "t-1").unwrap();
        let scratch = dir.path().join("scratch");
        std::fs::create_dir_all(&scratch).unwrap();
        std::fs::write(folder.join("notes.txt"), "v2\n").unwrap();
        let backup = task.checkpoint("sauvegarde", &scratch).unwrap();

        let restored = task
            .restore(&task.base, &backup.commit, "retour", &scratch)
            .unwrap();
        assert!(restored.changes.is_empty());
        assert_eq!(read(&folder.join("notes.txt")).as_deref(), Some("v1\n"));
        assert!(!folder.join(".git").exists());
    }
}
