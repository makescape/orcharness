//! Checkpoints, snapshots and diffs of a worktree, and the history of a task.

use crate::command::{bare, failed, git};
use crate::worktree::Worktree;
use crate::GitError;
use serde::Serialize;
use std::ffi::OsStr;
use std::path::Path;

/// Reads the history of a task, closed or not: from `dir`, or from `git_dir`
/// for a task whose repository termorcharness keeps. For commits only: it runs no filter,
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

/// `git add -A -- .`, leaving out the files termorcharness cannot read (a task may ship
/// execute-only binaries, mode 111): git refuses the whole add otherwise. They
/// keep the state of the last snapshot. The paths come from git's own errors,
/// so a file that becomes readable again is added at the next snapshot.
pub(crate) fn add_all(dir: &Path, envs: &[(&str, &OsStr)]) -> Result<Vec<String>, GitError> {
    // An exclusion from `git add` cannot remove entries already present in the
    // private index. Refuse that legacy base rather than copying its blobs into
    // another checkpoint or silently deleting the user's tracked files.
    let mut tracked = vec!["ls-files".to_owned(), "-z".into(), "--".into()];
    tracked.extend(
        crate::ATTACHMENT_NAMES
            .iter()
            .map(|name| format!(":(top,icase){name}")),
    );
    if !git(dir, &tracked, envs)?.is_empty() {
        return Err(GitError::TrackedAttachments);
    }
    let mut skipped: Vec<String> = Vec::new();
    loop {
        let mut args: Vec<String> = vec!["add".into(), "-A".into(), "--".into(), ".".into()];
        args.extend(
            crate::ATTACHMENT_NAMES
                .iter()
                .map(|name| format!(":(top,exclude,icase){name}")),
        );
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
    ("GIT_AUTHOR_NAME", "termorcharness"),
    ("GIT_AUTHOR_EMAIL", "termorcharness@localhost"),
    ("GIT_COMMITTER_NAME", "termorcharness"),
    ("GIT_COMMITTER_EMAIL", "termorcharness@localhost"),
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
        let frozen = self.freeze(message, &scratch.join("checkpoint.index"), false)?;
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
                "termorcharness checkpoint",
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
        Ok(self
            .freeze(message, &scratch.join("freeze.index"), false)?
            .commit)
    }

    /// Freeze only a fully readable, stable tree. Unlike a regular checkpoint,
    /// unreadable files and dirty submodules must never retain stale entries.
    pub fn freeze_strict_now(&self, message: &str, scratch: &Path) -> Result<String, GitError> {
        Ok(self
            .freeze(message, &scratch.join("freeze-strict.index"), true)?
            .commit)
    }

    /// The current checkpoint ref, for recording the expected value in an
    /// assembly intent. An absent ref is represented by an empty string.
    pub fn assembly_checkpoint_ref(&self) -> String {
        self.last_checkpoint().unwrap_or_default()
    }

    /// Publish a verified assembly tree as the task checkpoint, using CAS.
    /// Images and expected ref must already be durable in an intent. A retry
    /// after the ref moved to this exact candidate is harmless.
    pub fn checkpoint_assembly(
        &self,
        before: &str,
        candidate: &str,
        expected_ref: &str,
    ) -> Result<Checkpoint, crate::ApplyError> {
        if self.assembly_delta_state(before, candidate)? != crate::AssemblyDeltaState::After {
            return Err(crate::ApplyError::Conflict(
                "le dossier ne correspond pas à la postimage d’assemblage".into(),
            ));
        }
        let current = self.assembly_checkpoint_ref();
        if current != candidate {
            if current != expected_ref {
                return Err(crate::ApplyError::Conflict(
                    "le checkpoint a changé pendant l’assemblage".into(),
                ));
            }
            git(
                &self.path,
                [
                    "update-ref",
                    "-m",
                    "termorcharness assembly",
                    &self.checkpoint_ref,
                    candidate,
                    expected_ref,
                ],
                &[],
            )?;
        }
        let lineage = git(
            &self.path,
            ["rev-list", "--parents", "-n", "1", candidate],
            &[],
        )?;
        let parent = lineage
            .split_whitespace()
            .nth(1)
            .unwrap_or(candidate)
            .to_owned();
        Ok(Checkpoint {
            commit: candidate.to_owned(),
            parent,
            unchanged: current == candidate,
            changes: self.diff(&self.base, candidate)?,
        })
    }

    /// Keep an exact plan input reachable independently of a worker's moving checkpoint ref.
    pub fn pin_plan_commit(&self, coordinator: &str, commit: &str) -> Result<(), GitError> {
        crate::validate_task_id(coordinator)?;
        if !matches!(commit.len(), 40 | 64)
            || !commit.bytes().all(|byte| byte.is_ascii_hexdigit())
            || self.commit_of(commit)? != commit
        {
            return Err(GitError::Failed {
                command: "pin plan commit".into(),
                stderr: "commit de plan invalide".into(),
            });
        }
        let reference = format!("refs/termorcharness/plans/{coordinator}/{commit}");
        git(
            &self.path,
            [
                "update-ref",
                "--no-deref",
                "-m",
                "termorcharness plan",
                &reference,
                commit,
            ],
            &[],
        )?;
        Ok(())
    }

    /// The tree of the worktree, and a commit of it on the last checkpoint unless it
    /// is that checkpoint's tree.
    fn freeze(&self, message: &str, index: &Path, strict: bool) -> Result<Frozen, GitError> {
        let _ = std::fs::remove_file(index);
        let previous = self.last_checkpoint();
        let parent = previous.clone().unwrap_or_else(|| self.base.clone());
        let env = [("GIT_INDEX_FILE", index.as_os_str())];
        let result = (|| {
            // Start from the latest tracked tree: files introduced by an
            // assembly may also match an ignore rule, but remain tracked.
            git(&self.path, ["read-tree", &parent], &env)?;
            if strict {
                self.snapshot_strict(index)
            } else {
                add_all(&self.path, &env)?;
                git(&self.path, ["write-tree"], &env)
            }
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
        if !skipped.is_empty() {
            return Err(GitError::Failed {
                command: "snapshot --strict".into(),
                stderr: format!(
                    "impossible de vérifier l’arbre : {} fichier(s) illisible(s)",
                    skipped.len()
                ),
            });
        }
        // A Git tree records a submodule commit, not uncommitted files inside
        // it. Likewise, a file changed while the index was being written would
        // make the captured tree differ from the worktree used by checks.
        if !git(
            &self.path,
            [
                "diff",
                "--name-only",
                "--no-ext-diff",
                "--no-textconv",
                "--ignore-submodules=none",
                "--",
            ],
            &env,
        )?
        .is_empty()
        {
            return Err(GitError::Failed {
                command: "snapshot --strict".into(),
                stderr: "le dossier a changé pendant la capture ou contient un sous-module modifié"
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
            assert!(error.to_string().contains("illisible"), "{error}");
            let error = worktree
                .freeze_strict_now("before assembly", dir.path())
                .unwrap_err();
            assert!(error.to_string().contains("illisible"), "{error}");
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
                    // As termorcharness's own git reads it, without the system configuration:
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
            .contains("sous-module"));
        assert!(worktree
            .freeze_strict_now("before assembly", dir.path())
            .unwrap_err()
            .to_string()
            .contains("sous-module"));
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
        let attachments = worktree.path.join(".termorcharness-attachments/batch");
        std::fs::create_dir_all(&attachments).unwrap();
        std::fs::write(attachments.join("private.txt"), "private").unwrap();
        std::fs::write(
            worktree.path.join(".termorcharness-attachments/.gitignore"),
            "!**\n",
        )
        .unwrap();
        std::fs::write(worktree.path.join("visible.txt"), "visible").unwrap();

        let checkpoint = worktree.checkpoint("attachments", &scratch).unwrap();
        assert!(checkpoint.changes.iter().any(|c| c.path == "visible.txt"));
        assert!(!checkpoint
            .changes
            .iter()
            .any(|c| c.path.starts_with(".termorcharness-attachments")));
        let tree = git(
            &repo,
            ["ls-tree", "-r", "--name-only", &checkpoint.commit],
            &[],
        )
        .unwrap();
        assert!(!tree.contains(".termorcharness-attachments"));
        assert!(attachments.join("private.txt").exists());
        std::fs::remove_file(worktree.path.join(".termorcharness-attachments/.gitignore")).unwrap();
        std::fs::write(attachments.join("private.txt"), "still private").unwrap();
        std::fs::write(worktree.path.join("visible.txt"), "updated").unwrap();
        let second = worktree
            .checkpoint("attachments without ignore", &scratch)
            .unwrap();
        let tree = git(&repo, ["ls-tree", "-r", "--name-only", &second.commit], &[]).unwrap();
        assert!(!tree.contains(".termorcharness-attachments"));
        crate::apply_changes(&repo, &worktree.base, &second.commit).unwrap();
        assert_eq!(
            std::fs::read_to_string(repo.join("visible.txt")).unwrap(),
            "updated"
        );
        assert!(!repo.join(".termorcharness-attachments").exists());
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
            .join(".termorcharness-attachmentſ/private-1")
            .exists());
    }

    #[test]
    fn tracked_attachments_in_a_legacy_base_refuse_a_new_checkpoint() {
        let dir = tempfile::tempdir().unwrap();
        let repo = init_repo(dir.path());
        std::fs::create_dir(repo.join(".termorcharness-attachments")).unwrap();
        std::fs::write(
            repo.join(".termorcharness-attachments/private.txt"),
            "private",
        )
        .unwrap();
        git(
            &repo,
            ["add", "-f", ".termorcharness-attachments/private.txt"],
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
            std::fs::read_to_string(
                worktree
                    .path
                    .join(".termorcharness-attachments/private.txt")
            )
            .unwrap(),
            "private"
        );
    }

    #[test]
    fn a_unicode_attachment_alias_in_a_legacy_base_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let repo = init_repo(dir.path());
        let name = ".TERMORCHARNESS-ATTACHMENTſ";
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
