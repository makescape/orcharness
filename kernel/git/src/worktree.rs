//! Detached worktrees, and folders worked in place with orcharness's own repository.

use crate::checkpoint::add_all;
use crate::command::{
    command, command_direct, git, git_direct, register_separate, resolved, SEPARATE,
};
use crate::entries::fed;
use crate::submodules::{self, SHALLOW};
use crate::GitError;
use serde::Serialize;
use std::path::{Path, PathBuf};

/// Task ids end up in paths and ref names: `[a-z0-9-]{1,64}`, no leading dash.
pub fn validate_task_id(id: &str) -> Result<(), GitError> {
    let ok = !id.is_empty()
        && id.len() <= 64
        && !id.starts_with('-')
        && id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
    ok.then_some(())
        .ok_or_else(|| GitError::InvalidTaskId(id.to_owned()))
}

/// Tasks of one folder share its repository: one baseline commit at a time.
static IN_PLACE: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Folders a dependency manager or a build fills, at any depth: a folder task neither counts
/// them (`check_size`) nor keeps them in its private history, even when no `.gitignore`
/// names them. Its history no longer records what changes inside them.
pub const GENERATED_FOLDERS: &[&str] = &[
    "node_modules",
    ".pnpm-store",
    ".venv",
    "venv",
    "target",
    "dist",
    "build",
    ".next",
    ".turbo",
    "__pycache__",
    ".cache",
];

/// No conversion in the private history of a folder: its blobs are the bytes of the files, for
/// a turn taken back to give them back as they were. The folder's own rules on line endings
/// (`.gitattributes`, `core.autocrlf`) come after this file. Its filters stay.
const RAW_BYTES: &str = "# orcharness: the bytes of the files, as they are\n\
    * -text !eol -ident !working-tree-encoding\n";

/// Writes [`RAW_BYTES`] in a private history. One made without it forgets its index, whose
/// entries would keep the converted blobs of files that did not change since.
fn keep_bytes(git_dir: &Path) -> Result<(), GitError> {
    let file = git_dir.join("info").join("attributes");
    if std::fs::read_to_string(&file).is_ok_and(|text| text == RAW_BYTES) {
        return Ok(());
    }
    match std::fs::remove_file(git_dir.join("index")) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(GitError::Spawn(e)),
        _ => {}
    }
    std::fs::write(file, RAW_BYTES).map_err(GitError::Spawn)
}

/// Leaves [`GENERATED_FOLDERS`] out of the private history of the folder at `path`: its own
/// exclude file (orcharness's, never the folder's), and the index of a history that kept
/// them before, so that `git add -A` stops updating them. Run before each base snapshot.
fn exclude_generated(path: &Path, git_dir: &Path) -> Result<(), GitError> {
    let info = git_dir.join("info");
    std::fs::create_dir_all(&info).map_err(GitError::Spawn)?;
    let mut exclude = String::from("# orcharness: dependency and build folders\n");
    for name in GENERATED_FOLDERS {
        exclude.push_str(name);
        exclude.push_str("/\n");
    }
    std::fs::write(info.join("exclude"), exclude).map_err(GitError::Spawn)?;
    // `-f`, of the index alone here: git would otherwise enter a submodule to see its changes.
    let mut args: Vec<String> = ["rm", "-r", "-f", "-q", "--cached", "--ignore-unmatch", "--"]
        .map(String::from)
        .into();
    args.extend(
        GENERATED_FOLDERS
            .iter()
            .map(|name| format!(":(glob)**/{name}/**")),
    );
    git(path, &args, &[]).map(drop)
}

