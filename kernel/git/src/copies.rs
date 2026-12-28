//! A copy of the user's checkout for a variant of a session worked in place: a linked worktree
//! beside the repository (`<repository>.worktrees/`), on no branch, at a commit that holds the
//! files wanted, what no commit of the user holds included. Orcharness Bash makes those of its
//! sub-agents by the same rules (`bash/src/copies.rs`).
//!
//! The checkout is only read: its files, its index and its branches stay as they are. Its
//! index is copied to a private one, the commit is on no ref and never signed. The caller
//! vouches for the repository: its settings are the user's, not a task's.

use crate::checkpoint::IDENTITY;
use crate::command::{bare, command_checkout, failed, resolved, with_line_endings};
use crate::entries::{fed, index_info, Side};
use crate::files::read_blobs;
use crate::frozen::Git;
use crate::submodules::{self, SHALLOW};
use crate::worktree::{has_commit, linked_git_dir, Worktree, GENERATED_FOLDERS};
use crate::GitError;
use std::borrow::BorrowMut;
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Command;

/// The files no commit holds that git keeps for a copy, at most.
const MOST_CHANGED: u64 = 512 << 20;
/// Paths a reason names.
const NAMED: usize = 5;

/// The checkout of the user's that a session works in, or in a folder of.
#[derive(Debug, Clone)]
pub struct Checkout {
    /// Its root.
    pub root: PathBuf,
    /// The git directory it shares with the other worktrees of its repository.
    pub repository: PathBuf,
    /// The session's folder in it, `/` between names and at the end; empty for the root.
    prefix: String,
    head: String,
}

/// Why no copy can start from a folder.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NoCheckout {
    /// Its repository keeps its files in another folder.
    Elsewhere,
    /// Its repository has no commit yet.
    NoCommit,
}

/// The files of a copy.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CopyFiles {
    /// On no ref.
    pub commit: String,
    /// Its tree.
    pub tree: String,
    /// What stays in the checkout alone, relative to the session's folder.
    pub left_out: Vec<String>,
}

fn unusable(reason: String) -> GitError {
    GitError::Failed {
        command: "copy of the checkout".into(),
        stderr: reason,
    }
}

fn line(mut command: impl BorrowMut<Command>, args: &[&str]) -> Result<String, GitError> {
    let command = command.borrow_mut();
    let output = command.args(args).output().map_err(GitError::Spawn)?;
    if !output.status.success() {
        let args: Vec<OsString> = args.iter().map(OsString::from).collect();
        return Err(failed(&args, &output.stderr));
    }
    let text = String::from_utf8(output.stdout)
        .map_err(|_| unusable("a name that is not UTF-8".into()))?;
    Ok(text.trim_end_matches('\n').to_owned())
}

/// The names of a list git ends with NUL, and whether each is exactly it (UTF-8).
fn names(list: &[u8]) -> BTreeSet<(String, bool)> {
    list.split(|byte| *byte == 0)
        .filter(|name| !name.is_empty())
        .map(|name| {
            let exact = std::str::from_utf8(name).is_ok();
            (String::from_utf8_lossy(name).into_owned(), exact)
        })
        .collect()
}

/// `path` beneath `root` is reached through a link: what is there is not of the checkout.
fn behind_a_link(root: &Path, path: &str) -> bool {
    let above = Path::new(path).ancestors().skip(1);
    above
        .filter(|dir| !dir.as_os_str().is_empty())
        .any(|dir| root.join(dir).is_symlink())
}

impl Checkout {
    /// The checkout whose `.git` is in `root`, around `folder`.
    pub fn around(root: &Path, folder: &Path) -> Result<Result<Self, NoCheckout>, GitError> {
        let found = line(bare(root, None), &["rev-parse", "--show-toplevel"])?;
        let root = resolved(root.display().to_string());
        if resolved(found) != root {
            return Ok(Err(NoCheckout::Elsewhere));
        }
        if !has_commit(&root)? {
            return Ok(Err(NoCheckout::NoCommit));
        }
        let common = ["rev-parse", "--path-format=absolute", "--git-common-dir"];
        let repository = resolved(line(bare(&root, None), &common)?);
        let head = line(bare(&root, None), &["rev-parse", "HEAD^{commit}"])?;
        let folder = resolved(folder.display().to_string());
        let mut prefix = folder
            .strip_prefix(&root)
            .map_err(|_| unusable("the folder is outside its repository".into()))?
            .to_str()
            .ok_or_else(|| unusable("a name that is not UTF-8".into()))?
            .replace('\\', "/");
        if !prefix.is_empty() {
            prefix.push('/');
        }
        Ok(Ok(Self {
            root,
            repository,
            prefix,
            head,
        }))
    }

    /// The last commit.
    pub fn head(&self) -> &str {
        &self.head
    }

