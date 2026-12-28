//! What git sees in a worktree, for search: the files of the worktree (tracked
//! and untracked, minus ignored), the files changed since a commit, the tree of
//! a commit and its blobs. Paths are relative to the worktree root; a path that
//! is not UTF-8 is counted in `skipped`, never mangled.
use super::{failed, git, git_raw, GitError};
use crate::command::plain;
use std::collections::HashSet;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::Stdio;

/// A listing of Git paths usable by the search index.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Listing {
    /// Sorted, without duplicates.
    pub paths: Vec<String>,
    /// Paths that are not valid UTF-8.
    pub skipped: usize,
}

fn split_paths(raw: &[u8], listing: &mut Listing) {
    for part in raw.split(|b| *b == 0).filter(|p| !p.is_empty()) {
        match std::str::from_utf8(part) {
            Ok(path) => listing.paths.push(path.to_owned()),
            Err(_) => listing.skipped += 1,
        }
    }
}

fn finish(mut listing: Listing) -> Listing {
    listing.paths.sort_unstable();
    listing.paths.dedup();
    listing
}

/// A checkout as search needs it: its root, the shared git directory (where
/// indexes are keyed) and the commit it stands on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Checkout {
    /// Absolute root path of the checkout.
    pub root: PathBuf,
    /// Absolute Git common directory shared by linked worktrees.
    pub common_dir: PathBuf,
    /// Full object ID of the commit currently checked out.
    pub head: String,
}

/// Resolves the checkout containing `dir`, requiring a committed HEAD.
pub fn checkout(dir: &Path) -> Result<Checkout, GitError> {
    let absolute = |args: &[&str]| git(dir, args, &[]).map(crate::resolved);
    Ok(Checkout {
        root: absolute(&["rev-parse", "--show-toplevel"])?,
        common_dir: absolute(&["rev-parse", "--path-format=absolute", "--git-common-dir"])?,
        head: git(dir, ["rev-parse", "--verify", "HEAD^{commit}"], &[])?,
    })
}

/// Every file git would show: tracked, plus untracked that no ignore rule
/// excludes. Tracked files missing from the disk are still listed.
pub fn list(worktree: &Path) -> Result<Listing, GitError> {
    let raw = git_raw(
        worktree,
        [
            "ls-files",
            "-z",
            "--cached",
            "--others",
            "--exclude-standard",
            "--deduplicate",
        ],
    )?;
    let mut listing = Listing::default();
    split_paths(&raw, &mut listing);
    Ok(finish(listing))
}

/// Files whose content may differ from `commit`: tracked changes (deleted
/// included) and untracked files that are not ignored. A superset is fine.
pub fn changed_since(worktree: &Path, commit: &str) -> Result<Listing, GitError> {
    let mut listing = Listing::default();
    let diff = git_raw(
        worktree,
        [
            "diff",
            "--name-only",
            "-z",
            "--no-renames",
            "--no-ext-diff",
            "--no-textconv",
            // A submodule is a folder the task writes: git starts nothing in it.
            "--ignore-submodules=all",
            commit,
            "--",
        ],
    )?;
    split_paths(&diff, &mut listing);
    let untracked = git_raw(
        worktree,
        ["ls-files", "-z", "--others", "--exclude-standard"],
    )?;
    split_paths(&untracked, &mut listing);
    Ok(finish(listing))
}

/// A regular file stored in a Git commit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TreeFile {
    /// UTF-8 path relative to the root of the tree.
    pub path: String,
    /// Full object ID of the blob containing the file bytes.
    pub oid: String,
}

/// Regular files of `commit` (symlinks and submodules left out), by path.
pub fn tree(dir: &Path, commit: &str) -> Result<(Vec<TreeFile>, usize), GitError> {
    let raw = git_raw(dir, ["ls-tree", "-r", "-z", "--full-tree", commit])?;
    let (mut files, mut skipped) = (Vec::new(), 0);
    for entry in raw.split(|b| *b == 0).filter(|p| !p.is_empty()) {
        // "<mode> SP <type> SP <oid> TAB <path>"
        let Some(tab) = entry.iter().position(|b| *b == b'\t') else {
            continue;
        };
        let head = String::from_utf8_lossy(&entry[..tab]);
        let mut fields = head.split(' ');
        let (Some(mode), Some(kind), Some(oid)) = (fields.next(), fields.next(), fields.next())
        else {
            continue;
        };
        if kind != "blob" || !matches!(mode, "100644" | "100755") {
            continue;
        }
        match std::str::from_utf8(&entry[tab + 1..]) {
            Ok(path) => files.push(TreeFile {
                path: path.to_owned(),
                oid: oid.to_owned(),
            }),
            Err(_) => skipped += 1,
        }
    }
    files.sort_by(|a, b| a.path.cmp(&b.path));
    Ok((files, skipped))
}