/// The git dir of the linked worktree `path`, read from `repo` alone: the entry
/// of `worktrees/` whose `gitdir` file names `path`. Nothing inside `path` is read.
pub(crate) fn linked_git_dir(repo: &Path, path: &Path) -> Result<PathBuf, GitError> {
    let common = resolved(git_direct(
        repo,
        ["rev-parse", "--path-format=absolute", "--git-common-dir"],
        &[],
    )?);
    let entries = std::fs::read_dir(common.join("worktrees"))
        .into_iter()
        .flatten()
        .flatten();
    for entry in entries {
        let Ok(pointer) = std::fs::read_to_string(entry.path().join("gitdir")) else {
            continue;
        };
        // `<work tree>/.git`, as git wrote it when it made the worktree.
        let owner = Path::new(pointer.trim()).parent().map(Path::to_path_buf);
        let owner = owner.and_then(|dir| orcharness_kernel_platform::canonicalize(dir).ok());
        if owner.as_deref() == Some(path) {
            return orcharness_kernel_platform::canonicalize(entry.path()).map_err(GitError::Spawn);
        }
    }
    Err(GitError::Failed {
        command: "worktree reopen".into(),
        stderr: format!(
            "{} is no longer a worktree of {}",
            path.display(),
            repo.display()
        ),
    })
}

/// Whether `dir` is in a repository's work tree, with a commit or not. Any
/// other refusal of git (an unsafe owner, say) is an error: such a folder must
/// not be changed in place.
pub fn is_repository(dir: &Path) -> Result<bool, GitError> {
    match git_direct(dir, ["rev-parse", "--is-inside-work-tree"], &[]) {
        Ok(_) => Ok(true),
        Err(GitError::Failed { stderr, .. }) if stderr.contains("not a git repository") => {
            Ok(false)
        }
        Err(error) => Err(error),
    }
}

/// Whether `dir` is in a repository with a commit: a worktree needs one. Any
/// other refusal of git is an error, as for [`is_repository`].
pub fn has_commit(dir: &Path) -> Result<bool, GitError> {
    if !is_repository(dir)? {
        return Ok(false);
    }
    // `-q`: git says nothing about a HEAD without a commit, and fails aloud for the rest.
    match git_direct(dir, ["rev-parse", "--verify", "-q", "HEAD^{commit}"], &[]) {
        Ok(_) => Ok(true),
        Err(GitError::Failed { stderr, .. }) if stderr.is_empty() => Ok(false),
        Err(error) => Err(error),
    }
}

/// The git dir a repository shares with its worktrees (objects, refs, configuration),
/// where orcharness runs git for a task on it. A linked worktree or a repository made
/// with `--separate-git-dir` keeps it outside its own folder.
pub fn common_dir(repo: &Path) -> Result<PathBuf, GitError> {
    let dir = git_direct(
        repo,
        ["rev-parse", "--path-format=absolute", "--git-common-dir"],
        &[],
    )?;
    Ok(resolved(dir))
}

