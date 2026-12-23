//! Read-only Git diffs for in-place Bash sessions and detached worktrees.

use orcharness_rpc::changes::{Changes, ChangesState, DiffLine, FileChange};
use serde_json::Value;
use std::ffi::{OsStr, OsString};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

const MAX_PATCH: usize = 1 << 20;
/// Lines kept for the whole diff, as the Kernel's `MAX_LINES`.
const MAX_LINES: usize = 20_000;

fn git(folder: &Path) -> Command {
    let mut command = crate::native::command("git");
    command
        .current_dir(folder)
        .env("GIT_OPTIONAL_LOCKS", "0")
        .args([
            "--no-pager",
            "--literal-pathspecs",
            "-c",
            "core.fsmonitor=false",
            "-c",
            "core.hooksPath=/dev/null",
        ]);
    command
}

fn head(folder: &Path) -> Result<Option<String>, String> {
    let output = git(folder)
        .args(["rev-parse", "--verify", "HEAD"])
        .output()
        .map_err(|error| error.to_string())?;
    Ok(output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).trim().to_owned()))
}

pub fn worktree(folder: &Path, id: &str) -> Result<(PathBuf, String), String> {
    let output = git(folder)
        .args(["rev-parse", "--show-toplevel"])
        .output()
        .map_err(|error| error.to_string())?;
    if !output.status.success() {
        return Err("Bash worktree placement needs a Git repository".into());
    }
    let root = String::from_utf8(output.stdout).map_err(|error| error.to_string())?;
    let root = Path::new(root.trim_end_matches('\n'));
    let base = head(root)?.ok_or("Bash worktree placement needs an initial commit")?;
    let mut siblings = root.as_os_str().to_os_string();
    siblings.push(".worktrees");
    let siblings = PathBuf::from(siblings);
    std::fs::create_dir_all(&siblings).map_err(|error| error.to_string())?;
    if !siblings.symlink_metadata().is_ok_and(|info| info.is_dir()) {
        return Err("Bash worktrees require a regular sibling directory".into());
    }
    let destination = siblings.join(format!("bash-{id}"));
    let output = git(root)
        .args(["worktree", "add", "--detach", "--quiet"])
        .arg(&destination)
        .arg(&base)
        .output()
        .map_err(|error| error.to_string())?;
    if !output.status.success() {
        return Err("Git could not create the detached Bash worktree".into());
    }
    Ok((destination, base))
}

/// Work that only this worktree holds: files not committed, or commits on no branch. A state Git
/// cannot tell counts as work.
fn unfinished(folder: &Path) -> bool {
    let empty = |args: &[&str]| {
        let output = git(folder).args(args).output();
        output.is_ok_and(|output| output.status.success() && output.stdout.is_empty())
    };
    let refs = ["--not", "--branches", "--remotes", "--tags"];
    !empty(&["status", "--porcelain", "--untracked-files=all"])
        || !empty(&[&["rev-list", "--max-count=1", "HEAD"], &refs[..]].concat())
}

/// Removes the worktree that `worktree` made for the session `id`, and nothing else: a record
/// that names another folder is refused. The project, its branches and its commits stay. One
/// that holds unfinished work stays too, for its owner to look at: `false` then.
pub fn remove_worktree(project: &Path, folder: &Path, id: &OsStr) -> Result<bool, String> {
    let mut name = OsString::from("bash-");
    name.push(id);
    let siblings = folder.parent().filter(|dir| {
        folder.file_name() == Some(&name)
            && dir.to_string_lossy().ends_with(".worktrees")
            && !project.starts_with(folder)
    });
    let siblings = siblings.ok_or("this folder is not a Bash worktree")?;
    if folder.is_dir() && unfinished(folder) {
        return Ok(false);
    }
    let known = project.is_dir();
    if known {
        // Refused when Git no longer knows the folder: it is removed below.
        let _ = git(project)
            .args(["worktree", "remove", "--force"])
            .arg(folder)
            .output();
    }
    crate::daemon::remove_dir(folder)?;
    if known {
        let _ = git(project).args(["worktree", "prune"]).output();
    }
    // Only once empty.
    let _ = std::fs::remove_dir(siblings);
    Ok(true)
}

fn empty(folder: &Path) -> Changes {
    Changes {
        state: ChangesState::Ready,
        repo: folder.display().to_string(),
        base: String::new(),
        checkpoint: None,
        applied: None,
        apply_recovery: None,
        files: Vec::new(),
        truncated: false,
    }
}

/// A folder without a repository: nothing to compare.
pub fn none(folder: &Path) -> Result<Value, String> {
    serde_json::to_value(empty(folder)).map_err(|error| error.to_string())
}