    /// Where the copy `name` goes: beside the repository, or beside this checkout when it is
    /// itself a worktree kept there.
    pub fn place(&self, name: &str) -> PathBuf {
        let beside = self.root.parent().filter(|dir| {
            dir.to_string_lossy().ends_with(".worktrees") && self.root.join(".git").is_file()
        });
        match beside {
            Some(beside) => beside.join(name),
            None => {
                let mut beside = self.root.clone().into_os_string();
                beside.push(".worktrees");
                PathBuf::from(beside).join(name)
            }
        }
    }

    /// The session's folder in a copy at `root`.
    pub fn folder_in(&self, root: &Path) -> PathBuf {
        match self.prefix.trim_end_matches('/') {
            "" => root.to_path_buf(),
            prefix => root.join(prefix),
        }
    }

    /// The files git does not track in the session's folder, ignored ones aside, relative to
    /// it. A repository inside it ends with `/`.
    pub fn untracked(&self) -> Result<Vec<String>, GitError> {
        let mut command = command_checkout(&self.root)?;
        command.arg("-C").arg(self.folder_in(&self.root));
        let args = ["ls-files", "-z", "--others", "--exclude-standard"];
        Ok(names(&fed(command, &args, b"")?)
            .into_iter()
            .map(|(name, _)| name)
            .filter(|name| !crate::is_attachment_path(name))
            .collect())
    }

    /// The files as they are now: the last commit, what changed since, and those of
    /// `untracked` named. `private`: a file whose name says it holds secrets, which stays out.
    pub fn now(
        &self,
        untracked: &[String],
        private: &dyn Fn(&str) -> bool,
        message: &str,
        scratch: &Path,
    ) -> Result<CopyFiles, GitError> {
        let staged = Staged::of(self, scratch)?;
        let mut left_out = staged.take_changes(private)?;
        let mut there = Vec::new();
        let mut size = 0;
        for path in self.untracked()? {
            let full = format!("{}{path}", self.prefix);
            let info = self.root.join(&full).symlink_metadata().ok();
            let file = info.filter(|info| !info.is_dir() && !behind_a_link(&self.root, &full));
            match file.filter(|_| untracked.contains(&path) && !private(&path)) {
                Some(info) => {
                    size += info.len();
                    there.push(full);
                }
                None => left_out.push(path),
            }
        }
        if size > MOST_CHANGED {
            return Err(too_large());
        }
        staged.add(&self.root, &there)?;
        staged.commit(message, left_out)
    }

    /// The files as they were at `point`, a checkpoint of the session's own `history`: what
    /// differs there from now, over the files of now. What no checkpoint holds (a dependency
    /// or build folder the repository tracks) stays as it is now.
    pub fn at(
        &self,
        history: &Worktree,
        point: &str,
        private: &dyn Fn(&str) -> bool,
        message: &str,
        scratch: &Path,
    ) -> Result<CopyFiles, GitError> {
        let staged = Staged::of(self, scratch)?;
        let mut left_out = staged.take_changes(private)?;
        let index = scratch.join("copy-now.index");
        let _ = std::fs::remove_file(&index);
        let now = history.snapshot(&index);
        let _ = std::fs::remove_file(&index);
        let mut then: BTreeMap<String, Option<Side>> = BTreeMap::new();
        for entry in history.entries_between(&now?, point)? {
            if entry.named {
                then.insert(entry.path, entry.after);
            } else {
                left_out.push(entry.path);
            }
        }
        // Untracked, there then and now: the index does not have them.
        let untracked: BTreeSet<String> = self.untracked()?.into_iter().collect();
        for (path, side) in history.files_of(point)? {
            if untracked.contains(&path) {
                then.entry(path).or_insert(Some(side));
            }
        }
        then.retain(|path, side| {
            let kept = !private(path) && side.as_ref().is_none_or(|side| side.mode != "160000");
            if !kept && side.is_some() {
                left_out.push(path.clone());
            }
            kept
        });
        staged.put(history, then, scratch)?;
        left_out.sort();
        left_out.dedup();
        staged.commit(message, left_out)
    }

    /// Makes the copy at `root`, in a folder of its own.
    pub fn add(&self, root: &Path, commit: &str) -> Result<(), GitError> {
        let beside = root
            .parent()
            .ok_or_else(|| unusable("a copy without a folder around it".into()))?;
        std::fs::create_dir_all(beside).map_err(GitError::Spawn)?;
        // A link there would put it, and later its removal, somewhere else.
        if !beside.symlink_metadata().is_ok_and(|info| info.is_dir()) {
            return Err(unusable(format!("{} is not a folder", beside.display())));
        }
        command_checkout(&self.root)?.add_worktree(root, commit)?;
        // One that holds nothing git knows is in no commit.
        std::fs::create_dir_all(self.folder_in(root)).map_err(GitError::Spawn)
    }
}

fn too_large() -> GitError {
    unusable(format!(
        "the files that no commit holds are over {} MiB: commit them, or have Git ignore them",
        MOST_CHANGED >> 20
    ))
}

/// An index of ours, started from the checkout's.
struct Staged<'a> {
    checkout: &'a Checkout,
    index: PathBuf,
}

