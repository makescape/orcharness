//! Replaying the work of a task on the project's current commit: a three-way
//! merge computed in the object store (`merge-tree --write-tree`), never in a
//! working copy, then laid out in the task's own folder. The project's working
//! copy, index, HEAD and branches are never written.

use crate::checkpoint::{add_all, FileChange, IDENTITY};
use crate::command::{command_direct, failed, git, git_checkout, git_direct};
use crate::merge_tree::{
    self, base_by, parse_version, write_tree, LIST_DRIVERS, MERGE_TREE_MIN_GIT,
};
use crate::worktree::Worktree;
use crate::GitError;
use std::ffi::OsStr;
use std::path::Path;

/// `merge-tree --write-tree` came with git 2.38 (`--merge-base` with 2.40: older
/// ones get the same merge another way, `merge_tree`).
pub const MERGE_TREE_MIN: (u32, u32) = MERGE_TREE_MIN_GIT;

/// The result of a three-way merge: its tree, with conflict markers in the
/// conflicting text files, and the paths in conflict (empty when clean).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Merged {
    pub tree: String,
    pub conflicts: Vec<String>,
}

/// What laying a tree out in the folder of a task did.
#[derive(Debug, Clone)]
pub struct LaidOut {
    /// The checkpoint ref now: the laid out tree on top of the backup.
    pub commit: String,
    /// Files written or removed (backup → tree).
    pub files: Vec<FileChange>,
}

fn refused(reason: String) -> GitError {
    GitError::Failed {
        command: "rebase".into(),
        stderr: reason,
    }
}

/// Refused with what to do when the machine's git cannot merge without a
/// working copy from an explicit merge base: an older one would compute
/// another merge, or none.
pub fn check_merge_tree(repo: &Path) -> Result<(), GitError> {
    // Through termorcharness's git: same environment, and no console window on Windows.
    let output = command_direct(repo)?
        .arg("--version")
        .output()
        .map_err(GitError::Spawn)?;
    let text = String::from_utf8_lossy(&output.stdout);
    let (major, minor) = MERGE_TREE_MIN;
    match parse_version(&text) {
        Some(found) if found >= MERGE_TREE_MIN => Ok(()),
        Some((a, b)) => Err(refused(format!(
            "git {a}.{b} ne sait pas rejouer les changements sans copie de travail : installe git \
             {major}.{minor} ou plus récent"
        ))),
        None => Err(refused(format!(
            "version de git illisible ({}) : git {major}.{minor} ou plus récent est nécessaire",
            text.trim()
        ))),
    }
}

/// Merge drivers of the repository's configuration: a driver is a command,
/// which would run outside the sandbox on content the task chose. Each is
/// replaced by `false`, which git reads as a conflict on that file.
fn driver_overrides(repo: &Path) -> Result<Vec<String>, GitError> {
    merge_tree::driver_overrides(git_direct(repo, LIST_DRIVERS, &[]), |name| {
        refused(format!("pilote de fusion au nom inattendu : {name}"))
    })
}

/// The three-way merge of `ours` and `theirs` from `base`, all commits of
/// `repo`, written to its object store only. Exit 1 of git is a merge with
/// conflicts, anything else an error.
pub fn merge_trees(repo: &Path, base: &str, ours: &str, theirs: &str) -> Result<Merged, GitError> {
    let make = || command_direct(repo);
    let by = base_by(&make)?.map_err(|printed| {
        let (major, minor) = MERGE_TREE_MIN;
        refused(format!(
            "{printed} : git {major}.{minor} ou plus récent est nécessaire pour rejouer les changements"
        ))
    })?;
    let overrides = driver_overrides(repo)?;
    let written = write_tree(&make, by, &overrides, base, ours, theirs)?;
    let tree = written.tree;
    if tree.len() < 40 || !tree.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(failed(&written.args, b"merge-tree: no tree in its answer"));
    }
    if !written.clean && written.paths.is_empty() {
        return Err(failed(
            &written.args,
            b"merge-tree: conflicts without a path",
        ));
    }
    Ok(Merged {
        tree,
        conflicts: written.paths,
    })
}

/// The commit the project's HEAD names.
pub fn project_head(repo: &Path) -> Result<String, GitError> {
    git_direct(
        repo,
        ["rev-parse", "--verify", "--end-of-options", "HEAD^{commit}"],
        &[],
    )
}

/// Files of the project's working copy that differ from its HEAD, untracked
/// ones included, read with the line endings of the user's git.
/// `GIT_OPTIONAL_LOCKS=0`: git does not refresh its index.
pub fn dirty_files(repo: &Path) -> Result<Vec<String>, GitError> {
    let listed = git_checkout(
        repo,
        [
            "status",
            "--porcelain",
            "-z",
            "--untracked-files=all",
            "--no-renames",
        ],
        &[],
    )?;
    Ok(listed
        .split('\0')
        .filter_map(|entry| entry.get(3..))
        .filter(|path| !path.is_empty())
        .map(str::to_owned)
        .collect())
}

