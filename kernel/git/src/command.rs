//! Git hardened against what a repository can make it run: the registry of work trees whose git dir
//! is orcharness's own, the filters it empties, the command helpers.

use crate::frozen::{Git, Listing, Sections, Settled};
use crate::GitError;
use std::borrow::BorrowMut;
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::process::Command;

/// Work trees and the git dir orcharness runs git with: (work tree, git dir). A task
/// can write anywhere in its work tree, `.git` included, so git never looks for
/// the repository from there: a rewritten `.git` would give it a configuration
/// of the task's choice, and its filters would run outside the sandbox. A
/// linked worktree gets its own git dir in the user's repository
/// ([`linked_git_dir`]), a folder the one orcharness keeps in its data
/// ([`Worktree::in_place`]). Only orcharness's own git commands see it. The filters
/// to empty ([`filter_overrides`]) are read again at each command: the task of a
/// worktree cannot write the configuration of its repository, but another task
/// working in place on a parent folder can.
pub(crate) static SEPARATE: std::sync::Mutex<Vec<Separate>> = std::sync::Mutex::new(Vec::new());

#[derive(Clone)]
pub(crate) struct Separate {
    pub(crate) work_tree: PathBuf,
    git_dir: PathBuf,
    /// A repository orcharness keeps for a folder worked in place, rather than
    /// a linked worktree of the user's: its checkpoints keep the folder's bytes.
    own: bool,
}

/// Refused when the configuration of `git_dir` cannot be read: no command could run there.
pub(crate) fn register_separate(
    work_tree: &Path,
    git_dir: PathBuf,
    own: bool,
) -> Result<(), GitError> {
    filter_overrides(bare(work_tree, Some((work_tree, &git_dir))), false)?;
    let mut registry = SEPARATE.lock().unwrap_or_else(|p| p.into_inner());
    registry.retain(|known| known.work_tree != work_tree);
    registry.push(Separate {
        work_tree: work_tree.to_path_buf(),
        git_dir,
        own,
    });
    Ok(())
}

/// Forgets a work tree whose git dir was deleted: git sees its folder as it is again.
pub fn forget_separate(git_dir: &Path) {
    let git_dir =
        orcharness_kernel_platform::canonicalize(git_dir).unwrap_or_else(|_| git_dir.to_path_buf());
    let mut registry = SEPARATE.lock().unwrap_or_else(|p| p.into_inner());
    registry.retain(|known| known.git_dir != git_dir);
}

/// The private history orcharness keeps for the folder `dir`, registered here.
pub(crate) fn own_git_dir(dir: &Path) -> Option<PathBuf> {
    separate_git_dir(dir)
        .filter(|known| known.own)
        .map(|known| known.git_dir)
}

thread_local! {
    /// What [`read_as_linked`] has this thread see, over [`SEPARATE`].
    static LINKED: std::cell::RefCell<Option<Separate>> = const { std::cell::RefCell::new(None) };
}

/// Runs `act` with this thread's git commands beneath `work_tree` on `git_dir`, that of the
/// linked worktree it is in its repository. The copy a session works in place in is registered
/// with the session's private history, which every other thread keeps seeing meanwhile.
pub(crate) fn read_as_linked<T>(work_tree: &Path, git_dir: PathBuf, act: impl FnOnce() -> T) -> T {
    struct Before(Option<Separate>);
    impl Drop for Before {
        fn drop(&mut self) {
            LINKED.set(self.0.take());
        }
    }
    let _before = Before(LINKED.replace(Some(Separate {
        work_tree: work_tree.to_path_buf(),
        git_dir,
        own: false,
    })));
    act()
}

fn separate_git_dir(dir: &Path) -> Option<Separate> {
    let dir = orcharness_kernel_platform::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf());
    let linked = LINKED.with_borrow(Clone::clone);
    if let Some(linked) = linked.filter(|linked| dir.starts_with(&linked.work_tree)) {
        return Some(linked);
    }
    let registry = SEPARATE.lock().unwrap_or_else(|p| p.into_inner());
    // The nearest one: a task may work inside the folder of another.
    registry
        .iter()
        .filter(|known| dir.starts_with(&known.work_tree))
        .max_by_key(|known| known.work_tree.components().count())
        .cloned()
}

/// A path printed by git, in the form the rest of orcharness compares: on Windows
/// git prints `C:/x`.
pub(crate) fn resolved(printed: String) -> PathBuf {
    orcharness_kernel_platform::canonicalize(&printed).unwrap_or_else(|_| PathBuf::from(printed))
}

/// `git -C dir` with no repository-provided code: hooks, fsmonitor and
/// pagers are disabled, unknown filters emptied, submodules never entered by a
/// checkout or a patch (a command that compares files also needs
/// [`crate::submodules::SHALLOW`]), and git never takes optional locks. A registered work tree gets its git dir: git does not search it from `dir`.
/// The user's repository and its worktrees get the known filters of the system's
/// configuration ([`system_filters`]). The settings are read once ([`crate::frozen`]).
pub(crate) fn command(dir: &Path) -> Result<Git, GitError> {
    command_for(dir, separate_git_dir(dir))
}