/// Streams blobs through one `git cat-file --batch`, in the order given;
/// `each` returns `false` to stop early. Raw object content: no smudge or
/// eol filter runs (no repository code).
pub fn read_blobs(
    dir: &Path,
    oids: &[String],
    mut each: impl FnMut(usize, Vec<u8>) -> bool,
) -> Result<(), GitError> {
    let args = ["cat-file", "--batch"];
    // Kept for the whole reading, which starts nothing.
    let mut child = plain(dir)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(GitError::Spawn)?;
    let mut stdin = child.stdin.take().expect("piped stdin");
    let input: Vec<u8> = oids
        .iter()
        .flat_map(|oid| format!("{oid}\n").into_bytes())
        .collect();
    // A separate writer: git answers while we still send, pipes never fill up.
    let writer = std::thread::spawn(move || stdin.write_all(&input));
    let mut out = BufReader::with_capacity(1 << 20, child.stdout.take().expect("piped stdout"));
    let mut header = Vec::new();
    let mut result = Ok(());
    let mut stopped = false;
    for index in 0..oids.len() {
        header.clear();
        match out.read_until(b'\n', &mut header) {
            Ok(0) => {
                result = Err(GitError::Failed {
                    command: "cat-file --batch".into(),
                    stderr: "unexpected end of output".into(),
                });
                break;
            }
            Ok(_) => {}
            Err(error) => {
                result = Err(GitError::Spawn(error));
                break;
            }
        }
        let text = String::from_utf8_lossy(&header);
        let fields: Vec<&str> = text.trim_end().split(' ').collect();
        let size = match fields.as_slice() {
            [_, "blob", size] => size.parse::<usize>().ok(),
            _ => None,
        };
        let Some(size) = size else {
            result = Err(GitError::Failed {
                command: "cat-file --batch".into(),
                stderr: format!("unexpected header: {}", text.trim_end()),
            });
            break;
        };
        let mut content = vec![0; size + 1];
        if let Err(error) = out.read_exact(&mut content) {
            result = Err(GitError::Spawn(error));
            break;
        }
        content.pop();
        if !each(index, content) {
            stopped = true;
            break;
        }
    }
    drop(out);
    if result.is_err() || stopped {
        // Stop git early; it would otherwise block on a full pipe.
        let _ = child.kill();
    }
    let _ = writer.join();
    let output = child.wait_with_output().map_err(GitError::Spawn)?;
    if result.is_ok() && !stopped && !output.status.success() {
        return Err(failed(
            &args.iter().map(Into::into).collect::<Vec<_>>(),
            &output.stderr,
        ));
    }
    result
}

