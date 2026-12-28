//! Where a session works. A git repository gets a worktree; anything else is
//! worked on as it is, and a session without a project has a folder of its own.
use super::task::{written_by_a_task, Written};
use ignore::WalkBuilder;
use serde::{Deserialize, Serialize};
use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};

/// Folders of the sessions without a project, in the data directory.
pub(super) const SESSIONS: &str = "sessions";
/// Run folders of `usecase` and `bench`, in the data directory: each holds the case's
/// prepared repository ([`RUN_REPO`]), whose `.git` its task's worktree shares, beside
/// the run's canary and report.
pub const RUNS: &str = "runs";
/// The case repository's folder in a run folder: `<data>/runs/<run>/repo`, whose `.git`
/// is the only Git dir `check_grants` accepts under `runs`.
pub const RUN_REPO: &str = "repo";
/// Where the harness keeps the worktrees of its tasks.
#[cfg(test)]
const WORKTREES: &str = "worktrees";
/// A folder task keeps a private history of the whole folder: past this size,
/// each snapshot would cost more than the task itself.
const MAX_FOLDER_FILES: usize = 20_000;
const MAX_FOLDER_BYTES: u64 = 2 * 1024 * 1024 * 1024;

/// Whether a task writes in its own checkout or works in a supplied folder.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Placement {
    /// Task files live in a separate Git worktree.
    Worktree,
    /// Task files are read and written in the selected folder.
    Folder,
}

/// Why a session works in the folder itself rather than in a worktree, so that
/// the app says the true reason. `Missing`: there is nothing to work in, and
/// no session starts there ([`placement`] refuses it).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum FolderReason {
    /// Not in a git repository.
    NoRepository,
    /// In a git repository without a commit: a worktree has nothing to start from.
    NoCommit,
    /// Sessions without a project, and folders a task already worked in place,
    /// stay folders whatever git says of them now.
    InPlace,
    /// The folder is gone (deleted, moved, renamed).
    Missing,
}

/// What a session would do in a folder. `branch` is the one checked out in a
/// repository, none on a detached HEAD: the worktree of a task has no branch of
/// its own, so this is all that says where its work starts. `reason`: why a
/// folder is not given a worktree, none for one that is.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct FolderInfo {
    /// Placement selected for a new session in this location.
    pub kind: Placement,
    /// Current project branch, if it can be identified.
    pub branch: Option<String>,
    /// Reason a worktree is not offered for this folder.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<FolderReason>,
    /// Sessions worked in place there (`in-place`), and a new one that asks for a worktree
    /// gets a copy of the repository all the same. The placement above stays the default one.
    #[serde(
        rename = "worktreeOnRequest",
        skip_serializing_if = "std::ops::Not::not"
    )]
    pub worktree_on_request: bool,
    /// Sessions worked in place there, and one that asks for a worktree is refused: why.
    #[serde(rename = "worktreeRefused", skip_serializing_if = "Option::is_none")]
    pub worktree_refused: Option<FolderReason>,
    /// For worktree placement, whether the coordinator can get a Git worktree rather
    /// than a protected copy. Worker protocol, engine and mode are checked separately.
    #[serde(rename = "workerWorktree", skip_serializing_if = "Option::is_none")]
    pub worker_worktree: Option<bool>,
}