/// The files the configuration of the git dir `common_dir` includes, which git reads on
/// every command as it reads `config`: each `include.path` and `includeIf.<condition>.path`
/// of `config`, `config.worktree` and each linked worktree's `config.worktree`, whatever
/// the condition, then of the files they include in turn. Read from each file alone
/// (`git config --file`, which follows no include), never from the merged configuration.
/// A path is the one git opens, spelled as git spells it: `~/` from the home, a relative
/// one from the folder of the file that names it as that file was named, never through
/// the target of a link. Nothing is resolved here: a link, and the target it leads to,
/// are the caller's to judge. Absent files are listed too.
///
/// A file git cannot read, or an include not resolved here (`~user/`, another user's
/// home), goes to [`Includes::failed`]: the rest is still read and listed. `Err` only
/// when git cannot run.
pub fn config_includes(common_dir: &Path) -> Result<Includes, GitError> {
    let mut queue = vec![
        common_dir.join("config"),
        common_dir.join("config.worktree"),
    ];
    if let Ok(entries) = std::fs::read_dir(common_dir.join("worktrees")) {
        queue.extend(entries.flatten().map(|e| e.path().join("config.worktree")));
    }
    let mut read = Vec::new();
    let mut found = Vec::new();
    let mut failed = Vec::new();
    // Git stops at a depth of 10; a cycle or a fan-out stops here.
    while let Some(file) = queue.pop() {
        if read.contains(&file) || read.len() >= 256 || !file.is_file() {
            continue;
        }
        read.push(file.clone());
        let mut command = crate::command::bare(common_dir, None);
        command
            .args(["config", "--null", "--file"])
            .arg(&file)
            .args(["--get-regexp", r"^include(if\..*)?\.path$"]);
        let output = command.output().map_err(GitError::Spawn)?;
        match output.status.code() {
            Some(0) => {}
            // No such key.
            Some(1) => continue,
            _ => {
                failed.push(file.clone());
                continue;
            }
        }
        for record in output.stdout.split(|b| *b == 0).filter(|r| !r.is_empty()) {
            let Some(value) = record
                .iter()
                .position(|b| *b == b'\n')
                .map(|at| &record[at + 1..])
            else {
                continue;
            };
            let value = path_of_bytes(value);
            // `~user/`: another user's home, not resolved here; refused rather than missed.
            if value.to_string_lossy().starts_with('~') && !value.starts_with("~") {
                failed.push(value);
                continue;
            }
            let path = match value.strip_prefix("~") {
                Ok(rest) => match orcharness_kernel_platform::home_dir() {
                    Some(home) => home.join(rest),
                    None => continue,
                },
                Err(_) if value.is_absolute() => value,
                Err(_) => file.parent().unwrap_or(common_dir).join(value),
            };
            if !found.contains(&path) {
                found.push(path.clone());
            }
            queue.push(path);
        }
    }
    Ok(Includes { found, failed })
}

/// What [`config_includes`] read of a configuration.
#[derive(Debug, Default)]
pub struct Includes {
    /// Each included file, by the name git opens it by.
    pub found: Vec<PathBuf>,
    /// A configuration file git could not read, or an include path not resolved: what
    /// they include, or name, is unknown.
    pub failed: Vec<PathBuf>,
}

#[cfg(unix)]
pub(crate) fn path_of_bytes(bytes: &[u8]) -> PathBuf {
    use std::os::unix::ffi::OsStrExt;
    PathBuf::from(std::ffi::OsStr::from_bytes(bytes))
}

#[cfg(not(unix))]
pub(crate) fn path_of_bytes(bytes: &[u8]) -> PathBuf {
    PathBuf::from(String::from_utf8_lossy(bytes).into_owned())
}

/// The actual root of the repository containing this directory.
pub fn repository_root(repo: &Path) -> Result<PathBuf, GitError> {
    git_direct(repo, ["rev-parse", "--show-toplevel"], &[]).map(resolved)
}

/// The branch checked out in `dir`, if any.
pub fn current_branch(dir: &Path) -> Result<Option<String>, GitError> {
    match git_direct(dir, ["symbolic-ref", "--short", "-q", "HEAD"], &[]) {
        Ok(branch) => Ok(Some(branch).filter(|b| !b.is_empty())),
        Err(GitError::Failed { .. }) => Ok(None),
        Err(error) => Err(error),
    }
}

/// A task's checkout together with the Git references used to track its work.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Worktree {
    /// Root of the repository that owns the objects and refs.
    pub repo: PathBuf,
    /// Path where the task runs, either a linked checkout or the project itself.
    pub path: PathBuf,
    /// Full ID of the start commit used as the baseline for task changes.
    pub base: String,
    /// Fully qualified ref pointing at the latest checkpoint.
    pub checkpoint_ref: String,
}

impl Worktree {
    /// Creates `path` as a detached worktree of `repo` at `base` (a commit-ish).
    pub fn create(repo: &Path, path: &Path, task_id: &str, base: &str) -> Result<Self, GitError> {
        Self::create_at(repo, path, task_id, base, None)
    }