/// Which of `paths` git ignores. Tracked files are never reported ignored.
pub fn ignored(worktree: &Path, paths: &[String]) -> Result<HashSet<String>, GitError> {
    if paths.is_empty() {
        return Ok(HashSet::new());
    }
    let args = ["check-ignore", "-z", "--stdin"];
    let mut child = plain(worktree)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(GitError::Spawn)?;
    let mut stdin = child.stdin.take().expect("piped stdin");
    let input: Vec<u8> = paths.iter().flat_map(|p| p.bytes().chain([0])).collect();
    let writer = std::thread::spawn(move || stdin.write_all(&input));
    let output = child.wait_with_output().map_err(GitError::Spawn)?;
    let _ = writer.join();
    // Exit 1 means "nothing ignored".
    if !matches!(output.status.code(), Some(0 | 1)) {
        return Err(failed(
            &args.iter().map(Into::into).collect::<Vec<_>>(),
            &output.stderr,
        ));
    }
    let mut listing = Listing::default();
    split_paths(&output.stdout, &mut listing);
    Ok(listing.paths.into_iter().collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::init_repo;
    use crate::Worktree;

    /// A submodule of the base commit is a folder of the worktree: the task can
    /// make it a repository of its own, whose configuration git would follow.
    #[test]
    fn a_submodule_rewritten_in_the_worktree_runs_nothing() {
        let slashes = |path: &Path| path.to_string_lossy().replace('\\', "/");
        let run = |dir: &Path, args: &[&str]| {
            let done = std::process::Command::new("git")
                .arg("-C")
                .arg(dir)
                .args(["-c", "user.name=t", "-c", "user.email=t@t"])
                .args(args)
                .output()
                .unwrap();
            assert!(done.status.success(), "{args:?}");
        };
        let dir = tempfile::tempdir().unwrap();
        let repo = init_repo(dir.path());
        let module = repo.join("sub");
        std::fs::create_dir_all(&module).unwrap();
        run(&module, &["init", "-q"]);
        std::fs::write(module.join("a.txt"), "a\n").unwrap();
        run(&module, &["add", "."]);
        run(&module, &["commit", "-q", "-m", "sub"]);
        run(&repo, &["add", "sub"]);
        run(&repo, &["commit", "-q", "-m", "with a submodule"]);
        let wt = Worktree::create(&repo, &dir.path().join("wt"), "t-1", "HEAD").unwrap();

        // What a cell can write: the same commit, a changed file and a filter.
        // A guard: git 2.55 does not run it from here, and must never start to.
        let own = wt.path.join("sub");
        let ran = dir.path().join("ran");
        run(&own, &["init", "-q"]);
        run(&own, &["pull", "-q", &slashes(&module), "HEAD"]);
        std::fs::write(own.join("a.txt"), "changed\n").unwrap();
        let filter = format!("touch '{}'; cat", slashes(&ran));
        run(&own, &["config", "filter.own.clean", &filter]);
        std::fs::write(own.join(".git/info/attributes"), "* filter=own").unwrap();

        changed_since(&wt.path, &wt.base).unwrap();
        list(&wt.path).unwrap();
        assert!(!ran.exists(), "the configuration of the submodule ran");
    }

    #[test]
    fn listings_follow_what_git_sees() {
        let dir = tempfile::tempdir().unwrap();
        let repo = init_repo(dir.path());
        let wt = Worktree::create(&repo, &dir.path().join("wt"), "t-1", "HEAD").unwrap();
        let root = &wt.path;
        std::fs::write(root.join("new.py"), "x = 1\n").unwrap();
        std::fs::create_dir_all(root.join("ignored")).unwrap();
        std::fs::write(root.join("ignored/cache"), "x").unwrap();
        std::fs::write(root.join("README.md"), "changé\n").unwrap();

        let found = checkout(&root.join("ignored")).unwrap();
        assert_eq!(
            found.root,
            orcharness_kernel_platform::canonicalize(root).unwrap()
        );
        assert_eq!(found.head, wt.base);
        assert_eq!(found.common_dir, wt.common_dir().unwrap());

        let all = list(root).unwrap();
        assert_eq!(all.paths, [".gitignore", "README.md", "new.py"]);
        let changed = changed_since(root, &wt.base).unwrap();
        assert_eq!(changed.paths, ["README.md", "new.py"]);

        std::fs::remove_file(root.join("README.md")).unwrap();
        assert_eq!(
            changed_since(root, &wt.base).unwrap().paths,
            ["README.md", "new.py"]
        );
        // Still tracked, so still listed; reading it will fail and skip it.
        assert!(list(root).unwrap().paths.contains(&"README.md".to_owned()));

        let ignored = ignored(
            root,
            &["ignored/cache".into(), "new.py".into(), "README.md".into()],
        )
        .unwrap();
        assert_eq!(ignored, HashSet::from(["ignored/cache".to_owned()]));
        assert!(super::ignored(root, &["new.py".into()]).unwrap().is_empty());
    }

    #[test]
    fn blobs_of_the_base_commit_are_read_in_order() {
        let dir = tempfile::tempdir().unwrap();
        let repo = init_repo(dir.path());
        let wt = Worktree::create(&repo, &dir.path().join("wt"), "t-1", "HEAD").unwrap();
        // The worktree changes; the commit does not.
        std::fs::write(wt.path.join("README.md"), "changé\n").unwrap();
        let (files, skipped) = tree(&wt.path, &wt.base).unwrap();
        assert_eq!(skipped, 0);
        let paths: Vec<&str> = files.iter().map(|f| f.path.as_str()).collect();
        assert_eq!(paths, [".gitignore", "README.md"]);
        let oids: Vec<String> = files.iter().map(|f| f.oid.clone()).collect();
        let mut seen = Vec::new();
        read_blobs(&wt.path, &oids, |i, content| {
            seen.push((i, content));
            true
        })
        .unwrap();
        assert_eq!(
            seen,
            [(0, b"ignored/\n".to_vec()), (1, b"bonjour\n".to_vec())]
        );
        let mut first = 0;
        read_blobs(&wt.path, &oids, |_, _| {
            first += 1;
            false
        })
        .unwrap();
        assert_eq!(first, 1, "stops when asked");
        assert!(read_blobs(&wt.path, &["0".repeat(40)], |_, _| true).is_err());
    }
}
