//! Repositories beneath a work tree: a submodule's, or one that a task made there.
//!
//! A task can write one whole, with its settings, and those name programs. To say whether a
//! submodule changed, git starts another git in it, which follows them, outside the sandbox;
//! `-c` empties no filter whose name is only written there. So no command of orcharness lets
//! git enter one: they compare a submodule by its commit ([`SHALLOW`]), record that commit
//! apart ([`record`]), and its files are read with a git directory of orcharness's own
//! ([`changed`]).

use crate::command::{
    bare, command, command_checkout, filter_overrides, git_separate, line_ending_overrides,
};
use crate::entries::fed;
use crate::frozen::Git;
use crate::worktree::path_of_bytes;
use crate::GitError;
use std::collections::BTreeSet;
use std::ffi::OsStr;
use std::path::{Path, PathBuf};

/// For every command that compares the files of a work tree: a submodule is what its `HEAD`
/// says. An option, never a setting: `.gitmodules`, a file of the task, wins over those.
pub(crate) const SHALLOW: &str = "--ignore-submodules=dirty";

/// Submodules of submodules read by [`changed`]; deeper, one counts as changed.
const DEEPEST: usize = 16;
/// A `.git` file only names a folder.
const LONGEST_LINK: u64 = 16 << 10;

/// A submodule of an index.
struct Submodule {
    /// As git names it.
    name: Vec<u8>,
    commit: String,
}

impl Submodule {
    fn path(&self) -> PathBuf {
        path_of_bytes(&self.name)
    }
}

/// Those among the entries of `git ls-files --stage -z`.
fn listed(entries: &[u8]) -> Vec<Submodule> {
    entries
        .split(|byte| *byte == 0)
        .filter_map(|entry| {
            // `mode commit stage TAB path`
            let entry = entry.strip_prefix(b"160000 ")?;
            let tab = entry.iter().position(|byte| *byte == b'\t')?;
            let commit = entry[..tab].split(|byte| *byte == b' ').next()?;
            Some(Submodule {
                name: entry[tab + 1..].to_vec(),
                commit: std::str::from_utf8(commit).ok()?.to_owned(),
            })
        })
        .collect()
}

/// Whether `path` beneath `root` is a folder, reached through no link.
fn is_folder(root: &Path, path: &Path) -> bool {
    let mut at = root.to_path_buf();
    path.components().all(|name| {
        at.push(name);
        at.symlink_metadata().is_ok_and(|info| info.is_dir())
    })
}

/// Whether anything is there: a submodule that is not checked out has an empty folder, or none.
fn filled(folder: &Path) -> bool {
    match std::fs::read_dir(folder) {
        Ok(mut entries) => entries.next().is_some(),
        Err(error) => error.kind() != std::io::ErrorKind::NotFound,
    }
}

/// Of the index whose `entries` are those of `git ls-files --stage -z`, the submodules with
/// anything in their folder beneath `root`, and the git dirs of submodules that `admin`, the
/// git dir of that worktree, keeps: git says nothing of files left in the folder of one not
/// initialized, nor of a branch only the submodule has.
pub(crate) fn held(root: &Path, admin: &Path, entries: &[u8]) -> Vec<String> {
    let mut found: BTreeSet<String> = listed(entries)
        .iter()
        .filter(|submodule| filled(&root.join(submodule.path())))
        .map(|submodule| String::from_utf8_lossy(&submodule.name).into_owned())
        .collect();
    if let Ok(modules) = std::fs::read_dir(admin.join("modules")) {
        for module in modules.flatten() {
            found.insert(module.file_name().to_string_lossy().into_owned());
        }
    }
    found.into_iter().collect()
}

/// Brings the submodules among `entries` (`git ls-files --stage -z`), those of the index that
/// `envs` name, to what is in the work tree `dir`, as `git add -A` would: their commit now, or
/// gone. Gives those that remain, for that command to leave out, since it enters them.
pub(crate) fn record(
    dir: &Path,
    envs: &[(&str, &OsStr)],
    entries: &[u8],
) -> Result<Vec<Vec<u8>>, GitError> {
    let (there, gone): (Vec<_>, Vec<_>) = listed(entries)
        .into_iter()
        .partition(|submodule| is_folder(dir, &submodule.path()));
    let names = |submodules: Vec<Submodule>| -> Vec<Vec<u8>> {
        submodules.into_iter().map(|found| found.name).collect()
    };
    let (there, gone) = (names(there), names(gone));
    // A file or a link in the place of one is then new to `git add`.
    for (how, names) in [("--force-remove", &gone), ("--remove", &there)] {
        if !names.is_empty() {
            let mut update = command(dir)?;
            update.envs(envs.iter().copied());
            let input = [names.join(&0), vec![0]].concat();
            fed(update, &["update-index", how, "-z", "--stdin"], &input)?;
        }
    }
    Ok(there)
}