    /// [`Self::create`], its files those of `checkout` when given: a task whose base
    /// (what its diff, apply and restore count from) is not the tree it starts with.
    pub fn create_at(
        repo: &Path,
        path: &Path,
        task_id: &str,
        base: &str,
        checkout: Option<&str>,
    ) -> Result<Self, GitError> {
        validate_task_id(task_id)?;
        let repo = resolved(git_direct(repo, ["rev-parse", "--show-toplevel"], &[])?);
        let commit = |name: &str| {
            git_direct(
                &repo,
                [
                    "rev-parse",
                    "--verify",
                    "--end-of-options",
                    &format!("{name}^{{commit}}"),
                ],
                &[],
            )
        };
        let base = commit(base)?;
        let checkout = match checkout {
            Some(name) => commit(name)?,
            None => base.clone(),
        };
        command_direct(&repo)?.add_worktree(path, &checkout)?;
        let registered = (|| {
            let path = orcharness_kernel_platform::canonicalize(path).map_err(GitError::Spawn)?;
            register_separate(&path, linked_git_dir(&repo, &path)?, false)?;
            Ok(path)
        })();
        let path = match registered {
            Ok(path) => path,
            Err(error) => {
                if let Err(cleanup) = remove_linked(&repo, path) {
                    eprintln!("orcharness: could not roll back worktree creation: {cleanup}");
                }
                return Err(error);
            }
        };
        Ok(Self {
            path,
            repo,
            base,
            checkpoint_ref: format!("refs/orcharness/checkpoints/{task_id}"),
        })
    }

    /// Opens again the worktree `create` made for `task_id`, after the app that
    /// ran it stopped. Refused when the directory is gone or is no longer a
    /// worktree of `repo`, or when `base` is not a commit there.
    pub fn reopen(repo: &Path, path: &Path, task_id: &str, base: &str) -> Result<Self, GitError> {
        validate_task_id(task_id)?;
        let path = orcharness_kernel_platform::canonicalize(path).map_err(GitError::Spawn)?;
        let repo = resolved(git_direct(repo, ["rev-parse", "--show-toplevel"], &[])?);
        // The task wrote in `path` before the app stopped: the repository says
        // which git dir is its own, never the folder.
        register_separate(&path, linked_git_dir(&repo, &path)?, false)?;
        let base = git_direct(
            &repo,
            [
                "rev-parse",
                "--verify",
                "--end-of-options",
                &format!("{base}^{{commit}}"),
            ],
            &[],
        )?;
        Ok(Self {
            path,
            repo,
            base,
            checkpoint_ref: format!("refs/orcharness/checkpoints/{task_id}"),
        })
    }

    /// The task directory itself, for a container made for one run where the
    /// task must change the files in place. Its repository is orcharness's own, in
    /// `git_dir` (orcharness's data): nothing is written in the directory, which may
    /// be read-only for orcharness or have a repository of its own, left untouched.
    /// The base commit is the directory as found (tracked, untracked, minus
    /// ignored); checkpoints use a private index and their own ref, as elsewhere.
    pub fn in_place(dir: &Path, git_dir: &Path, task_id: &str) -> Result<Self, GitError> {
        validate_task_id(task_id)?;
        let path = orcharness_kernel_platform::canonicalize(dir).map_err(GitError::Spawn)?;
        if !path.is_dir() {
            return Err(GitError::Spawn(std::io::Error::other(format!(
                "{} is not a folder",
                path.display()
            ))));
        }
        std::fs::create_dir_all(git_dir).map_err(GitError::Spawn)?;
        let git_dir = orcharness_kernel_platform::canonicalize(git_dir).map_err(GitError::Spawn)?;
        let _baseline = IN_PLACE.lock().unwrap_or_else(|p| p.into_inner());
        register_separate(&path, git_dir.clone(), true)?;
        git(&path, ["init", "-q"], &[])?;
        exclude_generated(&path, &git_dir)?;
        keep_bytes(&git_dir)?;
        add_all(&path, &[])?;
        git(
            &path,
            [
                "-c",
                "user.name=orcharness",
                "-c",
                "user.email=orcharness@localhost",
                "-c",
                "commit.gpgsign=false",
                "commit",
                "-q",
                "--allow-empty",
                "--no-verify",
                "-m",
                "orcharness: task folder at the start",
            ],
            &[],
        )?;
        let base = git(
            &path,
            ["rev-parse", "--verify", "--end-of-options", "HEAD^{commit}"],
            &[],
        )?;
        Ok(Self {
            repo: path.clone(),
            path,
            base,
            checkpoint_ref: format!("refs/orcharness/checkpoints/{task_id}"),
        })
    }