/// For a real repository, as [`git_direct`], when the caller drives the process itself.
pub(crate) fn command_direct(dir: &Path) -> Result<Git, GitError> {
    command_for(dir, None)
}

/// Beneath a registered work tree or not, for a command that starts no program whatever the
/// settings say ([`starts_nothing`]), or that writes them.
pub(crate) fn plain(dir: &Path) -> Command {
    let separate = separate_git_dir(dir);
    let pair = separate
        .as_ref()
        .map(|known| (known.work_tree.as_path(), known.git_dir.as_path()));
    bare(dir, pair)
}

/// A real repository for a publication: with its remotes, and the whole configuration, the
/// system's included, for commands that run no filter.
pub(crate) fn settled_whole(dir: &Path) -> Result<Settled, GitError> {
    let listing = Listing::read(bare(dir, None))?;
    let overrides = settings_for(&listing.of(names_a_program), false)?;
    let common = common_dir_of(dir, None)?;
    let common = common.as_deref().map(|common| (common, Sections::Remotes));
    Settled::new(dir, None, listing, overrides, common)
}

/// The settings are read each time, whoever may have written them since.
fn command_for(dir: &Path, separate: Option<Separate>) -> Result<Git, GitError> {
    let own = separate.as_ref().is_some_and(|known| known.own);
    let pair = separate
        .as_ref()
        .map(|known| (known.work_tree.as_path(), known.git_dir.as_path()));
    let listing = Listing::read(bare(dir, pair))?;
    let overrides = settings_for(&listing.of(names_a_program), !own)?;
    // No task writes the settings of a history orcharness keeps.
    let common = match own {
        true => None,
        false => common_dir_of(dir, pair)?,
    };
    let common = common.as_deref().map(|common| (common, Sections::Files));
    Ok(Settled::new(dir, pair, listing, overrides, common)?.into())
}

/// The common directory of the repository around `dir`, or of the git dir given with it. `None`
/// where [`crate::frozen`] has no use for it.
fn common_dir_of(
    dir: &Path,
    separate: Option<(&Path, &Path)>,
) -> Result<Option<PathBuf>, GitError> {
    if !cfg!(unix) {
        return Ok(None);
    }
    let common = match separate {
        // As git reads it: a linked worktree says there where its repository is.
        Some((_, git_dir)) => match std::fs::read_to_string(git_dir.join("commondir")) {
            Ok(named) => git_dir.join(named.trim_end_matches(['\r', '\n'])),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => git_dir.to_owned(),
            Err(e) => return Err(GitError::Spawn(e)),
        },
        None => {
            let args = ["rev-parse", "--path-format=absolute", "--git-common-dir"];
            PathBuf::from(run(bare(dir, None), args, &[])?)
        }
    };
    orcharness_kernel_platform::canonicalize(common)
        .map(Some)
        .map_err(GitError::Spawn)
}

/// Whether [`settings_for`] looks at `key`.
fn names_a_program(key: &[u8]) -> bool {
    [
        &b"filter."[..],
        b"hook.",
        b"lfs.extension.",
        b"lfs.customtransfer.",
    ]
    .iter()
    .any(|section| key.starts_with(section))
        || (key.starts_with(b"url.") && key.ends_with(b".insteadof"))
}

/// Whether the git command `args` starts no program, whatever the settings name: it reads
/// objects, references or settings, or writes only those. It runs on the repository as it is:
/// it says where it is, or changes its settings.
pub(crate) fn starts_nothing(args: &[std::ffi::OsString]) -> bool {
    const READS: [&str; 11] = [
        "cat-file",
        "config",
        "diff-tree",
        "for-each-ref",
        "init",
        "ls-tree",
        "merge-base",
        "remote",
        "rev-list",
        "rev-parse",
        "show-ref",
    ];
    let is = |at: usize, names: &[&str]| {
        args.get(at)
            .is_some_and(|word| names.iter().any(|name| word == name))
    };
    is(0, &READS) || (is(0, &["worktree"]) && is(1, &["list", "prune", "remove"]))
}

/// As [`command_direct`], for a command that reads or writes the files of the
/// user's own checkout: with the line endings their git uses there. Git for
/// Windows sets `core.autocrlf` in its system configuration, which [`bare`]
/// leaves out: a file their git checked out in CRLF would read as modified. Not
/// for orcharness's work trees and folders, written and read without it.
pub(crate) fn command_checkout(repo: &Path) -> Result<Git, GitError> {
    with_line_endings(repo, None)
}

/// [`command_checkout`], of the linked worktree `pair` when given: its files and its git dir.
pub(crate) fn with_line_endings(dir: &Path, pair: Option<(&Path, &Path)>) -> Result<Git, GitError> {
    let listing = Listing::read(bare(dir, pair))?;
    let mut overrides = settings_for(&listing.of(names_a_program), true)?;
    overrides.extend(line_endings_in(&listing));
    // Nothing is stored in the repository from these files, and git's warning
    // about a conversion it could not undo would read as a command that failed.
    overrides.extend(["-c".to_owned(), "core.safecrlf=false".to_owned()]);
    let common = common_dir_of(dir, pair)?;
    let common = common.as_deref().map(|common| (common, Sections::Files));
    Ok(Settled::new(dir, pair, listing, overrides, common)?.into())
}