impl Drop for Staged<'_> {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.index);
    }
}

impl<'a> Staged<'a> {
    fn of(checkout: &'a Checkout, scratch: &Path) -> Result<Self, GitError> {
        let staged = Self {
            checkout,
            index: scratch.join("copy.index"),
        };
        let own = ["rev-parse", "--path-format=absolute", "--git-path", "index"];
        let own = line(bare(&checkout.root, None), &own)?;
        // It knows which files did not change, and saves reading them all.
        match std::fs::copy(own, &staged.index) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                line(staged.git()?, &["read-tree", "HEAD"])?;
            }
            copied => drop(copied.map_err(GitError::Spawn)?),
        }
        Ok(staged)
    }

    fn git(&self) -> Result<Git, GitError> {
        let mut command = command_checkout(&self.checkout.root)?;
        command.env("GIT_INDEX_FILE", &self.index);
        Ok(command)
    }

    fn update(&self, how: &[&str], paths: &[String], files: &Path) -> Result<(), GitError> {
        if paths.is_empty() {
            return Ok(());
        }
        let mut command = self.git()?;
        if files != self.checkout.root {
            command
                .env("GIT_DIR", self.git_dir()?)
                .env("GIT_WORK_TREE", files);
        }
        let mut args = vec!["update-index"];
        args.extend(how);
        args.extend(["-z", "--stdin"]);
        let input: Vec<u8> = paths.iter().flat_map(|p| p.bytes().chain([0])).collect();
        fed(command, &args, &input).map(drop)
    }

    fn git_dir(&self) -> Result<String, GitError> {
        let args = ["rev-parse", "--absolute-git-dir"];
        line(bare(&self.checkout.root, None), &args)
    }

    /// `paths` as they are beneath `files`, a folder laid out as the checkout.
    fn add(&self, files: &Path, paths: &[String]) -> Result<(), GitError> {
        self.update(&["--add", "--remove", "--replace"], paths, files)
    }

    /// What changed in the tracked files since the last commit. Gives those left as that
    /// commit has them.
    fn take_changes(&self, private: &dyn Fn(&str) -> bool) -> Result<Vec<String>, GitError> {
        let root = &self.checkout.root;
        let listed = fed(
            self.git()?,
            &["ls-files", "-z", "--modified", "--deleted"],
            b"",
        )?;
        let (mut there, mut gone, mut left_out, mut size) = (vec![], vec![], vec![], 0);
        for (path, exact) in names(&listed) {
            let info = root.join(&path).symlink_metadata().ok();
            let folder = info.as_ref().is_some_and(|info| info.is_dir());
            // The folder of a submodule, or one in place of a file: that file is gone.
            let submodule = folder && root.join(&path).join(".git").exists();
            if private(&path) || !exact || submodule {
                left_out.push(match path.strip_prefix(&self.checkout.prefix) {
                    Some(inside) => inside.to_owned(),
                    None => path,
                });
                continue;
            }
            match info.filter(|_| !folder && !behind_a_link(root, &path)) {
                Some(info) => {
                    size += info.len();
                    there.push(path);
                }
                None => gone.push(path),
            }
        }
        if size > MOST_CHANGED {
            return Err(too_large());
        }
        // Those gone first: a file may have taken the place of their folder.
        self.update(&["--force-remove"], &gone, root)?;
        self.add(root, &there)?;
        // Staged, never committed: as the last commit has them, or not at all.
        let staged = fed(
            self.git()?,
            &[
                "diff-index",
                "--cached",
                "--name-only",
                "--no-renames",
                "-z",
                "HEAD",
            ],
            b"",
        )?;
        let staged: Vec<String> = names(&staged)
            .into_iter()
            .map(|(path, _)| path)
            .filter(|path| private(path))
            .collect();
        if !staged.is_empty() {
            let mut sides = Vec::new();
            for path in staged {
                let held = fed(self.git()?, &["ls-tree", "-z", "HEAD", "--", &path], b"")?;
                sides.push((
                    path,
                    listed_files(&held).into_iter().next().map(|(_, side)| side),
                ));
            }
            let args = ["update-index", "-z", "--index-info"];
            fed(self.git()?, &args, &index_info(&sides))?;
            left_out.extend(sides.into_iter().map(|(path, _)| {
                let inside = path.strip_prefix(&self.checkout.prefix).map(str::to_owned);
                inside.unwrap_or(path)
            }));
            left_out.sort();
            left_out.dedup();
        }
        Ok(left_out)
    }

    /// `files` of `history`, relative to the session's folder, over what is there; `None`: gone.
    fn put(
        &self,
        history: &Worktree,
        files: BTreeMap<String, Option<Side>>,
        scratch: &Path,
    ) -> Result<(), GitError> {
        let full = |path: &str| format!("{}{path}", self.checkout.prefix);
        let laid = scratch.join("copy-files");
        let clear = || match std::fs::remove_dir_all(&laid) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(GitError::Spawn(e)),
            _ => Ok(()),
        };
        clear()?;
        let gone: Vec<String> = files
            .iter()
            .filter(|(_, side)| side.is_none())
            .map(|(path, _)| full(path))
            .collect();
        self.update(&["--force-remove"], &gone, &self.checkout.root)?;
        let there: Vec<(String, Side)> = files
            .into_iter()
            .filter_map(|(path, side)| Some((full(&path), side?)))
            .collect();
        let ids: Vec<String> = there.iter().map(|(_, side)| side.id.clone()).collect();
        let mut laying = Ok(());
        let mut size = 0;
        read_blobs(&history.path, &ids, |at, bytes| {
            size += bytes.len() as u64;
            let (path, side) = &there[at];
            laying = match size > MOST_CHANGED {
                true => Err(too_large()),
                false => lay(&laid.join(path), &side.mode, &bytes).map_err(GitError::Spawn),
            };
            laying.is_ok()
        })?;
        // Read as git would commit them from the checkout: its rules on line endings apply.
        let paths: Vec<String> = there.into_iter().map(|(path, _)| path).collect();
        let added = laying.and_then(|()| self.add(&laid, &paths));
        clear()?;
        added
    }

    fn commit(&self, message: &str, left_out: Vec<String>) -> Result<CopyFiles, GitError> {
        let head = &self.checkout.head;
        let tree = line(self.git()?, &["write-tree"])?;
        let last = line(self.git()?, &["rev-parse", &format!("{head}^{{tree}}")])?;
        let commit = if tree == last {
            head.clone()
        } else {
            let mut command = self.git()?;
            command.envs(IDENTITY);
            let args = [
                "commit-tree",
                "--no-gpg-sign",
                &tree,
                "-p",
                head,
                "-m",
                message,
            ];
            line(command, &args)?
        };
        Ok(CopyFiles {
            commit,
            tree,
            left_out,
        })
    }
}