    /// Opens again the directory `in_place` took for `task_id`, after the app
    /// that ran it stopped. Refused when the directory or orcharness's repository
    /// is gone, or when `base` is not a commit there.
    pub fn reopen_in_place(
        dir: &Path,
        git_dir: &Path,
        task_id: &str,
        base: &str,
    ) -> Result<Self, GitError> {
        validate_task_id(task_id)?;
        let path = orcharness_kernel_platform::canonicalize(dir).map_err(GitError::Spawn)?;
        let git_dir = orcharness_kernel_platform::canonicalize(git_dir).map_err(GitError::Spawn)?;
        register_separate(&path, git_dir.clone(), true)?;
        // A history made before the list: its checkpoints leave them out from now on.
        {
            let _baseline = IN_PLACE.lock().unwrap_or_else(|p| p.into_inner());
            exclude_generated(&path, &git_dir)?;
            keep_bytes(&git_dir)?;
        }
        let base = git(
            &path,
            [
                "rev-parse",
                "--verify",
                "--end-of-options",
                &format!("{base}^{{commit}}"),
            ],
            &[],
        )?;
        Ok(Self {
            repo: path.clone(),
            path,
            base,
            checkpoint_ref: format!("refs/orcharness/checkpoints/{task_id}"),
        })
    }

    /// Whether the checkpoints of this task keep the bytes of the files as they are: those of
    /// a folder worked in place do, a worktree's hold what git would commit.
    pub fn keeps_bytes(&self) -> bool {
        crate::command::own_git_dir(&self.path).is_some_and(|git_dir| {
            std::fs::read_to_string(git_dir.join("info").join("attributes"))
                .is_ok_and(|text| text == RAW_BYTES)
        })
    }

    /// Shared git directory of the repository (objects, refs): what `git`
    /// inside the worktree needs to read.
    pub fn common_dir(&self) -> Result<PathBuf, GitError> {
        let dir = git(
            &self.path,
            ["rev-parse", "--path-format=absolute", "--git-common-dir"],
            &[],
        )?;
        Ok(resolved(dir))
    }

    /// Detects content a checkout of `checkpoint` cannot recreate, including ignored files.
    /// A disposable index lets Git compare to the checkpoint without writing new objects.
    pub fn clean_at_checkpoint(&self, checkpoint: &str, index: &Path) -> Result<bool, GitError> {
        let admin = linked_git_dir(&self.repo, &self.path)?;
        if admin.join("locked").exists() {
            return Ok(false);
        }
        let head = git(&self.path, ["rev-parse", "--verify", "HEAD"], &[])?;
        match git(
            &self.path,
            ["merge-base", "--is-ancestor", &head, checkpoint],
            &[],
        ) {
            Ok(_) => {}
            Err(GitError::Failed { stderr, .. }) if stderr.is_empty() => return Ok(false),
            Err(error) => return Err(error),
        }
        let env = [("GIT_INDEX_FILE", index.as_os_str())];
        git(&self.path, ["read-tree", checkpoint], &env)?;
        let status = git(
            &self.path,
            [
                "status",
                "--porcelain=v1",
                "-z",
                "--untracked-files=all",
                "--ignored=matching",
                "--no-renames",
                SHALLOW,
            ],
            &env,
        )?;
        // The first status column compares the checkpoint to HEAD. Only the
        // second column (the actual files) matters here, as do ?? and !!.
        if status
            .split('\0')
            .any(|entry| entry.as_bytes().get(1).is_some_and(|b| *b != b' '))
        {
            return Ok(false);
        }
        // A checkout leaves the folder of a submodule empty, whatever is in this one.
        let mut listing = command(&self.path)?;
        listing.envs(env);
        let entries = fed(listing, &["ls-files", "--stage", "-z"], b"")?;
        Ok(submodules::held(&self.path, &admin, &entries).is_empty())
    }

