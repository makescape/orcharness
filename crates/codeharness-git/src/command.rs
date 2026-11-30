//! Git hardened against what a repository can make it run: the registry of work trees whose git dir
//! is codeharness's own, the filters it empties, the command helpers.

use crate::GitError;
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::process::Command;

/// Work trees and the git dir codeharness runs git with: (work tree, git dir). A task
/// can write anywhere in its work tree, `.git` included, so git never looks for
/// the repository from there: a rewritten `.git` would give it a configuration
/// of the task's choice, and its filters would run outside the sandbox. A
/// linked worktree gets its own git dir in the user's repository
/// ([`linked_git_dir`]), a folder the one codeharness keeps in its data
/// ([`Worktree::in_place`]). Only codeharness's own git commands see it. The filters
/// to empty ([`filter_overrides`]) are read again at each command: the task of a
/// worktree cannot write the configuration of its repository, but another task
/// working in place on a parent folder can.
pub(crate) static SEPARATE: std::sync::Mutex<Vec<Separate>> = std::sync::Mutex::new(Vec::new());

#[derive(Clone)]
pub(crate) struct Separate {
    pub(crate) work_tree: PathBuf,
    git_dir: PathBuf,
}

/// Refused when the configuration of `git_dir` cannot be read: no command could run there.
pub(crate) fn register_separate(work_tree: &Path, git_dir: PathBuf) -> Result<(), GitError> {
    filter_overrides(bare(work_tree, Some((work_tree, &git_dir))))?;
    let mut registry = SEPARATE.lock().unwrap_or_else(|p| p.into_inner());
    registry.retain(|known| known.work_tree != work_tree);
    registry.push(Separate {
        work_tree: work_tree.to_path_buf(),
        git_dir,
    });
    Ok(())
}

/// Forgets a work tree whose git dir was deleted: git sees its folder as it is again.
pub fn forget_separate(git_dir: &Path) {
    let git_dir =
        codeharness_platform::canonicalize(git_dir).unwrap_or_else(|_| git_dir.to_path_buf());
    let mut registry = SEPARATE.lock().unwrap_or_else(|p| p.into_inner());
    registry.retain(|known| known.git_dir != git_dir);
}

fn separate_git_dir(dir: &Path) -> Option<Separate> {
    let dir = codeharness_platform::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf());
    let registry = SEPARATE.lock().unwrap_or_else(|p| p.into_inner());
    // The nearest one: a task may work inside the folder of another.
    registry
        .iter()
        .filter(|known| dir.starts_with(&known.work_tree))
        .max_by_key(|known| known.work_tree.components().count())
        .cloned()
}

/// A path printed by git, in the form the rest of codeharness compares: on Windows
/// git prints `C:/x`.
pub(crate) fn resolved(printed: String) -> PathBuf {
    codeharness_platform::canonicalize(&printed).unwrap_or_else(|_| PathBuf::from(printed))
}

/// `git -C dir` with no repository-provided code: hooks, fsmonitor and
/// pagers are disabled, unknown filters emptied, and git never takes optional
/// locks. A registered work tree gets its git dir: git does not search it from `dir`.
pub(crate) fn command(dir: &Path) -> Result<Command, GitError> {
    command_for(dir, separate_git_dir(dir))
}

/// For a real repository, as [`git_direct`], when the caller drives the process itself.
pub(crate) fn command_direct(dir: &Path) -> Result<Command, GitError> {
    command_for(dir, None)
}

/// The filters are read each time, whoever may have written the configuration since.
fn command_for(dir: &Path, separate: Option<Separate>) -> Result<Command, GitError> {
    let pair = separate
        .as_ref()
        .map(|known| (known.work_tree.as_path(), known.git_dir.as_path()));
    let overrides = filter_overrides(bare(dir, pair))?;
    let mut command = bare(dir, pair);
    command.args(overrides);
    Ok(command)
}

