//! Files one by one: what differs between two checkpoints with the exact blobs, a tree with
//! only some of its files changed, and what git would not give back byte for byte.

use crate::checkpoint::IDENTITY;
use crate::command::{command, failed, git, git_raw};
use crate::worktree::Worktree;
use crate::GitError;
use std::borrow::BorrowMut;
use std::collections::BTreeSet;
use std::ffi::{OsStr, OsString};
use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};

/// What a path holds in a tree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Side {
    /// `100644`, `100755`, `120000` (a link) or `160000` (a repository of its own).
    pub mode: String,
    /// Its blob.
    pub id: String,
}

/// One path that differs between two trees, renames shown as a removal and an addition.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    /// Relative to the root of the tree; approximate unless [`Self::named`].
    pub path: String,
    /// The path is UTF-8: `path` is exactly it.
    pub named: bool,
    /// In the first tree.
    pub before: Option<Side>,
    /// In the second one.
    pub after: Option<Side>,
}

/// What git prints once given `input`.
pub(crate) fn fed(
    mut command: impl BorrowMut<Command>,
    args: &[&str],
    input: &[u8],
) -> Result<Vec<u8>, GitError> {
    let mut child = command
        .borrow_mut()
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(GitError::Spawn)?;
    let mut pipe = child.stdin.take().expect("piped stdin");
    let output = std::thread::scope(|scope| {
        // Git may answer before it has read everything; one that reads nothing says why.
        scope.spawn(move || pipe.write_all(input));
        child.wait_with_output()
    })
    .map_err(GitError::Spawn)?;
    if !output.status.success() {
        let args: Vec<OsString> = args.iter().map(OsString::from).collect();
        return Err(failed(&args, &output.stderr));
    }
    Ok(output.stdout)
}

fn side(mode: &str, id: &str) -> Option<Side> {
    (mode != "000000").then(|| Side {
        mode: mode.to_owned(),
        id: id.to_owned(),
    })
}

/// The lines `update-index -z --index-info` reads: removals first, so that a file may take
/// the place of a folder.
pub(crate) fn index_info(sides: &[(String, Option<Side>)]) -> Vec<u8> {
    let known = sides.iter().find_map(|(_, side)| side.as_ref());
    let none = "0".repeat(known.map_or(40, |side| side.id.len()));
    let (gone, there): (Vec<_>, Vec<_>) = sides.iter().partition(|(_, side)| side.is_none());
    let mut lines = Vec::new();
    for (path, side) in gone.into_iter().chain(there) {
        let (mode, id) = match side {
            Some(side) => (side.mode.as_str(), side.id.as_str()),
            None => ("0", none.as_str()),
        };
        lines.extend_from_slice(format!("{mode} {id}\t{path}").as_bytes());
        lines.push(0);
    }
    lines
}

impl Worktree {
    /// What differs from `before` to `after`, two commits or trees of this task's repository.
    pub fn entries_between(&self, before: &str, after: &str) -> Result<Vec<Entry>, GitError> {
        let raw = git_raw(
            &self.path,
            [
                "diff-tree",
                "-r",
                "-z",
                "--raw",
                "--no-renames",
                "--no-abbrev",
                before,
                after,
            ],
        )?;
        let unexpected = || GitError::Failed {
            command: "diff-tree".into(),
            stderr: "unexpected output".into(),
        };
        let mut fields = raw.split(|byte| *byte == 0);
        let mut entries = Vec::new();
        while let Some(head) = fields.next().filter(|head| !head.is_empty()) {
            let head = std::str::from_utf8(head).map_err(|_| unexpected())?;
            let parts: Vec<&str> = head.trim_start_matches(':').split(' ').collect();
            let [from_mode, to_mode, from, to, _] = parts.as_slice() else {
                return Err(unexpected());
            };
            let path = fields.next().ok_or_else(unexpected)?;
            entries.push(Entry {
                path: String::from_utf8_lossy(path).into_owned(),
                named: std::str::from_utf8(path).is_ok(),
                before: side(from_mode, from),
                after: side(to_mode, to),
            });
        }
        Ok(entries)
    }

    /// `tree` (a commit or a tree) with only `sides` changed, `None` for a file that goes.
    /// `scratch` holds the private index.
    pub fn tree_with(
        &self,
        tree: &str,
        sides: &[(String, Option<Side>)],
        scratch: &Path,
    ) -> Result<String, GitError> {
        let index = scratch.join("entries.index");
        let _ = std::fs::remove_file(&index);
        let env = [("GIT_INDEX_FILE", index.as_os_str())];
        let made = (|| {
            git(&self.path, ["read-tree", tree], &env)?;
            let mut update = command(&self.path)?;
            update.env("GIT_INDEX_FILE", &index);
            fed(
                update,
                &["update-index", "-z", "--index-info"],
                &index_info(sides),
            )?;
            git(&self.path, ["write-tree"], &env)
        })();
        let _ = std::fs::remove_file(&index);
        made
    }

    /// A commit of `tree` on `parent`, on no ref yet; `parent` itself when it has that tree.
    pub fn commit_of_tree(
        &self,
        tree: &str,
        parent: &str,
        message: &str,
    ) -> Result<String, GitError> {
        if self.tree_of(parent)? == tree {
            return Ok(parent.to_owned());
        }
        let identity: Vec<(&str, &OsStr)> =
            IDENTITY.iter().map(|(k, v)| (*k, OsStr::new(*v))).collect();
        git(
            &self.path,
            ["commit-tree", tree, "-p", parent, "-m", message],
            &identity,
        )
    }

