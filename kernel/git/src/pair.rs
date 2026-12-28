//! The patch between two files that belong to no repository.
use crate::command::{bare, failed};
use crate::GitError;
use std::path::Path;

/// The unified patch from `before` (nothing when `None`) to `after`, two ordinary files read
/// as they are: no attribute, filter, text conversion or other program has a say. The names in
/// it are those of the two files.
pub fn diff_pair(before: Option<&Path>, after: &Path) -> Result<String, GitError> {
    let dir = after.parent().unwrap_or(Path::new("."));
    let absent = Path::new(if cfg!(windows) { "NUL" } else { "/dev/null" });
    let mut command = bare(dir, None);
    command
        .args(["-c", "core.attributesFile=", "-c", "core.quotePath=false"])
        .args(["diff", "--no-index", "--no-color", "--no-ext-diff"])
        .args(["--no-textconv", "--src-prefix=a/", "--dst-prefix=b/", "--"])
        .arg(before.unwrap_or(absent))
        .arg(after);
    let output = command.output().map_err(GitError::Spawn)?;
    // 1: they differ, or one could not be read, and then no patch comes with it.
    let differ = output.status.code() == Some(1) && !output.stdout.is_empty();
    if !output.status.success() && !differ {
        return Err(failed(&["diff".into()], &output.stderr));
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn two_files_of_no_repository_have_a_patch() {
        let dir = tempfile::tempdir().unwrap();
        let (a, b) = (dir.path().join("a"), dir.path().join("b"));
        std::fs::write(&a, "one\ntwo\n").unwrap();
        std::fs::write(&b, "one\nthree\n").unwrap();
        let patch = diff_pair(Some(&a), &b).unwrap();
        assert!(patch.contains("\n-two\n+three\n"), "{patch}");
        let made = diff_pair(None, &b).unwrap();
        assert!(made.contains("new file mode"), "{made}");
        assert!(made.contains("\n+one\n+three\n"), "{made}");
        assert_eq!(diff_pair(Some(&a), &a).unwrap(), "");
        assert!(diff_pair(Some(&dir.path().join("gone")), &b).is_err());
    }
}