/// As [`command_direct`], for a command that reads or writes the files of the
/// user's own checkout: with the line endings their git uses there. Git for
/// Windows sets `core.autocrlf` in its system configuration, which [`bare`]
/// leaves out: a file their git checked out in CRLF would read as modified. Not
/// for codeharness's work trees and folders, written and read without it.
pub(crate) fn command_checkout(repo: &Path) -> Result<Command, GitError> {
    let line_endings = line_ending_overrides(bare(repo, None))?;
    let mut command = command_direct(repo)?;
    command.args(line_endings);
    // Nothing is stored in the repository from these files, and git's warning
    // about a conversion it could not undo would read as a command that failed.
    command.args(["-c", "core.safecrlf=false"]);
    Ok(command)
}

/// The command without the filter settings, which it serves to read.
pub(crate) fn bare(dir: &Path, separate: Option<(&Path, &Path)>) -> Command {
    let mut command = Command::new("git");
    command.arg("-C").arg(dir);
    if let Some((work_tree, git_dir)) = separate {
        command
            .arg(format!("--git-dir={}", git_dir.display()))
            .arg(format!("--work-tree={}", work_tree.display()));
    }
    command
        .args([
            "-c",
            "core.hooksPath=/dev/null",
            "-c",
            "core.fsmonitor=false",
            "-c",
            "core.pager=cat",
            // No background maintenance: it has commands of its own (`gc.recentObjectsHook`).
            "-c",
            "gc.auto=0",
            "-c",
            "maintenance.auto=false",
        ])
        // It would send `git config` to another file than the one git then follows.
        .env_remove("GIT_CONFIG")
        // Inherited, they would point git at another repository than `dir`.
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        // A missing object is never fetched: a promisor remote would run its upload-pack (git 2.45+).
        .env("GIT_NO_LAZY_FETCH", "1")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env("LC_ALL", "C");
    // The app has no console: each git would flash a window of its own.
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    command
}

/// Programs a filter may run: found in the PATH, never in the repository.
const KNOWN_FILTERS: [&str; 2] = ["git-lfs", "git-crypt"];
/// What they are run with. `%f` unquoted only: git quotes the path itself, and
/// inside quotes of the configuration a file name would be read by the shell.
const KNOWN_ARGUMENTS: [&str; 6] = ["clean", "smudge", "filter-process", "--", "%f", "--skip"];

/// A filter command codeharness lets git run outside the sandbox: `git-lfs` or
/// `git-crypt` by name, as their installers write them. A path could lead into
/// the work tree, `git lfs` to an alias, and any other word to a shell construct.
fn known_filter(command: &str) -> bool {
    let mut words = command.split(' ').filter(|w| !w.is_empty());
    let program = words.next().unwrap_or("");
    let program = program
        .strip_prefix('"')
        .and_then(|p| p.strip_suffix('"'))
        .unwrap_or(program);
    KNOWN_FILTERS.contains(&program) && words.all(|word| KNOWN_ARGUMENTS.contains(&word))
}

/// Names of the filters with a command codeharness does not know, from
/// `git config -z --get-regexp '^filter\.'`: `key LF value NUL` records.
/// `None` when a name is not UTF-8: it could not be named back to git.
fn unknown_filters(listed: &[u8]) -> Option<Vec<String>> {
    let mut names: Vec<String> = Vec::new();
    for record in listed.split(|b| *b == 0).filter(|r| !r.is_empty()) {
        let line = record
            .iter()
            .position(|b| *b == b'\n')
            .unwrap_or(record.len());
        let key = std::str::from_utf8(&record[..line]).ok()?;
        let value = String::from_utf8_lossy(record.get(line + 1..).unwrap_or_default());
        let Some((name, variable)) = key
            .strip_prefix("filter.")
            .and_then(|rest| rest.rsplit_once('.'))
        else {
            continue;
        };
        let runs = matches!(variable, "clean" | "smudge" | "process");
        if runs && !known_filter(&value) && !names.iter().any(|n| n == name) {
            names.push(name.to_owned());
        }
    }
    Some(names)
}