/// Paths among `paths` whose file in `commit` still holds one of `markers` at
/// the start of a line. Git reads the commit's blobs: no filter runs.
pub fn files_with_markers(
    repo: &Path,
    commit: &str,
    markers: &[String],
    paths: &[String],
) -> Result<Vec<String>, GitError> {
    if markers.is_empty() || paths.is_empty() {
        return Ok(Vec::new());
    }
    // `git grep` did not support `--end-of-options` in older supported Git
    // releases. Only a full object ID may occupy the revision argument.
    if !matches!(commit.len(), 40 | 64) || !commit.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err(refused(
            "le checkpoint doit être un identifiant Git complet".into(),
        ));
    }
    let mut args: Vec<String> = vec!["grep".into(), "-l".into(), "-F".into()];
    for marker in markers {
        args.extend(["-e".into(), marker.clone()]);
    }
    args.extend([commit.into(), "--".into()]);
    args.extend(paths.iter().map(|path| format!(":(literal){path}")));
    let listed = match git_direct(repo, &args, &[]) {
        Ok(listed) => listed,
        Err(GitError::Failed { stderr, .. }) if stderr.is_empty() => return Ok(Vec::new()),
        Err(error) => return Err(error),
    };
    let prefix = format!("{commit}:");
    Ok(listed
        .lines()
        .map(|line| line.strip_prefix(&prefix).unwrap_or(line).to_owned())
        .collect())
}

