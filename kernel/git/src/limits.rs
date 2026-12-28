//! Metadata checks before Git hashes a worker snapshot or builds a patch.

use crate::command::{command, command_direct, failed, git};
use crate::worktree::path_of_bytes;
use crate::{GitError, Worktree};
use std::borrow::BorrowMut;
use std::collections::BTreeMap;
use std::ffi::OsString;
use std::io::{Read, Seek, Write};
use std::path::Path;
use std::process::{Command, Stdio};

const MIB: u64 = 1024 * 1024;
const MAX_FILE_BYTES: u64 = 64 * MIB;
const MAX_SNAPSHOT_BYTES: u64 = 2048 * MIB;
const MAX_PATCH_INPUT_BYTES: u64 = 256 * MIB;
const MAX_FILES: usize = 20_000;

#[derive(Default)]
struct Sizes {
    count: usize,
    bytes: u64,
    largest: Vec<(u64, String)>,
}

impl Sizes {
    fn add(&mut self, size: u64, path: String) {
        self.count += 1;
        self.bytes = self.bytes.saturating_add(size);
        self.largest.push((size, path));
        self.largest.sort_unstable_by(|a, b| b.cmp(a));
        self.largest.truncate(3);
    }

    fn check(&self, command: &str, max_bytes: u64) -> Result<(), GitError> {
        if self.count <= MAX_FILES
            && self.bytes <= max_bytes
            && self
                .largest
                .first()
                .is_none_or(|(size, _)| *size <= MAX_FILE_BYTES)
        {
            return Ok(());
        }
        let files = self
            .largest
            .iter()
            .map(|(bytes, path)| format!("{path} ({bytes} bytes)"))
            .collect::<Vec<_>>()
            .join(", ");
        Err(GitError::Failed {
            command: command.into(),
            stderr: format!("size limit exceeded; largest files: {files}"),
        })
    }
}

impl Worktree {
    /// What a worker freeze could hash, excluding untracked files Git ignores.
    pub fn check_worker_snapshot_size(&self) -> Result<(), GitError> {
        let scratch = tempfile::tempdir().map_err(GitError::Spawn)?;
        let index = scratch.path().join("index");
        let checkpoint = self
            .commit_of(&self.checkpoint_ref)
            .unwrap_or_else(|_| self.base.clone());
        git(
            &self.path,
            ["read-tree", &checkpoint],
            &[("GIT_INDEX_FILE", index.as_os_str())],
        )?;
        let args = [
            "ls-files",
            "-z",
            "--cached",
            "--others",
            "--exclude-standard",
            "--deduplicate",
        ];
        let result = command(&self.path)?
            .env("GIT_INDEX_FILE", index)
            .args(args)
            .output()
            .map_err(GitError::Spawn)?;
        if !result.status.success() {
            return Err(failed(&args.map(OsString::from), &result.stderr));
        }
        let mut sizes = Sizes::default();
        for path in result
            .stdout
            .split(|byte| *byte == 0)
            .filter(|path| !path.is_empty())
        {
            let path = path_of_bytes(path);
            match self.path.join(&path).symlink_metadata() {
                Ok(meta) if !meta.is_dir() => {
                    if !crate::is_attachment_path(&path.to_string_lossy()) {
                        sizes.add(meta.len(), path.display().to_string());
                    }
                }
                Ok(_) => {}
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => return Err(GitError::Spawn(error)),
            }
        }
        sizes.check("snapshot", MAX_SNAPSHOT_BYTES)
    }
}