    /// Keep a pristine task's base reachable when it has not needed a checkpoint ref yet.
    pub fn pin_checkpoint_if_absent(&self, checkpoint: &str) -> Result<(), GitError> {
        if self.commit_of(&self.checkpoint_ref).as_deref().ok() == Some(checkpoint) {
            return Ok(());
        }
        git(
            &self.path,
            ["update-ref", &self.checkpoint_ref, checkpoint, ""],
            &[],
        )
        .map(drop)
    }

    /// Removes the worktree directory; checkpoints stay reachable by their ref.
    pub fn remove(&self) -> Result<(), GitError> {
        remove_linked(&self.repo, &self.path)?;
        let mut registry = SEPARATE.lock().unwrap_or_else(|p| p.into_inner());
        registry.retain(|known| known.work_tree != self.path);
        Ok(())
    }
}

fn remove_linked(repo: &Path, path: &Path) -> Result<(), GitError> {
    git_direct(
        repo,
        [
            "worktree".as_ref(),
            "remove".as_ref(),
            "--force".as_ref(),
            path.as_os_str(),
        ],
        &[],
    )
    .map(drop)
}

#[cfg(test)]
mod tests {
    /// Git opens an include by the name it was given and resolves a relative include
    /// from the folder of that name, never from where a link leads: so are they listed.
    #[cfg(unix)]
    #[test]
    fn includes_are_listed_by_the_name_git_opens_them_by() {
        let dir = tempfile::tempdir().unwrap();
        let dir = orcharness_kernel_platform::canonicalize(dir.path()).unwrap();
        let repo = crate::tests::init_repo(&dir);
        let target = dir.join("elsewhere");
        std::fs::create_dir_all(&target).unwrap();
        std::fs::write(target.join("real.cfg"), "[include]\n\tpath = sub.cfg\n").unwrap();
        let named = dir.join("named.cfg");
        std::os::unix::fs::symlink(target.join("real.cfg"), &named).unwrap();
        let mut config = std::fs::OpenOptions::new()
            .append(true)
            .open(repo.join(".git/config"))
            .unwrap();
        use std::io::Write;
        writeln!(config, "[include]\n\tpath = {}", named.display()).unwrap();
        let mut found = super::config_includes(&repo.join(".git")).unwrap().found;
        found.sort();
        assert_eq!(found, [named, dir.join("sub.cfg")]);
    }

    #[test]
    fn a_commit_is_told_from_no_commit_and_from_a_repository_git_refuses() {
        let dir = tempfile::tempdir().unwrap();
        let empty = dir.path().join("empty");
        std::fs::create_dir_all(&empty).unwrap();
        assert!(!super::has_commit(&empty).unwrap(), "not a repository");
        super::git_direct(&empty, ["init", "-q"], &[]).unwrap();
        assert!(!super::has_commit(&empty).unwrap(), "no commit yet");
        let repo = crate::tests::init_repo(dir.path());
        assert!(super::has_commit(&repo).unwrap());
        std::fs::write(repo.join(".git/config"), "[").unwrap();
        assert!(super::has_commit(&repo).is_err());
    }

    use super::*;
    use crate::tests::init_repo;
    #[cfg(unix)]
    use std::process::Command;

