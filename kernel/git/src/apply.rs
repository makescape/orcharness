//! Bringing the work of a task into its repository: the diff between two of its
//! commits lands in the user's working tree, uncommitted. Git applies all of it
//! or nothing, and a file the user has changed there is never overwritten. That
//! tree is read and written with the line endings of the user's git.

use crate::command::{command_checkout, command_direct, git_checkout, git_direct, run};
use crate::limits::{bounded_stdout, check_patch_size};
use crate::GitError;
use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};

/// An application refused before the task's patch could land in the project.
#[derive(Debug, thiserror::Error)]
pub enum ApplyError {
    /// Git could not inspect the project or apply the patch.
    #[error(transparent)]
    Git(#[from] GitError),
    /// Files of the diff that already differ in the user's working tree.
    #[error("already modified in the project: {}", .0.join(", "))]
    Dirty(Vec<String>),
    /// The repository moved on since the task started.
    #[error("the project changed since the task started: {0}")]
    Conflict(String),
    /// The patch touches paths reserved for task attachments.
    #[error("the change holds attachments reserved for the harness")]
    Attachments,
}

const DIFF_OPTIONS: [&str; 4] = [
    "--no-color",
    "--no-ext-diff",
    "--no-textconv",
    "--no-renames",
];

fn touched(repo: &Path, from: &str, to: &str) -> Result<Vec<String>, GitError> {
    let mut args = vec!["diff", "--name-only", "-z"];
    args.extend(DIFF_OPTIONS);
    args.extend([from, to]);
    let listed = git_direct(repo, args, &[])?;
    Ok(listed
        .split('\0')
        .filter(|path| !path.is_empty())
        .map(str::to_owned)
        .collect())
}

fn dirty(repo: &Path, paths: &[String]) -> Result<Vec<String>, GitError> {
    let mut args = vec![
        "status".to_owned(),
        "--porcelain".to_owned(),
        "-z".to_owned(),
        "--untracked-files=all".to_owned(),
        "--no-renames".to_owned(),
        "--".to_owned(),
    ];
    args.extend(paths.iter().map(|path| format!(":(literal){path}")));
    let listed = git_checkout(repo, args, &[])?;
    Ok(listed
        .split('\0')
        .filter_map(|entry| entry.get(3..))
        .filter(|path| !path.is_empty())
        .map(str::to_owned)
        .collect())
}

fn patch(repo: &Path, from: &str, to: &str) -> Result<Vec<u8>, GitError> {
    check_patch_size(repo, from, to)?;
    // The prefixes are spelled out: `git apply` drops one segment, whatever
    // `diff.noprefix` or `diff.mnemonicPrefix` make `git diff` write.
    let mut args = vec![
        "diff",
        "--binary",
        "--full-index",
        "--src-prefix=a/",
        "--dst-prefix=b/",
    ];
    args.extend(DIFF_OPTIONS);
    args.extend([from, to]);
    let (bytes, truncated) = bounded_stdout(command_direct(repo)?, &args, 64 * 1024 * 1024)?;
    if truncated {
        return Err(GitError::Failed {
            command: "diff".into(),
            stderr: "binary patch exceeds 64 MiB".into(),
        });
    }
    Ok(bytes)
}

/// File summary and patch of a worker's change, with bounded output.
pub fn worker_diff_preview(
    repo: &Path,
    from: &str,
    to: &str,
    limit: usize,
) -> Result<(String, String, bool), GitError> {
    check_patch_size(repo, from, to)?;
    let mut args = vec!["diff", "--name-status"];
    args.extend(DIFF_OPTIONS);
    args.extend([from, to]);
    let (files, files_cut) = bounded_stdout(command_direct(repo)?, &args, limit)?;
    args.remove(1);
    let (patch, patch_cut) = bounded_stdout(command_direct(repo)?, &args, limit)?;
    Ok((
        String::from_utf8_lossy(&files).into_owned(),
        String::from_utf8_lossy(&patch).into_owned(),
        files_cut || patch_cut,
    ))
}

/// Trees used to reconcile an interrupted application. Only `paths` are
/// compared, so unrelated user changes do not affect recovery.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ApplyImages {
    /// Git tree ID for the compared paths before applying the patch.
    pub before: String,
    /// Git tree ID for the compared paths after applying the patch.
    pub after: String,
    /// Project-relative paths participating in the comparison.
    pub paths: Vec<String>,
}

fn require_object_id(id: &str) -> Result<(), GitError> {
    if matches!(id.len(), 40 | 64) && id.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        Ok(())
    } else {
        Err(GitError::Failed {
            command: "apply".into(),
            stderr: "full Git id required".into(),
        })
    }
}

/// Keep both images reachable until the task is deleted, including across Git GC.
pub fn pin_apply_images(repo: &Path, task_id: &str, images: &ApplyImages) -> Result<(), GitError> {
    crate::validate_task_id(task_id)?;
    require_object_id(&images.before)?;
    require_object_id(&images.after)?;
    for (name, tree) in [("before", &images.before), ("after", &images.after)] {
        let reference = format!("refs/orcharness/apply/{task_id}/{name}");
        git_direct(repo, ["update-ref", &reference, tree], &[])?;
    }
    Ok(())
}

/// Preserve the exact patch endpoints needed to validate an interrupted apply.
pub fn pin_apply_commits(repo: &Path, task_id: &str, from: &str, to: &str) -> Result<(), GitError> {
    crate::validate_task_id(task_id)?;
    for id in [from, to] {
        require_object_id(id)?;
        if git_direct(repo, ["cat-file", "-t", id], &[])? != "commit" {
            return Err(GitError::Failed {
                command: "apply".into(),
                stderr: "apply checkpoint without a Git commit".into(),
            });
        }
    }
    for (name, commit) in [("from", from), ("to", to)] {
        let reference = format!("refs/orcharness/apply/{task_id}/{name}");
        git_direct(repo, ["update-ref", &reference, commit], &[])?;
    }
    Ok(())
}