/// `mode type id TAB path NUL` lines of `ls-tree -z`.
fn listed_files(listed: &[u8]) -> Vec<(String, Side)> {
    listed
        .split(|byte| *byte == 0)
        .filter_map(|row| {
            let (head, path) = std::str::from_utf8(row).ok()?.split_once('\t')?;
            let mut parts = head.split(' ');
            let mode = parts.next()?.to_owned();
            let id = parts.nth(1)?.to_owned();
            Some((path.to_owned(), Side { mode, id }))
        })
        .collect()
}

fn lay(path: &Path, mode: &str, bytes: &[u8]) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        use std::os::unix::fs::PermissionsExt;
        if mode == "120000" {
            return std::os::unix::fs::symlink(std::ffi::OsStr::from_bytes(bytes), path);
        }
        std::fs::write(path, bytes)?;
        if mode == "100755" {
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755))?;
        }
        Ok(())
    }
    #[cfg(not(unix))]
    {
        let _ = mode;
        std::fs::write(path, bytes)
    }
}

impl Worktree {
    /// Every file of `tree` (a commit or a tree of this task's repository) with a UTF-8 name.
    fn files_of(&self, tree: &str) -> Result<Vec<(String, Side)>, GitError> {
        let listed = crate::command::git_raw(&self.path, ["ls-tree", "-r", "-z", tree])?;
        Ok(listed_files(&listed))
    }
}

/// Git on the linked worktree `path` by its own directory `admin`, read from its repository:
/// nothing in it says where that is.
fn linked(path: &Path, admin: &Path) -> Result<Git, GitError> {
    with_line_endings(path, Some((path, admin)))
}

/// What the copy at `path` of `repository` holds that would be lost with it: files that are
/// not those of its commit, commits no branch has beyond `base`, which it started from.
/// Dependency and build folders git ignores can be made again. `None`: nothing.
fn holds_more(repository: &Path, path: &Path, base: &str) -> Result<Option<CopyHolds>, GitError> {
    let Ok(admin) = linked_git_dir(repository, path) else {
        return Ok(Some(CopyHolds::Detached));
    };
    if admin.join("locked").exists() {
        return Ok(Some(CopyHolds::Locked));
    }
    let under_way = [
        "rebase-merge",
        "rebase-apply",
        "MERGE_HEAD",
        "CHERRY_PICK_HEAD",
    ];
    if under_way.iter().any(|name| admin.join(name).exists()) {
        return Ok(Some(CopyHolds::Operation));
    }
    let refs = ["--not", base, "--branches", "--remotes", "--tags"];
    let commits = [&["rev-list", "--max-count=1", "HEAD"], &refs[..]].concat();
    if !line(linked(path, &admin)?, &commits)?.is_empty() {
        return Ok(Some(CopyHolds::Commits));
    }
    let args = [
        "status",
        "--porcelain=v1",
        "-z",
        "--untracked-files=all",
        "--ignored=matching",
        "--no-renames",
        SHALLOW,
    ];
    let listed = fed(linked(path, &admin)?, &args, b"")?;
    let entries = fed(linked(path, &admin)?, &["ls-files", "--stage", "-z"], b"")?;
    let mut files: Vec<String> = names(&listed)
        .into_iter()
        .filter_map(|(row, _)| {
            let path = row.get(3..)?;
            let mut parts = path.trim_end_matches('/').split('/');
            let again = row.starts_with("!!")
                && parts.any(|name| GENERATED_FOLDERS.contains(&name) || name == ".DS_Store");
            (!again && !crate::is_attachment_path(path)).then(|| path.to_owned())
        })
        .collect();
    // Empty in a copy as it was made: git enters none to say what changed there since.
    for submodule in submodules::held(path, &admin, &entries) {
        if !files.contains(&submodule) {
            files.push(submodule);
        }
    }
    Ok((!files.is_empty()).then_some(CopyHolds::Files(files)))
}