    /// Moves the checkpoint ref of the task to `commit`, if it is still at `from`.
    pub fn advance_checkpoint(&self, commit: &str, from: &str) -> Result<(), GitError> {
        if commit == from {
            return Ok(());
        }
        let message = "orcharness restore";
        git(
            &self.path,
            [
                "update-ref",
                "-m",
                message,
                &self.checkpoint_ref,
                commit,
                from,
            ],
            &[],
        )
        .map(drop)
    }

    /// Those of `paths` git leaves aside now (an ignore rule names them, whether a checkpoint
    /// has them or not), or stores under another form than their bytes (`filter`).
    pub fn set_aside(&self, paths: &[String]) -> Result<Vec<String>, GitError> {
        if paths.is_empty() {
            return Ok(Vec::new());
        }
        let input: Vec<u8> = paths.iter().flat_map(|p| p.bytes().chain([0])).collect();
        let ignored = fed(
            command(&self.path)?,
            // `--verbose --non-matching`: every path answered, so that none is no failure.
            &[
                "check-ignore",
                "--no-index",
                "-z",
                "--stdin",
                "--verbose",
                "--non-matching",
            ],
            &input,
        );
        // Exit 1, nothing ignored, whatever was printed.
        let ignored = match ignored {
            Ok(listed) => listed,
            Err(GitError::Failed { stderr, .. }) if stderr.is_empty() => Vec::new(),
            Err(error) => return Err(error),
        };
        let mut found = BTreeSet::new();
        let fields: Vec<&[u8]> = ignored.split(|byte| *byte == 0).collect();
        // `source NUL line NUL pattern NUL path NUL`, the first three empty without a match.
        for row in fields.as_chunks::<4>().0 {
            // A pattern that starts with `!` keeps the file.
            if !row[2].is_empty() && !row[2].starts_with(b"!") {
                found.insert(String::from_utf8_lossy(row[3]).into_owned());
            }
        }
        let filters = fed(
            command(&self.path)?,
            &["check-attr", "-z", "--stdin", "filter"],
            &input,
        )?;
        let fields: Vec<&[u8]> = filters.split(|byte| *byte == 0).collect();
        // `path NUL attribute NUL value NUL`.
        for row in fields.as_chunks::<3>().0 {
            if row[2] != b"unspecified" && row[2] != b"unset" {
                found.insert(String::from_utf8_lossy(row[0]).into_owned());
            }
        }
        Ok(found.into_iter().collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A folder with its private history: what is stored is what the files hold, whatever the
    /// folder's own rules say of line endings.
    #[test]
    fn a_private_history_keeps_the_bytes_and_tells_what_changed() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("folder");
        std::fs::create_dir(&folder).unwrap();
        std::fs::write(
            folder.join(".gitattributes"),
            "* text=auto\n*.big filter=lfs\n",
        )
        .unwrap();
        std::fs::write(folder.join(".gitignore"), "*.log\n!kept.log\n").unwrap();
        std::fs::write(folder.join("crlf.txt"), "one\r\ntwo\r\n").unwrap();
        std::fs::write(folder.join("same.txt"), "same").unwrap();
        std::fs::write(folder.join("gone.txt"), "gone").unwrap();
        let task = Worktree::in_place(&folder, &dir.path().join("history"), "t-1").unwrap();
        assert!(task.keeps_bytes());
        let scratch = dir.path().join("scratch");
        std::fs::create_dir(&scratch).unwrap();
        std::fs::write(folder.join("crlf.txt"), "one\ntwo\n").unwrap();
        std::fs::remove_file(folder.join("gone.txt")).unwrap();
        std::fs::write(folder.join("new é.txt"), "new").unwrap();
        let last = task.checkpoint("turn 1", &scratch).unwrap();
        assert!(last.exact);

        let entries = task.entries_between(&task.base, &last.commit).unwrap();
        let shape: Vec<_> = entries
            .iter()
            .map(|e| (e.path.as_str(), e.before.is_some(), e.after.is_some()))
            .collect();
        assert_eq!(
            shape,
            [
                ("crlf.txt", true, true),
                ("gone.txt", true, false),
                ("new é.txt", false, true)
            ]
        );
        let id = entries[0].before.clone().unwrap().id;
        crate::files::read_blobs(&folder, &[id], |_, bytes| {
            assert_eq!(bytes, b"one\r\ntwo\r\n");
            true
        })
        .unwrap();

        // The base again, but for one file: only what is named changes.
        let back: Vec<_> = entries
            .iter()
            .filter(|e| e.path != "new é.txt")
            .map(|e| (e.path.clone(), e.before.clone()))
            .collect();
        let tree = task.tree_with(&last.commit, &back, &scratch).unwrap();
        let commit = task.commit_of_tree(&tree, &last.commit, "back").unwrap();
        let left = task.entries_between(&task.base, &commit).unwrap();
        assert_eq!(left.len(), 1);
        assert_eq!(left[0].path, "new é.txt");
        task.advance_checkpoint(&commit, &last.commit).unwrap();
        assert!(task.advance_checkpoint(&last.commit, &last.commit).is_ok());
        assert!(task.advance_checkpoint(&task.base, &last.commit).is_err());
        assert_eq!(task.commit_of(&task.checkpoint_ref).unwrap(), commit);

        let named = ["a.log", "kept.log", "x.big", "same.txt", "dist/a.js"].map(String::from);
        assert_eq!(
            task.set_aside(&named).unwrap(),
            ["a.log", "dist/a.js", "x.big"]
        );
        assert!(task.set_aside(&["same.txt".into()]).unwrap().is_empty());
    }
}