/// `-c` settings that empty every filter codeharness does not know, for the
/// repository `bare` runs in. A filter's command comes from a configuration
/// the user wrote, or from one a task left in a folder, and it may run a file
/// of the work tree: either way, code a task chose would run outside the
/// sandbox. Such files are then stored as they are on disk.
fn filter_overrides(bare: Command) -> Result<Vec<String>, GitError> {
    let listed = configured(bare, r"^filter\.")?;
    let mut overrides = Vec::new();
    let unexpected = |name: &str| GitError::Failed {
        command: "config".into(),
        stderr: format!("filtre git au nom inattendu : {name}"),
    };
    let names = unknown_filters(&listed).ok_or_else(|| unexpected("(non UTF-8)"))?;
    for name in names {
        // `-c` splits at the first `=`: such a name could not be emptied.
        if name.contains('=') {
            return Err(unexpected(&name));
        }
        for variable in ["clean", "smudge", "process"] {
            overrides.extend(["-c".to_owned(), format!("filter.{name}.{variable}=")]);
        }
        overrides.extend(["-c".to_owned(), format!("filter.{name}.required=false")]);
    }
    Ok(overrides)
}

/// `-c` settings repeating the `core.autocrlf` and `core.eol` of the whole
/// configuration of `bare`'s repository, the system's included. These two keys
/// only, which name no program: the filters and every other key of the system
/// configuration stay out of the command they are given to.
fn line_ending_overrides(mut bare: Command) -> Result<Vec<String>, GitError> {
    bare.env_remove("GIT_CONFIG_NOSYSTEM");
    Ok(repeated(&configured(bare, r"^core\.(autocrlf|eol)$")?))
}

/// `-c` settings from the records of [`configured`], in the order git reads them:
/// the last one of a key wins, as it did there. A key written without `=` is
/// true, as `-c key` alone is.
fn repeated(listed: &[u8]) -> Vec<String> {
    listed
        .split(|b| *b == 0)
        .filter(|record| !record.is_empty())
        .flat_map(|record| {
            let setting = String::from_utf8_lossy(record).replacen('\n', "=", 1);
            ["-c".to_owned(), setting]
        })
        .collect()
}

/// The entries of the configuration of `bare`'s repository whose key matches
/// `pattern`: `key LF value NUL` records, `key NUL` for a key written without `=`.
fn configured(mut bare: Command, pattern: &str) -> Result<Vec<u8>, GitError> {
    let args = ["config", "-z", "--get-regexp", pattern];
    let output = bare.args(args).output().map_err(GitError::Spawn)?;
    // 1: no such key. Anything else: the configuration could not be read.
    if !output.status.success() && output.status.code() != Some(1) {
        let args: Vec<_> = args.iter().map(std::ffi::OsString::from).collect();
        return Err(failed(&args, &output.stderr));
    }
    Ok(output.stdout)
}

pub(crate) fn failed(args: &[std::ffi::OsString], stderr: &[u8]) -> GitError {
    GitError::Failed {
        command: args
            .iter()
            .map(|a| a.to_string_lossy())
            .collect::<Vec<_>>()
            .join(" "),
        stderr: String::from_utf8_lossy(stderr).trim().to_owned(),
    }
}

/// Raw stdout, for `-z` listings whose paths may hold any byte.
pub(crate) fn git_raw<I, S>(dir: &Path, args: I) -> Result<Vec<u8>, GitError>
where
    I: IntoIterator<Item = S>,
    S: AsRef<OsStr>,
{
    let args: Vec<_> = args.into_iter().map(|a| a.as_ref().to_owned()).collect();
    let output = command(dir)?
        .args(&args)
        .output()
        .map_err(GitError::Spawn)?;
    if !output.status.success() {
        return Err(failed(&args, &output.stderr));
    }
    Ok(output.stdout)
}

pub(crate) fn git<I, S>(dir: &Path, args: I, envs: &[(&str, &OsStr)]) -> Result<String, GitError>
where
    I: IntoIterator<Item = S>,
    S: AsRef<OsStr>,
{
    run(command(dir)?, args, envs)
}

/// For a real repository: a folder task on the same folder, or around it, must
/// not redirect it to codeharness's private history.
pub(crate) fn git_direct<I, S>(
    dir: &Path,
    args: I,
    envs: &[(&str, &OsStr)],
) -> Result<String, GitError>
where
    I: IntoIterator<Item = S>,
    S: AsRef<OsStr>,
{
    run(command_for(dir, None)?, args, envs)
}