/// Where git looks for hooks: a place no file can be. On Windows `/dev/null` is a
/// folder of the drive for git, and one of the work tree for git-lfs, which
/// writes its hooks there: the device itself instead.
pub(crate) const NO_HOOKS: &str = match cfg!(windows) {
    true => "core.hooksPath=//./NUL",
    false => "core.hooksPath=/dev/null",
};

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
            NO_HOOKS,
            "-c",
            "core.fsmonitor=false",
            "-c",
            "core.pager=cat",
            // No background maintenance: it has commands of its own (`gc.recentObjectsHook`).
            "-c",
            "gc.auto=0",
            "-c",
            "maintenance.auto=false",
            // Either would start a git in a submodule, on settings a task may have written:
            // for a checkout, and for a patch that shows what changed inside.
            "-c",
            "submodule.recurse=false",
            "-c",
            "diff.submodule=short",
            // Told in the settings of the repository, which are not there to write
            // ([`crate::frozen`]); and orcharness reads the path from there.
            "-c",
            "worktree.useRelativePaths=false",
        ])
        // It would send `git config` to another file than the one git then follows.
        .env_remove("GIT_CONFIG")
        // Inherited, they would point git at another repository than `dir`.
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_COMMON_DIR")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        // A missing object is never fetched: a promisor remote would run its upload-pack. Git
        // knows the first since 2.45; before, the second is enough: no transport is allowed.
        // `publish.rs` takes it back for what goes to the network.
        .env("GIT_NO_LAZY_FETCH", "1")
        .env("GIT_ALLOW_PROTOCOL", "")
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

/// A filter command orcharness lets git run outside the sandbox: `git-lfs` or
/// `git-crypt` by name, as their installers write them. A path could lead into
/// the work tree, `git lfs` to an alias, and any other word to a shell construct.
fn known_filter(command: &str) -> bool {
    let mut words = command.split(' ').filter(|w| !w.is_empty()).skip(1);
    KNOWN_FILTERS.contains(&program(command)) && words.all(|word| KNOWN_ARGUMENTS.contains(&word))
}

/// The program a filter command starts with, as the configuration writes it.
fn program(command: &str) -> &str {
    let first = command.split(' ').find(|w| !w.is_empty()).unwrap_or("");
    first
        .strip_prefix('"')
        .and_then(|p| p.strip_suffix('"'))
        .unwrap_or(first)
}

/// Names of the filters with a command orcharness does not know
/// ([`filters_where`]).
fn unknown_filters(listed: &[u8]) -> Option<Vec<String>> {
    filters_where(listed, |command| !known_filter(command))
}

/// Names of the filters that run git-lfs ([`filters_where`]).
fn lfs_filters(listed: &[u8]) -> Option<Vec<String>> {
    filters_where(listed, |command| program(command) == "git-lfs")
}

/// Names of the hooks a configuration declares (`hook.<name>.command`, git 2.54), from the
/// records `key LF value NUL`: git runs them wherever [`NO_HOOKS`] sends it. `None` when a name
/// is not UTF-8.
fn declared_hooks(listed: &[u8]) -> Option<BTreeSet<String>> {
    let mut names = BTreeSet::new();
    for record in listed.split(|b| *b == 0) {
        let key = record.split(|b| *b == b'\n').next().unwrap_or_default();
        let Some(key) = key.strip_prefix(b"hook.") else {
            continue;
        };
        // `hook.<name>.<variable>`: a key without a name declares none.
        if let Some(dot) = key.iter().rposition(|b| *b == b'.') {
            names.insert(std::str::from_utf8(&key[..dot]).ok()?.to_owned());
        }
    }
    Some(names)
}

/// Names of the filters with a command `wanted` takes, from
/// `git config -z --get-regexp`: `key LF value NUL` records.
/// `None` when a name is not UTF-8: it could not be named back to git.
fn filters_where(listed: &[u8], wanted: impl Fn(&str) -> bool) -> Option<Vec<String>> {
    let mut names: Vec<String> = Vec::new();
    // Only a filter's key must be readable: the listing may hold other keys.
    let filters = listed
        .split(|b| *b == 0)
        .filter(|record| record.starts_with(b"filter."));
    for record in filters {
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
        if runs && wanted(&value) && !names.iter().any(|n| n == name) {
            names.push(name.to_owned());
        }
    }
    Some(names)
}

/// `-c` settings about the filters and the hooks, for the repository `bare` runs in
/// ([`settings_for`]), from the records of every file of its configuration.
pub(crate) fn filter_overrides(bare: Command, from_system: bool) -> Result<Vec<String>, GitError> {
    // With the system's file, to tell what it adds: `bare`'s command does not read it.
    settings_for(&Listing::read(bare)?.of(names_a_program), from_system)
}

