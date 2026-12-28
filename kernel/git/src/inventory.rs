//! What a task's worktree holds that removing it would lose, and its removal in two steps:
//! moved aside, looked at again where no path leads to it any more, then deleted.
//!
//! Everything a checkout of the checkpoint does not bring back counts: files that differ
//! from it, untracked and ignored ones, a staged version, what a submodule folder holds, a
//! repository of its own, and the commits only this worktree reaches (its `HEAD`, the
//! moves of that `HEAD`, its own refs), since they go with its git dir.

use crate::command::{git, git_direct, git_raw, register_separate, SEPARATE};
use crate::ignored::Ignored;
use crate::submodules::{self, SHALLOW};
use crate::worktree::{linked_git_dir, path_of_bytes, Worktree};
use crate::GitError;
use std::collections::BTreeSet;
use std::ffi::OsStr;
use std::path::{Path, PathBuf};

/// Names kept of one list; the rest is counted in a last entry.
const LISTED: usize = 1000;
/// Commits named on one command line.
const COMMITS: usize = 200;

/// What a worktree holds beside its checkpoint, by kind. Equal inventories: nothing that
/// counts changed in between.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Inventory {
    /// The commit its `HEAD` names.
    pub head: String,
    /// The branch checked out there, if any: a task's worktree starts detached.
    pub branch: Option<String>,
    /// `HEAD` is not among the ancestors of the checkpoint: the worktree made again from the
    /// checkpoint would not be where this one is.
    pub elsewhere: bool,
    /// Tracked files that differ from the checkpoint, or whose staged version is nowhere else.
    pub tracked: Vec<String>,
    /// Untracked files.
    pub untracked: Vec<String>,
    /// Ignored files and folders, as git names them.
    pub ignored: Vec<String>,
    /// Each ignored file, those of the folders included.
    pub ignored_files: Ignored,
    /// Submodules with anything in their folder or their git dir.
    pub submodules: Vec<String>,
    /// Those of the tracked and untracked files that are symbolic links, with what they name.
    pub links: Vec<String>,
    /// Commits no ref of the repository reaches, repositories in place of `.git` or among the
    /// ignored files, and folders that cannot be read.
    pub unrecoverable: Vec<String>,
    /// Git operations under way there, and locks.
    pub operations: Vec<String>,
}

