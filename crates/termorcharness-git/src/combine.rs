//! Several changes of tasks brought together on one commit, without a working copy:
//! each change (`from..to`, two commits of the repository) is merged three ways
//! (`git merge-tree --write-tree --merge-base`) onto the result of the ones before,
//! then written as a commit (`commit-tree`). No work tree, index or ref moves: the
//! result is a commit on no ref, which the caller keeps reachable (a worktree
//! detached on it). A conflict stops at the change that brought it, with its paths.

use crate::checkpoint::IDENTITY;
use crate::command::git;
use crate::merge_tree::{
    base_by, driver_overrides, write_tree, BaseBy, LIST_DRIVERS, MERGE_TREE_MIN_GIT,
};
use crate::worktree::Worktree;
use crate::GitError;
use std::ffi::OsStr;

/// The first Git with `merge-tree --write-tree` (2.38, October 2022); 2.38 and 2.39,
/// without `--merge-base`, get the same merge another way (`merge_tree`).
pub const COMBINE_MIN_GIT: (u32, u32) = MERGE_TREE_MIN_GIT;

/// One change to bring in: what turns `from` into `to`, two commits of the repository.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Change {
    pub from: String,
    pub to: String,
    /// The message of the commit it makes, when it changes something.
    pub message: String,
}

/// What [`Worktree::combine`] made.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Combination {
    /// Every change applied: `commit` (the base itself when none changed anything), and
    /// for each change, whether it changed the tree.
    Combined { commit: String, applied: Vec<bool> },
    /// The change at `index` conflicts with the base and the changes before it: the
    /// conflicting paths, as git names them. Nothing was written but loose objects.
    Conflict { index: usize, paths: Vec<String> },
}

#[derive(Debug, thiserror::Error)]
pub enum CombineError {
    #[error(transparent)]
    Git(#[from] GitError),
    /// The installed git cannot merge without a working copy from a chosen base.
    #[error("{found} : il faut git {}.{} ou plus récent pour combiner des changements", COMBINE_MIN_GIT.0, COMBINE_MIN_GIT.1)]
    GitTooOld { found: String },
    /// A commit of a change, or the base, is not in the repository (any more).
    #[error("{0} n'est pas un commit de ce dépôt")]
    Missing(String),
    #[error("le changement contient des pièces jointes réservées au harness")]
    Attachments,
}

/// Only a full object id reaches git as a commit: nothing that reads as an option,
/// a range or a second argument.
fn object_id(text: &str) -> bool {
    matches!(text.len(), 40 | 64) && text.bytes().all(|b| b.is_ascii_hexdigit())
}

impl Worktree {
    /// Applies `changes` in order onto `base`, three ways, in the repository of this
    /// worktree and without touching its files, its index or any ref. A merge driver
    /// of the configuration never runs: a file it would merge is a conflict.
    pub fn combine(&self, base: &str, changes: &[Change]) -> Result<Combination, CombineError> {
        let make = || crate::command::command(&self.path);
        let by = match base_by(&make)? {
            Ok(by) => by,
            Err(found) => return Err(CombineError::GitTooOld { found }),
        };
        for commit in std::iter::once(base).chain(changes.iter().flat_map(|c| [&*c.from, &*c.to])) {
            self.check_commit(commit)?;
        }
        for change in changes {
            if self
                .diff(&change.from, &change.to)?
                .iter()
                .any(|entry| crate::is_attachment_path(&entry.path))
            {
                return Err(CombineError::Attachments);
            }
        }
        // A driver is a command of the configuration, which may run a file of a work
        // tree: `false` makes git count its file as a conflict, and run nothing else.
        let overrides = driver_overrides(git(&self.path, LIST_DRIVERS, &[]), |name| {
            GitError::Failed {
                command: "config".into(),
                stderr: format!("pilote de fusion au nom inattendu : {name}"),
            }
        })?;
        let identity: Vec<(&str, &OsStr)> =
            IDENTITY.iter().map(|(k, v)| (*k, OsStr::new(*v))).collect();
        let mut current = base.to_owned();
        let mut applied = Vec::with_capacity(changes.len());
        for (index, change) in changes.iter().enumerate() {
            if change.from == change.to {
                applied.push(false);
                continue;
            }
            let tree = match self.merge_tree(by, &overrides, &change.from, &current, &change.to)? {
                Ok(tree) => tree,
                Err(paths) => return Ok(Combination::Conflict { index, paths }),
            };
            let before = git(
                &self.path,
                [
                    "rev-parse",
                    "--verify",
                    "--end-of-options",
                    &format!("{current}^{{tree}}"),
                ],
                &[],
            )?;
            if tree == before {
                applied.push(false);
                continue;
            }
            current = git(
                &self.path,
                [
                    "commit-tree",
                    "--no-gpg-sign",
                    "-p",
                    &current,
                    "-m",
                    &change.message,
                    "--end-of-options",
                    &tree,
                ],
                &identity,
            )?;
            applied.push(true);
        }
        Ok(Combination::Combined {
            commit: current,
            applied,
        })
    }