impl Worktree {
    /// Writes `tree` in the folder of the task, after `backup`, the checkpoint
    /// just taken of the folder as it is (the checkpoint ref must point at it,
    /// or be absent with `backup` the base). Files of `tree` are written, files
    /// `backup` has and `tree` has not are removed, ignored files stay. The
    /// checkpoint ref then moves to a commit of `tree` whose parents are
    /// `backup` and `onto`, the project's commit the task now starts from:
    /// every earlier checkpoint stays in its history, so restoring `backup`
    /// undoes this, and a fork from it sees `onto` as an ancestor.
    ///
    /// Refused with nothing changed when the folder no longer matches `backup`.
    /// Git writes the files one by one: a failure while it does leaves the
    /// folder partly written, and `backup` brings it back.
    pub fn lay_out(
        &self,
        tree: &str,
        backup: &str,
        onto: &str,
        message: &str,
        scratch: &Path,
    ) -> Result<LaidOut, GitError> {
        let backup = self.commit_of(backup)?;
        let onto = self.commit_of(onto)?;
        let head = self.commit_of(&self.checkpoint_ref).ok();
        if head.as_deref().unwrap_or(&self.base) != backup {
            return Err(refused(format!(
                "{} n'est plus le dernier checkpoint de la tâche",
                backup.get(..12).unwrap_or(&backup)
            )));
        }
        let backup_tree = git(
            &self.path,
            ["rev-parse", &format!("{backup}^{{tree}}")],
            &[],
        )?;
        let index = scratch.join("rebase.index");
        let _ = std::fs::remove_file(&index);
        let env = [("GIT_INDEX_FILE", index.as_os_str())];
        let result = (|| {
            git(&self.path, ["read-tree", &backup], &env)?;
            add_all(&self.path, &env)?;
            let now = git(&self.path, ["write-tree"], &env)?;
            if now != backup_tree {
                return Err(refused(
                    "le dossier a changé depuis le checkpoint de sauvegarde : rien n'est fait"
                        .into(),
                ));
            }
            git(&self.path, ["read-tree", "--reset", "-u", tree], &env)
        })();
        let _ = std::fs::remove_file(&index);
        result?;

        let identity: Vec<(&str, &OsStr)> =
            IDENTITY.iter().map(|(k, v)| (*k, OsStr::new(*v))).collect();
        let commit = git(
            &self.path,
            [
                "commit-tree",
                tree,
                "-p",
                &backup,
                "-p",
                &onto,
                "-m",
                message,
            ],
            &identity,
        )?;
        // Compare-and-swap on the backup; an absent ref must stay absent until now.
        let expected = head.unwrap_or_default();
        git(
            &self.path,
            [
                "update-ref",
                "-m",
                "termorcharness rebase",
                &self.checkpoint_ref,
                &commit,
                &expected,
            ],
            &[],
        )?;
        Ok(LaidOut {
            commit,
            files: self.diff(&backup, tree)?,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::init_repo;

    fn commit_all(repo: &Path, message: &str) -> String {
        let identity: Vec<(&str, &OsStr)> =
            IDENTITY.iter().map(|(k, v)| (*k, OsStr::new(*v))).collect();
        git(repo, ["add", "-A"], &[]).unwrap();
        git(repo, ["commit", "-q", "-m", message], &identity).unwrap();
        git(repo, ["rev-parse", "HEAD"], &[]).unwrap()
    }

    #[test]
    fn a_version_is_read_from_what_git_prints() {
        assert_eq!(
            parse_version("git version 2.54.0 (Apple Git-157)\n"),
            Some((2, 54))
        );
        assert_eq!(parse_version("git version 2.39.5.windows.1"), Some((2, 39)));
        assert!(parse_version("git version 2.39.5").unwrap() >= MERGE_TREE_MIN);
        assert!(parse_version("git version 2.37.9").unwrap() < MERGE_TREE_MIN);
        assert_eq!(parse_version("hub version 2"), None);
        assert_eq!(parse_version(""), None);
    }

    #[test]
    fn marker_search_refuses_revision_options_and_partial_object_ids() {
        let dir = tempfile::tempdir().unwrap();
        let repo = init_repo(dir.path());
        let markers = vec!["<<<<<<< ours".to_owned()];
        let paths = vec!["f.txt".to_owned()];
        for revision in ["--help", "HEAD", "1234", &"g".repeat(40)] {
            let error = files_with_markers(&repo, revision, &markers, &paths).unwrap_err();
            assert!(
                error.to_string().contains("identifiant Git complet"),
                "{error}"
            );
        }
    }

    #[test]
    fn a_merge_writes_no_working_copy_and_names_its_conflicts() {
        let dir = tempfile::tempdir().unwrap();
        let repo = init_repo(dir.path());
        std::fs::write(repo.join("f.txt"), "a\nb\nc\n").unwrap();
        let base = commit_all(&repo, "base");
        std::fs::write(repo.join("f.txt"), "A\nb\nc\n").unwrap();
        let ours = commit_all(&repo, "ours");
        git(&repo, ["checkout", "-q", "--detach", &base], &[]).unwrap();
        std::fs::write(repo.join("f.txt"), "a\nb\nC\n").unwrap();
        std::fs::write(repo.join("g.txt"), "g\n").unwrap();
        let clean_side = commit_all(&repo, "theirs");
        git(&repo, ["checkout", "-q", "--detach", &base], &[]).unwrap();
        std::fs::write(repo.join("f.txt"), "Z\nb\nc\n").unwrap();
        let conflicting = commit_all(&repo, "conflicting");
        git(&repo, ["checkout", "-q", "main"], &[]).unwrap();

        let clean = merge_trees(&repo, &base, &ours, &clean_side).unwrap();
        assert!(clean.conflicts.is_empty());
        let merged = git(
            &repo,
            ["cat-file", "-p", &format!("{}:f.txt", clean.tree)],
            &[],
        );
        assert_eq!(merged.unwrap(), "A\nb\nC");

        let conflict = merge_trees(&repo, &base, &ours, &conflicting).unwrap();
        assert_eq!(conflict.conflicts, ["f.txt"]);
        let markers = vec![format!("<<<<<<< {ours}")];
        let marked = files_with_markers(
            &repo,
            &commit_tree(&repo, &conflict.tree),
            &markers,
            &conflict.conflicts,
        )
        .unwrap();
        assert_eq!(marked, ["f.txt"]);
        assert_eq!(git(&repo, ["status", "--porcelain"], &[]).unwrap(), "");
        assert!(merge_trees(&repo, &base, &ours, "absent").is_err());
    }

    fn commit_tree(repo: &Path, tree: &str) -> String {
        let identity: Vec<(&str, &OsStr)> =
            IDENTITY.iter().map(|(k, v)| (*k, OsStr::new(*v))).collect();
        git(repo, ["commit-tree", tree, "-m", "t"], &identity).unwrap()
    }

    #[test]
    fn a_merge_driver_of_the_configuration_never_runs() {
        let dir = tempfile::tempdir().unwrap();
        let repo = init_repo(dir.path());
        let ran = dir.path().join("ran");
        let driver = format!("touch '{}'; true", ran.to_string_lossy().replace('\\', "/"));
        git(&repo, ["config", "merge.own.driver", &driver], &[]).unwrap();
        std::fs::write(repo.join(".gitattributes"), "*.txt merge=own\n").unwrap();
        std::fs::write(repo.join("f.txt"), "a\n").unwrap();
        let base = commit_all(&repo, "base");
        std::fs::write(repo.join("f.txt"), "b\n").unwrap();
        let ours = commit_all(&repo, "ours");
        git(&repo, ["checkout", "-q", "--detach", &base], &[]).unwrap();
        std::fs::write(repo.join("f.txt"), "c\n").unwrap();
        let theirs = commit_all(&repo, "theirs");
        git(&repo, ["checkout", "-q", "main"], &[]).unwrap();

        let merged = merge_trees(&repo, &base, &ours, &theirs).unwrap();
        assert!(!ran.exists(), "the merge driver ran outside the sandbox");
        assert_eq!(merged.conflicts, ["f.txt"]);
    }
}