    #[test]
    fn a_worktree_reopens_where_it_stopped_and_nowhere_else() {
        let dir = tempfile::tempdir().unwrap();
        let repo = init_repo(dir.path());
        let path = dir.path().join("wt");
        let first = Worktree::create(&repo, &path, "t-1", "HEAD").unwrap();
        let scratch = dir.path().join("scratch");
        std::fs::create_dir_all(&scratch).unwrap();
        std::fs::write(path.join("a.py"), "a = 1\n").unwrap();
        let before = first.checkpoint("tour 1", &scratch).unwrap();

        let again = Worktree::reopen(&repo, &path, "t-1", &first.base).unwrap();
        assert_eq!(
            (&again.path, &again.base, &again.checkpoint_ref),
            (&first.path, &first.base, &first.checkpoint_ref)
        );
        std::fs::write(path.join("b.py"), "b = 2\n").unwrap();
        let after = again.checkpoint("tour 2", &scratch).unwrap();
        assert_eq!(
            after.parent, before.commit,
            "the checkpoints go on from the last one"
        );

        let other = tempfile::tempdir().unwrap();
        let foreign = init_repo(other.path());
        assert!(Worktree::reopen(&foreign, &path, "t-1", &first.base).is_err());
        assert!(
            Worktree::reopen(&repo, &repo, "t-1", &first.base).is_err(),
            "the checkout itself is not the worktree"
        );
        std::fs::remove_dir_all(&path).unwrap();
        assert!(Worktree::reopen(&repo, &path, "t-1", &first.base).is_err());
    }

    #[test]
    fn an_in_place_directory_reopens_from_orcharness_kernel_s_repository() {
        let dir = tempfile::tempdir().unwrap();
        let task_dir = dir.path().join("task");
        let git_dir = dir.path().join("data/repos/t-4");
        std::fs::create_dir_all(&task_dir).unwrap();
        let first = Worktree::in_place(&task_dir, &git_dir, "t-4").unwrap();
        let again = Worktree::reopen_in_place(&task_dir, &git_dir, "t-4", &first.base).unwrap();
        assert_eq!(again.base, first.base);
        assert_eq!(again.path, first.path);
        assert!(!task_dir.join(".git").exists());
        assert!(Worktree::reopen_in_place(&task_dir, &git_dir, "t-4", "absent").is_err());
        assert!(
            Worktree::reopen_in_place(&task_dir, &dir.path().join("gone"), "t-4", "HEAD").is_err()
        );
    }

    /// Dependency and build folders stay out of a folder's private history at any depth,
    /// without a `.gitignore`, and leave a history that had kept them; a file of the same
    /// name stays in, and the folder's own files are untouched.
    #[test]
    fn a_folder_history_leaves_dependency_and_build_folders_out() {
        let dir = tempfile::tempdir().unwrap();
        let task_dir = dir.path().join("task");
        let git_dir = dir.path().join("data/repos/t-5");
        for name in GENERATED_FOLDERS {
            std::fs::create_dir_all(task_dir.join("api").join(name)).unwrap();
            std::fs::write(task_dir.join("api").join(name).join("x.js"), "x").unwrap();
        }
        std::fs::create_dir_all(task_dir.join("node_modules/pkg")).unwrap();
        std::fs::write(task_dir.join("node_modules/pkg/index.js"), "x").unwrap();
        std::fs::write(task_dir.join("build.rs"), "fn main() {}").unwrap();
        std::fs::write(task_dir.join("api/dist.txt"), "kept").unwrap();
        // A history made before the list kept a dependency folder in its index.
        register_separate(
            &orcharness_kernel_platform::canonicalize(&task_dir).unwrap(),
            {
                std::fs::create_dir_all(&git_dir).unwrap();
                orcharness_kernel_platform::canonicalize(&git_dir).unwrap()
            },
            true,
        )
        .unwrap();
        git(&task_dir, ["init", "-q"], &[]).unwrap();
        git(&task_dir, ["add", "-A"], &[]).unwrap();
        let tracked = |task: &Worktree| {
            git(
                &task.path,
                ["ls-tree", "-r", "--name-only", &task.base],
                &[],
            )
            .unwrap()
        };
        let first = Worktree::in_place(&task_dir, &git_dir, "t-5").unwrap();
        assert_eq!(
            tracked(&first),
            "api/dist.txt\nbuild.rs",
            "{}",
            tracked(&first)
        );
        assert!(!task_dir.join(".git").exists());
        assert!(!task_dir.join(".gitignore").exists());
        // A change inside one is not a change of the session.
        let scratch = dir.path().join("scratch");
        std::fs::create_dir_all(&scratch).unwrap();
        std::fs::write(task_dir.join("node_modules/pkg/index.js"), "changed").unwrap();
        std::fs::write(task_dir.join("api/dist.txt"), "changed").unwrap();
        let changed = first.checkpoint("turn", &scratch).unwrap();
        let paths: Vec<_> = changed.changes.iter().map(|c| c.path.as_str()).collect();
        assert_eq!(paths, ["api/dist.txt"]);
        let again = Worktree::reopen_in_place(&task_dir, &git_dir, "t-5", &first.base).unwrap();
        assert_eq!(again.base, first.base);
    }