fn capped(mut names: Vec<String>) -> Vec<String> {
    if names.len() > LISTED {
        let more = names.len() - LISTED;
        names.truncate(LISTED);
        names.push(format!("… and {more} more"));
    }
    names
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

/// What git leaves in the git dir of a worktree while an operation is under way.
const OPERATIONS: [(&str, &str); 8] = [
    ("locked", "the worktree is locked in git"),
    ("index.lock", "a git command holds the index"),
    ("MERGE_HEAD", "a git merge is not finished"),
    ("CHERRY_PICK_HEAD", "a git cherry-pick is not finished"),
    ("REVERT_HEAD", "a git revert is not finished"),
    ("BISECT_LOG", "a git bisect is not finished"),
    ("rebase-merge", "a git rebase is not finished"),
    ("rebase-apply", "a git rebase is not finished"),
];

impl Worktree {
    /// Reads what the worktree holds beside `checkpoint`. Writes nothing but `index`, a
    /// private one that must not exist yet: git compares the content of every file. `private`
    /// says which ignored files hold secrets.
    pub fn inventory(
        &self,
        checkpoint: &str,
        index: &Path,
        private: &dyn Fn(&str) -> bool,
    ) -> Result<Inventory, GitError> {
        let admin = linked_git_dir(&self.repo, &self.path)?;
        self.inventory_from(&admin, checkpoint, index, private)
    }

    /// [`Self::inventory`], the git dir of the worktree known: one moved aside is no longer
    /// where the repository says.
    fn inventory_from(
        &self,
        admin: &Path,
        checkpoint: &str,
        index: &Path,
        private: &dyn Fn(&str) -> bool,
    ) -> Result<Inventory, GitError> {
        let mut found = Inventory {
            head: git(&self.path, ["rev-parse", "--verify", "HEAD"], &[])?,
            branch: git(&self.path, ["symbolic-ref", "--short", "-q", "HEAD"], &[]).ok(),
            ..Inventory::default()
        };
        found.elsewhere = match git(
            &self.path,
            ["merge-base", "--is-ancestor", &found.head, checkpoint],
            &[],
        ) {
            Ok(_) => false,
            Err(GitError::Failed { stderr, .. }) if stderr.is_empty() => true,
            Err(error) => return Err(error),
        };
        found.operations = OPERATIONS
            .iter()
            .filter(|(name, _)| admin.join(name).symlink_metadata().is_ok())
            .map(|(_, said)| (*said).to_owned())
            .collect();
        // The files, then the submodules: both from one private index of the checkpoint.
        let env = [("GIT_INDEX_FILE", index.as_os_str())];
        git(&self.path, ["read-tree", checkpoint], &env)?;
        let status = self.raw(
            &[
                "status",
                "--porcelain=v1",
                "-z",
                "--untracked-files=all",
                "--ignored=matching",
                "--no-renames",
                SHALLOW,
            ],
            index,
        )?;
        let mut tracked = BTreeSet::new();
        let mut ignored = Vec::new();
        for entry in status.split(|byte| *byte == 0).filter(|e| e.len() > 3) {
            // The first column compares the checkpoint to HEAD: only the second, the actual
            // files, matters, as do `??` and `!!`.
            let (kind, path) = (entry[1], &entry[3..]);
            match kind {
                b' ' => continue,
                b'?' => found.untracked.push(text(path)),
                b'!' => {
                    found.ignored.push(text(path));
                    ignored.push(path_of_bytes(path));
                    continue;
                }
                _ => {
                    tracked.insert(text(path));
                }
            }
            let path = path_of_bytes(path);
            if let Ok(target) = std::fs::read_link(self.path.join(&path)) {
                found
                    .links
                    .push(format!("{} -> {}", path.display(), target.display()));
            }
        }
        for path in self.staged_nowhere_else(checkpoint)? {
            tracked.insert(path);
        }
        found.tracked = tracked.into_iter().collect();
        // Any with something there, changed or not: git enters none to tell.
        let entries = self.raw(&["ls-files", "--stage", "-z"], index)?;
        found.submodules = submodules::held(&self.path, admin, &entries);
        found.ignored_files = Ignored::read(&self.path, &ignored, private);
        let within = &found.ignored_files;
        found.unrecoverable.extend(
            (within.repositories.iter())
                .map(|folder| format!("{folder} is a repository of its own"))
                .chain((within.unread.iter()).map(|folder| format!("{folder} cannot be read"))),
        );
        // A linked worktree has a file there, whatever it says: git never reads it.
        if self.path.join(".git").is_dir() {
            found
                .unrecoverable
                .push(".git is a repository of its own".into());
        }
        for commit in self.own_commits(admin, checkpoint)? {
            let short: String = commit.chars().take(12).collect();
            found.unrecoverable.push(format!("commit {short}"));
        }
        for list in [
            &mut found.tracked,
            &mut found.untracked,
            &mut found.ignored,
            &mut found.submodules,
            &mut found.links,
            &mut found.unrecoverable,
        ] {
            *list = capped(std::mem::take(list));
        }
        Ok(found)
    }

    fn raw(&self, args: &[&str], index: &Path) -> Result<Vec<u8>, GitError> {
        let mut command = crate::command::command(&self.path)?;
        let output = command
            .args(args)
            .env("GIT_INDEX_FILE", index)
            .output()
            .map_err(GitError::Spawn)?;
        if !output.status.success() {
            let args: Vec<_> = args.iter().map(std::ffi::OsString::from).collect();
            return Err(crate::command::failed(&args, &output.stderr));
        }
        Ok(output.stdout)
    }

    /// The files whose version in the worktree's own index is neither in `HEAD` nor in the
    /// checkpoint: staged, then changed again.
    fn staged_nowhere_else(&self, checkpoint: &str) -> Result<Vec<String>, GitError> {
        let against = |commit: &str| -> Result<BTreeSet<Vec<u8>>, GitError> {
            let names = git_raw(
                &self.path,
                [
                    "diff-index",
                    "--cached",
                    "--no-renames",
                    "--diff-filter=d",
                    "--name-only",
                    "-z",
                    commit,
                    "--",
                ],
            )?;
            Ok(names
                .split(|byte| *byte == 0)
                .filter(|name| !name.is_empty())
                .map(<[u8]>::to_vec)
                .collect())
        };
        let staged = against("HEAD")?;
        if staged.is_empty() {
            return Ok(Vec::new());
        }
        Ok(staged
            .intersection(&against(checkpoint)?)
            .map(|name| format!("{} (staged)", text(name)))
            .collect())
    }

    /// The commits the removal of this worktree would leave without a ref: asked of the
    /// repository, whose refs stay, about every commit the worktree's git dir names.
    fn own_commits(&self, admin: &Path, checkpoint: &str) -> Result<Vec<String>, GitError> {
        let mut named = BTreeSet::new();
        let id = |word: &str| {
            let hex = word.len() >= 40 && word.bytes().all(|b| b.is_ascii_hexdigit());
            (hex && word.bytes().any(|b| b != b'0')).then(|| word.to_owned())
        };
        named.extend(id(&git(
            &self.path,
            ["rev-parse", "--verify", "HEAD"],
            &[],
        )?));
        for line in std::fs::read_to_string(admin.join("logs/HEAD"))
            .unwrap_or_default()
            .lines()
        {
            named.extend(line.split(' ').take(2).filter_map(id));
        }
        for name in ["ORIG_HEAD", "MERGE_HEAD", "CHERRY_PICK_HEAD", "REVERT_HEAD"] {
            let read = std::fs::read_to_string(admin.join(name)).unwrap_or_default();
            named.extend(read.lines().filter_map(id));
        }
        // `refs/worktree/`, `refs/bisect/`, `refs/rewritten/`: only this worktree's.
        let mut folders = vec![admin.join("refs")];
        while let Some(folder) = folders.pop() {
            for entry in std::fs::read_dir(folder).into_iter().flatten().flatten() {
                match entry.file_type() {
                    Ok(kind) if kind.is_dir() => folders.push(entry.path()),
                    _ => named.extend(id(std::fs::read_to_string(entry.path())
                        .unwrap_or_default()
                        .trim())),
                }
            }
        }
        let named: Vec<String> = named.into_iter().collect();
        let mut lost = BTreeSet::new();
        for some in named.chunks(COMMITS) {
            let mut args = vec!["rev-list", "--ignore-missing"];
            let limit = format!("--max-count={}", LISTED + 1);
            args.push(&limit);
            args.extend(some.iter().map(String::as_str));
            args.extend(["--not", checkpoint, "--glob=refs/*"]);
            let found = git_direct(&self.repo, args, &[])?;
            lost.extend(found.lines().map(str::to_owned));
        }
        Ok(lost.into_iter().collect())
    }

    /// Removes the worktree only if it still holds exactly `seen`: moved to `aside`, a
    /// path on the same volume that must not exist, where nothing that knows its former
    /// path writes any more, and read again there. `Err(found)`: something changed, and
    /// the worktree is back in its place, untouched. Once `Ok`, [`Aside::discard`] deletes
    /// it. `index`: as for [`Self::inventory`].
    pub fn take_aside(
        &self,
        aside: &Path,
        seen: &Inventory,
        checkpoint: &str,
        index: &Path,
        private: &dyn Fn(&str) -> bool,
    ) -> Result<Result<Aside, Inventory>, GitError> {
        let admin = linked_git_dir(&self.repo, &self.path)?;
        if aside.symlink_metadata().is_ok() {
            return Err(GitError::Failed {
                command: "worktree release".into(),
                stderr: "an earlier release was not finished".into(),
            });
        }
        std::fs::rename(&self.path, aside).map_err(GitError::InUse)?;
        // Registered by the name git's commands look it up by: found otherwise, they would
        // take their repository from the `.git` of the task.
        let read = orcharness_kernel_platform::canonicalize(aside)
            .map_err(GitError::Spawn)
            .and_then(|path| {
                register_separate(&path, admin.clone(), false)?;
                let there = Self {
                    path,
                    ..self.clone()
                };
                let read = there.inventory_from(&admin, checkpoint, index, private);
                forget(&there.path);
                read
            });
        let taken = Aside {
            repo: self.repo.clone(),
            path: self.path.clone(),
            aside: aside.to_path_buf(),
        };
        if self.path.symlink_metadata().is_ok() {
            return Err(replaced());
        }
        if read.as_ref().is_ok_and(|found| found == seen) {
            return Ok(Ok(taken));
        }
        taken.put_back()?;
        read.map(Err)
    }
}

/// The branch that holds `commit` in `repo`, local or remote-tracking, `wanted` (its full ref)
/// before any other: work found there again without the task. `None`: the commit is not in
/// the repository, or no branch reaches it any more. Nothing is asked of the network.
pub fn branch_holding(
    repo: &Path,
    commit: &str,
    wanted: Option<&str>,
) -> Result<Option<String>, GitError> {
    let named = format!("{commit}^{{commit}}");
    let known = [
        "rev-parse",
        "--verify",
        "--quiet",
        "--end-of-options",
        &named,
    ];
    match git_direct(repo, known, &[]) {
        Ok(_) => {}
        Err(GitError::Failed { stderr, .. }) if stderr.is_empty() => return Ok(None),
        Err(error) => return Err(error),
    }
    let holding = git_direct(
        repo,
        [
            "for-each-ref",
            "--format=%(refname)",
            "--contains",
            commit,
            "refs/heads/",
            "refs/remotes/",
        ],
        &[],
    )?;
    // `origin/HEAD` names another one of the list.
    let mut branches = holding.lines().filter(|name| !name.ends_with("/HEAD"));
    let first = branches.clone().next();
    Ok(branches
        .find(|name| Some(*name) == wanted)
        .or(first)
        .map(str::to_owned))
}

/// Names no path: a client whose request holds the task id would not be shown the error.
fn replaced() -> GitError {
    GitError::Failed {
        command: "worktree release".into(),
        stderr: "another folder took the place of the worktree while it was moved aside: both \
                 are kept, side by side in the worktrees of the data folder"
            .into(),
    }
}

fn forget(work_tree: &Path) {
    let mut registry = SEPARATE.lock().unwrap_or_else(|p| p.into_inner());
    registry.retain(|known| known.work_tree != work_tree);
}

/// A worktree moved aside, to delete or to put back.
#[derive(Debug, Clone)]
pub struct Aside {
    /// The repository it is registered in.
    pub repo: PathBuf,
    /// Where it was.
    pub path: PathBuf,
    /// Where it is.
    pub aside: PathBuf,
}

impl Aside {
    /// Ends the removal: [`Self::unregister`], then [`Self::delete`]. Asked again after a
    /// stop, it goes on.
    pub fn discard(&self) -> Result<(), GitError> {
        self.unregister()?;
        self.delete()
    }

    /// Removes its registration from the repository, so that its place can be taken again.
    pub fn unregister(&self) -> Result<(), GitError> {
        let registered = git_direct(&self.repo, ["worktree", "list", "--porcelain"], &[])?
            .lines()
            .filter_map(|line| line.strip_prefix("worktree "))
            .any(|known| same_place(Path::new(known), &self.path));
        // Its folder is gone from there: git removes the registration alone.
        if registered && self.path.symlink_metadata().is_err() {
            git_direct(
                &self.repo,
                [
                    OsStr::new("worktree"),
                    "remove".as_ref(),
                    "--force".as_ref(),
                    self.path.as_os_str(),
                ],
                &[],
            )?;
        }
        forget(&self.path);
        Ok(())
    }

    /// Deletes its files, once [`Self::unregister`] went through. Long for the dependencies of
    /// a project: nothing else needs to wait for it.
    pub fn delete(&self) -> Result<(), GitError> {
        let mut removed = std::fs::remove_dir_all(&self.aside);
        if (removed.as_ref()).is_err_and(|e| e.kind() == std::io::ErrorKind::PermissionDenied) {
            // Some tools leave their folders read-only: nothing can be removed from one.
            open_folders(&self.aside);
            removed = std::fs::remove_dir_all(&self.aside);
        }
        match removed {
            Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
                Err(GitError::Remove(self.aside.clone(), error))
            }
            _ => Ok(()),
        }
    }

    /// Brings it back where it was, when nothing took its place.
    pub fn put_back(&self) -> Result<(), GitError> {
        if self.path.symlink_metadata().is_ok() {
            return Err(replaced());
        }
        std::fs::rename(&self.aside, &self.path)
            .map_err(|error| GitError::Remove(self.aside.clone(), error))
    }
}

