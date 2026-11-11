//! Bringing the work of a task into its repository: the diff between two of its
//! commits lands in the user's working tree, uncommitted. Git applies all of it
//! or nothing, and a file the user has changed there is never overwritten.

use crate::command::{command_direct, failed, git_direct};
use crate::GitError;
use std::ffi::OsString;
use std::io::Write;
use std::path::Path;
use std::process::Stdio;

#[derive(Debug, thiserror::Error)]
pub enum ApplyError {
    #[error(transparent)]
    Git(#[from] GitError),
    /// Files of the diff that already differ in the user's working tree.
    #[error("déjà modifiés dans le projet : {}", .0.join(", "))]
    Dirty(Vec<String>),
    /// The repository moved on since the task started.
    #[error("le projet a changé depuis le départ de la tâche : {0}")]
    Conflict(String),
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
    let listed = git_direct(repo, args, &[])?;
    Ok(listed
        .split('\0')
        .filter_map(|entry| entry.get(3..))
        .filter(|path| !path.is_empty())
        .map(str::to_owned)
        .collect())
}

fn patch(repo: &Path, from: &str, to: &str) -> Result<Vec<u8>, GitError> {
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
    let output = command_direct(repo)?
        .args(&args)
        .output()
        .map_err(GitError::Spawn)?;
    if !output.status.success() {
        let args: Vec<OsString> = args.iter().map(OsString::from).collect();
        return Err(failed(&args, &output.stderr));
    }
    Ok(output.stdout)
}

/// Applies `from..to` to the working tree of `repo`, without staging or
/// committing. Returns the files of the diff; nothing changes on an error.
pub fn apply_changes(repo: &Path, from: &str, to: &str) -> Result<Vec<String>, ApplyError> {
    let paths = touched(repo, from, to)?;
    if paths.is_empty() {
        return Ok(paths);
    }
    let dirty = dirty(repo, &paths)?;
    if !dirty.is_empty() {
        return Err(ApplyError::Dirty(dirty));
    }
    let patch = patch(repo, from, to)?;
    let mut child = command_direct(repo)?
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
    use std::ffi::OsStr;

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