/// [`git_direct`] with [`command_checkout`]: for the files of the user's checkout.
pub(crate) fn git_checkout<I, S>(
    repo: &Path,
    args: I,
    envs: &[(&str, &OsStr)],
) -> Result<String, GitError>
where
    I: IntoIterator<Item = S>,
    S: AsRef<OsStr>,
{
    run(command_checkout(repo)?, args, envs)
}

/// For a work tree codeharness has not registered, with codeharness's own `git_dir`:
/// git never looks for a repository from `work_tree`.
pub(crate) fn git_separate<I, S>(
    work_tree: &Path,
    git_dir: &Path,
    args: I,
    envs: &[(&str, &OsStr)],
) -> Result<String, GitError>
where
    I: IntoIterator<Item = S>,
    S: AsRef<OsStr>,
{
    let separate = Separate {
        work_tree: work_tree.to_path_buf(),
        git_dir: git_dir.to_path_buf(),
    };
    run(command_for(work_tree, Some(separate))?, args, envs)
}

pub(crate) fn run<I, S>(
    mut command: Command,
    args: I,
    envs: &[(&str, &OsStr)],
) -> Result<String, GitError>
where
    I: IntoIterator<Item = S>,
    S: AsRef<OsStr>,
{
    let args: Vec<_> = args.into_iter().map(|a| a.as_ref().to_owned()).collect();
    command.args(&args);
    for (key, value) in envs {
        command.env(key, value);
    }
    let output = command.output().map_err(GitError::Spawn)?;
    if !output.status.success() {
        return Err(failed(&args, &output.stderr));
    }
    Ok(String::from_utf8_lossy(&output.stdout)
        .trim_end()
        .to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::checkpoint::IDENTITY;
    use crate::remove::remove_task;
    use crate::tests::init_repo;
    use crate::worktree::Worktree;

    /// What a cell can do with `open()`: the worktree is writable, its `.git` too.
    #[test]
    fn a_git_file_rewritten_in_the_worktree_runs_nothing() {
        let slashes = |path: &Path| path.to_string_lossy().replace('\\', "/");
        let dir = tempfile::tempdir().unwrap();
        let repo = init_repo(dir.path());
        let path = dir.path().join("wt");
        let worktree = Worktree::create(&repo, &path, "t-1", "HEAD").unwrap();
        let scratch = dir.path().join("scratch");
        std::fs::create_dir_all(&scratch).unwrap();

        // A repository of the cell's own, which borrows the real objects and
        // declares a filter: git would run it outside the sandbox.
        let own = dir.path().join("own");
        std::fs::create_dir_all(&own).unwrap();
        git_direct(&own, ["init", "-q"], &[]).unwrap();
        let ran = dir.path().join("ran");
        let filter = format!("touch '{}'; cat", slashes(&ran));
        git_direct(&own, ["config", "filter.own.clean", &filter], &[]).unwrap();
        std::fs::write(
            own.join(".git/objects/info/alternates"),
            format!("{}\n", slashes(&repo.join(".git/objects"))),
        )
        .unwrap();
        std::fs::write(
            path.join(".git"),
            format!("gitdir: {}\n", slashes(&own.join(".git"))),
        )
        .unwrap();
        std::fs::write(path.join(".gitattributes"), "* filter=own\n").unwrap();
        std::fs::write(path.join("new.txt"), "x\n").unwrap();

        let checkpoint = worktree.checkpoint("tour 1", &scratch).unwrap();
        assert!(!ran.exists(), "the filter of the rewritten .git ran");
        assert!(checkpoint.changes.iter().any(|c| c.path == "new.txt"));
        let kept = git_direct(&repo, ["for-each-ref", "refs/codeharness"], &[]).unwrap();
        assert!(
            kept.contains("t-1"),
            "the checkpoint is in the real repository"
        );

        // Reopened after the app stopped: the folder still says nothing about its repository.
        let again = Worktree::reopen(&repo, &path, "t-1", &worktree.base).unwrap();
        std::fs::write(path.join("more.txt"), "y\n").unwrap();
        let next = again.checkpoint("tour 2", &scratch).unwrap();
        assert_eq!(next.parent, checkpoint.commit);
        assert!(!ran.exists(), "the filter ran after the reopening");
        assert_eq!(
            again.common_dir().unwrap(),
            codeharness_platform::canonicalize(repo.join(".git")).unwrap()
        );
    }

    /// `touch <marker>; cat`: a filter that leaves a trace when git runs it.
    fn marking_filter(marker: &Path) -> String {
        let marker = marker.to_string_lossy().replace('\\', "/");
        format!("touch '{marker}'; cat")
    }

    /// The user's own filter may name a script of the repository, which the task can rewrite.
    #[test]
    fn a_filter_of_the_user_s_configuration_runs_nothing_at_a_checkpoint() {
        let dir = tempfile::tempdir().unwrap();
        let repo = init_repo(dir.path());
        let ran = dir.path().join("ran");
        let filter = marking_filter(&ran);
        git_direct(&repo, ["config", "filter.own.clean", &filter], &[]).unwrap();
        git_direct(&repo, ["config", "filter.own.required", "true"], &[]).unwrap();
        let worktree = Worktree::create(&repo, &dir.path().join("wt"), "t-1", "HEAD").unwrap();
        std::fs::write(worktree.path.join(".gitattributes"), "* filter=own\n").unwrap();
        std::fs::write(worktree.path.join("new.txt"), "x\n").unwrap();

        let checkpoint = worktree.checkpoint("tour 1", dir.path()).unwrap();
        assert!(!ran.exists(), "the filter ran outside the sandbox");
        assert!(checkpoint.changes.iter().any(|c| c.path == "new.txt"));
        let index = dir.path().join("cells.index");
        worktree.snapshot(&index).unwrap();
        assert!(!ran.exists(), "the filter ran at a snapshot");
    }

    /// A session working in place on a parent folder can write the configuration of a
    /// repository a worktree task already opened: its filter must not run either.
    #[test]
    fn a_filter_added_after_the_worktree_opened_runs_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let repo = init_repo(dir.path());
        let worktree = Worktree::create(&repo, &dir.path().join("wt"), "t-1", "HEAD").unwrap();
        let ran = dir.path().join("ran");
        let filter = marking_filter(&ran);
        git_direct(&repo, ["config", "filter.late.clean", &filter], &[]).unwrap();
        git_direct(&repo, ["config", "filter.late.required", "true"], &[]).unwrap();
        std::fs::write(repo.join(".git/info/attributes"), "* filter=late\n").unwrap();
        std::fs::write(worktree.path.join("new.txt"), "x\n").unwrap();

        let index = dir.path().join("cells.index");
        worktree.snapshot(&index).unwrap();
        assert!(!ran.exists(), "the filter ran at a snapshot");
        let checkpoint = worktree.checkpoint("tour 1", dir.path()).unwrap();
        assert!(!ran.exists(), "the filter ran at a checkpoint");
        assert!(checkpoint.changes.iter().any(|c| c.path == "new.txt"));
    }

    /// A task can leave a repository of its own in a folder: opened as a project
    /// later, its configuration is the task's.
    #[test]
    fn a_repository_whose_filters_are_unknown_runs_nothing_when_it_becomes_a_project() {
        let dir = tempfile::tempdir().unwrap();
        let repo = init_repo(dir.path());
        let identity: Vec<(&str, &OsStr)> =
            IDENTITY.iter().map(|(k, v)| (*k, OsStr::new(*v))).collect();
        std::fs::write(repo.join(".gitattributes"), "* filter=own\n").unwrap();
        git_direct(&repo, ["add", "."], &[]).unwrap();
        git_direct(&repo, ["commit", "-q", "-m", "attributes"], &identity).unwrap();
        let ran = dir.path().join("ran");
        let filter = marking_filter(&ran);
        git_direct(&repo, ["config", "filter.own.smudge", &filter], &[]).unwrap();
        git_direct(&repo, ["config", "filter.own.clean", &filter], &[]).unwrap();

        let path = dir.path().join("wt");
        let worktree = Worktree::create(&repo, &path, "t-1", "HEAD").unwrap();
        assert!(!ran.exists(), "the filter ran when the worktree was made");
        assert_eq!(
            std::fs::read_to_string(path.join("README.md")).unwrap(),
            "bonjour\n"
        );
        Worktree::reopen(&repo, &path, "t-1", &worktree.base).unwrap();
        remove_task(&repo, &path, "t-1").unwrap();
        assert!(!ran.exists(), "the filter ran later");
    }

    #[test]
    fn only_the_filters_codeharness_knows_keep_their_commands() {
        for known in [
            "git-lfs clean -- %f",
            "git-lfs smudge -- %f",
            "git-lfs smudge --skip -- %f",
            "git-lfs filter-process",
            "\"git-crypt\" clean",
            "\"git-crypt\" smudge",
        ] {
            assert!(known_filter(known), "{known}");
        }
        for unknown in [
            "python tools/clean.py",
            "./git-lfs clean",
            "tools/git-lfs clean -- %f",
            "\"/usr/bin/git-crypt\" clean",
            "sh -c 'git-lfs clean'",
            "git-lfs clean; rm -rf x",
            // The shell would read a file name inside these quotes.
            "git-lfs clean -- \"%f\"",
            // An alias of the configuration may stand for `lfs`.
            "git lfs smudge -- %f",
            "git-lfs\tclean",
            "git-lfs env",
            "",
        ] {
            assert!(!known_filter(unknown), "{unknown}");
        }
        let listed = b"filter.lfs.clean\ngit-lfs clean -- %f\0filter.lfs.required\ntrue\0\
                       filter.a.b.process\npython x.py\0filter.a.b.clean\ngit-lfs clean\0";
        assert_eq!(
            unknown_filters(listed),
            Some(vec!["a.b".to_owned()]),
            "one unknown command is enough"
        );
        assert_eq!(unknown_filters(b"filter.\xff.clean\nx\0"), None);
    }

    #[test]
    fn line_endings_are_repeated_in_the_order_git_reads_them() {
        assert_eq!(
            repeated(b"core.autocrlf\0core.eol\ncrlf\0core.autocrlf\ninput\0core.autocrlf\n\0"),
            [
                "-c",
                // Written without `=`: true.
                "core.autocrlf",
                "-c",
                "core.eol=crlf",
                "-c",
                "core.autocrlf=input",
                "-c",
                // Written with nothing after `=`: false.
                "core.autocrlf=",
            ]
        );
        assert!(repeated(b"").is_empty());
    }

    #[test]
    fn a_real_repository_ignores_a_folder_task_on_the_same_folder() {
        let dir = tempfile::tempdir().unwrap();
        let repo = init_repo(dir.path());
        let head = git_direct(&repo, ["rev-parse", "HEAD"], &[]).unwrap();
        let folder_task =
            Worktree::in_place(&repo, &dir.path().join("data/repos/f"), "t-7").unwrap();
        assert_ne!(folder_task.base, head);
        let worktree = Worktree::create(&repo, &dir.path().join("wt"), "t-8", "HEAD").unwrap();
        assert_eq!(worktree.base, head);
        std::fs::write(
            worktree.path.join("new.txt"),
            "x
    ",
        )
        .unwrap();
        let checkpoint = worktree.checkpoint("c", dir.path()).unwrap();
        assert!(!checkpoint.unchanged);
        let reopened = Worktree::reopen(&repo, &worktree.path, "t-8", &head).unwrap();
        assert_eq!(reopened.base, head);
    }

    #[test]
    fn each_directory_uses_its_nearest_repository() {
        let dir = tempfile::tempdir().unwrap();
        let outer = dir.path().join("outer");
        let inner = outer.join("inner");
        std::fs::create_dir_all(&inner).unwrap();
        let outer_task =
            Worktree::in_place(&outer, &dir.path().join("data/repos/o"), "t-5").unwrap();
        let inner_task =
            Worktree::in_place(&inner, &dir.path().join("data/repos/i"), "t-6").unwrap();
        let index = dir.path().join("index");
        std::fs::write(
            inner.join("a.txt"),
            "a
    ",
        )
        .unwrap();
        assert_eq!(
            separate_git_dir(&inner).unwrap().work_tree,
            codeharness_platform::canonicalize(&inner).unwrap()
        );
        assert!(inner_task.snapshot(&index).is_ok());
        assert!(outer_task.snapshot(&index).is_ok());
    }
}