/// What keeps a copy where it is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CopyHolds {
    /// Files only it has, or without some it started with.
    Files(Vec<String>),
    /// Commits on no branch.
    Commits,
    /// A lock of `git worktree lock`.
    Locked,
    /// A rebase, a merge or a cherry-pick that did not end.
    Operation,
    /// Something else is in its place, or its repository does not know it any more.
    Detached,
    /// Its repository is gone.
    RepositoryGone,
    /// Git did not say.
    Unknown(String),
}

impl std::fmt::Display for CopyHolds {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Files(files) => {
                let said = files.iter().take(NAMED).cloned().collect::<Vec<_>>();
                write!(f, "it holds files that only it has: {}", said.join(", "))?;
                match files.len().saturating_sub(NAMED) {
                    0 => Ok(()),
                    more => write!(f, " and {more} more"),
                }
            }
            Self::Commits => f.write_str("it holds commits that are on no branch"),
            Self::Locked => f.write_str("it is locked"),
            Self::Operation => f.write_str("a Git operation is under way in it"),
            Self::Detached => f.write_str("it is no longer a worktree of its repository"),
            Self::RepositoryGone => f.write_str("its repository is gone"),
            Self::Unknown(error) => write!(f, "Git cannot tell what it holds ({error})"),
        }
    }
}

/// Removes the copy at `path` of `repository`, started from the commit `base`, and the folder
/// around it once empty. One that holds more than it started with stays: why is given back.
/// The repository, its branches and its other worktrees stay.
pub fn remove_copy(
    repository: &Path,
    path: &Path,
    base: &str,
) -> Result<Option<CopyHolds>, GitError> {
    if path.symlink_metadata().is_ok() {
        if !repository.is_dir() {
            return Ok(Some(CopyHolds::RepositoryGone));
        }
        // Not known to hold nothing: it stays.
        let more = holds_more(repository, path, base)
            .unwrap_or_else(|error| Some(CopyHolds::Unknown(error.to_string())));
        if more.is_some() {
            return Ok(more);
        }
    }
    discard(repository, path)?;
    Ok(None)
}

/// Removes what a stop left of a copy while [`Checkout::add`] made it at `path`; `commit`:
/// what it was made from. `false`: something else is there, or someone worked in it since,
/// left as it is.
pub fn remove_cut_copy(repository: &Path, path: &Path, commit: &str) -> Result<bool, GitError> {
    if let Ok(info) = path.symlink_metadata() {
        let ours = match linked_git_dir(repository, path) {
            // Git keeps it locked until it is whole: nobody worked in one that is.
            Ok(admin) if admin.join("locked").exists() => true,
            Ok(admin) => {
                std::fs::read_to_string(admin.join("HEAD")).is_ok_and(|head| head.trim() == commit)
                    && holds_more(repository, path, commit)?.is_none()
            }
            Err(_) => info.is_dir() && std::fs::remove_dir(path).is_ok(),
        };
        if !ours {
            return Ok(false);
        }
    }
    discard(repository, path)?;
    Ok(true)
}

/// Reads the copy at `root` of `repository`, started from the commit `base` for `task_id`, as
/// the linked worktree it is: `act` gets it so, with the commit it is at. Its session works in
/// place there, on a history of its own, which every other thread goes on using.
pub fn in_copy<T, E: From<GitError>>(
    repository: &Path,
    root: &Path,
    task_id: &str,
    base: &str,
    act: impl FnOnce(&Worktree, &str) -> Result<T, E>,
) -> Result<T, E> {
    crate::worktree::validate_task_id(task_id)?;
    let path = orcharness_kernel_platform::canonicalize(root).map_err(GitError::Spawn)?;
    let admin = linked_git_dir(repository, &path)?;
    crate::command::read_as_linked(&path, admin, || {
        let worktree = Worktree {
            repo: repository.to_path_buf(),
            base: base.to_owned(),
            checkpoint_ref: format!("refs/orcharness/checkpoints/{task_id}"),
            path: path.clone(),
        };
        let head = worktree.commit_of("HEAD")?;
        act(&worktree, &head)
    })
}