/// Size of the changed blobs on both sides, since the diff may read either.
pub(crate) fn check_patch_size(repo: &Path, from: &str, to: &str) -> Result<(), GitError> {
    let args = [
        "diff",
        "--raw",
        "--no-abbrev",
        "-z",
        "--no-renames",
        "--no-ext-diff",
        "--no-textconv",
        from,
        to,
        "--",
    ];
    let changes = command_direct(repo)?
        .args(args)
        .output()
        .map_err(GitError::Spawn)?;
    if !changes.status.success() {
        return Err(failed(&args.map(OsString::from), &changes.stderr));
    }
    let malformed = || GitError::Failed {
        command: "diff sizes".into(),
        stderr: "cannot read the size of the changed Git blobs".into(),
    };
    let mut objects = BTreeMap::<&str, Vec<&[u8]>>::new();
    let mut paths = BTreeMap::<&[u8], u64>::new();
    let mut entries = changes.stdout.split(|byte| *byte == 0);
    while let Some(header) = entries.next() {
        if header.is_empty() {
            break;
        }
        let path = entries.next().ok_or_else(malformed)?;
        let fields: Vec<_> = std::str::from_utf8(header)
            .map_err(|_| malformed())?
            .trim_start_matches(':')
            .split_ascii_whitespace()
            .collect();
        let [before_mode, after_mode, before, after, _] = fields.as_slice() else {
            return Err(malformed());
        };
        paths.insert(path, 0);
        for (mode, id) in [(*before_mode, *before), (*after_mode, *after)] {
            if matches!(mode, "100644" | "100755" | "120000") {
                objects.entry(id).or_default().push(path);
            }
        }
    }
    let mut input = tempfile::tempfile().map_err(GitError::Spawn)?;
    for id in objects.keys() {
        writeln!(input, "{id}").map_err(GitError::Spawn)?;
    }
    input.rewind().map_err(GitError::Spawn)?;
    let args = ["cat-file", "--batch-check=%(objectsize)"];
    let result = command_direct(repo)?
        .args(args)
        .stdin(input)
        .output()
        .map_err(GitError::Spawn)?;
    if !result.status.success() {
        return Err(failed(&args.map(OsString::from), &result.stderr));
    }
    let result = String::from_utf8_lossy(&result.stdout);
    if result.lines().count() != objects.len() {
        return Err(malformed());
    }
    let mut largest_blob = 0;
    for (size, entries) in result.lines().zip(objects.values()) {
        let size: u64 = size.parse().map_err(|_| malformed())?;
        largest_blob = largest_blob.max(size);
        for path in entries {
            let total = paths.get_mut(path).expect("path belongs to the diff");
            *total = total.saturating_add(size);
        }
    }
    let mut sizes = Sizes::default();
    for (path, size) in paths {
        sizes.add(size, path_of_bytes(path).display().to_string());
    }
    if largest_blob <= MAX_FILE_BYTES
        && sizes.count <= MAX_FILES
        && sizes.bytes <= MAX_PATCH_INPUT_BYTES
    {
        return Ok(());
    }
    sizes.check("diff", MAX_PATCH_INPUT_BYTES)
}

/// Reads at most one byte past the limit so the caller can report truncation.
pub(crate) fn bounded_stdout(
    mut command: impl BorrowMut<Command>,
    args: &[&str],
    limit: usize,
) -> Result<(Vec<u8>, bool), GitError> {
    let mut stderr = tempfile::tempfile().map_err(GitError::Spawn)?;
    let mut child = command
        .borrow_mut()
        .args(args)
        .stdout(Stdio::piped())
        .stderr(stderr.try_clone().map_err(GitError::Spawn)?)
        .spawn()
        .map_err(GitError::Spawn)?;
    let mut bytes = Vec::new();
    let stdout = child.stdout.take().expect("stdout is piped");
    let read = stdout.take(limit as u64 + 1).read_to_end(&mut bytes);
    let truncated = bytes.len() > limit;
    if truncated || read.is_err() {
        let _ = child.kill();
    }
    let status = child.wait().map_err(GitError::Spawn)?;
    read.map_err(GitError::Spawn)?;
    if !truncated && !status.success() {
        let mut error = Vec::new();
        stderr.rewind().map_err(GitError::Spawn)?;
        stderr
            .take(4096)
            .read_to_end(&mut error)
            .map_err(GitError::Spawn)?;
        let args: Vec<OsString> = args.iter().map(OsString::from).collect();
        return Err(failed(&args, &error));
    }
    bytes.truncate(limit);
    Ok((bytes, truncated))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::init_repo;

    #[test]
    fn a_worker_preview_reads_at_most_the_requested_bytes() {
        let dir = tempfile::tempdir().unwrap();
        let repo = init_repo(dir.path());
        let worktree =
            Worktree::create(&repo, &dir.path().join("worker"), "worker", "HEAD").unwrap();
        let scratch = tempfile::tempdir().unwrap();
        std::fs::write(
            worktree.path.join("patch.txt"),
            "a line to preview\n".repeat(10_000),
        )
        .unwrap();
        let to = worktree
            .checkpoint("worker changes", scratch.path())
            .unwrap()
            .commit;
        let (files, patch, truncated) =
            crate::worker_diff_preview(&repo, &worktree.base, &to, 256).unwrap();
        assert!(truncated);
        assert!(files.contains("patch.txt"));
        assert_eq!(patch.len(), 256);
        assert!(patch.contains("a line to preview"));
    }
}
