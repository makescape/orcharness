//! Checkpoints, snapshots and diffs of a worktree, and the history of a task.

use crate::command::{bare, command, failed, git};
use crate::entries::fed;
use crate::limits::bounded_stdout;
use crate::submodules::{self, SHALLOW};
use crate::worktree::Worktree;
use crate::GitError;
use serde::Serialize;
use std::ffi::OsStr;
use std::path::Path;

/// Reads the history of a task, closed or not: from `dir`, or from `git_dir`
/// for a task whose repository orcharness keeps. For commits only: it runs no filter,
/// and needs none of the state of a work tree.
pub fn read_history(dir: &Path, git_dir: Option<&Path>, args: &[&str]) -> Result<String, GitError> {
    let bytes = read_history_bytes(dir, git_dir, args)?;
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

/// The same commit-only read, retaining Git's exact NUL-delimited path names.
pub fn read_history_bytes(
    dir: &Path,
    git_dir: Option<&Path>,
    args: &[&str],
) -> Result<Vec<u8>, GitError> {
    let output = history_command(dir, git_dir)
        .args(args)
        .output()
        .map_err(GitError::Spawn)?;
    if !output.status.success() {
        let args: Vec<_> = args.iter().map(std::ffi::OsString::from).collect();
        return Err(failed(&args, &output.stderr));
    }
    Ok(output.stdout)
}

/// Reads only the leading bytes of a Git history command and reports truncation.
pub fn read_history_prefix(
    dir: &Path,
    args: &[&str],
    limit: usize,
) -> Result<(String, bool), GitError> {
    let (bytes, truncated) = bounded_stdout(history_command(dir, None), args, limit)?;
    Ok((String::from_utf8_lossy(&bytes).into_owned(), truncated))
}

fn history_command(dir: &Path, git_dir: Option<&Path>) -> std::process::Command {
    let mut command = bare(dir, None);
    if let Some(git_dir) = git_dir {
        command.arg(format!("--git-dir={}", git_dir.display()));
    }
    // A read runs nothing: the system's `safe.directory` still has its say.
    command
        .args(["-c", "core.quotePath=false"])
        .env_remove("GIT_CONFIG_NOSYSTEM");
    command
}

/// Files a normal snapshot cannot represent. They must not be certified by a
/// strict snapshot, or overwritten by moving the worktree to another tree.
pub(crate) struct Omitted {
    unreadable: Vec<String>,
    repositories: Vec<Vec<u8>>,
}

mod repositories;
/// `git add -A -- .`, leaving out the files orcharness cannot read (a task may ship
/// execute-only binaries, mode 111): git refuses the whole add otherwise. They
/// keep the state of the last snapshot. The paths come from git's own errors,
/// so a file that becomes readable again is added at the next snapshot.
///
/// The submodules of the index are recorded apart ([`submodules::record`]): `git add` starts
/// a git in each, which follows the settings a task may have written there.
pub(crate) fn add_all(dir: &Path, envs: &[(&str, &OsStr)]) -> Result<Omitted, GitError> {
    let on_index = || {
        let mut command = command(dir)?;
        command.envs(envs.iter().copied());
        Ok::<_, GitError>(command)
    };
    let mut skipped: Vec<String> = Vec::new();
    loop {
        // Again after a failure: with `add.ignoreErrors`, git keeps what it added before it.
        let entries = fed(on_index()?, &["ls-files", "--stage", "-z"], b"")?;
        // An exclusion from `git add` cannot remove entries already present in the
        // private index. Refuse that legacy base rather than copying its blobs into
        // another checkpoint or silently deleting the user's tracked files.
        let attachment = |entry: &[u8]| {
            let tab = entry.iter().position(|byte| *byte == b'\t');
            tab.is_some_and(|tab| {
                crate::is_attachment_path(&String::from_utf8_lossy(&entry[tab + 1..]))
            })
        };
        if entries.split(|byte| *byte == 0).any(attachment) {
            return Err(GitError::TrackedAttachments);
        }
        repositories::check_index(dir, &entries)?;
        let mut recorded = submodules::record(dir, envs, &entries)?;
        // Without --directory, an untracked folder reported as one path
        // ending in '/' is a repository boundary. Never ask git add to turn
        // it into a gitlink or to resolve the HEAD of an unborn repository.
        let others = fed(
            on_index()?,
            &["ls-files", "-z", "--others", "--exclude-standard"],
            b"",
        )?;
        let repositories = repositories::separate(dir, envs, &others, &mut recorded)?;
        let mut specs = b".\0".to_vec();
        for name in crate::ATTACHMENT_NAMES {
            specs.extend(format!(":(top,exclude,icase){name}\0").into_bytes());
        }
        for path in skipped
            .iter()
            .map(String::as_bytes)
            .chain(recorded.iter().map(Vec::as_slice))
            .chain(repositories.iter().map(Vec::as_slice))
        {
            specs.extend([b":(exclude,literal)", path, b"\0"].concat());
        }
        let add = ["add", "-A", "--pathspec-from-file=-", "--pathspec-file-nul"];
        match fed(on_index()?, &add, &specs) {
            Ok(_) => {
                return Ok(Omitted {
                    unreadable: skipped,
                    repositories,
                })
            }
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

/// The commit and file summary captured for one checkpoint.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Checkpoint {
    /// Full object ID of the checkpoint commit.
    pub commit: String,
    /// Full object ID of the previous commit in the task's checkpoint chain.
    pub parent: String,
    /// Whether the attempted checkpoint reused the preceding commit's tree.
    pub unchanged: bool,
    /// `git diff --name-status` between the task base and this checkpoint.
    pub changes: Vec<FileChange>,
    /// Its blobs are the bytes of the files, as they were ([`Worktree::keeps_bytes`]).
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub exact: bool,
}

/// One changed path from Git's name-status output.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct FileChange {
    /// Git's change status, such as `A`, `M` or `D`.
    pub status: String,
    /// Changed path relative to the repository root.
    pub path: String,
}

pub(crate) const IDENTITY: [(&str, &str); 4] = [
    ("GIT_AUTHOR_NAME", "orcharness"),
    ("GIT_AUTHOR_EMAIL", "orcharness@localhost"),
    ("GIT_COMMITTER_NAME", "orcharness"),
    ("GIT_COMMITTER_EMAIL", "orcharness@localhost"),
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
        let exact = self.keeps_bytes();
        let frozen = self.freeze(message, &scratch.join("checkpoint.index"))?;
        let changes = self.diff(&self.base, &frozen.tree)?;
        if frozen.unchanged {
            return Ok(Checkpoint {
                commit: frozen.commit,
                parent: frozen.parent,
                unchanged: true,
                changes,
                exact,
            });
        }
        // Old value guards against a concurrent writer; an empty old value means "must not exist".
        let expected = frozen.previous.unwrap_or_default();
        git(
            &self.path,
            [
                "update-ref",
                "-m",
                "orcharness checkpoint",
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
            exact,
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
        let previous = self.last_checkpoint();
        let parent = previous.clone().unwrap_or_else(|| self.base.clone());
        let env = [("GIT_INDEX_FILE", index.as_os_str())];
        let result = (|| {
            // Start from the latest tracked tree: a tracked file may also match
            // an ignore rule, and stays tracked.
            git(&self.path, ["read-tree", &parent], &env)?;
            add_all(&self.path, &env)?;
            git(&self.path, ["write-tree"], &env)
        })();
        let _ = std::fs::remove_file(index);
        let tree = result?;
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

    fn last_checkpoint(&self) -> Option<String> {
        git(
            &self.path,
            ["rev-parse", "--verify", "--quiet", &self.checkpoint_ref],
            &[],
        )
        .ok()
    }

    /// Tree of the worktree as it is now (tracked + untracked, minus ignored).
    /// `index` is kept between calls: git then rehashes only the files whose
    /// stat changed. It must live out of the kernel's reach.
    pub fn snapshot(&self, index: &Path) -> Result<String, GitError> {
        let env = [("GIT_INDEX_FILE", index.as_os_str())];
        if !index.exists() {
            let base = self.last_checkpoint().unwrap_or_else(|| self.base.clone());
            git(&self.path, ["read-tree", &base], &env)?;
        }
        add_all(&self.path, &env)?;
        git(&self.path, ["write-tree"], &env)
    }

    /// A verification tree must not reuse stale index entries for unreadable files.
    pub fn snapshot_strict(&self, index: &Path) -> Result<String, GitError> {
        let env = [("GIT_INDEX_FILE", index.as_os_str())];
        if !index.exists() {
            let base = self.last_checkpoint().unwrap_or_else(|| self.base.clone());
            git(&self.path, ["read-tree", &base], &env)?;
        }
        let skipped = add_all(&self.path, &env)?;
        if !skipped.repositories.is_empty() {
            return Err(GitError::Failed {
                command: "snapshot --strict".into(),
                stderr: "cannot check the tree: untracked nested repository".into(),
            });
        }
        if !skipped.unreadable.is_empty() {
            return Err(GitError::Failed {
                command: "snapshot --strict".into(),
                stderr: format!(
                    "cannot check the tree: {} unreadable file(s)",
                    skipped.unreadable.len()
                ),
            });
        }
        // A Git tree records a submodule commit, not uncommitted files inside
        // it. Likewise, a file changed while the index was being written would
        // make the captured tree differ from the worktree used by checks.
        let changed = git(
            &self.path,
            [
                "diff",
                "--name-only",
                "--no-ext-diff",
                "--no-textconv",
                SHALLOW,
                "--",
            ],
            &env,
        )?;
        let mut captured = command(&self.path)?;
        captured.envs(env);
        if !changed.is_empty() || !submodules::changed(&self.path, captured, &[])?.is_empty() {
            return Err(GitError::Failed {
                command: "snapshot --strict".into(),
                stderr: "the folder changed during the capture or holds a modified submodule"
                    .into(),
            });
        }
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
    fn a_new_nested_repository_is_not_staged_by_the_parent() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("project");
        let name = "lib b/dépôt [un]";
        let inner = root.join(name);
        std::fs::create_dir_all(&inner).unwrap();
        git(&inner, ["init", "-q", "-b", "main"], &[]).unwrap();
        std::fs::write(inner.join("private"), "not captured").unwrap();
        std::fs::write(root.join("lib b/dépôt u"), "sibling").unwrap();
        let parent = Worktree::in_place(&root, &dir.path().join("history"), "parent").unwrap();
        let index = dir.path().join("capture.index");
        let first = parent.snapshot(&index).unwrap();
        let list =
            |tree: &str| git(&root, ["ls-tree", "-r", "--name-only", "-z", tree], &[]).unwrap();
        assert_eq!(list(&first), "lib b/dépôt u\0");
        std::fs::write(root.join("ordinary.txt"), "added").unwrap();
        std::fs::write(inner.join("private"), "changed").unwrap();
        let next = parent.snapshot(&index).unwrap();
        assert_eq!(list(&next), "lib b/dépôt u\0ordinary.txt\0");
        assert_eq!(parent.diff(&first, &next).unwrap()[0].path, "ordinary.txt");
        assert!(parent.snapshot_strict(&index).is_err());
        assert_eq!(std::fs::read(inner.join("private")).unwrap(), b"changed");
    }

    #[test]
    fn a_new_nested_repository_with_an_already_tracked_file_stays_opaque() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("project");
        let nested = root.join("library");
        std::fs::create_dir_all(&nested).unwrap();
        std::fs::write(nested.join("before"), "tracked by parent").unwrap();
        let parent = Worktree::in_place(&root, &dir.path().join("history"), "parent").unwrap();
        crate::command::git_direct(&nested, ["init", "-q", "-b", "main"], &[]).unwrap();
        assert!(nested.join(".git").is_dir());
        std::fs::write(nested.join("before"), "now private").unwrap();
        std::fs::write(nested.join("new"), "also private").unwrap();
        let snapshot = parent.snapshot(&dir.path().join("capture.index"));
        assert!(snapshot
            .unwrap_err()
            .to_string()
            .contains("nested repository"));
        assert_eq!(
            std::fs::read(nested.join("before")).unwrap(),
            b"now private"
        );
    }

    #[test]
    fn a_new_nested_repository_without_a_commit_in_a_git_worktree_stays_out() {
        let dir = tempfile::tempdir().unwrap();
        let repo = init_repo(dir.path());
        let root = dir.path().join("wt");
        let parent = Worktree::create(&repo, &root, "parent", "HEAD").unwrap();
        let inner = root.join("lib b/dépôt [un]");
        std::fs::create_dir_all(&inner).unwrap();
        crate::command::git_direct(&inner, ["init", "-q", "-b", "main"], &[]).unwrap();
        std::fs::write(inner.join("private"), "not captured").unwrap();
        std::fs::write(root.join("ordinary.txt"), "added").unwrap();
        let next = parent.checkpoint("one", dir.path()).unwrap();
        assert_eq!(next.changes.len(), 1);
        assert_eq!(next.changes[0].path, "ordinary.txt");
        assert!(parent
            .snapshot_strict(&dir.path().join("verify.index"))
            .is_err());
        assert_eq!(
            std::fs::read(inner.join("private")).unwrap(),
            b"not captured"
        );
    }

    #[test]
    fn a_private_history_does_not_turn_an_untracked_repository_into_a_submodule() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("project");
        let inner = init_repo(&root.join("library"));
        let parent = Worktree::in_place(&root, &dir.path().join("history"), "parent").unwrap();
        let tree = parent.snapshot(&dir.path().join("capture.index")).unwrap();
        assert_eq!(
            git(&root, ["ls-tree", "-r", "--name-only", "-z", &tree], &[]).unwrap(),
            ""
        );
        assert!(inner.join("README.md").is_file());
    }

    #[test]
    fn a_restore_keeps_a_new_nested_repository_and_refuses_to_replace_it() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("project");
        let nested = root.join("library");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("ordinary"), "one").unwrap();
        std::fs::write(&nested, "a file before the repository").unwrap();
        let parent = Worktree::in_place(&root, &dir.path().join("history"), "parent").unwrap();
        let scratch = dir.path().join("scratch");
        std::fs::create_dir(&scratch).unwrap();
        std::fs::remove_file(&nested).unwrap();
        let first = parent.checkpoint("one", &scratch).unwrap();
        std::fs::create_dir(&nested).unwrap();
        // Bypass the registered private history of the parent for fixture setup.
        crate::command::git_direct(&nested, ["init", "-q", "-b", "main"], &[]).unwrap();
        assert!(nested.join(".git").is_dir());
        std::fs::write(nested.join("private"), "not captured").unwrap();
        std::fs::write(root.join("ordinary"), "two").unwrap();
        let backup = parent.checkpoint("two", &scratch).unwrap();
        let restored = parent
            .restore(&first.commit, &backup.commit, "restore", &scratch)
            .unwrap();
        assert_eq!(std::fs::read(root.join("ordinary")).unwrap(), b"one");
        assert_eq!(
            std::fs::read(nested.join("private")).unwrap(),
            b"not captured"
        );
        let blocked = parent
            .restore(&parent.base, &restored.commit, "unsafe", &scratch)
            .unwrap_err();
        assert!(blocked.to_string().contains("nested repository"));
        assert!(nested.join(".git").is_dir());
        assert_eq!(
            std::fs::read(nested.join("private")).unwrap(),
            b"not captured"
        );
    }

    #[cfg(unix)]
    #[test]
    fn strict_snapshot_refuses_an_unreadable_changed_file() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let repo = init_repo(dir.path());
        let worktree = Worktree::create(&repo, &dir.path().join("wt"), "strict", "HEAD").unwrap();
        let file = worktree.path.join("README.md");
        let index = dir.path().join("verify.index");
        worktree.snapshot_strict(&index).unwrap();
        std::fs::write(&file, "changed\n").unwrap();
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o000)).unwrap();
        // Privileged test runners can read mode-000 files and cannot exercise this case.
        if std::fs::read(&file).is_err() {
            let error = worktree.snapshot_strict(&index).unwrap_err();
            assert!(error.to_string().contains("unreadable"), "{error}");
        }
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o644)).unwrap();
        assert!(worktree.snapshot_strict(&index).is_ok());
    }

    #[test]
    fn strict_snapshot_refuses_dirty_submodule_content() {
        let dir = tempfile::tempdir().unwrap();
        let nested = tempfile::tempdir().unwrap();
        let repo = init_repo(dir.path());
        let subrepo = init_repo(nested.path());
        let run = |path: &Path, args: &[&str]| {
            let output = std::process::Command::new("git")
                .arg("-C")
                .arg(path)
                .args([
                    "-c",
                    "protocol.file.allow=always",
                    "-c",
                    "user.name=Test",
                    "-c",
                    "user.email=test@example.invalid",
                    // As orcharness's own git reads it, without the system configuration:
                    // Git for Windows sets it there, and the checkout would differ.
                    "-c",
                    "core.autocrlf=false",
                ])
                .args(args)
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
        };
        run(
            &repo,
            &["submodule", "add", subrepo.to_str().unwrap(), "nested"],
        );
        run(&repo, &["commit", "-qm", "add submodule"]);
        let worktree =
            Worktree::create(&repo, &dir.path().join("wt"), "submodule", "HEAD").unwrap();
        run(&worktree.path, &["submodule", "update", "--init"]);
        let index = dir.path().join("verify.index");
        worktree.snapshot_strict(&index).unwrap();
        std::fs::write(worktree.path.join("nested/README.md"), "dirty\n").unwrap();
        assert!(worktree
            .snapshot_strict(&index)
            .unwrap_err()
            .to_string()
            .contains("submodule"));
    }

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
    fn checkpoints_exclude_attachments_without_an_ignore_file() {
        let dir = tempfile::tempdir().unwrap();
        let repo = init_repo(dir.path());
        let worktree =
            Worktree::create(&repo, &dir.path().join("wt"), "attachments", "HEAD").unwrap();
        let scratch = dir.path().join("scratch");
        std::fs::create_dir_all(&scratch).unwrap();
        let attachments = worktree.path.join(".orcharness-attachments/batch");
        std::fs::create_dir_all(&attachments).unwrap();
        std::fs::write(attachments.join("private.txt"), "private").unwrap();
        std::fs::write(
            worktree.path.join(".orcharness-attachments/.gitignore"),
            "!**\n",
        )
        .unwrap();
        std::fs::write(worktree.path.join("visible.txt"), "visible").unwrap();

        let checkpoint = worktree.checkpoint("attachments", &scratch).unwrap();
        assert!(checkpoint.changes.iter().any(|c| c.path == "visible.txt"));
        assert!(!checkpoint
            .changes
            .iter()
            .any(|c| c.path.starts_with(".orcharness-attachments")));
        let tree = git(
            &repo,
            ["ls-tree", "-r", "--name-only", &checkpoint.commit],
            &[],
        )
        .unwrap();
        assert!(!tree.contains(".orcharness-attachments"));
        assert!(attachments.join("private.txt").exists());
        std::fs::remove_file(worktree.path.join(".orcharness-attachments/.gitignore")).unwrap();
        std::fs::write(attachments.join("private.txt"), "still private").unwrap();
        std::fs::write(worktree.path.join("visible.txt"), "updated").unwrap();
        let second = worktree
            .checkpoint("attachments without ignore", &scratch)
            .unwrap();
        let tree = git(&repo, ["ls-tree", "-r", "--name-only", &second.commit], &[]).unwrap();
        assert!(!tree.contains(".orcharness-attachments"));
        crate::apply_changes(&repo, &worktree.base, &second.commit).unwrap();
        assert_eq!(
            std::fs::read_to_string(repo.join("visible.txt")).unwrap(),
            "updated"
        );
        assert!(!repo.join(".orcharness-attachments").exists());
    }

    #[test]
    fn checkpoints_exclude_unicode_case_aliases_even_without_gitignore() {
        let dir = tempfile::tempdir().unwrap();
        let repo = init_repo(dir.path());
        let worktree = Worktree::create(&repo, &dir.path().join("wt"), "aliases", "HEAD").unwrap();
        let scratch = dir.path().join("scratch");
        std::fs::create_dir_all(&scratch).unwrap();
        // Create a Unicode spelling first: on case-insensitive APFS every
        // spelling then resolves to that actual directory entry.
        for (index, name) in crate::ATTACHMENT_NAMES.iter().enumerate().rev() {
            let folder = worktree.path.join(name);
            std::fs::create_dir_all(&folder).unwrap();
            std::fs::write(folder.join(format!("private-{index}")), "private").unwrap();
        }
        std::fs::write(worktree.path.join("visible.txt"), "visible").unwrap();
        let checkpoint = worktree.checkpoint("exclude aliases", &scratch).unwrap();
        assert_eq!(
            checkpoint
                .changes
                .iter()
                .map(|entry| entry.path.as_str())
                .collect::<Vec<_>>(),
            vec!["visible.txt"]
        );
        let entries = git(
            &repo,
            ["ls-tree", "-r", "-z", "--name-only", &checkpoint.commit],
            &[],
        )
        .unwrap();
        assert!(!entries.split('\0').any(crate::is_attachment_path));
        assert!(worktree
            .path
            .join(".orcharness-attachmentſ/private-1")
            .exists());
    }

    #[test]
    fn tracked_attachments_in_a_legacy_base_refuse_a_new_checkpoint() {
        let dir = tempfile::tempdir().unwrap();
        let repo = init_repo(dir.path());
        std::fs::create_dir(repo.join(".orcharness-attachments")).unwrap();
        std::fs::write(repo.join(".orcharness-attachments/private.txt"), "private").unwrap();
        git(
            &repo,
            ["add", "-f", ".orcharness-attachments/private.txt"],
            &[],
        )
        .unwrap();
        let identity: Vec<(&str, &OsStr)> =
            IDENTITY.iter().map(|(k, v)| (*k, OsStr::new(*v))).collect();
        git(&repo, ["commit", "-qm", "legacy"], &identity).unwrap();
        let worktree = Worktree::create(&repo, &dir.path().join("wt"), "legacy", "HEAD").unwrap();
        let scratch = dir.path().join("scratch");
        std::fs::create_dir(&scratch).unwrap();
        assert!(matches!(
            worktree.checkpoint("refused", &scratch),
            Err(GitError::TrackedAttachments)
        ));
        assert_eq!(
            std::fs::read_to_string(worktree.path.join(".orcharness-attachments/private.txt"))
                .unwrap(),
            "private"
        );
    }

    #[test]
    fn a_unicode_attachment_alias_in_a_legacy_base_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let repo = init_repo(dir.path());
        let name = ".ORCHARNESS-ATTACHMENTſ";
        std::fs::create_dir(repo.join(name)).unwrap();
        std::fs::write(repo.join(name).join("private"), "private").unwrap();
        git(&repo, ["add", "-f", "--", name], &[]).unwrap();
        let identity: Vec<(&str, &OsStr)> =
            IDENTITY.iter().map(|(k, v)| (*k, OsStr::new(*v))).collect();
        git(&repo, ["commit", "-qm", "legacy alias"], &identity).unwrap();
        let worktree =
            Worktree::create(&repo, &dir.path().join("wt"), "legacy-alias", "HEAD").unwrap();
        let scratch = dir.path().join("scratch");
        std::fs::create_dir(&scratch).unwrap();
        assert!(matches!(
            worktree.checkpoint("refused", &scratch),
            Err(GitError::TrackedAttachments)
        ));
        assert_eq!(
            std::fs::read_to_string(worktree.path.join(name).join("private")).unwrap(),
            "private"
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