/// The submodules of an index, beneath `root`, whose files are not known to be those of the
/// commit it has for them; those at `paths` alone, unless there are none. `index` is git on that
/// index. One that is not checked out has not changed; one that cannot be read has.
pub(crate) fn changed(root: &Path, index: Git, paths: &[String]) -> Result<Vec<String>, GitError> {
    let mut args = vec!["ls-files", "--stage", "-z", "--"];
    let named: Vec<String> = paths
        .iter()
        .map(|path| format!(":(literal){path}"))
        .collect();
    args.extend(named.iter().map(String::as_str));
    let mut found = Vec::new();
    let mut reader = None;
    for submodule in listed(&fed(index, &args, b"")?) {
        if !filled(&root.join(submodule.path())) {
            continue;
        }
        let reader = match &reader {
            Some(reader) => reader,
            None => reader.insert(Reader::new(submodule.commit.len())?),
        };
        if !reader.unchanged(root, &submodule, DEEPEST)? {
            found.push(String::from_utf8_lossy(&submodule.name).into_owned());
        }
    }
    Ok(found)
}

/// The paths that `git status --porcelain -z` (`status`, given [`SHALLOW`]) names in the user's
/// checkout `repo`, with the submodules whose files changed; of `paths` alone, unless there are
/// none.
pub(crate) fn with_changed(
    repo: &Path,
    status: &str,
    paths: &[String],
) -> Result<Vec<String>, GitError> {
    let mut found: Vec<String> = status
        .split('\0')
        .filter_map(|entry| entry.get(3..))
        .filter(|path| !path.is_empty())
        .map(str::to_owned)
        .collect();
    for submodule in changed(repo, command_checkout(repo)?, paths)? {
        if !found.contains(&submodule) {
            found.push(submodule);
        }
    }
    Ok(found)
}

/// Git on the files of a submodule, with a git directory and settings of orcharness's own: of
/// the submodule's repository, only the objects are read.
struct Reader {
    dir: tempfile::TempDir,
    settings: Vec<String>,
}

impl Reader {
    /// For commits whose id has `length` digits.
    fn new(length: usize) -> Result<Self, GitError> {
        let dir = tempfile::tempdir().map_err(GitError::Spawn)?;
        let git_dir = dir.path().join("git");
        std::fs::create_dir_all(&git_dir).map_err(GitError::Spawn)?;
        let mut args = vec!["init", "-q", "--template="];
        if length == 64 {
            args.push("--object-format=sha256");
        }
        git_separate(dir.path(), &git_dir, args, &[])?;
        // As the git of the user reads the files of their checkout.
        let own = || bare(dir.path(), Some((dir.path(), &git_dir)));
        let mut settings = filter_overrides(own(), true)?;
        settings.extend(line_ending_overrides(own())?);
        settings.extend(["-c".to_owned(), "core.safecrlf=false".to_owned()]);
        Ok(Self { dir, settings })
    }

    /// Whether the files of `submodule`, beneath `root`, are those of its commit, and no other.
    fn unchanged(
        &self,
        root: &Path,
        submodule: &Submodule,
        deeper: usize,
    ) -> Result<bool, GitError> {
        let folder = root.join(submodule.path());
        let objects = is_folder(root, &submodule.path()).then(|| objects_of(&folder));
        let (Some(objects), true) = (objects.flatten(), deeper > 0) else {
            return Ok(false);
        };
        let git_dir = self.dir.path().join("git");
        let write = |name: &str, text: &str| {
            std::fs::write(git_dir.join(name), format!("{text}\n")).map_err(GitError::Spawn)
        };
        std::fs::create_dir_all(git_dir.join("objects/info")).map_err(GitError::Spawn)?;
        write("objects/info/alternates", &objects)?;
        write("HEAD", &submodule.commit)?;
        let _ = std::fs::remove_file(git_dir.join("index"));
        // `None`: git could not tell.
        let read = |args: &[&str]| -> Result<Option<Vec<u8>>, GitError> {
            let output = bare(&folder, Some((&folder, &git_dir)))
                .args(&self.settings)
                .args(args)
                .output()
                .map_err(GitError::Spawn)?;
            Ok(output.status.success().then_some(output.stdout))
        };
        if read(&["read-tree", &submodule.commit])?.is_none() {
            return Ok(false);
        }
        let status = [
            "status",
            "--porcelain=v1",
            "-z",
            "--untracked-files=all",
            "--no-renames",
            SHALLOW,
        ];
        if read(&status)?.is_none_or(|differs| !differs.is_empty()) {
            return Ok(false);
        }
        let Some(entries) = read(&["ls-files", "--stage", "-z"])? else {
            return Ok(false);
        };
        for inner in listed(&entries) {
            if filled(&folder.join(inner.path())) && !self.unchanged(&folder, &inner, deeper - 1)? {
                return Ok(false);
            }
        }
        Ok(true)
    }
}

/// The object store of the repository whose work tree is `folder`, as a line of `alternates`.
fn objects_of(folder: &Path) -> Option<String> {
    let entry = folder.join(".git");
    let info = entry.symlink_metadata().ok()?;
    let git_dir = if info.is_dir() {
        entry
    } else if info.is_file() && info.len() <= LONGEST_LINK {
        let text = std::fs::read_to_string(&entry).ok()?;
        folder.join(
            text.strip_prefix("gitdir: ")?
                .trim_end_matches(['\r', '\n']),
        )
    } else {
        return None;
    };
    let objects = orcharness_kernel_platform::canonicalize(git_dir.join("objects")).ok()?;
    let line = objects.to_str().filter(|line| !line.contains('\n'))?;
    objects.is_dir().then(|| line.to_owned())
}

#[cfg(test)]
mod tests;