/// Whether `folder` is there to work in. Only its absence is `Ok(false)`: a
/// file in its place, or a folder that cannot be read, is an error of its own.
pub fn exists(folder: &Path) -> Result<bool, String> {
    match fs::metadata(folder) {
        Ok(found) if found.is_dir() => Ok(true),
        Ok(_) => Err(format!("{} is not a folder", folder.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(format!("{}: {e}", folder.display())),
    }
}

/// The refusal of a folder that is gone, said the same wherever it is met.
pub fn missing(folder: &Path) -> String {
    format!(
        "{} no longer exists: it was deleted, moved or renamed",
        folder.display()
    )
}

/// A worktree needs a repository with a commit.
fn has_commit(dir: &Path) -> Result<bool, String> {
    orcharness_kernel_git::has_commit(dir).map_err(|e| format!("{}: {e}", dir.display()))
}

/// The branch checked out in `dir`, if any.
pub fn current_branch(dir: &Path) -> Result<Option<String>, String> {
    orcharness_kernel_git::current_branch(dir).map_err(|e| e.to_string())
}

/// The folder of a session started without a project. Not a repository.
pub fn session_folder(data_dir: &Path, task_id: &str) -> Result<PathBuf, String> {
    let path = data_dir.join(SESSIONS).join(task_id);
    fs::create_dir_all(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    orcharness_kernel_platform::canonicalize(&path).map_err(|e| format!("{}: {e}", path.display()))
}

/// Removes the folder of a deleted session started without a project.
pub fn remove_session_folder(data_dir: &Path, task_id: &str) -> Result<(), String> {
    let path = data_dir.join(SESSIONS).join(task_id);
    match fs::remove_dir_all(&path) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
            Err(format!("{}: {e}", path.display()))
        }
        _ => Ok(()),
    }
}

/// The session on screen says what it was told: a folder changed since then does not start.
/// A repository given a worktree may be worked in place instead, as the user asks: the
/// kernel's profile guards its `.git` entry and settings as for any folder (`git_protected`).
pub fn confirmed(data_dir: &Path, folder: &Path, expected: Placement) -> Result<Placement, String> {
    let found = placement(data_dir, folder)?;
    if found == expected || (found, expected) == (Placement::Worktree, Placement::Folder) {
        Ok(expected)
    } else {
        Err(format!(
            "{} changed since it was chosen: open a new session",
            folder.display()
        ))
    }
}

/// Classifies where a new task would run for the supplied project path.
pub fn placement(data_dir: &Path, folder: &Path) -> Result<Placement, String> {
    placement_and_reason(data_dir, folder).map(|(placement, _)| placement)
}

/// [`placement`], and why a folder is not given a worktree. A folder that is
/// gone is refused: git would only say it cannot change into it.
pub fn placement_and_reason(
    data_dir: &Path,
    folder: &Path,
) -> Result<(Placement, Option<FolderReason>), String> {
    if !exists(folder)? {
        return Err(missing(folder));
    }
    // Resolved once: what is checked here is what git is then asked about.
    let asked =
        orcharness_kernel_platform::canonicalize(folder).unwrap_or_else(|_| folder.to_path_buf());
    // A task could write there, `.git` included: git is not asked what that folder
    // is. Sessions without a project and folders worked in place stay folders.
    match written_by_a_task(data_dir, &asked) {
        Some(Written::Worktree) => {
            return Err(format!(
                "{} is the worktree of a session: open its project",
                folder.display()
            ))
        }
        Some(Written::Folder) => return Ok((Placement::Folder, Some(FolderReason::InPlace))),
        None => {}
    }
    if !orcharness_kernel_git::is_repository(&asked)
        .map_err(|e| format!("{}: {e}", asked.display()))?
    {
        return Ok((Placement::Folder, Some(FolderReason::NoRepository)));
    }
    Ok(if has_commit(&asked)? {
        (Placement::Worktree, None)
    } else {
        (Placement::Folder, Some(FolderReason::NoCommit))
    })
}

/// Refuses a folder too big to snapshot, before anything of it is copied. Only
/// what a snapshot takes counts: the `.gitignore` files of the folder and the
/// user's global ones, as `git add -A` reads them from orcharness's private history,
/// and never the dependency and build folders ([`GENERATED_FOLDERS`]), which that
/// history leaves out. Not `git ls-files`: it lists a whole home folder before its
/// first line, and this walk stops at the limit.
///
/// [`GENERATED_FOLDERS`]: orcharness_kernel_git::GENERATED_FOLDERS
pub fn check_size(folder: &Path) -> Result<(), String> {
    let (mut files, mut bytes) = (0, 0);
    // Where the files are, by entry of the folder: the refusal names the biggest.
    let mut by_entry: std::collections::HashMap<std::ffi::OsString, usize> = Default::default();
    let walk = WalkBuilder::new(folder)
        .standard_filters(false)
        .git_ignore(true)
        .git_global(true)
        .require_git(false)
        .filter_entry(|entry| {
            let name = entry.file_name();
            name != OsStr::new(".git")
                && !(entry.file_type().is_some_and(|kind| kind.is_dir())
                    && entry.depth() > 0
                    && orcharness_kernel_git::GENERATED_FOLDERS
                        .iter()
                        .any(|generated| name == OsStr::new(generated)))
        })
        .build();
    // What orcharness cannot list, git will not snapshot either.
    for entry in walk.flatten() {
        // Links are not followed: a link counts as one small file.
        if entry.file_type().is_none_or(|kind| kind.is_dir()) {
            continue;
        }
        files += 1;
        bytes += entry.metadata().map_or(0, |found| found.len());
        if let Some(first) = entry
            .path()
            .strip_prefix(folder)
            .ok()
            .and_then(|rest| rest.components().next())
        {
            *by_entry.entry(first.as_os_str().to_owned()).or_default() += 1;
        }
        if files > MAX_FOLDER_FILES || bytes > MAX_FOLDER_BYTES {
            return Err(too_big(folder, files > MAX_FOLDER_FILES, &by_entry));
        }
    }
    Ok(())
}

/// The real reason, and what the user can do about it.
fn too_big(
    folder: &Path,
    files: bool,
    by_entry: &std::collections::HashMap<std::ffi::OsString, usize>,
) -> String {
    let limit = match files {
        true => format!("more than {} files", grouped(MAX_FOLDER_FILES)),
        false => format!("more than {} GiB", MAX_FOLDER_BYTES >> 30),
    };
    let most = by_entry
        .iter()
        .max_by_key(|(_, count)| **count)
        .filter(|(_, count)| **count > MAX_FOLDER_FILES / 4)
        .map(|(name, _)| format!(", most of them in {}", Path::new(name).display()))
        .unwrap_or_default();
    format!(
        "{} holds {limit}{most}, without counting dependency and build folders (node_modules, \
         .venv, target, dist, build…): too many for a session without Git, whose private history \
         copies them at each snapshot. Initialize Git there (git init, then a commit) with a \
         .gitignore for what it generates, or choose a subfolder.",
        folder.display()
    )
}

/// 20000 as « 20,000 ».
fn grouped(n: usize) -> String {
    let digits = n.to_string();
    let mut out = String::new();
    for (i, digit) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(digit);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(dir: &Path, args: &[&str]) {
        let done = std::process::Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .output()
            .unwrap();
        assert!(done.status.success(), "{args:?}");
    }

    fn commit(dir: &Path) {
        run(
            dir,
            &[
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@t",
                "commit",
                "-q",
                "--allow-empty",
                "-m",
                "x",
            ],
        );
    }

    #[test]
    fn a_detached_head_has_no_branch() {
        let dir = tempfile::tempdir().unwrap();
        run(dir.path(), &["init", "-q", "-b", "trunk"]);
        commit(dir.path());
        assert_eq!(
            current_branch(dir.path()).unwrap().as_deref(),
            Some("trunk")
        );
        run(dir.path(), &["checkout", "-q", "--detach"]);
        assert_eq!(current_branch(dir.path()).unwrap(), None);
    }

    #[test]
    fn only_a_repository_with_a_commit_gets_a_worktree() {
        let data = tempfile::tempdir().unwrap();
        let folder = tempfile::tempdir().unwrap();
        let place = || placement(data.path(), folder.path()).unwrap();
        assert_eq!(place(), Placement::Folder);
        run(folder.path(), &["init", "-q"]);
        assert_eq!(place(), Placement::Folder);
        commit(folder.path());
        assert_eq!(place(), Placement::Worktree);
    }

    #[test]
    fn a_committed_project_defaults_to_a_detached_worktree_and_accepts_explicit_folder() {
        use crate::engine::ScriptedEngine;
        use crate::harness::{Harness, HarnessConfig, NullSink};
        use crate::permissions::{Decision, StaticApprover};
        use std::sync::Arc;

        if orcharness_kernel_sandbox::testing::backend_or_skip().is_none()
            || orcharness_kernel_python::find_python().is_none()
        {
            return;
        }
        let project = tempfile::tempdir().unwrap();
        let project = orcharness_kernel_platform::canonicalize(project.path()).unwrap();
        run(&project, &["init", "-q", "-b", "trunk"]);
        fs::write(project.join("edit.txt"), "base\n").unwrap();
        run(&project, &["add", "edit.txt"]);
        commit(&project);
        let data = tempfile::tempdir().unwrap();
        let harness = Harness::open(
            HarnessConfig::new(data.path()),
            Arc::new(StaticApprover(Decision::Allow)),
            Arc::new(NullSink),
        )
        .unwrap();
        assert_eq!(
            placement(data.path(), &project).unwrap(),
            Placement::Worktree
        );
        let detached = harness
            .create_task(&project, "default-place", "HEAD")
            .unwrap();
        assert_ne!(detached.worktree.path, project);
        assert_eq!(current_branch(&detached.worktree.path).unwrap(), None);
        harness.close_task(detached).unwrap();
        let paths = [
            ".git/HEAD",
            ".git/index",
            ".git/config",
            ".git/refs/heads/trunk",
        ];
        let before = paths.map(|path| fs::read(project.join(path)).unwrap());

        assert_eq!(
            confirmed(data.path(), &project, Placement::Folder).unwrap(),
            Placement::Folder
        );
        let mut task = harness
            .create_task_in_folder(&project, "explicit-folder")
            .unwrap();
        assert_eq!(task.worktree.path, project);
        fs::write(project.join("edit.txt"), "changed in place\n").unwrap();
        harness
            .run_turn(
                &mut task,
                "Make the folder change",
                &mut ScriptedEngine::from_cells::<&str>(&[]),
            )
            .unwrap();
        let checkpoint = task
            .worktree
            .commit_of(&task.worktree.checkpoint_ref)
            .unwrap();
        assert_eq!(
            task.worktree
                .diff(&task.worktree.base, &checkpoint)
                .unwrap()[0]
                .path,
            "edit.txt"
        );
        harness.close_task(task).unwrap();
        assert_eq!(
            before,
            paths.map(|path| fs::read(project.join(path)).unwrap())
        );
    }

    #[test]
    fn a_folder_says_why_it_gets_no_worktree() {
        let data = tempfile::tempdir().unwrap();
        let folder = tempfile::tempdir().unwrap();
        let reason = || placement_and_reason(data.path(), folder.path()).unwrap();
        assert_eq!(
            reason(),
            (Placement::Folder, Some(FolderReason::NoRepository))
        );
        run(folder.path(), &["init", "-q"]);
        assert_eq!(reason(), (Placement::Folder, Some(FolderReason::NoCommit)));
        commit(folder.path());
        assert_eq!(reason(), (Placement::Worktree, None));
        let session = session_folder(data.path(), "t1").unwrap();
        assert_eq!(
            placement_and_reason(data.path(), &session).unwrap(),
            (Placement::Folder, Some(FolderReason::InPlace))
        );
    }

    /// Deleted after it was chosen: refused with what happened, never with
    /// git's "cannot change to", nor taken for a folder without git.
    #[test]
    fn a_folder_that_is_gone_is_refused_as_such() {
        let data = tempfile::tempdir().unwrap();
        let parent = tempfile::tempdir().unwrap();
        let folder = parent.path().join("project");
        fs::create_dir(&folder).unwrap();
        assert_eq!(exists(&folder), Ok(true));
        fs::remove_dir(&folder).unwrap();
        assert_eq!(exists(&folder), Ok(false));
        let refused = placement(data.path(), &folder).unwrap_err();
        assert!(refused.contains("no longer exists"), "{refused}");
        assert!(confirmed(data.path(), &folder, Placement::Folder)
            .unwrap_err()
            .contains("no longer exists"));
        fs::write(&folder, "a file").unwrap();
        assert!(exists(&folder).unwrap_err().contains("is not a folder"));
    }

    #[test]
    fn a_folder_that_changed_since_its_choice_does_not_start() {
        let data = tempfile::tempdir().unwrap();
        let folder = tempfile::tempdir().unwrap();
        let confirm = |expected| confirmed(data.path(), folder.path(), expected);
        assert_eq!(confirm(Placement::Folder), Ok(Placement::Folder));
        run(folder.path(), &["init", "-q"]);
        commit(folder.path());
        assert_eq!(confirm(Placement::Worktree), Ok(Placement::Worktree));
        // A repository may be worked in place, as the user asks.
        assert_eq!(confirm(Placement::Folder), Ok(Placement::Folder));
        // A folder that became a repository after its choice still does not get a worktree.
        let plain = tempfile::tempdir().unwrap();
        assert!(confirmed(data.path(), plain.path(), Placement::Worktree).is_err());
    }

    #[test]
    fn a_session_folder_is_not_a_repository() {
        let data = tempfile::tempdir().unwrap();
        let path = session_folder(data.path(), "desk-t").unwrap();
        assert!(path.is_dir());
        assert!(!path.join(".git").exists());
        assert_eq!(placement(data.path(), &path), Ok(Placement::Folder));
    }

    #[test]
    fn a_folder_a_task_worked_in_stays_a_folder_whatever_appears_in_it() {
        let data = tempfile::tempdir().unwrap();
        let folder = tempfile::tempdir().unwrap();
        fs::create_dir_all(folder.path().join("src")).unwrap();
        let history = crate::harness::folder_history(data.path(), folder.path()).unwrap();
        fs::create_dir_all(&history).unwrap();
        // What the task could leave: a repository with a commit.
        run(folder.path(), &["init", "-q"]);
        commit(folder.path());
        let place = |dir: &Path| placement(data.path(), dir);
        assert_eq!(place(folder.path()), Ok(Placement::Folder));
        assert_eq!(place(&folder.path().join("src")), Ok(Placement::Folder));
        // Nothing says who made that repository: without the history, git is asked.
        fs::remove_dir_all(&history).unwrap();
        assert_eq!(place(folder.path()), Ok(Placement::Worktree));
    }

    #[test]
    fn the_worktree_of_a_task_is_not_a_project() {
        let data = tempfile::tempdir().unwrap();
        let worktree = data.path().join(WORKTREES).join("desk-t");
        fs::create_dir_all(worktree.join("src")).unwrap();
        // Whatever the task left there, a repository of its own included.
        run(&worktree, &["init", "-q"]);
        commit(&worktree);
        assert!(placement(data.path(), &worktree).is_err());
        assert!(placement(data.path(), &worktree.join("src")).is_err());
    }

    #[test]
    fn a_session_folder_stays_a_folder_inside_a_repository() {
        let data = tempfile::tempdir().unwrap();
        run(data.path(), &["init", "-q"]);
        commit(data.path());
        let path = session_folder(data.path(), "desk-t").unwrap();
        assert_eq!(placement(data.path(), &path), Ok(Placement::Folder));
    }

    /// Over the limit, the user reads why and what to do: the limit passed, where most of
    /// the files are, and the ways out.
    #[test]
    fn a_small_folder_passes_and_a_crowded_one_says_why_and_what_to_do() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("a.txt"), "a").unwrap();
        assert!(check_size(dir.path()).is_ok());
        let sub = dir.path().join("photos");
        fs::create_dir(&sub).unwrap();
        for index in 0..=MAX_FOLDER_FILES {
            fs::File::create(sub.join(index.to_string())).unwrap();
        }
        let refused = check_size(dir.path()).unwrap_err();
        for part in [
            "more than 20,000 files",
            "most of them in photos",
            "without counting dependency and build folders",
            "git init",
            "choose a subfolder",
        ] {
            assert!(refused.contains(part), "{part}: {refused}");
        }
        assert_eq!(grouped(2_000_000), "2,000,000");
        assert_eq!(grouped(999), "999");
    }

    /// Dependency and build folders do not count, at any depth, with no `.gitignore`
    /// naming them; a file of the same name does, and so does the folder itself when the
    /// user opens it (`~/project/build` chosen as the session's folder).
    #[test]
    fn dependency_and_build_folders_do_not_count_without_a_gitignore() {
        let dir = tempfile::tempdir().unwrap();
        let deep = dir.path().join("api/web/node_modules/pkg");
        fs::create_dir_all(&deep).unwrap();
        for index in 0..=MAX_FOLDER_FILES {
            fs::File::create(deep.join(index.to_string())).unwrap();
        }
        for name in orcharness_kernel_git::GENERATED_FOLDERS {
            fs::create_dir_all(dir.path().join("api").join(name)).unwrap();
            fs::write(dir.path().join("api").join(name).join("x"), "x").unwrap();
        }
        assert!(check_size(dir.path()).is_ok());
        assert!(check_size(&dir.path().join("api/web/node_modules")).is_err());
        let file = tempfile::tempdir().unwrap();
        for index in 0..=MAX_FOLDER_FILES {
            fs::File::create(file.path().join(format!("build-{index}"))).unwrap();
        }
        fs::write(file.path().join("build"), "a file, not a folder").unwrap();
        assert!(check_size(file.path()).is_err());
    }

    /// What the folder ignores stays out of its snapshots: `exports`, say.
    #[test]
    fn what_the_folder_ignores_does_not_count() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join(".gitignore"), "exports\n").unwrap();
        let ignored = dir.path().join("exports");
        fs::create_dir(&ignored).unwrap();
        for index in 0..=MAX_FOLDER_FILES {
            fs::File::create(ignored.join(index.to_string())).unwrap();
        }
        assert!(check_size(dir.path()).is_ok());
        fs::remove_file(dir.path().join(".gitignore")).unwrap();
        assert!(check_size(dir.path()).is_err());
    }
}
