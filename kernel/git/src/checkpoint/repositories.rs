//! A nested repository is a boundary even in a private history whose index
//! does not contain a gitlink for it.
use super::Omitted;
use crate::command::git_raw;
use crate::worktree::path_of_bytes;
use crate::GitError;
use std::collections::{HashMap, HashSet};
use std::io::ErrorKind;
use std::path::Path;

fn conflict() -> GitError {
    GitError::Failed {
        command: "checkpoint".into(),
        stderr: "a path of the parent overlaps a nested repository: nothing is done".into(),
    }
}

/// A tracked directory can have become a repository since the last checkpoint.
/// In this case even `ls-files --others` would descend into it. Check once per
/// directory, parent first, without following a symlink.
pub(super) fn check_index(dir: &Path, entries: &[u8]) -> Result<(), GitError> {
    let mut checked = HashMap::new();
    for entry in entries.split(|b| *b == 0) {
        if let Some(tab) = entry.iter().position(|b| *b == b'\t') {
            check_parents(dir, &entry[tab + 1..], &mut checked)?;
        }
    }
    Ok(())
}

fn check_parents<'a>(
    dir: &Path,
    name: &'a [u8],
    checked: &mut HashMap<&'a [u8], bool>,
) -> Result<bool, GitError> {
    for (i, _) in name.iter().enumerate().filter(|(_, b)| **b == b'/') {
        let path = &name[..i];
        let folder = match checked.get(path) {
            Some(folder) => *folder,
            None => {
                let folder = ordinary_folder(&dir.join(path_of_bytes(path)))?;
                checked.insert(path, folder);
                folder
            }
        };
        if !folder {
            return Ok(false);
        }
    }
    Ok(true)
}

fn ordinary_folder(path: &Path) -> Result<bool, GitError> {
    match path.symlink_metadata() {
        Ok(info) if info.is_dir() => match path.join(".git").symlink_metadata() {
            Err(error) if error.kind() == ErrorKind::NotFound => Ok(true),
            _ => Err(conflict()),
        },
        Ok(_) => Ok(false),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(false),
        Err(error) => Err(GitError::Failed {
            command: "checkpoint".into(),
            stderr: format!("cannot verify a directory before capture: {error}"),
        }),
    }
}

/// In a Git worktree a newly added submodule with a commit is part of the task,
/// as one gitlink. Ask only the parent to record its pointer, just as for known
/// submodules. In a private history a nested repository belongs to the user.
/// An unborn checkout has no pointer to record in either case.
pub(super) fn separate(
    dir: &Path,
    envs: &[(&str, &std::ffi::OsStr)],
    others: &[u8],
    recorded: &mut Vec<Vec<u8>>,
) -> Result<Vec<Vec<u8>>, GitError> {
    let mut omitted = Vec::new();
    let private = crate::command::own_git_dir(dir).is_some();
    for path in others
        .split(|b| *b == 0)
        .filter_map(|path| path.strip_suffix(b"/"))
        .filter(|path| !path.is_empty())
    {
        if !private {
            let mut parent = crate::command::command(dir)?;
            parent.envs(envs.iter().copied());
            let input = [path, b"\0"].concat();
            match crate::entries::fed(parent, &["update-index", "--add", "-z", "--stdin"], &input) {
                Ok(_) => {
                    recorded.push(path.to_vec());
                    continue;
                }
                // Git in the C locale reports a folder without a commit in
                // exactly this way. Index / I/O errors must still abort.
                Err(GitError::Failed { stderr, .. })
                    if stderr.lines().next().is_some_and(|s| {
                        s.ends_with(": is a directory - add files inside instead")
                    }) => {}
                Err(error) => return Err(error),
            }
        }
        omitted.push(path.to_vec());
    }
    Ok(omitted)
}

impl Omitted {
    /// A reset may also replace a folder above a repository with a file.
    /// Test the changed names on disk so case and Unicode aliases on macOS
    /// obey the same rules as the actual checkout.
    pub(crate) fn check_target(
        &self,
        dir: &Path,
        backup: &str,
        target: &str,
    ) -> Result<(), GitError> {
        let changed = git_raw(
            dir,
            [
                "diff-tree",
                "-r",
                "--raw",
                "--no-renames",
                "--no-commit-id",
                "-z",
                backup,
                target,
                "--",
            ],
        )?;
        let mut checked = HashMap::new();
        let mut parents = HashSet::new();
        for nested in &self.repositories {
            let path = path_of_bytes(nested);
            for parent in path
                .ancestors()
                .skip(1)
                .filter(|p| !p.as_os_str().is_empty())
            {
                parents.insert(
                    orcharness_kernel_platform::canonicalize(dir.join(parent))
                        .map_err(|_| conflict())?,
                );
            }
        }
        let mut fields = changed.split(|b| *b == 0);
        while let Some(meta) = fields.next().filter(|v| !v.is_empty()) {
            let file = fields
                .next()
                .filter(|v| !v.is_empty())
                .ok_or_else(conflict)?;
            // Changing the pointer of a tracked submodule never checks it out.
            if meta.starts_with(b":160000 160000 ") {
                continue;
            }
            if !check_parents(dir, file, &mut checked)? {
                continue;
            }
            let path = dir.join(path_of_bytes(file));
            if ordinary_folder(&path)?
                && !parents.is_empty()
                && parents.contains(
                    &orcharness_kernel_platform::canonicalize(&path).map_err(|_| conflict())?,
                )
            {
                return Err(conflict());
            }
        }
        Ok(())
    }
}