/// The settings a command gets from `listed`, `scope NUL record NUL`. They empty
/// every filter orcharness does not know: a filter's command comes from a
/// configuration the user wrote, or from one a task left in a folder, and it may
/// run a file of the work tree: either way, code a task chose would run outside
/// the sandbox. Such files are then stored as they are on disk. So are those of
/// git-lfs when its settings would have it run more ([`lfs_runs_more`]);
/// otherwise it is kept offline ([`lfs_offline`]). With `from_system`, they also
/// repeat [`system_filters`]. No hook the configuration declares runs either.
fn settings_for(listed: &[u8], from_system: bool) -> Result<Vec<String>, GitError> {
    let (seen, whole) = by_scope(listed);
    let mut overrides = Vec::new();
    let unexpected = |what: &str, name: &str| GitError::Failed {
        command: "config".into(),
        stderr: format!("git {what} with an unexpected name: {name}"),
    };
    let unreadable = || unexpected("filter", "(non UTF-8)");
    for name in declared_hooks(&whole).ok_or_else(|| unexpected("hook", "(non UTF-8)"))? {
        // As for a filter below.
        if name.contains('=') {
            return Err(unexpected("hook", &name));
        }
        overrides.extend(["-c".to_owned(), format!("hook.{name}.enabled=false")]);
    }
    let more = lfs_runs_more(listed);
    let mut emptied = unknown_filters(&seen).ok_or_else(unreadable)?;
    if more {
        for name in lfs_filters(&seen).ok_or_else(unreadable)? {
            if !emptied.contains(&name) {
                emptied.push(name);
            }
        }
    }
    for name in emptied {
        // `-c` splits at the first `=`: such a name could not be emptied.
        if name.contains('=') {
            return Err(unexpected("filter", &name));
        }
        for variable in ["clean", "smudge", "process"] {
            overrides.extend(["-c".to_owned(), format!("filter.{name}.{variable}=")]);
        }
        overrides.extend(["-c".to_owned(), format!("filter.{name}.required=false")]);
    }
    if !more {
        if from_system {
            overrides.extend(system_filters(&seen, &whole));
        }
        if lfs_filters(&whole).is_some_and(|names| !names.is_empty()) {
            overrides.extend(lfs_offline());
        }
    }
    Ok(overrides)
}

/// The server git-lfs is given: an address nothing answers.
const LFS_NOWHERE: &str = "https://127.0.0.1:0";

/// Whether the configuration would have git-lfs do more than store and write
/// contents, from the records of every file: an extension, a program it runs on
/// each file; a transfer program the repository declares (or one's arguments),
/// run to fetch a content whatever address it is given; a rewrite of that address
/// ([`LFS_NOWHERE`]), which would send it to a server, reached through programs
/// the configuration names (`core.sshCommand`, a credential helper). A transfer
/// program of the user's own configuration is theirs to run.
fn lfs_runs_more(listed: &[u8]) -> bool {
    scoped(listed).any(|(scope, record)| {
        let mut parts = record.splitn(2, |b| *b == b'\n');
        let key = parts.next().unwrap_or_default();
        let users = matches!(scope, b"system" | b"global" | b"command");
        key.starts_with(b"lfs.extension.")
            || (key.starts_with(b"lfs.customtransfer.") && !users)
            || (key.starts_with(b"url.")
                && parts
                    .next()
                    .is_some_and(|prefix| LFS_NOWHERE.as_bytes().starts_with(prefix)))
    })
}

/// git-lfs kept from any download, as [`bare`] keeps git from fetching a missing
/// object: a repository chooses the server and, through its settings, what runs
/// to reach it. A content the repository does not hold stays the pointer, without
/// a failure.
fn lfs_offline() -> [String; 4] {
    [
        "-c".to_owned(),
        format!("lfs.url={LFS_NOWHERE}"),
        "-c".to_owned(),
        "lfs.skipdownloaderrors=true".to_owned(),
    ]
}

/// `-c` settings giving a command the known filters that the system's
/// configuration declares or completes, from the records it reads itself (`seen`)
/// and those with the system's (`whole`). Git for Windows declares git-lfs
/// there: without it an LFS file reads as modified, and one a task writes is
/// stored whole. A filter with a command orcharness does not know anywhere
/// stays out. Nothing when the system adds nothing: the command then reads the
/// user's filters itself.
fn system_filters(seen: &[u8], whole: &[u8]) -> Vec<String> {
    // The record of each key as git would take it: the last one.
    fn effective(listed: &[u8]) -> Option<BTreeMap<&str, &str>> {
        listed
            .split(|b| *b == 0)
            .filter(|record| !record.is_empty())
            .map(|record| {
                let record = std::str::from_utf8(record).ok()?;
                Some((record.split('\n').next()?, record))
            })
            .collect()
    }
    fn filter_of(key: &str) -> Option<(&str, &str)> {
        let (name, variable) = key.strip_prefix("filter.")?.rsplit_once('.')?;
        matches!(variable, "clean" | "smudge" | "process" | "required").then_some((name, variable))
    }
    let (Some(before), Some(after), Some(unknown)) =
        (effective(seen), effective(whole), unknown_filters(whole))
    else {
        return Vec::new();
    };
    let added: BTreeSet<&str> = after
        .iter()
        .filter(|(key, record)| before.get(*key) != Some(record))
        .filter_map(|(key, _)| filter_of(key).map(|(name, _)| name))
        // `required` alone would make git fail on every file of the filter.
        .filter(|name| {
            ["clean", "smudge", "process"]
                .iter()
                .any(|variable| after.contains_key(format!("filter.{name}.{variable}").as_str()))
        })
        // `-c` splits at the first `=`.
        .filter(|name| !name.contains('=') && !unknown.iter().any(|u| u == name))
        .collect();
    after
        .iter()
        .filter(|(key, _)| filter_of(key).is_some_and(|(name, _)| added.contains(name)))
        .flat_map(|(_, record)| repeated(record.as_bytes()))
        .collect()
}

