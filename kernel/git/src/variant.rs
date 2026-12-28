//! The files a variant of a task starts from when the user keeps them: the task's folder as
//! it is, without the untracked files left out. The folder, its index and its refs stay as
//! they are.

use crate::checkpoint::{add_all, IDENTITY};
use crate::command::git;
use crate::worktree::Worktree;
use crate::GitError;
use std::ffi::OsStr;
use std::path::Path;

/// Paths given to one git command.
const PATHS: usize = 200;

impl Worktree {
    /// The files git does not track in the worktree, ignored ones aside, relative to it.
    pub fn untracked(&self) -> Result<Vec<String>, GitError> {
        let listed = git(
            &self.path,
            ["ls-files", "-z", "--others", "--exclude-standard"],
            &[],
        )?;
        Ok(listed
            .split('\0')
            .filter(|path| {
                !path.is_empty() && !path.ends_with('/') && !crate::is_attachment_path(path)
            })
            .map(str::to_owned)
            .collect())
    }

    /// The worktree as it is now without `left_out`, as a commit on the last checkpoint (or
    /// the base) that no ref holds: the last checkpoint itself when nothing differs from it.
    pub fn freeze_without(
        &self,
        left_out: &[String],
        message: &str,
        scratch: &Path,
    ) -> Result<String, GitError> {
        let parent = self
            .commit_of(&self.checkpoint_ref)
            .unwrap_or_else(|_| self.base.clone());
        let index = scratch.join("variant.index");
        let _ = std::fs::remove_file(&index);
        let env = [("GIT_INDEX_FILE", index.as_os_str())];
        let tree = (|| {
            git(&self.path, ["read-tree", &parent], &env)?;
            add_all(&self.path, &env)?;
            for paths in left_out.chunks(PATHS) {
                let mut args = vec!["update-index", "--force-remove", "--"];
                args.extend(paths.iter().map(String::as_str));
                git(&self.path, args, &env)?;
            }
            git(&self.path, ["write-tree"], &env)
        })();
        let _ = std::fs::remove_file(&index);
        let tree = tree?;
        if tree == self.tree_of(&parent)? {
            return Ok(parent);
        }
        let identity: Vec<(&str, &OsStr)> =
            IDENTITY.iter().map(|(k, v)| (*k, OsStr::new(*v))).collect();
        git(
            &self.path,
            ["commit-tree", &tree, "-p", &parent, "-m", message],
            &identity,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::init_repo;

    #[test]
    fn a_frozen_folder_leaves_out_the_files_named_and_touches_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let repo = init_repo(dir.path());
        let worktree = Worktree::create(&repo, &dir.path().join("wt"), "t-1", "HEAD").unwrap();
        let scratch = dir.path().join("scratch");
        std::fs::create_dir_all(&scratch).unwrap();
        let wt = &worktree.path;
        assert_eq!(
            worktree.freeze_without(&[], "same", &scratch).unwrap(),
            worktree.base,
            "nothing differs from the base"
        );
        std::fs::write(wt.join("README.md"), "edited\n").unwrap();
        std::fs::create_dir(wt.join("sub")).unwrap();
        std::fs::write(wt.join("sub/kept é.txt"), "kept").unwrap();
        // In a checkpoint already: left out all the same.
        std::fs::write(wt.join("[left].txt"), "left").unwrap();
        let last = worktree.checkpoint("turn 1", &scratch).unwrap();
        std::fs::create_dir_all(wt.join("ignored")).unwrap();
        std::fs::write(wt.join("ignored/cache"), "x").unwrap();
        let status = || git(wt, ["status", "--porcelain"], &[]).unwrap();
        let before = status();

        assert_eq!(
            worktree.untracked().unwrap(),
            ["[left].txt", "sub/kept é.txt"]
        );
        let frozen = worktree
            .freeze_without(&["[left].txt".into()], "variant", &scratch)
            .unwrap();
        let files = git(wt, ["ls-tree", "-r", "-z", "--name-only", &frozen], &[]).unwrap();
        let files: Vec<&str> = files.split('\0').filter(|name| !name.is_empty()).collect();
        assert!(files.contains(&"sub/kept é.txt"), "{files:?}");
        assert!(!files.contains(&"[left].txt") && !files.contains(&"ignored/cache"));
        assert_eq!(
            git(wt, ["show", &format!("{frozen}:README.md")], &[]).unwrap(),
            "edited"
        );
        assert_eq!(
            worktree.commit_of(&format!("{frozen}^")).unwrap(),
            last.commit
        );
        assert_eq!(
            worktree.commit_of(&worktree.checkpoint_ref).unwrap(),
            last.commit
        );
        assert_eq!(status(), before);
        assert!(wt.join("[left].txt").exists());
    }
}