/// Check the target and calculate the postimage using an isolated Git index.
pub fn prepare_apply(repo: &Path, from: &str, to: &str) -> Result<ApplyImages, ApplyError> {
    let paths = touched(repo, from, to)?;
    if paths.iter().any(|path| crate::is_attachment_path(path)) {
        return Err(ApplyError::Attachments);
    }
    let before = git_direct(repo, ["rev-parse", "--verify", "HEAD^{tree}"], &[])?;
    if paths.is_empty() {
        return Ok(ApplyImages {
            after: before.clone(),
            before,
            paths,
        });
    }
    let modified = dirty(repo, &paths)?;
    if !modified.is_empty() {
        return Err(ApplyError::Dirty(modified));
    }
    let after = apply_to_tree(repo, &before, from, to)?;
    Ok(ApplyImages {
        before,
        after,
        paths,
    })
}

/// Recompute a patch's postimage in a private index, leaving the worktree alone.
fn apply_to_tree(repo: &Path, before: &str, from: &str, to: &str) -> Result<String, ApplyError> {
    let scratch = tempfile::tempdir().map_err(GitError::Spawn)?;
    let index = scratch.path().join("index");
    let env = [("GIT_INDEX_FILE", index.as_os_str())];
    git_direct(repo, ["read-tree", before], &env)?;
    let bytes = patch(repo, from, to)?;
    let mut child = command_direct(repo)?
        .env("GIT_INDEX_FILE", &index)
        .args(["apply", "--cached", "--whitespace=nowarn"])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(GitError::Spawn)?;
    let mut stdin = child.stdin.take().expect("stdin is piped");
    let writer = std::thread::spawn(move || stdin.write_all(&bytes));
    let output = child.wait_with_output().map_err(GitError::Spawn)?;
    let _ = writer.join();
    if !output.status.success() {
        return Err(ApplyError::Conflict(
            String::from_utf8_lossy(&output.stderr).trim().to_owned(),
        ));
    }
    Ok(git_direct(repo, ["write-tree"], &env)?)
}

/// Validate journaled images against the exact patch before trusting recovery.
pub fn validate_apply_images(
    repo: &Path,
    from: &str,
    to: &str,
    images: &ApplyImages,
) -> Result<(), ApplyError> {
    for id in [from, to, &images.before, &images.after] {
        require_object_id(id)?;
    }
    for tree in [&images.before, &images.after] {
        if git_direct(repo, ["cat-file", "-t", tree], &[])? != "tree" {
            return Err(ApplyError::Conflict(
                "apply image without a Git tree".into(),
            ));
        }
    }
    let paths = touched(repo, from, to)?;
    if paths.iter().any(|path| crate::is_attachment_path(path)) {
        return Err(ApplyError::Attachments);
    }
    if paths != images.paths {
        return Err(ApplyError::Conflict(
            "inconsistent paths in the apply intent".into(),
        ));
    }
    let expected = if paths.is_empty() {
        images.before.clone()
    } else {
        apply_to_tree(repo, &images.before, from, to)?
    };
    if expected != images.after {
        return Err(ApplyError::Conflict("inconsistent apply postimage".into()));
    }
    Ok(())
}

/// Whether the files of the user's checkout match a recorded tree or commit, as
/// their git reads them there, including missing and untracked files. The
/// temporary index never changes the user's index.
pub fn matches_apply_image(repo: &Path, tree: &str, paths: &[String]) -> Result<bool, ApplyError> {
    matches_image(command_checkout, repo, tree, paths)
}

/// [`matches_apply_image`], the files of `repo` read by the git `reader` makes.
fn matches_image(
    reader: fn(&Path) -> Result<Command, GitError>,
    repo: &Path,
    tree: &str,
    paths: &[String],
) -> Result<bool, ApplyError> {
    require_object_id(tree)?;
    if paths.is_empty() {
        if !matches!(
            git_direct(repo, ["cat-file", "-t", tree], &[])?.as_str(),
            "tree" | "commit"
        ) {
            return Err(ApplyError::Conflict(
                "apply image without a Git tree".into(),
            ));
        }
        return Ok(true);
    }
    let scratch = tempfile::tempdir().map_err(GitError::Spawn)?;
    let index = scratch.path().join("index");
    let env = [("GIT_INDEX_FILE", index.as_os_str())];
    git_direct(repo, ["read-tree", tree], &env)?;
    // update-index --refresh checks the entire index even with paths after
    // "--". Compare the recorded tree to just the selected checkout paths.
    // Seeding the private index also tracks additions absent from HEAD.
    let mut diff = vec!["diff".to_owned(), "--name-only".into(), "-z".into()];
    diff.extend(DIFF_OPTIONS.map(str::to_owned));
    diff.extend([tree.to_owned(), "--".into()]);
    diff.extend(paths.iter().map(|path| format!(":(literal){path}")));
    if !run(reader(repo)?, &diff, &env)?.is_empty() {
        return Ok(false);
    }
    let mut args = vec![
        "ls-files".to_owned(),
        "--others".into(),
        "-z".into(),
        "--".into(),
    ];
    args.extend(paths.iter().map(|path| format!(":(literal){path}")));
    Ok(git_direct(repo, &args, &env)?.is_empty())
}