/// The `(scope, record)` pairs of `git config -z --show-scope`.
fn scoped(listed: &[u8]) -> impl Iterator<Item = (&[u8], &[u8])> {
    let mut fields = listed.split(|b| *b == 0);
    std::iter::from_fn(move || Some((fields.next()?, fields.next()?)))
}

/// The records of [`scoped`] outside the system's configuration, and all of them,
/// each followed by a NUL.
fn by_scope(listed: &[u8]) -> (Vec<u8>, Vec<u8>) {
    let (mut seen, mut whole) = (Vec::new(), Vec::new());
    for (scope, record) in scoped(listed) {
        whole.extend_from_slice(record);
        whole.push(0);
        if scope != b"system" {
            seen.extend_from_slice(record);
            seen.push(0);
        }
    }
    (seen, whole)
}

/// `-c` settings repeating the `core.autocrlf` and `core.eol` of a whole
/// configuration, the system's included. These two keys
/// only, which name no program: the filters and every other key of the system
/// configuration stay out of the command they are given to.
fn line_endings_in(listing: &Listing) -> Vec<String> {
    let (_, whole) = by_scope(&listing.of(|key| matches!(key, b"core.autocrlf" | b"core.eol")));
    repeated(&whole)
}

/// [`line_endings_in`] the configuration of `bare`'s repository.
pub(crate) fn line_ending_overrides(bare: Command) -> Result<Vec<String>, GitError> {
    Ok(line_endings_in(&Listing::read(bare)?))
}

/// `-c` settings from records `key LF value NUL`, in the order git reads them:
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
    let output = match starts_nothing(&args) {
        true => plain(dir).args(&args).output(),
        false => command(dir)?.args(&args).output(),
    }
    .map_err(GitError::Spawn)?;
    if !output.status.success() {
        return Err(failed(&args, &output.stderr));
    }
    Ok(output.stdout)
}

/// The name and email git gives the user's commits, from their own settings and what those
/// include; `None` unless both are set.
pub fn user_identity() -> Option<(String, String)> {
    let home = orcharness_kernel_platform::home_dir()?;
    let read = |key: &str| {
        let arguments = ["config", "--global", "--includes", "--get", key];
        let value = run(bare(&home, None), arguments, &[]).ok()?;
        let value = value.trim();
        (!value.is_empty()).then(|| value.to_owned())
    };
    Some((read("user.name")?, read("user.email")?))
}

pub(crate) fn git<I, S>(dir: &Path, args: I, envs: &[(&str, &OsStr)]) -> Result<String, GitError>
where
    I: IntoIterator<Item = S>,
    S: AsRef<OsStr>,
{
    let args: Vec<_> = args.into_iter().map(|a| a.as_ref().to_owned()).collect();
    match starts_nothing(&args) {
        true => run(plain(dir), args, envs),
        false => run(command(dir)?, args, envs),
    }
}

/// For a real repository: a folder task on the same folder, or around it, must
/// not redirect it to orcharness's private history.
pub(crate) fn git_direct<I, S>(
    dir: &Path,
    args: I,
    envs: &[(&str, &OsStr)],
) -> Result<String, GitError>
where
    I: IntoIterator<Item = S>,
    S: AsRef<OsStr>,
{
    let args: Vec<_> = args.into_iter().map(|a| a.as_ref().to_owned()).collect();
    match starts_nothing(&args) {
        true => run(bare(dir, None), args, envs),
        false => run(command_direct(dir)?, args, envs),
    }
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

/// For a work tree orcharness has not registered, with orcharness's own `git_dir`:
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
        own: true,
    };
    run(command_for(work_tree, Some(separate))?, args, envs)
}