/// Removes the folder of the copies around `root`, once it holds none.
pub fn leave_beside(root: &Path) {
    let beside = root.parent();
    if let Some(beside) = beside.filter(|dir| dir.to_string_lossy().ends_with(".worktrees")) {
        let _ = std::fs::remove_dir(beside);
    }
}

fn discard(repository: &Path, path: &Path) -> Result<(), GitError> {
    if repository.is_dir() {
        let mut command = bare(repository, None);
        // Twice: a stop while it was made leaves it locked. Refused when git does not know
        // it, or no more: the folder is then removed below.
        command.args(["worktree", "remove", "--force", "--force"]);
        let _ = command.arg(path).output().map_err(GitError::Spawn)?;
    }
    match std::fs::remove_dir_all(path) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
            return Err(GitError::Remove(path.to_path_buf(), e));
        }
        _ => {}
    }
    leave_beside(path);
    Ok(())
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::tests::init_repo;
    use std::os::unix::fs::{MetadataExt, PermissionsExt};

    const SECRETS: fn(&str) -> bool = |path| path.rsplit('/').next() == Some(".env");

    struct Bench {
        dir: tempfile::TempDir,
        repo: PathBuf,
        scratch: PathBuf,
    }

    fn git(dir: &Path, args: &[&str]) -> String {
        let done = Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(["-c", "user.name=t", "-c", "user.email=t@t"])
            .args(["-c", "commit.gpgSign=false"])
            .args(args)
            .output()
            .unwrap();
        assert!(done.status.success(), "git {args:?}: {done:?}");
        String::from_utf8(done.stdout)
            .unwrap()
            .trim_end()
            .to_owned()
    }

    impl Bench {
        fn new() -> Self {
            let dir = tempfile::tempdir().unwrap();
            let root = orcharness_kernel_platform::canonicalize(dir.path()).unwrap();
            let repo = init_repo(&root);
            let scratch = root.join("scratch");
            std::fs::create_dir(&scratch).unwrap();
            let bench = Self { dir, repo, scratch };
            bench.write(".gitattributes", "*.crlf text eol=crlf\n");
            bench.write("dos.crlf", "one\r\ntwo\r\n");
            bench.write("sub/inside.txt", "inside");
            bench.write("dist/tracked.js", "tracked");
            bench.write("gone.txt", "gone");
            bench.write("conf/.env", "KEY=committed");
            bench.write(".git/info/exclude", "node_modules/\n");
            git(&bench.repo, &["add", "."]);
            git(&bench.repo, &["commit", "-q", "-m", "second"]);
            bench
        }

        fn write(&self, path: &str, text: &str) {
            let path = self.repo.join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        }

        fn around(&self, folder: &str) -> Checkout {
            Checkout::around(&self.repo, &self.repo.join(folder))
                .unwrap()
                .unwrap()
        }

        /// The files of the user, their index and their refs, the index rewritten or not.
        fn fingerprint(&self) -> Vec<(PathBuf, Vec<u8>, u64)> {
            let mut found = Vec::new();
            let mut left = vec![self.repo.clone()];
            while let Some(dir) = left.pop() {
                for entry in std::fs::read_dir(dir).unwrap() {
                    let path = entry.unwrap().path();
                    if path.ends_with(".git/objects") || path.ends_with(".git/worktrees") {
                        continue;
                    }
                    let meta = std::fs::symlink_metadata(&path).unwrap();
                    match meta.is_dir() {
                        true => left.push(path),
                        false => {
                            found.push((path.clone(), std::fs::read(&path).unwrap(), meta.ino()))
                        }
                    }
                }
            }
            found.sort();
            found
        }
    }

    fn read(root: &Path, path: &str) -> Option<String> {
        std::fs::read_to_string(root.join(path)).ok()
    }

    /// The uncommitted work goes along, the untracked files named with it; private ones stay.
    /// The repository signs its commits: this one is not signed. Its files, its index, its
    /// branches and its configuration stay as they are.
    #[test]
    fn a_copy_holds_the_uncommitted_work_and_the_checkout_stays_as_it_is() {
        let bench = Bench::new();
        let signed = bench.dir.path().join("signed");
        let program = bench.dir.path().join("sign");
        std::fs::write(&program, format!("#!/bin/sh\ntouch {signed:?}\nexit 1\n")).unwrap();
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
        git(&bench.repo, &["config", "commit.gpgSign", "true"]);
        git(
            &bench.repo,
            &["config", "gpg.program", program.to_str().unwrap()],
        );
        let hook = bench.repo.join(".git/hooks/post-checkout");
        std::fs::create_dir_all(hook.parent().unwrap()).unwrap();
        std::fs::copy(&program, &hook).unwrap();
        bench.write("README.md", "staged\n");
        git(&bench.repo, &["add", "README.md"]);
        bench.write("README.md", "staged, then edited\n");
        bench.write("new-staged.txt", "staged");
        git(&bench.repo, &["add", "new-staged.txt"]);
        bench.write("dos.crlf", "one\r\n");
        std::fs::remove_file(bench.repo.join("gone.txt")).unwrap();
        bench.write("conf/.env", "KEY=edited");
        bench.write(".env", "KEY=untracked");
        bench.write("asked é.txt", "asked");
        bench.write("not asked.txt", "not asked");
        bench.write("ignored/x", "ignored");
        let before = bench.fingerprint();
        let head = git(&bench.repo, &["rev-parse", "HEAD"]);

        let checkout = bench.around("");
        assert_eq!(
            checkout.untracked().unwrap(),
            [".env", "asked é.txt", "not asked.txt"]
        );
        let asked = ["asked é.txt".to_owned(), ".env".to_owned()];
        let made = checkout
            .now(&asked, &SECRETS, "copy", &bench.scratch)
            .unwrap();
        assert_eq!(made.left_out, ["conf/.env", ".env", "not asked.txt"]);
        let root = checkout.place("kernel-v");
        assert_eq!(root, bench.repo.with_file_name("repo.worktrees/kernel-v"));
        checkout.add(&root, &made.commit).unwrap();
        assert_eq!(bench.fingerprint(), before);
        assert!(!signed.exists(), "neither signed nor hooked");

        assert_eq!(read(&root, "README.md").unwrap(), "staged, then edited\n");
        assert_eq!(read(&root, "new-staged.txt").unwrap(), "staged");
        assert_eq!(read(&root, "dos.crlf").unwrap(), "one\r\n");
        assert_eq!(read(&root, "asked é.txt").unwrap(), "asked");
        assert_eq!(read(&root, "conf/.env").unwrap(), "KEY=committed");
        for gone in ["gone.txt", ".env", "not asked.txt", "ignored/x"] {
            assert!(read(&root, gone).is_none(), "{gone}");
        }
        assert_eq!(git(&root, &["rev-parse", "HEAD^"]), head);
        assert_eq!(git(&root, &["status", "--porcelain"]), "");
        assert_eq!(git(&root, &["branch", "--show-current"]), "");
        let log = git(&root, &["log", "-1", "--format=%G?%an"]);
        assert_eq!(log, "Norcharness");
        // A copy of the copy goes beside it, not one folder deeper.
        let again = Checkout::around(&root, &root).unwrap().unwrap();
        assert_eq!(again.place("kernel-w"), root.with_file_name("kernel-w"));
        assert_eq!(again.repository, checkout.repository);
        // Nothing to add: the commit of the copy itself.
        let same = again.now(&[], &SECRETS, "copy", &bench.scratch).unwrap();
        assert_eq!(same.commit, made.commit);
    }

    /// The files of an earlier point, from the session's own history: over those of now, line
    /// endings as the repository keeps them, what the history leaves aside untouched.
    #[test]
    fn a_copy_holds_the_files_of_a_point_of_the_history() {
        for folder in ["", "sub"] {
            let bench = Bench::new();
            let at = |path: &str| match folder {
                "" => path.to_owned(),
                folder => format!("{folder}/{path}"),
            };
            bench.write(&at("then.txt"), "untracked, there all along");
            bench.write(&at("inside.txt"), "at the point");
            bench.write(&at("deep/later-gone.txt"), "gone since");
            bench.write(&at(".env"), "KEY=untracked");
            bench.write(&at("dist/built.js"), "ignored by the history");
            let history = Worktree::in_place(
                &bench.repo.join(folder),
                &bench.dir.path().join("history"),
                "t-1",
            )
            .unwrap();
            let point = history.checkpoint("point", &bench.scratch).unwrap();
            // Committed since, by the user: the point is over it.
            bench.write("README.md", "committed since\n");
            git(&bench.repo, &["add", "README.md"]);
            git(&bench.repo, &["commit", "-q", "-m", "since"]);
            bench.write(&at("inside.txt"), "since");
            bench.write(&at("then.txt"), "since");
            bench.write(&at("since.txt"), "since");
            std::fs::remove_dir_all(bench.repo.join(at("deep"))).unwrap();
            let before = bench.fingerprint();

            let checkout = bench.around(folder);
            let made = checkout
                .at(&history, &point.commit, &SECRETS, "copy", &bench.scratch)
                .unwrap();
            assert_eq!(made.left_out, [".env"], "{folder:?}");
            let root = checkout.place("kernel-v");
            checkout.add(&root, &made.commit).unwrap();
            assert_eq!(bench.fingerprint(), before);
            assert!(checkout.folder_in(&root).is_dir());
            assert_eq!(read(&root, &at("inside.txt")).unwrap(), "at the point");
            assert_eq!(
                read(&root, &at("then.txt")).unwrap(),
                "untracked, there all along"
            );
            assert_eq!(
                read(&root, &at("deep/later-gone.txt")).unwrap(),
                "gone since"
            );
            assert!(read(&root, &at("since.txt")).is_none());
            assert_eq!(read(&root, "dos.crlf").unwrap(), "one\r\ntwo\r\n");
            assert_eq!(read(&root, "dist/tracked.js").unwrap(), "tracked");
            // Outside the session's folder, its history holds nothing: as now.
            let readme = match folder {
                "" => "bonjour\n",
                _ => "committed since\n",
            };
            assert_eq!(read(&root, "README.md").unwrap(), readme);
            assert_eq!(git(&root, &["status", "--porcelain"]), "");
            assert!(!bench.scratch.join("copy-files").exists());
        }
    }

    #[test]
    fn a_repository_without_a_commit_starts_no_copy() {
        let dir = tempfile::tempdir().unwrap();
        git(dir.path(), &["init", "-q"]);
        let none = Checkout::around(dir.path(), dir.path()).unwrap();
        assert_eq!(none.unwrap_err(), NoCheckout::NoCommit);
    }

    /// A copy goes with its session when it holds nothing of its own, and stays otherwise.
    #[test]
    fn a_copy_that_holds_more_than_it_started_with_stays() {
        let bench = Bench::new();
        bench.write("README.md", "uncommitted\n");
        let checkout = bench.around("");
        let files = checkout.now(&[], &SECRETS, "copy", &bench.scratch).unwrap();
        let (repository, base) = (&checkout.repository, &files.commit);
        let worktrees = git(&bench.repo, &["worktree", "list"]);
        let root = checkout.place("kernel-v");
        type Work = fn(&Path);
        let kept: [(&str, Work); 6] = [
            ("README.md", |r| {
                std::fs::write(r.join("README.md"), "work").unwrap()
            }),
            ("new.txt", |r| {
                std::fs::write(r.join("new.txt"), "work").unwrap()
            }),
            ("ignored/", |r| {
                std::fs::create_dir(r.join("ignored")).unwrap();
                std::fs::write(r.join("ignored/x"), "work").unwrap();
            }),
            ("gone.txt", |r| {
                std::fs::remove_file(r.join("gone.txt")).unwrap()
            }),
            ("on no branch", |r| {
                git(r, &["commit", "-q", "--allow-empty", "-m", "work"]);
            }),
            ("locked", |r| {
                git(r, &["worktree", "lock", "."]);
            }),
        ];
        for (named, work) in kept {
            checkout.add(&root, base).unwrap();
            work(&root);
            let why = remove_copy(repository, &root, base).unwrap().unwrap();
            assert!(why.to_string().contains(named), "{named}: {why:?}");
            assert!(root.join("README.md").exists(), "{named}");
            discard(repository, &root).unwrap();
        }
        let gone: [(&str, Work); 4] = [
            ("nothing", |_| {}),
            ("a build", |r| {
                std::fs::create_dir_all(r.join("node_modules/x")).unwrap();
                std::fs::write(r.join("node_modules/x/y"), "again").unwrap();
            }),
            ("a commit on a branch", |r| {
                git(r, &["switch", "-q", "-c", "mine"]);
                git(r, &["commit", "-q", "--allow-empty", "-m", "work"]);
            }),
            ("itself", |r| std::fs::remove_dir_all(r).unwrap()),
        ];
        for (what, work) in gone {
            checkout.add(&root, base).unwrap();
            work(&root);
            let why = remove_copy(repository, &root, base).unwrap();
            assert_eq!(why, None, "{what}");
            assert!(!root.parent().unwrap().exists(), "{what}");
            assert_eq!(git(&bench.repo, &["worktree", "list"]), worktrees, "{what}");
        }
        assert_eq!(
            git(&bench.repo, &["log", "-1", "--format=%s", "mine"]),
            "work"
        );
    }

    /// What a stop left of a copy goes; what someone else has there stays.
    #[test]
    fn only_what_a_stop_left_of_a_copy_is_cleared() {
        let bench = Bench::new();
        let checkout = bench.around("");
        let head = git(&bench.repo, &["rev-parse", "HEAD"]);
        let (repository, root) = (&checkout.repository, checkout.place("kernel-v"));
        let clear = || remove_cut_copy(repository, &root, &head).unwrap();
        assert!(clear(), "nothing there");
        std::fs::create_dir_all(&root).unwrap();
        assert!(clear() && !root.exists());
        // Stopped while git wrote the files: locked, half of them there.
        checkout.add(&root, &head).unwrap();
        let admin = linked_git_dir(repository, &root).unwrap();
        std::fs::write(admin.join("locked"), "initializing").unwrap();
        std::fs::remove_file(root.join("README.md")).unwrap();
        assert!(clear() && !root.exists() && !admin.exists());
        checkout.add(&root, &head).unwrap();
        assert!(clear() && !root.exists(), "whole, and nobody worked in it");
        checkout.add(&root, &head).unwrap();
        std::fs::write(root.join("mine.txt"), "mine").unwrap();
        assert!(!clear());
        assert_eq!(read(&root, "mine.txt").unwrap(), "mine");
        discard(repository, &root).unwrap();
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("mine.txt"), "mine").unwrap();
        assert!(!clear());
        assert_eq!(read(&root, "mine.txt").unwrap(), "mine");
    }
}