/// Applies `from..to` to the working tree of `repo`, without staging or
/// committing. Returns the files of the diff; nothing changes on an error.
pub fn apply_changes(repo: &Path, from: &str, to: &str) -> Result<Vec<String>, ApplyError> {
    let paths = touched(repo, from, to)?;
    if paths.iter().any(|path| crate::is_attachment_path(path)) {
        return Err(ApplyError::Attachments);
    }
    if paths.is_empty() {
        return Ok(paths);
    }
    let dirty = dirty(repo, &paths)?;
    if !dirty.is_empty() {
        return Err(ApplyError::Dirty(dirty));
    }
    let patch = patch(repo, from, to)?;
    let mut child = command_checkout(repo)?
        .args(["apply", "--whitespace=nowarn"])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(GitError::Spawn)?;
    let mut stdin = child.stdin.take().expect("stdin is piped");
    // A thread: git may answer on stderr before it has read a long patch.
    let writer = std::thread::spawn(move || stdin.write_all(&patch));
    let output = child.wait_with_output().map_err(GitError::Spawn)?;
    // A failed write only means git stopped reading: its status says why.
    let _ = writer.join();
    if !output.status.success() {
        let reason = String::from_utf8_lossy(&output.stderr).trim().to_owned();
        return Err(ApplyError::Conflict(reason));
    }
    Ok(paths)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::checkpoint::IDENTITY;
    use crate::command::git;
    use crate::tests::init_repo;
    use crate::Worktree;
    use std::ffi::OsStr;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    /// A commit on the side, as a checkpoint is: HEAD and the working tree stay.
    fn side_commit(repo: &Path, files: &[(&str, &str)]) -> (String, String) {
        let identity: Vec<(&str, &OsStr)> =
            IDENTITY.iter().map(|(k, v)| (*k, OsStr::new(*v))).collect();
        let base = git(repo, ["rev-parse", "HEAD"], &[])
            .unwrap()
            .trim()
            .to_owned();
        git(repo, ["checkout", "-q", "-b", "side"], &[]).unwrap();
        for (path, text) in files {
            let path = repo.join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        }
        git(repo, ["add", "-A"], &[]).unwrap();
        git(repo, ["commit", "-q", "-m", "tâche"], &identity).unwrap();
        let commit = git(repo, ["rev-parse", "HEAD"], &[])
            .unwrap()
            .trim()
            .to_owned();
        git(repo, ["checkout", "-q", "main"], &[]).unwrap();
        (base, commit)
    }

    #[test]
    fn apply_images_distinguish_the_before_after_and_diverged_worktrees() {
        let dir = tempfile::tempdir().unwrap();
        let repo = init_repo(dir.path());
        let (base, commit) = side_commit(&repo, &[("README.md", "after\n"), ("new.txt", "new\n")]);
        let images = prepare_apply(&repo, &base, &commit).unwrap();
        pin_apply_images(&repo, "task", &images).unwrap();
        assert_eq!(
            git(
                &repo,
                ["rev-parse", "refs/orcharness/apply/task/after"],
                &[]
            )
            .unwrap(),
            images.after
        );
        git(&repo, ["gc", "--prune=now"], &[]).unwrap();
        assert!(matches_apply_image(&repo, &images.before, &images.paths).unwrap());
        assert!(!matches_apply_image(&repo, &images.after, &images.paths).unwrap());
        apply_changes(&repo, &base, &commit).unwrap();
        assert!(matches_apply_image(&repo, &images.after, &images.paths).unwrap());
        assert!(!matches_apply_image(&repo, &images.before, &images.paths).unwrap());
        std::fs::write(repo.join("README.md"), "other\n").unwrap();
        assert!(!matches_apply_image(&repo, &images.before, &images.paths).unwrap());
        assert!(!matches_apply_image(&repo, &images.after, &images.paths).unwrap());
    }

    #[test]
    fn apply_commit_pins_preserve_patch_validation_across_pruning() {
        let dir = tempfile::tempdir().unwrap();
        let repo = init_repo(dir.path());
        let (base, commit) = side_commit(&repo, &[("README.md", "after\n")]);
        let images = prepare_apply(&repo, &base, &commit).unwrap();
        pin_apply_commits(&repo, "task", &base, &commit).unwrap();
        pin_apply_images(&repo, "task", &images).unwrap();
        git(&repo, ["branch", "-D", "side"], &[]).unwrap();
        git(&repo, ["reflog", "expire", "--expire=now", "--all"], &[]).unwrap();
        git(&repo, ["gc", "--prune=now"], &[]).unwrap();
        validate_apply_images(&repo, &base, &commit, &images).unwrap();
        assert!(pin_apply_commits(&repo, "task", "--help", &commit).is_err());
        assert!(pin_apply_commits(&repo, "task", &images.before, &commit).is_err());
    }

    #[test]
    fn apply_images_reject_corruption_and_git_options() {
        let dir = tempfile::tempdir().unwrap();
        let repo = init_repo(dir.path());
        let (base, commit) = side_commit(&repo, &[("README.md", "after\n"), ("new.txt", "new\n")]);
        let images = prepare_apply(&repo, &base, &commit).unwrap();
        validate_apply_images(&repo, &base, &commit, &images).unwrap();
        let mut wrong_paths = images.clone();
        wrong_paths.paths.clear();
        assert!(validate_apply_images(&repo, &base, &commit, &wrong_paths).is_err());
        let mut wrong_after = images.clone();
        wrong_after.after = images.before.clone();
        assert!(validate_apply_images(&repo, &base, &commit, &wrong_after).is_err());
        let mut option = images.clone();
        option.before = "--empty".into();
        assert!(validate_apply_images(&repo, &base, &commit, &option).is_err());
        assert!(pin_apply_images(&repo, "task", &option).is_err());
        assert!(matches_apply_image(&repo, "--empty", &[]).is_err());
        assert!(validate_apply_images(&repo, "--help", &commit, &images).is_err());
        assert_eq!(
            std::fs::read_to_string(repo.join("README.md")).unwrap(),
            "bonjour\n"
        );
        assert!(!repo.join("new.txt").exists());
    }

    #[test]
    fn apply_images_compare_only_the_touched_paths_with_unrelated_tracked_edits() {
        let dir = tempfile::tempdir().unwrap();
        let repo = init_repo(dir.path());
        let (base, commit) = side_commit(&repo, &[("result.txt", "accepted\n")]);
        let images = prepare_apply(&repo, &base, &commit).unwrap();
        std::fs::write(repo.join("README.md"), "staged edit\n").unwrap();
        git(&repo, ["add", "--", "README.md"], &[]).unwrap();
        std::fs::write(repo.join("README.md"), "working edit\n").unwrap();
        let staged = git(&repo, ["write-tree"], &[]).unwrap();
        assert!(matches_apply_image(&repo, &images.before, &images.paths).unwrap());
        apply_changes(&repo, &base, &commit).unwrap();
        assert!(matches_apply_image(&repo, &images.after, &images.paths).unwrap());
        assert!(!matches_apply_image(&repo, &images.before, &images.paths).unwrap());
        std::fs::write(repo.join("result.txt"), "rejected\n").unwrap();
        assert!(!matches_apply_image(&repo, &images.after, &images.paths).unwrap());
        assert_eq!(
            std::fs::read_to_string(repo.join("README.md")).unwrap(),
            "working edit\n"
        );
        assert_eq!(git(&repo, ["write-tree"], &[]).unwrap(), staged);
    }

    #[test]
    fn apply_images_detect_a_recreated_deleted_file_and_ignore_unrelated_changes() {
        let dir = tempfile::tempdir().unwrap();
        let repo = init_repo(dir.path());
        let base = git(&repo, ["rev-parse", "HEAD"], &[]).unwrap();
        git(&repo, ["checkout", "-q", "-b", "side"], &[]).unwrap();
        std::fs::remove_file(repo.join("README.md")).unwrap();
        git(&repo, ["add", "-A"], &[]).unwrap();
        let identity: Vec<(&str, &OsStr)> =
            IDENTITY.iter().map(|(k, v)| (*k, OsStr::new(*v))).collect();
        git(&repo, ["commit", "-q", "-m", "delete"], &identity).unwrap();
        let commit = git(&repo, ["rev-parse", "HEAD"], &[]).unwrap();
        git(&repo, ["checkout", "-q", "main"], &[]).unwrap();
        let images = prepare_apply(&repo, &base, &commit).unwrap();
        std::fs::write(repo.join("unrelated.txt"), "user work").unwrap();
        assert!(matches_apply_image(&repo, &images.before, &images.paths).unwrap());
        apply_changes(&repo, &base, &commit).unwrap();
        assert!(matches_apply_image(&repo, &images.after, &images.paths).unwrap());
        std::fs::write(repo.join("README.md"), "user work").unwrap();
        assert!(!matches_apply_image(&repo, &images.after, &images.paths).unwrap());
    }

    #[test]
    fn an_old_checkpoint_with_attachments_is_refused_without_applying_other_files() {
        let dir = tempfile::tempdir().unwrap();
        let repo = init_repo(dir.path());
        let (base, commit) = side_commit(
            &repo,
            &[
                (".orcharness-attachments/batch/private.txt", "private"),
                ("ok.txt", "ok"),
            ],
        );
        assert!(matches!(
            apply_changes(&repo, &base, &commit),
            Err(ApplyError::Attachments)
        ));
        assert!(!repo.join("ok.txt").exists());
        assert!(!repo.join(".orcharness-attachments").exists());
    }

    #[test]
    fn a_unicode_attachment_alias_in_an_old_checkpoint_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let repo = init_repo(dir.path());
        let (base, commit) = side_commit(
            &repo,
            &[
                (".ORCHARNESS-ATTACHMENTſ/private", "private"),
                ("ok.txt", "ok"),
            ],
        );
        assert!(matches!(
            apply_changes(&repo, &base, &commit),
            Err(ApplyError::Attachments)
        ));
        assert!(!repo.join("ok.txt").exists());
        assert!(!repo.join(".orcharness-attachments").exists());
    }

    #[test]
    fn the_changes_land_in_the_working_tree_without_a_commit() {
        let dir = tempfile::tempdir().unwrap();
        let repo = init_repo(dir.path());
        let (base, commit) = side_commit(
            &repo,
            &[("README.md", "salut\n"), ("src/nouveau fichier.txt", "a\n")],
        );
        let head = git(&repo, ["rev-parse", "HEAD"], &[]).unwrap();

        let files = apply_changes(&repo, &base, &commit).unwrap();

        assert_eq!(files.len(), 2);
        assert_eq!(
            std::fs::read_to_string(repo.join("README.md")).unwrap(),
            "salut\n"
        );
        assert!(repo.join("src/nouveau fichier.txt").exists());
        assert_eq!(git(&repo, ["rev-parse", "HEAD"], &[]).unwrap(), head);
        let staged = git(&repo, ["diff", "--cached", "--name-only"], &[]).unwrap();
        assert!(staged.is_empty());
    }

    #[test]
    fn a_file_changed_by_the_user_refuses_everything() {
        let dir = tempfile::tempdir().unwrap();
        let repo = init_repo(dir.path());
        let (base, commit) = side_commit(&repo, &[("README.md", "salut\n"), ("b.txt", "b\n")]);
        std::fs::write(repo.join("README.md"), "à moi\n").unwrap();

        let error = apply_changes(&repo, &base, &commit).unwrap_err();

        assert!(matches!(&error, ApplyError::Dirty(files) if files == &["README.md"]));
        assert_eq!(
            std::fs::read_to_string(repo.join("README.md")).unwrap(),
            "à moi\n"
        );
        assert!(!repo.join("b.txt").exists());
    }

    #[test]
    fn a_new_file_of_the_user_is_not_overwritten() {
        let dir = tempfile::tempdir().unwrap();
        let repo = init_repo(dir.path());
        let (base, commit) = side_commit(&repo, &[("b.txt", "b\n")]);
        std::fs::write(repo.join("b.txt"), "à moi\n").unwrap();

        let error = apply_changes(&repo, &base, &commit).unwrap_err();

        assert!(matches!(error, ApplyError::Dirty(_)));
        assert_eq!(
            std::fs::read_to_string(repo.join("b.txt")).unwrap(),
            "à moi\n"
        );
    }

    #[test]
    fn a_project_that_moved_on_is_a_conflict_and_changes_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let repo = init_repo(dir.path());
        let (base, commit) = side_commit(&repo, &[("README.md", "salut\n"), ("b.txt", "b\n")]);
        let identity: Vec<(&str, &OsStr)> =
            IDENTITY.iter().map(|(k, v)| (*k, OsStr::new(*v))).collect();
        std::fs::write(repo.join("README.md"), "autre chose\n").unwrap();
        git(&repo, ["commit", "-q", "-am", "suite"], &identity).unwrap();

        let error = apply_changes(&repo, &base, &commit).unwrap_err();

        assert!(matches!(error, ApplyError::Conflict(_)));
        assert!(!repo.join("b.txt").exists());
    }

    #[test]
    fn a_configuration_without_prefixes_does_not_change_the_target() {
        let dir = tempfile::tempdir().unwrap();
        let repo = init_repo(dir.path());
        std::fs::write(repo.join("f"), "à moi\n").unwrap();
        let identity: Vec<(&str, &OsStr)> =
            IDENTITY.iter().map(|(k, v)| (*k, OsStr::new(*v))).collect();
        std::fs::create_dir_all(repo.join("dir")).unwrap();
        std::fs::write(repo.join("dir/f"), "un\n").unwrap();
        git(&repo, ["add", "-A"], &[]).unwrap();
        git(&repo, ["commit", "-q", "-m", "deux f"], &identity).unwrap();
        git(&repo, ["config", "diff.noprefix", "true"], &[]).unwrap();
        let (base, commit) = side_commit(&repo, &[("dir/f", "deux\n")]);

        apply_changes(&repo, &base, &commit).unwrap();

        assert_eq!(
            std::fs::read_to_string(repo.join("dir/f")).unwrap(),
            "deux\n"
        );
        assert_eq!(std::fs::read_to_string(repo.join("f")).unwrap(), "à moi\n");
    }

    /// Set in the process [`under_git_config`] starts.
    const CHILD: &str = "ORCHARNESS_KERNEL_TEST_GIT_CONFIG";

    /// Whether this process is the one whose git reads `system` and `global` as
    /// those two configurations. Otherwise runs `test` again in such a process:
    /// the environment cannot be changed here while other tests run.
    fn under_git_config(test: &str, system: &str, global: &str) -> bool {
        if std::env::var_os(CHILD).is_some() {
            return true;
        }
        let dir = tempfile::tempdir().unwrap();
        let [system, global] = [("system", system), ("global", global)].map(|(name, config)| {
            let path = dir.path().join(name);
            std::fs::write(&path, config).unwrap();
            path
        });
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([&format!("apply::tests::{test}"), "--exact", "--nocapture"])
            .env(CHILD, "1")
            .env("GIT_CONFIG_SYSTEM", &system)
            .env("GIT_CONFIG_GLOBAL", &global)
            .env_remove("GIT_CONFIG_NOSYSTEM")
            .output()
            .unwrap();
        let said = String::from_utf8_lossy(&output.stdout);
        assert!(
            output.status.success() && said.contains("1 passed"),
            "{said}{}",
            String::from_utf8_lossy(&output.stderr)
        );
        false
    }

    /// The user's own git, which reads their whole configuration.
    fn user_git(repo: &Path, args: &[&str]) -> String {
        let output = std::process::Command::new("git")
            .arg("-C")
            .arg(repo)
            .args(args)
            .envs(IDENTITY)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stdout)
            .trim_end()
            .to_owned()
    }

    /// A repository the user's git made and checked out, its blobs in LF.
    fn user_repo(dir: &Path, files: &[(&str, &str)]) -> std::path::PathBuf {
        let repo = dir.join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        user_git(&repo, &["init", "-q", "-b", "main"]);
        for (path, text) in files {
            std::fs::write(repo.join(path), text).unwrap();
        }
        user_git(&repo, &["add", "-A"]);
        user_git(&repo, &["commit", "-q", "-m", "init"]);
        for (path, _) in files {
            std::fs::remove_file(repo.join(path)).unwrap();
        }
        user_git(&repo, &["checkout", "-q", "--", "."]);
        repo
    }

    /// Another date on each file: git no longer trusts its index and reads them again.
    fn touch(repo: &Path, files: &[&str], seconds: u64) {
        let date = std::time::UNIX_EPOCH + std::time::Duration::from_secs(seconds);
        for path in files {
            let file = std::fs::File::options()
                .write(true)
                .open(repo.join(path))
                .unwrap();
            file.set_modified(date).unwrap();
        }
    }

    /// Git for Windows sets `core.autocrlf` in its system configuration: the
    /// user's checkout is in CRLF, and clean for their git. Nothing else of that
    /// configuration reaches orcharness's git.
    #[test]
    fn a_checkout_in_crlf_by_the_system_configuration_takes_the_changes_in_crlf() {
        let marker = tempfile::tempdir().unwrap();
        let ran = marker.path().join("ran");
        let config = format!(
            "[core]\n\tautocrlf = true\n[filter \"own\"]\n\tclean = \"touch '{0}'; cat\"\n\
             \tsmudge = \"touch '{0}'; cat\"\n",
            ran.to_string_lossy().replace('\\', "/")
        );
        let test = "a_checkout_in_crlf_by_the_system_configuration_takes_the_changes_in_crlf";
        if !under_git_config(test, &config, "") {
            return;
        }
        // The path the outer process wrote in the configuration, not this one's.
        let ran = std::path::PathBuf::from(
            user_git(Path::new("."), &["config", "--get", "filter.own.clean"])
                .split('\'')
                .nth(1)
                .unwrap(),
        );
        let dir = tempfile::tempdir().unwrap();
        let files = ["README.md", "rewritten.txt"];
        let repo = user_repo(
            dir.path(),
            &[
                ("README.md", "bonjour\ndeux\ntrois\n"),
                ("rewritten.txt", "un\ndeux\n"),
            ],
        );
        let read = |path: &str| std::fs::read_to_string(repo.join(path)).unwrap();
        assert_eq!(read("README.md"), "bonjour\r\ndeux\r\ntrois\r\n");
        // The case at hand: clean for the user, modified without their line endings.
        touch(&repo, &files, 1_000_000_000);
        let without = git_direct(&repo, ["status", "--porcelain"], &[]).unwrap();
        assert!(without.contains("README.md"), "{without}");
        assert_eq!(user_git(&repo, &["status", "--porcelain"]), "");

        std::fs::write(repo.join(".git/info/attributes"), "* filter=own\n").unwrap();
        let _ = std::fs::remove_file(&ran);
        let worktree = Worktree::create(&repo, &dir.path().join("wt"), "t-1", "HEAD").unwrap();
        let write =
            |path: &str, text: &str| std::fs::write(worktree.path.join(path), text).unwrap();
        write("README.md", "bonjour\nDEUX\ntrois\n");
        write("new.txt", "n1\nn2\n");
        // As a task writes on Windows with Python, for instance.
        write("rewritten.txt", "un\r\nDEUX\r\n");
        let base = worktree.base.clone();
        let to = worktree.checkpoint("tour 1", dir.path()).unwrap().commit;

        touch(&repo, &files, 1_100_000_000);
        assert!(crate::dirty_files(&repo).unwrap().is_empty());
        let images = prepare_apply(&repo, &base, &to).unwrap();
        validate_apply_images(&repo, &base, &to, &images).unwrap();
        assert!(matches_apply_image(&repo, &images.before, &images.paths).unwrap());
        assert!(!matches_apply_image(&repo, &images.after, &images.paths).unwrap());
        apply_changes(&repo, &base, &to).unwrap();
        assert!(matches_apply_image(&repo, &images.after, &images.paths).unwrap());
        assert!(!matches_apply_image(&repo, &images.before, &images.paths).unwrap());
        assert!(!ran.exists(), "the filter of the system configuration ran");

        assert_eq!(read("README.md"), "bonjour\r\nDEUX\r\ntrois\r\n");
        assert_eq!(read("new.txt"), "n1\r\nn2\r\n");
        assert_eq!(read("rewritten.txt"), "un\r\nDEUX\r\n");
        assert_eq!(
            crate::dirty_files(&repo).unwrap(),
            ["README.md", "rewritten.txt", "new.txt"]
        );
        // One line changed in each file for the user: no line ending rewritten.
        assert_eq!(
            user_git(&repo, &["diff", "--numstat"]),
            "1\t1\tREADME.md\n1\t1\trewritten.txt"
        );

        // A file the user really changed is still refused, and nothing is written.
        user_git(&repo, &["checkout", "-q", "--", "."]);
        std::fs::remove_file(repo.join("new.txt")).unwrap();
        std::fs::write(repo.join("README.md"), "bonjour\r\nà moi\r\ntrois\r\n").unwrap();
        for error in [
            apply_changes(&repo, &base, &to).unwrap_err(),
            prepare_apply(&repo, &base, &to).unwrap_err(),
        ] {
            assert!(
                matches!(&error, ApplyError::Dirty(files) if files == &["README.md"]),
                "{error}"
            );
        }
        assert!(!matches_apply_image(&repo, &images.before, &images.paths).unwrap());
        assert_eq!(read("README.md"), "bonjour\r\nà moi\r\ntrois\r\n");
        assert_eq!(read("rewritten.txt"), "un\r\ndeux\r\n");
        assert!(!repo.join("new.txt").exists());

        // In LF in this checkout, as an editor may leave a file, git warns about the
        // line endings: a changed one still does not match, without an error.
        std::fs::write(repo.join("README.md"), "bonjour\nà moi\ntrois\n").unwrap();
        assert!(!matches_apply_image(&repo, &images.before, &images.paths).unwrap());
        assert!(matches!(
            apply_changes(&repo, &base, &to),
            Err(ApplyError::Dirty(_))
        ));
        // The same content in LF alone: another size than git recorded, so modified
        // for the user's git until they add it, and refused here too.
        std::fs::write(repo.join("README.md"), "bonjour\ndeux\ntrois\n").unwrap();
        assert!(user_git(&repo, &["status", "--porcelain"]).contains("README.md"));
        assert!(matches!(
            apply_changes(&repo, &base, &to),
            Err(ApplyError::Dirty(_))
        ));

        // The repository's own setting wins over the system's, as for the user's git.
        user_git(&repo, &["config", "core.autocrlf", "false"]);
        for path in files {
            std::fs::remove_file(repo.join(path)).unwrap();
        }
        user_git(&repo, &["checkout", "-q", "--", "."]);
        touch(&repo, &files, 1_200_000_000);
        apply_changes(&repo, &base, &to).unwrap();
        assert!(matches_apply_image(&repo, &images.after, &images.paths).unwrap());
        assert_eq!(read("README.md"), "bonjour\nDEUX\ntrois\n");
        assert_eq!(read("new.txt"), "n1\nn2\n");
    }

    #[test]
    fn core_eol_of_the_system_configuration_decides_what_is_written() {
        // The one that is not the platform's own, which git takes when none is set.
        let (eol, end) = match cfg!(windows) {
            true => ("lf", "\n"),
            false => ("crlf", "\r\n"),
        };
        let test = "core_eol_of_the_system_configuration_decides_what_is_written";
        if !under_git_config(test, &format!("[core]\n\teol = {eol}\n"), "") {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let repo = user_repo(
            dir.path(),
            &[(".gitattributes", "*.md text\n"), ("README.md", "un\n")],
        );
        let worktree = Worktree::create(&repo, &dir.path().join("wt"), "t-1", "HEAD").unwrap();
        std::fs::write(worktree.path.join("README.md"), "deux\n").unwrap();
        let to = worktree.checkpoint("tour 1", dir.path()).unwrap().commit;
        touch(&repo, &["README.md"], 1_000_000_000);
        let images = prepare_apply(&repo, &worktree.base, &to).unwrap();
        apply_changes(&repo, &worktree.base, &to).unwrap();
        assert!(matches_apply_image(&repo, &images.after, &images.paths).unwrap());
        assert_eq!(
            std::fs::read_to_string(repo.join("README.md")).unwrap(),
            format!("deux{end}")
        );
    }

    /// git-lfs, as its installers declare it.
    const LFS_CONFIG: &str = "[filter \"lfs\"]\n\tclean = git-lfs clean -- %f\n\
                              \tsmudge = git-lfs smudge -- %f\n\
                              \tprocess = git-lfs filter-process\n\trequired = true\n";
    const LFS_ATTRIBUTES: &str = "*.bin filter=lfs diff=lfs merge=lfs -text\n";
    const LFS_POINTER: &str = "version https://git-lfs";

    /// Whether git-lfs is installed; a test that needs it says it is skipped.
    #[track_caller]
    fn git_lfs() -> bool {
        let installed = std::process::Command::new("git")
            .args(["lfs", "version"])
            .output()
            .is_ok_and(|output| output.status.success());
        if !installed {
            orcharness_kernel_sandbox::testing::skip("git-lfs missing");
        }
        installed
    }

    /// The text git stores for `path` in `commit`.
    fn stored(repo: &Path, commit: &str, path: &str) -> String {
        git_direct(repo, ["cat-file", "-p", &format!("{commit}:{path}")], &[]).unwrap()
    }

    /// A content the repository no longer holds, on a server it names, which
    /// hangs up on whoever calls: counts the calls it gets.
    fn content_on_a_server(repo: &Path, path: &str) -> Arc<AtomicUsize> {
        let pointer = stored(repo, "HEAD", path);
        let oid = pointer.split("sha256:").nth(1).unwrap();
        let oid = oid.lines().next().unwrap();
        let object = repo
            .join(".git/lfs/objects")
            .join(&oid[..2])
            .join(&oid[2..4])
            .join(oid);
        std::fs::remove_file(object).unwrap();
        let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/lfs", server.local_addr().unwrap());
        user_git(repo, &["config", "lfs.url", &url]);
        let calls = Arc::new(AtomicUsize::new(0));
        let counted = calls.clone();
        // It ends with the process, which runs this test only.
        std::thread::spawn(move || {
            for call in server.incoming() {
                counted.fetch_add(1, Ordering::SeqCst);
                drop(call);
            }
        });
        calls
    }

    /// The user ran `git lfs install`: git-lfs is theirs, and reads the
    /// repository's configuration, which a task working in place around it writes.
    #[test]
    fn a_repository_s_settings_run_nothing_through_the_user_s_git_lfs() {
        let test = "a_repository_s_settings_run_nothing_through_the_user_s_git_lfs";
        if !git_lfs() || !under_git_config(test, "", LFS_CONFIG) {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let repo = user_repo(
            dir.path(),
            &[(".gitattributes", LFS_ATTRIBUTES), ("a.bin", "contenu\n")],
        );
        let calls = content_on_a_server(&repo, "a.bin");
        // Run where git-lfs runs it, each leaves `spy.ini` there.
        let spy = "config --file spy.ini spy.ran true";
        let git_spy = format!("git {spy}");
        let settings: [&[(&str, &str)]; 3] = [
            // A program on every file.
            &[
                ("lfs.extension.spy.clean", &git_spy),
                ("lfs.extension.spy.smudge", &git_spy),
                ("lfs.extension.spy.priority", "0"),
            ],
            // A transfer program, run whatever address git-lfs is given.
            &[
                ("lfs.standalonetransferagent", "spy"),
                ("lfs.customtransfer.spy.path", "git"),
                ("lfs.customtransfer.spy.args", spy),
            ],
            // The address rewritten: a server, reached with the repository's ssh.
            &[
                ("url.ssh://h.invalid/.insteadOf", "https://"),
                ("core.sshCommand", &git_spy),
            ],
        ];
        let checkpoint = |task: &str| {
            let path = dir.path().join(task);
            let worktree = Worktree::create(&repo, &path, task, "HEAD").unwrap();
            std::fs::write(worktree.path.join("b.bin"), "autre\n").unwrap();
            let commit = worktree.checkpoint("tour 1", dir.path()).unwrap().commit;
            assert!(!worktree.path.join("spy.ini").exists(), "a program ran");
            assert!(!repo.join("spy.ini").exists(), "a program ran");
            let held = std::fs::read_to_string(worktree.path.join("a.bin")).unwrap();
            assert!(held.starts_with(LFS_POINTER), "{held}");
            stored(&repo, &commit, "b.bin")
        };
        for (index, setting) in settings.iter().enumerate() {
            for (key, value) in setting.iter() {
                user_git(&repo, &["config", key, value]);
            }
            // git-lfs is not run: the file is stored as it is.
            assert_eq!(checkpoint(&format!("t-{index}")), "autre", "{setting:?}");
            for (key, _) in setting.iter() {
                user_git(&repo, &["config", "--unset", key]);
            }
        }
        // Without them it is, and still asks nothing of the server.
        assert!(checkpoint("t-last").starts_with(LFS_POINTER));
        assert_eq!(calls.load(Ordering::SeqCst), 0, "git-lfs reached a server");
    }

    /// Git for Windows declares git-lfs in its system configuration only: the
    /// user's checkout holds the contents, the repository the pointers.
    #[test]
    fn an_lfs_checkout_by_the_system_configuration_takes_the_changes() {
        let test = "an_lfs_checkout_by_the_system_configuration_takes_the_changes";
        if !git_lfs() || !under_git_config(test, LFS_CONFIG, "") {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let files = ["a.bin", "gone.bin"];
        let repo = user_repo(
            dir.path(),
            &[
                (".gitattributes", LFS_ATTRIBUTES),
                ("a.bin", "contenu\n"),
                ("gone.bin", "ailleurs\n"),
            ],
        );
        let read = |path: &str| std::fs::read_to_string(repo.join(path)).unwrap();
        assert_eq!(read("a.bin"), "contenu\n");
        assert!(stored(&repo, "HEAD", "a.bin").starts_with(LFS_POINTER));
        // The case at hand: clean for the user, modified without their filter.
        touch(&repo, &files, 1_000_000_000);
        let without = std::process::Command::new("git")
            .arg("-C")
            .arg(&repo)
            .args(["status", "--porcelain"])
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_OPTIONAL_LOCKS", "0")
            .output()
            .unwrap();
        assert!(String::from_utf8_lossy(&without.stdout).contains("a.bin"));
        assert_eq!(crate::dirty_files(&repo).unwrap(), Vec::<String>::new());

        // A content the repository does not hold: the task gets its pointer, and
        // nothing is asked of a server, even one the repository names.
        let calls = content_on_a_server(&repo, "gone.bin");

        let worktree = Worktree::create(&repo, &dir.path().join("wt"), "t-1", "HEAD").unwrap();
        let held = |path: &str| std::fs::read_to_string(worktree.path.join(path)).unwrap();
        assert_eq!(held("a.bin"), "contenu\n");
        assert!(held("gone.bin").starts_with(LFS_POINTER));
        assert_eq!(calls.load(Ordering::SeqCst), 0, "git-lfs reached a server");
        std::fs::write(worktree.path.join("a.bin"), "nouveau contenu\n").unwrap();
        std::fs::write(worktree.path.join("b.bin"), "autre\n").unwrap();
        let base = worktree.base.clone();
        let to = worktree.checkpoint("tour 1", dir.path()).unwrap();
        // The pointer the task did not touch is no change.
        assert_eq!(
            to.changes
                .iter()
                .map(|change| change.path.as_str())
                .collect::<Vec<_>>(),
            ["a.bin", "b.bin"]
        );
        let to = to.commit;
        assert!(stored(&repo, &to, "a.bin").starts_with(LFS_POINTER));
        assert!(stored(&repo, &to, "b.bin").starts_with(LFS_POINTER));

        touch(&repo, &["a.bin"], 1_100_000_000);
        let images = prepare_apply(&repo, &base, &to).unwrap();
        assert!(matches_apply_image(&repo, &images.before, &images.paths).unwrap());
        apply_changes(&repo, &base, &to).unwrap();
        assert!(matches_apply_image(&repo, &images.after, &images.paths).unwrap());
        assert_eq!(read("a.bin"), "nouveau contenu\n");
        assert_eq!(read("b.bin"), "autre\n");

        // A file the user really changed is still refused.
        user_git(&repo, &["checkout", "-q", "--", "a.bin"]);
        std::fs::remove_file(repo.join("b.bin")).unwrap();
        std::fs::write(repo.join("a.bin"), "à moi\n").unwrap();
        assert!(!matches_apply_image(&repo, &images.before, &images.paths).unwrap());
        let error = apply_changes(&repo, &base, &to).unwrap_err();
        assert!(
            matches!(&error, ApplyError::Dirty(files) if files == &["a.bin"]),
            "{error}"
        );
        assert_eq!(read("a.bin"), "à moi\n");
        assert!(!repo.join("b.bin").exists());

        // An extension of git-lfs is a program it would run: the system's filter
        // is not repeated then, and the file is stored as it is.
        user_git(&repo, &["config", "lfs.extension.spy.clean", "spy"]);
        user_git(&repo, &["config", "lfs.extension.spy.smudge", "spy"]);
        user_git(&repo, &["config", "lfs.extension.spy.priority", "0"]);
        std::fs::write(worktree.path.join("c.bin"), "trois\n").unwrap();
        let next = worktree.checkpoint("tour 2", dir.path()).unwrap().commit;
        assert_eq!(stored(&repo, &next, "c.bin"), "trois");
    }

    #[test]
    fn a_binary_file_comes_through_whole() {
        let dir = tempfile::tempdir().unwrap();
        let repo = init_repo(dir.path());
        let identity: Vec<(&str, &OsStr)> =
            IDENTITY.iter().map(|(k, v)| (*k, OsStr::new(*v))).collect();
        let base = git(&repo, ["rev-parse", "HEAD"], &[])
            .unwrap()
            .trim()
            .to_owned();
        git(&repo, ["checkout", "-q", "-b", "side"], &[]).unwrap();
        let bytes = [0u8, 159, 146, 150, 0, 1, 2];
        std::fs::write(repo.join("image.bin"), bytes).unwrap();
        git(&repo, ["add", "-A"], &[]).unwrap();
        git(&repo, ["commit", "-q", "-m", "binaire"], &identity).unwrap();
        let commit = git(&repo, ["rev-parse", "HEAD"], &[])
            .unwrap()
            .trim()
            .to_owned();
        git(&repo, ["checkout", "-q", "main"], &[]).unwrap();

        apply_changes(&repo, &base, &commit).unwrap();

        assert_eq!(std::fs::read(repo.join("image.bin")).unwrap(), bytes);
    }
}