/// Gives the folders beneath `root` back to their owner, links never followed.
#[cfg(unix)]
fn open_folders(root: &Path) {
    use std::os::unix::fs::PermissionsExt;
    let mut folders = vec![root.to_path_buf()];
    while let Some(folder) = folders.pop() {
        let _ = std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(0o700));
        for entry in std::fs::read_dir(&folder).into_iter().flatten().flatten() {
            if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
                folders.push(entry.path());
            }
        }
    }
}

#[cfg(not(unix))]
fn open_folders(_: &Path) {}

/// Whether both name one place, its last folder being gone: git may print another spelling
/// of the folder above.
fn same_place(one: &Path, other: &Path) -> bool {
    let spelled = |path: &Path| {
        let above = path.parent().and_then(|above| {
            orcharness_kernel_platform::canonicalize(above)
                .ok()
                .zip(path.file_name())
        });
        above.map_or_else(|| path.to_path_buf(), |(above, name)| above.join(name))
    };
    spelled(one) == spelled(other)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::init_repo;

    const ID: [&str; 4] = ["-c", "user.name=t", "-c", "user.email=t@t"];

    struct Setup {
        dir: tempfile::TempDir,
        repo: PathBuf,
        worktree: Worktree,
    }

    impl Setup {
        fn new() -> Self {
            let dir = tempfile::tempdir().unwrap();
            let repo = init_repo(dir.path());
            let path = dir.path().join("worktrees/t-1");
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            let worktree = Worktree::create(&repo, &path, "t-1", "HEAD").unwrap();
            Self {
                dir,
                repo,
                worktree,
            }
        }

        fn write(&self, name: &str, content: &str) {
            let path = self.worktree.path.join(name);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, content).unwrap();
        }

        fn git(&self, args: &[&str]) -> String {
            git(&self.worktree.path, args, &[]).unwrap()
        }

        fn commit(&self, message: &str) -> String {
            self.git(&[&ID[..], &["commit", "-qam", message]].concat());
            self.git(&["rev-parse", "HEAD"])
        }

        fn index(&self) -> PathBuf {
            tempfile::Builder::new()
                .tempdir_in(self.dir.path())
                .unwrap()
                .keep()
                .join("index")
        }

        fn read(&self) -> Inventory {
            self.read_at(&self.worktree.base)
        }

        fn read_at(&self, checkpoint: &str) -> Inventory {
            self.worktree
                .inventory(checkpoint, &self.index(), &|path| path.ends_with(".env"))
                .unwrap()
        }

        fn take(&self, seen: &Inventory) -> Result<Result<Aside, Inventory>, GitError> {
            let aside = self.dir.path().join("worktrees/.releasing-t-1");
            self.worktree
                .take_aside(&aside, seen, &self.worktree.base, &self.index(), &|_| false)
        }
    }

    fn clean(found: &Inventory) -> bool {
        let head = found.head.clone();
        *found
            == Inventory {
                head,
                ..Inventory::default()
            }
    }

    #[test]
    fn a_pristine_or_checkpointed_worktree_holds_nothing_of_its_own() {
        let setup = Setup::new();
        assert!(clean(&setup.read()), "{:?}", setup.read());
        setup.write("new.txt", "kept by the checkpoint");
        let scratch = setup.dir.path().join("scratch");
        std::fs::create_dir_all(&scratch).unwrap();
        let checkpoint = setup.worktree.checkpoint("turn 1", &scratch).unwrap();
        let found = setup.read_at(&checkpoint.commit);
        assert!(clean(&found), "{found:?}");
        assert_eq!(setup.read().untracked, ["new.txt"]);
    }

    #[test]
    fn every_kind_of_file_the_checkpoint_does_not_hold_is_named() {
        let setup = Setup::new();
        setup.write("README.md", "changed");
        setup.write("notes/a b.txt", "x");
        setup.write("ignored/cache.bin", "x");
        let found = setup.read();
        assert_eq!(found.tracked, ["README.md"]);
        assert_eq!(found.untracked, ["notes/a b.txt"]);
        assert_eq!(found.ignored, ["ignored/"]);
        std::fs::remove_file(setup.worktree.path.join("README.md")).unwrap();
        assert_eq!(setup.read().tracked, ["README.md"], "deleted");
    }

    #[cfg(unix)]
    #[test]
    fn a_link_is_named_with_what_it_names() {
        let setup = Setup::new();
        std::os::unix::fs::symlink("/elsewhere", setup.worktree.path.join("data")).unwrap();
        let found = setup.read();
        assert_eq!(found.links, ["data -> /elsewhere"]);
        assert_eq!(found.untracked, ["data"]);
    }

    /// Staged, then put back as it was: the files say nothing, the index holds the only copy.
    #[test]
    fn a_staged_version_that_is_nowhere_else_is_named() {
        let setup = Setup::new();
        setup.write("README.md", "staged only");
        setup.git(&["add", "README.md"]);
        setup.write("README.md", "bonjour\n");
        assert_eq!(setup.read().tracked, ["README.md (staged)"]);
    }

    #[test]
    fn commits_only_the_worktree_reaches_are_named_until_a_ref_holds_them() {
        let setup = Setup::new();
        let base = setup.worktree.base.clone();
        setup.write("README.md", "committed");
        let own = setup.commit("mine");
        let short = |commit: &str| format!("commit {}", &commit[..12]);
        assert_eq!(setup.read_at(&own).unrecoverable, Vec::<String>::new());
        assert!(!setup.read_at(&own).elsewhere);
        let found = setup.read();
        assert!(found.elsewhere && found.unrecoverable == [short(&own)]);
        // The files are those of the base again: only the reflog names the commit.
        setup.git(&["reset", "-q", "--hard", &base]);
        let found = setup.read();
        assert_eq!(found.unrecoverable, [short(&own)]);
        assert!(found.tracked.is_empty(), "{found:?}");
        // A ref of this worktree goes with it, a branch stays.
        setup.git(&["update-ref", "refs/worktree/mine", &own]);
        assert_eq!(setup.read().unrecoverable, [short(&own)]);
        setup.git(&["branch", "kept", &own]);
        assert!(clean(&setup.read()), "{:?}", setup.read());
        setup.git(&["checkout", "-q", "-b", "work"]);
        assert_eq!(setup.read().branch.as_deref(), Some("work"));
    }

    #[test]
    fn a_submodule_with_anything_in_its_folder_is_named() {
        let setup = Setup::new();
        let head = setup.worktree.base.clone();
        let entry = format!("160000,{head},vendor/lib");
        setup.git(&["update-index", "--add", "--cacheinfo", &entry]);
        std::fs::create_dir_all(setup.worktree.path.join("vendor/lib")).unwrap();
        let with = setup.commit("a submodule");
        assert_eq!(setup.read_at(&with).submodules, Vec::<String>::new());
        // Git itself says nothing of this file.
        setup.write("vendor/lib/work.txt", "x");
        assert_eq!(setup.read_at(&with).submodules, ["vendor/lib"]);
        std::fs::remove_file(setup.worktree.path.join("vendor/lib/work.txt")).unwrap();
        // The git dir a submodule left there may hold branches of its own.
        let admin = linked_git_dir(&setup.repo, &setup.worktree.path).unwrap();
        std::fs::create_dir_all(admin.join("modules/lib")).unwrap();
        assert_eq!(setup.read_at(&with).submodules, ["lib"]);
    }

    #[test]
    fn a_git_operation_or_a_repository_in_place_of_the_link_is_named() {
        let setup = Setup::new();
        let admin = linked_git_dir(&setup.repo, &setup.worktree.path).unwrap();
        std::fs::write(admin.join("index.lock"), "").unwrap();
        std::fs::write(admin.join("locked"), "").unwrap();
        assert_eq!(setup.read().operations.len(), 2);
        let link = setup.worktree.path.join(".git");
        std::fs::remove_file(&link).unwrap();
        std::fs::create_dir(&link).unwrap();
        assert_eq!(
            setup.read().unrecoverable,
            [".git is a repository of its own"]
        );
    }

    /// A repository cloned in an ignored folder may hold commits of its own.
    #[test]
    fn a_repository_among_the_ignored_files_is_named() {
        let setup = Setup::new();
        setup.write("ignored/clone/.git/HEAD", "ref: refs/heads/main");
        setup.write("ignored/.env", "x");
        let found = setup.read();
        assert_eq!(
            found.unrecoverable,
            ["ignored/clone/ is a repository of its own"]
        );
        assert_eq!(found.ignored_files.private, ["ignored/.env"]);
        assert_eq!(found.ignored, ["ignored/"]);
    }

    /// An ignored file that appears while the worktree goes brings it back.
    #[test]
    fn an_ignored_file_that_appeared_since_brings_the_worktree_back() {
        let setup = Setup::new();
        setup.write("ignored/a.bin", "x");
        let seen = setup.read();
        setup.write("ignored/late.bin", "hours of work");
        let found = setup.take(&seen).unwrap().unwrap_err();
        assert_eq!(found.ignored, seen.ignored, "git says the same");
        let drift = found.ignored_files.since(&seen.ignored_files);
        assert_eq!(drift.new, ["ignored/late.bin"]);
        assert!(setup.worktree.path.join("ignored/late.bin").exists());
        setup.take(&setup.read()).unwrap().unwrap();
    }

    #[test]
    fn a_commit_is_held_by_a_local_or_a_remote_branch_and_by_no_other_ref() {
        let setup = Setup::new();
        setup.write("README.md", "published");
        let commit = setup.commit("mine");
        let held = |wanted| branch_holding(&setup.repo, &commit, wanted).unwrap();
        assert_eq!(held(None), None);
        setup.git(&["update-ref", "refs/orcharness/checkpoints/t-1", &commit]);
        setup.git(&["tag", "v1", &commit]);
        assert_eq!(held(None), None, "a tag or a checkpoint is no branch");
        setup.git(&["update-ref", "refs/remotes/origin/feat", &commit]);
        assert_eq!(held(None).as_deref(), Some("refs/remotes/origin/feat"));
        setup.git(&["branch", "work", &commit]);
        assert_eq!(held(None).as_deref(), Some("refs/heads/work"));
        let wanted = Some("refs/remotes/origin/feat");
        assert_eq!(held(wanted).as_deref(), wanted);
        setup.git(&["update-ref", "-d", "refs/remotes/origin/feat"]);
        assert_eq!(held(wanted).as_deref(), Some("refs/heads/work"));
        let absent = "0123456789012345678901234567890123456789";
        assert_eq!(branch_holding(&setup.repo, absent, None).unwrap(), None);
    }

    #[test]
    fn a_long_list_is_cut_and_counted() {
        let names = capped((0..LISTED + 3).map(|n| n.to_string()).collect());
        assert_eq!(names.len(), LISTED + 1);
        assert_eq!(names[LISTED], "… and 3 more");
    }

    #[test]
    fn a_worktree_taken_aside_unchanged_is_discarded_and_its_place_is_free() {
        let setup = Setup::new();
        // Never consulted, there as in its place: a task can write it.
        std::fs::write(
            setup.worktree.path.join(".git"),
            "gitdir: /nonexistent-untrusted\n",
        )
        .unwrap();
        let seen = setup.read();
        let aside = setup.take(&seen).unwrap().unwrap();
        assert!(!setup.worktree.path.exists() && aside.aside.is_dir());
        aside.discard().unwrap();
        // Again, as after a stop halfway.
        aside.discard().unwrap();
        assert!(!aside.aside.exists());
        let list = git_direct(&setup.repo, ["worktree", "list"], &[]).unwrap();
        assert_eq!(list.lines().count(), 1, "{list}");
        Worktree::create(&setup.repo, &setup.worktree.path, "t-1", "HEAD").unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn a_read_only_folder_does_not_stop_the_removal() {
        use std::os::unix::fs::PermissionsExt;
        let setup = Setup::new();
        setup.write("ignored/module/file", "x");
        let module = setup.worktree.path.join("ignored/module");
        std::fs::set_permissions(&module, std::fs::Permissions::from_mode(0o500)).unwrap();
        let aside = setup.take(&setup.read()).unwrap().unwrap();
        aside.discard().unwrap();
        assert!(!aside.aside.exists());
    }

    #[test]
    fn a_worktree_that_changed_since_it_was_seen_goes_back_untouched() {
        let setup = Setup::new();
        let seen = setup.read();
        setup.write("late.txt", "work");
        let found = setup.take(&seen).unwrap().unwrap_err();
        assert_eq!(found.untracked, ["late.txt"]);
        let late = setup.worktree.path.join("late.txt");
        assert_eq!(std::fs::read_to_string(late).unwrap(), "work");
        // It works as before: git still finds it, by the path it had.
        assert_eq!(setup.read().untracked, ["late.txt"]);
    }

    #[test]
    fn a_worktree_left_aside_goes_back_unless_its_place_is_taken() {
        let setup = Setup::new();
        let aside = setup.take(&setup.read()).unwrap().unwrap();
        // One already aside is never overwritten.
        std::fs::create_dir(&setup.worktree.path).unwrap();
        assert!(aside.put_back().is_err() && aside.aside.is_dir());
        std::fs::remove_dir(&setup.worktree.path).unwrap();
        aside.put_back().unwrap();
        assert!(clean(&setup.read()));
        std::fs::create_dir(&aside.aside).unwrap();
        assert!(setup.take(&setup.read()).is_err());
        assert!(clean(&setup.read()), "left where it was");
    }
}