    #[cfg(unix)]
    #[test]
    fn in_place_keeps_its_repository_outside_a_read_only_task_directory() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        // The task directory has a repository of its own, and orcharness may not write in it.
        let task_dir = init_repo(dir.path());
        std::fs::write(task_dir.join("data.csv"), "a\n").unwrap();
        let own_head = git(&task_dir, ["rev-parse", "HEAD"], &[]).unwrap();
        let own_refs = git(&task_dir, ["for-each-ref"], &[]).unwrap();
        let git_dir = dir.path().join("data/repos/t-1");
        let task = Worktree::in_place(&task_dir.join("."), &git_dir, "t-1").unwrap();
        assert_eq!(
            task.path,
            orcharness_kernel_platform::canonicalize(&task_dir).unwrap()
        );
        let scratch = dir.path().join("scratch");
        std::fs::create_dir_all(&scratch).unwrap();

        std::fs::write(task_dir.join("new.py"), "x = 1\n").unwrap();
        let first = task.checkpoint("tour 1", &scratch).unwrap();
        assert_eq!(first.changes.len(), 1, "{:?}", first.changes);
        assert_eq!(first.changes[0].path, "new.py");
        // The task's own repository did not move and got no orcharness ref.
        let mut own = Command::new("git");
        own.arg("-C").arg(&task_dir).args(["rev-parse", "HEAD"]);
        assert_eq!(
            String::from_utf8(own.output().unwrap().stdout)
                .unwrap()
                .trim(),
            own_head
        );
        let mut refs = Command::new("git");
        refs.arg("-C").arg(&task_dir).arg("for-each-ref");
        assert_eq!(
            String::from_utf8(refs.output().unwrap().stdout)
                .unwrap()
                .trim(),
            own_refs
        );
        assert!(git_dir.join("HEAD").is_file());

        // A read-only directory works too: nothing is written in it.
        let locked = dir.path().join("locked");
        std::fs::create_dir_all(&locked).unwrap();
        std::fs::write(locked.join("input.txt"), "x\n").unwrap();
        // An execute-only file (mode 111) cannot be read: it is left out, not fatal.
        std::fs::write(locked.join("tool"), "#!/bin/sh\n").unwrap();
        std::fs::set_permissions(locked.join("tool"), std::fs::Permissions::from_mode(0o111))
            .unwrap();
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o555)).unwrap();
        let task = Worktree::in_place(&locked, &dir.path().join("data/repos/t-2"), "t-2").unwrap();
        assert!(!locked.join(".git").exists());
        assert_eq!(
            task.checkpoint("tour 1", &scratch).unwrap().changes.len(),
            0
        );
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(Worktree::in_place(&dir.path().join("absent"), &git_dir, "t-3").is_err());
    }

    #[test]
    fn task_ids_are_safe_for_paths_and_refs() {
        for good in ["t1", "task-42", "a"] {
            assert!(validate_task_id(good).is_ok());
        }
        for bad in ["", "-x", "../a", "A", "a/b", "a b", &"x".repeat(65)] {
            assert!(validate_task_id(bad).is_err(), "{bad}");
        }
    }
}