pub fn read(folder: &Path) -> Result<Value, String> {
    let mut result = empty(folder);
    if !folder.is_dir() {
        result.state = ChangesState::FolderMissing;
        return serde_json::to_value(result).map_err(|error| error.to_string());
    }
    // Folder mode also accepts ordinary directories. Only skip Git when
    // every ancestor is known to lack a marker. A .git file can name a
    // worktree, and unreadable or damaged metadata must still report errors.
    if folder.ancestors().all(|dir| {
        matches!(dir.join(".git").symlink_metadata(), Err(e) if e.kind() == std::io::ErrorKind::NotFound)
    }) {
        return none(folder);
    }
    result.base = head(folder)?.unwrap_or_default();
    let (listed, truncated) = capture(
        git(folder).args(["status", "--porcelain=v1", "-z", "--no-renames", "-uall"]),
        MAX_PATCH,
        false,
    )?;
    result.truncated = truncated;
    let mut remaining = MAX_LINES;
    for row in listed
        .split_inclusive(|&byte| byte == 0)
        .filter(|row| row.last() == Some(&0))
    {
        let Ok(line) = std::str::from_utf8(&row[..row.len() - 1]) else {
            result.truncated = true;
            continue;
        };
        let Some(path) = line.get(3..) else {
            continue;
        };
        let relative = Path::new(path);
        if relative
            .components()
            .any(|part| !matches!(part, std::path::Component::Normal(_)))
            || relative
                .file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name == ".env" || name.starts_with(".env."))
        {
            continue;
        }
        let untracked = line.starts_with("??");
        let mut file = FileChange {
            path: path.into(),
            status: if untracked || line.starts_with('A') {
                "A"
            } else if line[..2].contains('D') {
                "D"
            } else {
                "M"
            }
            .into(),
            add: 0,
            del: 0,
            binary: false,
            lines: Vec::new(),
        };
        if remaining > 0 {
            let mut patch = git(folder);
            patch.args(["diff", "--no-ext-diff", "--no-textconv", "--no-color"]);
            if untracked {
                patch.args(["--no-index", "--", "/dev/null", path]);
            } else {
                if result.base.is_empty() {
                    patch.arg("--cached");
                } else {
                    patch.arg("HEAD");
                }
                patch.args(["--", path]);
            }
            let (bytes, clipped) = capture(&mut patch, MAX_PATCH, untracked)?;
            result.truncated |= clipped;
            parse_patch(
                &mut file,
                &String::from_utf8_lossy(&bytes),
                &mut remaining,
                &mut result.truncated,
            );
        } else {
            result.truncated = true;
        }
        result.files.push(file);
        if result.files.len() == 500 {
            result.truncated = true;
            break;
        }
    }
    serde_json::to_value(result).map_err(|error| error.to_string())
}

fn capture(
    command: &mut Command,
    limit: usize,
    allow_difference: bool,
) -> Result<(Vec<u8>, bool), String> {
    let mut child = command
        .stdout(Stdio::piped())
        .spawn()
        .map_err(|error| error.to_string())?;
    let mut bytes = Vec::new();
    child
        .stdout
        .take()
        .expect("piped output")
        .take((limit + 1) as u64)
        .read_to_end(&mut bytes)
        .map_err(|error| error.to_string())?;
    let status = child.wait().map_err(|error| error.to_string())?;
    let clipped = bytes.len() > limit;
    bytes.truncate(limit);
    if !clipped && !status.success() && !(allow_difference && status.code() == Some(1)) {
        return Err("Git could not read Bash changes".into());
    }
    Ok((bytes, clipped))
}

fn parse_patch(file: &mut FileChange, patch: &str, remaining: &mut usize, truncated: &mut bool) {
    let mut hunk = None;
    for line in patch.lines() {
        if line.starts_with("Binary files ") {
            file.binary = true;
        }
        if let Some(header) = line.strip_prefix("@@ ") {
            let mut ranges = header.split_whitespace();
            let start = |range: &str| range.get(1..)?.split(',').next()?.parse::<u32>().ok();
            hunk = ranges
                .next()
                .and_then(start)
                .zip(ranges.next().and_then(start));
        } else if let Some((a, b)) = &mut hunk
            && let Some(kind) = line.as_bytes().first()
        {
            let (left, right) = match kind {
                b'+' => {
                    file.add += 1;
                    *b += 1;
                    (None, Some(*b - 1))
                }
                b'-' => {
                    file.del += 1;
                    *a += 1;
                    (Some(*a - 1), None)
                }
                b' ' => {
                    *a += 1;
                    *b += 1;
                    (Some(*a - 1), Some(*b - 1))
                }
                _ => continue,
            };
            if *remaining == 0 {
                *truncated = true;
                continue;
            }
            *remaining -= 1;
            file.lines.push(DiffLine {
                a: left,
                b: right,
                kind: (*kind as char).to_string(),
                text: line[1..].into(),
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn only_a_worktree_made_for_the_session_is_removed() {
        let base = std::env::temp_dir().join(format!("ob-remove-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let project = base.join("project");
        let theirs = base.join("project.worktrees/bash-other");
        let elsewhere = base.join("documents/bash-mine");
        for dir in [&project, &theirs, &elsewhere] {
            std::fs::create_dir_all(dir).unwrap();
        }
        for folder in [&project, &theirs, &elsewhere] {
            assert!(remove_worktree(&project, folder, "mine".as_ref()).is_err());
            assert!(folder.is_dir());
        }
        std::fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn a_plain_folder_has_no_diff_but_a_broken_repository_still_fails() {
        let root = std::env::temp_dir().join(crate::os::uuid().unwrap());
        fs::create_dir(&root).unwrap();
        let folder = root.join("project");
        fs::create_dir(&folder).unwrap();
        fs::write(folder.join("file.txt"), "first line\n").unwrap();
        assert_eq!(read(&folder).unwrap(), none(&folder).unwrap());

        // A linked worktree has a .git file, not a directory.
        let metadata = root.join("metadata");
        let init = git(&folder)
            .args(["init", "--quiet", "--separate-git-dir"])
            .arg(&metadata)
            .status()
            .unwrap();
        assert!(init.success());
        assert!(folder.join(".git").is_file());
        assert_eq!(read(&folder).unwrap()["files"][0]["path"], "file.txt");
        let nested = folder.join("nested");
        fs::create_dir(&nested).unwrap();
        assert!(
            git(&folder)
                .args(["add", "file.txt"])
                .status()
                .unwrap()
                .success()
        );
        assert_eq!(read(&nested).unwrap()["files"][0]["path"], "file.txt");
        fs::write(folder.join(".git"), "gitdir: missing\n").unwrap();
        assert!(read(&folder).is_err());
        assert!(read(&nested).is_err());
        fs::remove_dir_all(&root).unwrap();
    }
}