pub(crate) fn run<I, S>(
    mut command: impl BorrowMut<Command>,
    args: I,
    envs: &[(&str, &OsStr)],
) -> Result<String, GitError>
where
    I: IntoIterator<Item = S>,
    S: AsRef<OsStr>,
{
    let args: Vec<_> = args.into_iter().map(|a| a.as_ref().to_owned()).collect();
    let command = command.borrow_mut();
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
        let kept = git_direct(&repo, ["for-each-ref", "refs/orcharness"], &[]).unwrap();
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
            orcharness_kernel_platform::canonicalize(repo.join(".git")).unwrap()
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

    /// A task can make a repository where there was none, opened as a project later: none of
    /// the programs its settings name runs, whatever orcharness does there.
    #[test]
    fn a_repository_of_the_task_s_own_runs_none_of_the_programs_it_names() {
        let dir = tempfile::tempdir().unwrap();
        let repo = init_repo(dir.path());
        let identity: Vec<(&str, &OsStr)> =
            IDENTITY.iter().map(|(k, v)| (*k, OsStr::new(*v))).collect();
        // Two sides of a merge that ask for its driver.
        let commit = |text: &str| {
            std::fs::write(repo.join("README.md"), text).unwrap();
            git_direct(&repo, ["commit", "-qam", text], &identity).unwrap();
            git_direct(&repo, ["rev-parse", "HEAD"], &[]).unwrap()
        };
        let base = git_direct(&repo, ["rev-parse", "HEAD"], &[]).unwrap();
        let theirs = commit("theirs\n");
        git_direct(&repo, ["reset", "-q", "--hard", &base], &[]).unwrap();
        let ours = commit("ours\n");

        // Each leaves a file of its own.
        let ran = dir.path().join("ran");
        std::fs::create_dir(&ran).unwrap();
        let program = |name: &str| {
            let marker = ran.join(name).to_string_lossy().replace('\\', "/");
            format!("touch '{marker}'; cat >/dev/null; false")
        };
        let set = |key: &str, value: &str| {
            git_direct(&repo, ["config", "--add", key, value], &[]).unwrap();
        };
        for key in [
            "core.fsmonitor",
            "core.sshCommand",
            "core.askPass",
            "core.pager",
            "core.editor",
            "core.alternateRefsCommand",
            "credential.helper",
            "gpg.program",
            "gpg.ssh.program",
            "diff.external",
            "diff.own.command",
            "diff.own.textconv",
            "merge.own.driver",
            "filter.own.clean",
            "filter.own.smudge",
            "filter.own.process",
            "gc.recentObjectsHook",
            "uploadpack.packObjectsHook",
        ] {
            set(key, &program(key));
        }
        for command in [
            "status",
            "add",
            "diff",
            "commit-tree",
            "read-tree",
            "rev-parse",
        ] {
            set(
                &format!("alias.{command}"),
                &format!("!{}", program(command)),
            );
            set(&format!("pager.{command}"), &program(command));
        }
        for (key, value) in [
            // Of the user, for what is published.
            ("user.name", "t"),
            ("user.email", "t@example.invalid"),
            ("commit.gpgSign", "true"),
            ("log.showSignature", "true"),
            ("filter.own.required", "true"),
            ("submodule.recurse", "true"),
            ("diff.submodule", "diff"),
        ] {
            set(key, value);
        }
        std::fs::write(
            repo.join(".git/info/attributes"),
            "* filter=own diff=own merge=own\n",
        )
        .unwrap();
        let hooks = repo.join(".git/hooks");
        std::fs::create_dir_all(&hooks).unwrap();
        for event in [
            "reference-transaction",
            "post-index-change",
            "post-checkout",
        ] {
            let script = hooks.join(event);
            std::fs::write(&script, format!("#!/bin/sh\n{}\n", program(event))).unwrap();
            #[cfg(unix)]
            {
                let mode = std::os::unix::fs::PermissionsExt::from_mode(0o755);
                std::fs::set_permissions(&script, mode).unwrap();
            }
            // Git 2.54 runs these wherever `core.hooksPath` leads.
            set(&format!("hook.own-{event}.event"), event);
            let declared = program(&format!("declared-{event}"));
            set(&format!("hook.own-{event}.command"), &declared);
        }

        let nothing_ran = |what: &str| {
            let ran: Vec<_> = std::fs::read_dir(&ran)
                .unwrap()
                .map(|entry| entry.unwrap().file_name())
                .collect();
            assert!(ran.is_empty(), "{what}: {ran:?} ran");
        };
        // Opened, listed, compared.
        assert!(crate::is_repository(&repo).unwrap() && crate::has_commit(&repo).unwrap());
        crate::current_branch(&repo).unwrap();
        crate::config_includes(&crate::common_dir(&repo).unwrap()).unwrap();
        assert_eq!(crate::project_head(&repo).unwrap(), ours);
        crate::files::checkout(&repo).unwrap();
        crate::files::list(&repo).unwrap();
        crate::files::changed_since(&repo, &base).unwrap();
        crate::files::ignored(&repo, &["README.md".into()]).unwrap();
        std::fs::write(repo.join("README.md"), "0urs\n").unwrap();
        assert_eq!(crate::dirty_files(&repo).unwrap(), ["README.md"]);
        nothing_ran("a reading");
        let show = format!("{ours}:README.md");
        for args in [
            &["diff", "--no-ext-diff", "--no-textconv", &base, &ours][..],
            &["show", "--no-textconv", &show][..],
        ] {
            crate::read_history(&repo, None, args).unwrap();
        }
        crate::worker_diff_preview(&repo, &base, &ours, 1 << 20).unwrap();
        nothing_ran("a diff");
        let merged = crate::merge_trees(&repo, &base, &ours, &theirs).unwrap();
        assert_eq!(merged.conflicts, ["README.md"]);
        nothing_ran("a merge");
        // Worked in, apart and in place.
        let scratch = dir.path();
        let worktree = Worktree::create(&repo, &dir.path().join("wt"), "t-1", "HEAD").unwrap();
        nothing_ran("a worktree");
        std::fs::write(worktree.path.join("new.txt"), "x\n").unwrap();
        let first = worktree.checkpoint("turn 1", scratch).unwrap();
        worktree
            .snapshot_strict(&scratch.join("strict.index"))
            .unwrap();
        worktree
            .restore(&worktree.base, &first.commit, "back", scratch)
            .unwrap();
        worktree
            .inventory(&first.commit, &scratch.join("inventory.index"), &|_| false)
            .unwrap();
        worktree.remove().unwrap();
        nothing_ran("the session of a worktree");
        let checkout = crate::Checkout::around(&repo, &repo).unwrap().unwrap();
        let files = checkout.now(&[], &|_| false, "copy", scratch).unwrap();
        let root = dir.path().join("repo.worktrees/one");
        checkout.add(&root, &files.commit).unwrap();
        crate::remove_copy(&repo, &root, &files.commit).unwrap();
        nothing_ran("a copy");
        let place = Worktree::in_place(&repo, &dir.path().join("history"), "t-2").unwrap();
        place.checkpoint("turn 1", scratch).unwrap();
        nothing_ran("a session in place");
        // Applied, then published.
        git_direct(&repo, ["read-tree", "--reset", "-u", "HEAD"], &[]).unwrap();
        crate::apply_changes(&repo, &worktree.base, &first.commit).unwrap();
        nothing_ran("an apply");
        let timeout = std::time::Duration::from_secs(60);
        let tree = crate::publish::tree_of(&repo, &first.commit).unwrap();
        let made = crate::publish::commit_change(&repo, &tree, &ours, "change", timeout).unwrap();
        crate::publish::create_branch(&repo, "refs/heads/orcharness/x", &made).unwrap();
        assert!(crate::publish::origin_url(&repo).is_err());
        nothing_ran("a publication");
    }

    #[test]
    fn every_hook_a_configuration_declares_is_turned_off_by_its_name() {
        let given = |records: &[(&str, &str)]| settings_for(&listed(records), true);
        assert_eq!(
            given(&[
                ("local", "hook.lint.event\npre-commit"),
                ("local", "hook.lint.command\nsh -c x"),
                ("global", "hook.A b.c.command\nx"),
                ("system", "hook.all.command\nx"),
                // No name.
                ("local", "hook.jobs\n2"),
            ])
            .unwrap(),
            flags(&[
                "hook.A b.c.enabled=false",
                "hook.all.enabled=false",
                "hook.lint.enabled=false",
            ])
        );
        // A name `-c` could not turn off: no command runs there.
        assert!(given(&[("local", "hook.a=b.command\nx")]).is_err());
        assert!(settings_for(b"local\0hook.\xff.command\nx\0", true).is_err());
    }

    #[test]
    fn only_the_filters_orcharness_kernel_knows_keep_their_commands() {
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

    /// `scope NUL record NUL`, as git lists them.
    fn listed(records: &[(&str, &str)]) -> Vec<u8> {
        records
            .iter()
            .flat_map(|(scope, record)| format!("{scope}\0{record}\0").into_bytes())
            .collect()
    }

    /// git-lfs as Git for Windows declares it.
    const SYSTEM_LFS: [(&str, &str); 4] = [
        ("system", "filter.lfs.clean\ngit-lfs clean -- %f"),
        ("system", "filter.lfs.smudge\ngit-lfs smudge -- %f"),
        ("system", "filter.lfs.process\ngit-lfs filter-process"),
        ("system", "filter.lfs.required\ntrue"),
    ];

    /// The settings that repeat [`SYSTEM_LFS`], by key.
    const REPEATED: [&str; 4] = [
        "filter.lfs.clean=git-lfs clean -- %f",
        "filter.lfs.process=git-lfs filter-process",
        "filter.lfs.required=true",
        "filter.lfs.smudge=git-lfs smudge -- %f",
    ];

    /// The same as `git lfs install` writes it for the user.
    fn installed() -> Vec<(&'static str, &'static str)> {
        SYSTEM_LFS.map(|(_, record)| ("global", record)).to_vec()
    }

    fn flags(settings: &[&str]) -> Vec<String> {
        settings
            .iter()
            .flat_map(|setting| ["-c".to_owned(), (*setting).to_owned()])
            .collect()
    }

    #[test]
    fn only_the_known_filters_the_system_adds_are_repeated() {
        let repeated_for = |records: &[(&str, &str)]| {
            let (seen, whole) = by_scope(&listed(records));
            system_filters(&seen, &whole)
        };
        let with = |more: &[(&'static str, &'static str)]| [&SYSTEM_LFS[..], more].concat();
        assert_eq!(repeated_for(&SYSTEM_LFS), flags(&REPEATED));

        // `git lfs install` wrote the same for the user: their own are read as before.
        assert!(repeated_for(&with(&installed())).is_empty());

        // A setting of the user's own wins over the system's, which completes it.
        let skip = with(&[("global", "filter.lfs.smudge\ngit-lfs smudge --skip -- %f")]);
        assert_eq!(
            repeated_for(&skip),
            flags(&[
                REPEATED[0],
                REPEATED[1],
                REPEATED[2],
                "filter.lfs.smudge=git-lfs smudge --skip -- %f"
            ])
        );

        // An unknown command of the system stays out, alone or beside git-lfs.
        let own = ("system", "filter.own.clean\ncorp-tool --run");
        assert!(repeated_for(&[own]).is_empty());
        assert_eq!(repeated_for(&with(&[own])), flags(&REPEATED));
        for unknown in [
            ("system", "filter.lfs.clean\nsh -c x"),
            ("local", "filter.lfs.process\n./git-lfs filter-process"),
            // Written without `=`, or with nothing after it: no command known.
            ("local", "filter.lfs.smudge"),
            ("global", "filter.lfs.clean\n"),
        ] {
            assert!(repeated_for(&with(&[unknown])).is_empty(), "{unknown:?}");
        }

        // A requirement without a command would fail every file.
        assert!(repeated_for(&[("system", "filter.x.required\ntrue")]).is_empty());
        assert!(repeated_for(&[]).is_empty());
    }

    #[test]
    fn git_lfs_is_kept_offline_and_not_run_when_its_settings_would_run_more() {
        let given = |records: &[(&str, &str)], from_system| {
            settings_for(&listed(records), from_system).unwrap()
        };
        let offline = lfs_offline().to_vec();
        // Git for Windows: repeated for the user's repository, not for orcharness's own.
        let repeated = [flags(&REPEATED), offline.clone()].concat();
        assert_eq!(given(&SYSTEM_LFS, true), repeated);
        assert_eq!(given(&SYSTEM_LFS, false), offline);
        // `git lfs install`: the user's own commands, kept offline all the same.
        assert_eq!(given(&installed(), true), offline);
        assert_eq!(given(&installed(), false), offline);
        // Without git-lfs there is nothing to say.
        let crypt = ("global", "filter.crypt.clean\ngit-crypt clean");
        assert!(given(&[crypt], true).is_empty());
        assert!(given(&[], true).is_empty());

        let emptied = |name: &str| {
            flags(&[
                &format!("filter.{name}.clean="),
                &format!("filter.{name}.smudge="),
                &format!("filter.{name}.process="),
                &format!("filter.{name}.required=false"),
            ])
        };
        let beside = |setting| [installed(), vec![setting]].concat();
        for setting in [
            ("local", "lfs.extension.x.clean\ntouch x"),
            ("global", "lfs.extension.x.smudge\ncat"),
            ("local", "lfs.customtransfer.x.path\n/bin/x"),
            ("worktree", "lfs.customtransfer.x.args\n-c x"),
            ("local", "url.ssh://h/.insteadof\nhttps://127.0.0.1:0"),
            ("global", "url.ssh://h/.insteadof\nhttps://"),
        ] {
            assert_eq!(given(&beside(setting), true), emptied("lfs"), "{setting:?}");
            // The system's filter is then not repeated, and needs no emptying.
            let system = [&SYSTEM_LFS[..], &[setting]].concat();
            assert!(given(&system, true).is_empty(), "{setting:?}");
        }
        // A transfer program of the user's own, and rewrites of other addresses.
        for setting in [
            ("global", "lfs.customtransfer.x.path\n/bin/x"),
            ("global", "url.git@h:.insteadof\nhttps://h/"),
            ("local", "url.x.insteadof\ngh:"),
        ] {
            assert_eq!(given(&beside(setting), true), offline, "{setting:?}");
        }
        // The last of a base's prefixes does not hide the one that matters.
        let two = [
            installed(),
            vec![
                ("local", "url.ssh://h/.insteadof\nhttps://"),
                ("local", "url.ssh://h/.insteadof\ngh:"),
            ],
        ]
        .concat();
        assert_eq!(given(&two, true), emptied("lfs"));
        // Whatever the filter's name; git-crypt keeps its command.
        let extension = ("local", "lfs.extension.x.clean\ntouch x");
        let big = ("local", "filter.big.clean\ngit-lfs clean -- %f");
        assert_eq!(given(&[big, crypt, extension], true), emptied("big"));
        // Unknown and running git-lfs: emptied once.
        let unknown = ("global", "filter.big.smudge\nsh -c x");
        assert_eq!(given(&[big, unknown, extension], true), emptied("big"));
        // A name `-c` could not empty: no command runs there.
        let odd = ("local", "filter.a=b.clean\ngit-lfs clean");
        assert!(settings_for(&listed(&[odd, extension]), true).is_err());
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
            orcharness_kernel_platform::canonicalize(&inner).unwrap()
        );
        assert!(inner_task.snapshot(&index).is_ok());
        assert!(outer_task.snapshot(&index).is_ok());
    }
}