    fn check_commit(&self, commit: &str) -> Result<(), CombineError> {
        if !object_id(commit) {
            return Err(CombineError::Missing(commit.to_owned()));
        }
        let found = git(
            &self.path,
            [
                "rev-parse",
                "--verify",
                "--quiet",
                "--end-of-options",
                &format!("{commit}^{{commit}}"),
            ],
            &[],
        );
        match found {
            Ok(_) => Ok(()),
            Err(GitError::Failed { stderr, .. }) if stderr.is_empty() => {
                Err(CombineError::Missing(commit.to_owned()))
            }
            Err(error) => Err(error.into()),
        }
    }

    /// The tree `merge-tree` wrote, or the paths it says conflict (exit 1).
    fn merge_tree(
        &self,
        by: BaseBy,
        overrides: &[String],
        base: &str,
        ours: &str,
        theirs: &str,
    ) -> Result<Result<String, Vec<String>>, CombineError> {
        let written = write_tree(
            &|| crate::command::command(&self.path),
            by,
            overrides,
            base,
            ours,
            theirs,
        )?;
        match written.clean {
            true if object_id(&written.tree) => Ok(Ok(written.tree)),
            true => Err(crate::command::failed(&written.args, &written.stderr).into()),
            false => Ok(Err(written.paths)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::command::git_direct;
    use crate::merge_tree::parse_version;
    use crate::tests::init_repo;
    use std::path::Path;

    fn commit_file(worktree: &Worktree, scratch: &Path, path: &str, text: &str) -> String {
        std::fs::write(worktree.path.join(path), text).unwrap();
        worktree.checkpoint("c", scratch).unwrap().commit
    }

    /// Everything in the folder but the repository's own `.git` (its objects grow), as
    /// bytes: what must not move.
    fn files(dir: &Path) -> Vec<(String, Vec<u8>)> {
        let mut all = Vec::new();
        let mut stack = vec![dir.to_path_buf()];
        while let Some(at) = stack.pop() {
            for entry in std::fs::read_dir(&at).unwrap().flatten() {
                let path = entry.path();
                if path.is_dir() && entry.file_name() == ".git" {
                    continue;
                }
                if path.is_dir() {
                    stack.push(path);
                } else {
                    let name = path.strip_prefix(dir).unwrap().display().to_string();
                    all.push((name, std::fs::read(&path).unwrap()));
                }
            }
        }
        all.sort();
        all
    }

    struct Fixture {
        _dir: tempfile::TempDir,
        repo: std::path::PathBuf,
        coordinator: Worktree,
        base: String,
        scratch: std::path::PathBuf,
    }

    fn fixture() -> Fixture {
        let dir = tempfile::tempdir().unwrap();
        let repo = init_repo(dir.path());
        std::fs::write(repo.join("shared.txt"), "one\ntwo\nthree\n").unwrap();
        git_direct(&repo, ["add", "."], &[]).unwrap();
        let identity: Vec<(&str, &OsStr)> =
            IDENTITY.iter().map(|(k, v)| (*k, OsStr::new(*v))).collect();
        git_direct(&repo, ["commit", "-q", "-m", "shared"], &identity).unwrap();
        let scratch = dir.path().join("scratch");
        std::fs::create_dir_all(&scratch).unwrap();
        let coordinator = Worktree::create(&repo, &dir.path().join("co"), "co", "HEAD").unwrap();
        let base = coordinator.base.clone();
        Fixture {
            _dir: dir,
            repo,
            coordinator,
            base,
            scratch,
        }
    }

    impl Fixture {
        /// A worker from `base` that writes `path`: its change.
        fn worker(&self, id: &str, path: &str, text: &str) -> Change {
            let at = self.repo.parent().unwrap().join(id);
            let worker = Worktree::create(&self.repo, &at, id, &self.base).unwrap();
            let scratch = self.scratch.join(id);
            std::fs::create_dir_all(&scratch).unwrap();
            let to = commit_file(&worker, &scratch, path, text);
            Change {
                from: self.base.clone(),
                to,
                message: format!("combine {id}"),
            }
        }

        fn show(&self, commit: &str, path: &str) -> String {
            git(
                &self.coordinator.path,
                ["show", &format!("{commit}:{path}")],
                &[],
            )
            .unwrap()
        }
    }

    #[test]
    fn combining_an_old_checkpoint_with_attachments_is_refused() {
        let f = fixture();
        let attachments = f.repo.join(".termorcharness-attachments/batch");
        std::fs::create_dir_all(&attachments).unwrap();
        std::fs::write(attachments.join("private"), "private").unwrap();
        git_direct(&f.repo, ["add", "-f", ".termorcharness-attachments"], &[]).unwrap();
        let identity: Vec<(&str, &OsStr)> =
            IDENTITY.iter().map(|(k, v)| (*k, OsStr::new(*v))).collect();
        git_direct(&f.repo, ["commit", "-q", "-m", "old checkpoint"], &identity).unwrap();
        let to = git_direct(&f.repo, ["rev-parse", "HEAD"], &[]).unwrap();
        let change = Change {
            from: f.base.clone(),
            to,
            message: "combine".into(),
        };
        assert!(matches!(
            f.coordinator.combine(&f.base, &[change]),
            Err(CombineError::Attachments)
        ));
    }

    #[test]
    fn combining_a_unicode_attachment_alias_is_refused() {
        let f = fixture();
        let name = ".TERMORCHARNESS-ATTACHMENTſ";
        let attachments = f.repo.join(name).join("batch");
        std::fs::create_dir_all(&attachments).unwrap();
        std::fs::write(attachments.join("private"), "private").unwrap();
        git_direct(&f.repo, ["add", "-f", "--", name], &[]).unwrap();
        let identity: Vec<(&str, &OsStr)> =
            IDENTITY.iter().map(|(k, v)| (*k, OsStr::new(*v))).collect();
        git_direct(&f.repo, ["commit", "-q", "-m", "old alias"], &identity).unwrap();
        let to = git_direct(&f.repo, ["rev-parse", "HEAD"], &[]).unwrap();
        let change = Change {
            from: f.base.clone(),
            to,
            message: "combine".into(),
        };
        assert!(matches!(
            f.coordinator.combine(&f.base, &[change]),
            Err(CombineError::Attachments)
        ));
    }

    #[test]
    fn changes_to_different_files_are_combined_without_touching_any_folder() {
        let f = fixture();
        let a = f.worker("w-a", "a.txt", "a\n");
        let b = f.worker("w-b", "shared.txt", "one\ntwo\nTHREE\n");
        let before: Vec<_> = [
            &f.repo,
            &f.coordinator.path,
            &f.repo.parent().unwrap().join("w-a"),
        ]
        .iter()
        .map(|d| files(d))
        .collect();
        let head = git_direct(&f.repo, ["rev-parse", "HEAD"], &[]).unwrap();
        let refs = git_direct(&f.repo, ["for-each-ref"], &[]).unwrap();
        let Combination::Combined { commit, applied } =
            f.coordinator.combine(&f.base, &[a.clone(), b]).unwrap()
        else {
            panic!("a conflict");
        };
        assert_eq!(applied, [true, true]);
        assert_eq!(f.show(&commit, "a.txt"), "a");
        assert_eq!(f.show(&commit, "shared.txt"), "one\ntwo\nTHREE");
        let after: Vec<_> = [
            &f.repo,
            &f.coordinator.path,
            &f.repo.parent().unwrap().join("w-a"),
        ]
        .iter()
        .map(|d| files(d))
        .collect();
        assert_eq!(before, after, "no file of any folder moved");
        assert_eq!(
            git_direct(&f.repo, ["rev-parse", "HEAD"], &[]).unwrap(),
            head
        );
        assert_eq!(git_direct(&f.repo, ["for-each-ref"], &[]).unwrap(), refs);

        // The same change twice: the second changes nothing, never applied twice.
        let Combination::Combined { applied, .. } =
            f.coordinator.combine(&f.base, &[a.clone(), a]).unwrap()
        else {
            panic!("a conflict");
        };
        assert_eq!(applied, [true, false]);
    }

    #[test]
    fn a_conflict_names_its_change_and_paths_and_an_empty_change_is_nothing() {
        let f = fixture();
        let empty = Change {
            from: f.base.clone(),
            to: f.base.clone(),
            message: "nothing".into(),
        };
        let a = f.worker("w-a", "shared.txt", "ONE\ntwo\nthree\n");
        let b = f.worker("w-b", "shared.txt", "uno\ntwo\nthree\n");
        assert_eq!(
            f.coordinator
                .combine(&f.base, &[empty.clone(), a, b])
                .unwrap(),
            Combination::Conflict {
                index: 2,
                paths: vec!["shared.txt".into()]
            }
        );
        assert_eq!(
            f.coordinator.combine(&f.base, &[empty]).unwrap(),
            Combination::Combined {
                commit: f.base.clone(),
                applied: vec![false]
            }
        );
    }

    #[test]
    fn a_merge_driver_of_the_configuration_never_runs() {
        let f = fixture();
        let ran = f.repo.parent().unwrap().join("ran");
        let command = format!(
            "touch '{}'; cat %A > /dev/null",
            ran.to_string_lossy().replace('\\', "/")
        );
        git_direct(&f.repo, ["config", "merge.own.driver", &command], &[]).unwrap();
        std::fs::write(f.repo.join(".git/info/attributes"), "* merge=own\n").unwrap();
        let a = f.worker("w-a", "shared.txt", "ONE\ntwo\nthree\n");
        let b = f.worker("w-b", "shared.txt", "one\ntwo\nTHREE\n");
        let combined = f.coordinator.combine(&f.base, &[a, b]).unwrap();
        assert!(!ran.exists(), "the driver ran");
        assert_eq!(
            combined,
            Combination::Conflict {
                index: 1,
                paths: vec!["shared.txt".into()]
            },
            "its file is a conflict"
        );
    }

    #[test]
    fn only_object_ids_and_known_commits_are_combined() {
        let f = fixture();
        let bad = |from: &str| Change {
            from: from.into(),
            to: f.base.clone(),
            message: "m".into(),
        };
        for from in ["HEAD", "--output=/tmp/x", &"0".repeat(40)] {
            assert!(matches!(
                f.coordinator.combine(&f.base, &[bad(from)]),
                Err(CombineError::Missing(_))
            ));
        }
        assert_eq!(
            parse_version("git version 2.39.3 (Apple Git-146)"),
            Some((2, 39))
        );
        assert_eq!(parse_version("git version 2.45.1.windows.1"), Some((2, 45)));
        assert_eq!(parse_version("nope"), None);
        // 2.38 and 2.39 merge without `--merge-base`; 2.37 has no `--write-tree`.
        assert!(parse_version("git version 2.39.3").unwrap() >= COMBINE_MIN_GIT);
        assert!(parse_version("git version 2.37.1").unwrap() < COMBINE_MIN_GIT);
        assert_eq!(
            crate::merge_tree::merge_drivers(
                "merge.a.driver\nx\0merge.a.b.driver\ny\0merge.a.name\nz\0"
            )
            .unwrap(),
            ["a", "a.b"]
        );
        assert!(crate::merge_tree::merge_drivers("merge.a=b.driver\nx\0").is_err());
    }
}
