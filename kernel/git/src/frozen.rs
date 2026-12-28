//! Git on settings read once.
//!
//! What a repository's settings name (a filter, a hook, a merge driver, an ssh) is turned off by
//! its name, from a listing a first git makes. The command itself would then read them again, and
//! a process a task left in the background can write some in between: measured on 25/12/2026, the
//! filter ran 12 times of 150. So the command gets a common directory of orcharness's own
//! (`GIT_COMMON_DIR`): a link to each entry of the repository's, but for its settings, written
//! there from that listing. `HEAD` and the index are still those of the work tree.
//!
//! A command that writes settings must not run there: they would go with that directory. Nor one
//! that prints its path ([`crate::command::plain`]), or writes it ([`Git::add_worktree`]).
//!
//! Not on Windows, where a link asks for a right users do not have: the settings are read twice.

use crate::command::{bare, failed, run};
use crate::GitError;
use std::borrow::{Borrow, BorrowMut};
use std::ffi::OsStr;
use std::ops::{Deref, DerefMut};
use std::path::{Path, PathBuf};
use std::process::Command;

/// A repository whose settings were read, for as many commands as wanted.
pub(crate) struct Settled {
    dir: PathBuf,
    /// Its work tree and its git dir, when git does not look for them.
    separate: Option<(PathBuf, PathBuf)>,
    pub(crate) listing: Listing,
    /// `-c` settings.
    overrides: Vec<String>,
    /// The repository's common directory and the one in its place. `None`: git reads the
    /// settings again.
    common: Option<(PathBuf, tempfile::TempDir)>,
}

impl Settled {
    /// `overrides` come from `listing`. `common`: the common directory of the repository, unless
    /// no task can write its settings.
    pub(crate) fn new(
        dir: &Path,
        separate: Option<(&Path, &Path)>,
        listing: Listing,
        overrides: Vec<String>,
        common: Option<(&Path, Sections)>,
    ) -> Result<Self, GitError> {
        let common = match common {
            Some((common, kept)) => {
                (listing.frozen(common, kept)?).map(|instead| (common.to_owned(), instead))
            }
            None => None,
        };
        Ok(Self {
            dir: dir.to_owned(),
            separate: separate.map(|(tree, git_dir)| (tree.to_owned(), git_dir.to_owned())),
            listing,
            overrides,
            common,
        })
    }

    /// A command of [`bare`] on these settings. It must end before `self` goes.
    pub(crate) fn command(&self) -> Command {
        let separate = self.separate.as_ref();
        let mut command = bare(&self.dir, separate.map(|(a, b)| (a.as_path(), b.as_path())));
        command.args(&self.overrides);
        if let Some((_, instead)) = &self.common {
            command.env("GIT_COMMON_DIR", instead.path());
        }
        command
    }

    /// Completes the linked worktree that `git worktree add` just made at `path` on these
    /// settings: before 2.48 or so, git names the directory it was given as its repository, and
    /// it does not know that each worktree has settings of its own.
    fn complete(&self, path: &Path) -> std::io::Result<()> {
        let Some((common, instead)) = &self.common else {
            return Ok(());
        };
        let link = path.join(".git");
        let text = std::fs::read_to_string(&link)?;
        let named = text.strip_prefix("gitdir: ").unwrap_or_default();
        let named = Path::new(named.trim_end_matches(['\r', '\n']));
        let instead = instead.path();
        let resolved = orcharness_kernel_platform::canonicalize(instead)?;
        let entry = [instead, &resolved, common]
            .iter()
            .find_map(|place| named.strip_prefix(place).ok())
            .ok_or_else(|| std::io::Error::other("git names another repository there"))?;
        let there = common.join(entry);
        // A session in place may write both folders, and put a link there by now.
        if there != named {
            let text = format!("gitdir: {}\n", there.display());
            put(path, Path::new(""), ".git", text.as_bytes())?;
        }
        match self.listing.of_new_worktree() {
            Some(own) if !own.is_empty() => put(common, entry, "config.worktree", &own),
            _ => Ok(()),
        }
    }
}

/// Puts the file `name`, holding `text`, in the folder `below` beneath `root`, in the place of
/// what has that name. No link is followed from `root` on: the file goes there or nowhere.
#[cfg(unix)]
fn put(root: &Path, below: &Path, name: &str, text: &[u8]) -> std::io::Result<()> {
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
    use std::os::unix::ffi::OsStrExt;
    let named = |name: &OsStr| Ok::<_, std::io::Error>(std::ffi::CString::new(name.as_bytes())?);
    let open = |at: libc::c_int, name: &OsStr, flags: libc::c_int| {
        let name = named(name)?;
        let flags = flags | libc::O_NOFOLLOW | libc::O_CLOEXEC;
        // SAFETY: `name` is a C string for the whole call, `at` an open folder or `AT_FDCWD`.
        let opened = unsafe { libc::openat(at, name.as_ptr(), flags, 0o600 as libc::c_uint) };
        match opened {
            -1 => Err(std::io::Error::last_os_error()),
            // SAFETY: just opened, and owned by nothing else.
            opened => Ok(unsafe { OwnedFd::from_raw_fd(opened) }),
        }
    };
    let mut dir = open(libc::AT_FDCWD, root.as_os_str(), libc::O_DIRECTORY)?;
    for part in below.components() {
        let std::path::Component::Normal(part) = part else {
            return Err(std::io::Error::other("not a folder beneath"));
        };
        dir = open(dir.as_raw_fd(), part, libc::O_DIRECTORY)?;
    }
    let making = format!("{name}.{}", std::process::id());
    let new = libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL;
    let mut file = std::fs::File::from(open(dir.as_raw_fd(), making.as_ref(), new)?);
    let (from, to) = (named(making.as_ref())?, named(name.as_ref())?);
    let placed = std::io::Write::write_all(&mut file, text).and_then(|()| {
        let at = dir.as_raw_fd();
        // SAFETY: two C strings and an open folder, for the whole call.
        match unsafe { libc::renameat(at, from.as_ptr(), at, to.as_ptr()) } {
            0 => Ok(()),
            _ => Err(std::io::Error::last_os_error()),
        }
    });
    if placed.is_err() {
        // SAFETY: as above.
        unsafe { libc::unlinkat(dir.as_raw_fd(), from.as_ptr(), 0) };
    }
    placed
}

/// Never needed: [`Listing::frozen`] gives nothing there.
#[cfg(not(unix))]
fn put(_: &Path, _: &Path, name: &str, _: &[u8]) -> std::io::Result<()> {
    Err(std::io::Error::other(format!("{name} cannot be put there")))
}

/// One command of a [`Settled`] repository, with it: kept until git ended, not only until it
/// started.
pub(crate) struct Git {
    command: Command,
    settled: Settled,
}

impl Git {
    /// `git worktree add --detach` at `path`, which holds `commit`.
    pub(crate) fn add_worktree(mut self, path: &Path, commit: &str) -> Result<(), GitError> {
        let args = ["worktree", "add", "--detach", "--quiet"].map(OsStr::new);
        let args = args.into_iter().chain([path.as_os_str(), commit.as_ref()]);
        run(&mut self.command, args, &[])?;
        self.settled.complete(path).map_err(GitError::Spawn)
    }
}

impl From<Settled> for Git {
    fn from(settled: Settled) -> Self {
        Self {
            command: settled.command(),
            settled,
        }
    }
}

impl Deref for Git {
    type Target = Command;
    fn deref(&self) -> &Command {
        &self.command
    }
}

impl DerefMut for Git {
    fn deref_mut(&mut self) -> &mut Command {
        &mut self.command
    }
}

impl Borrow<Command> for Git {
    fn borrow(&self) -> &Command {
        &self.command
    }
}

impl BorrowMut<Command> for Git {
    fn borrow_mut(&mut self) -> &mut Command {
        &mut self.command
    }
}

/// Every setting git reads for a repository, the system's included, and whose it is:
/// `scope NUL key LF value NUL`, `scope NUL key NUL` for a key written without `=`.
pub(crate) struct Listing(Vec<u8>);

impl Listing {
    /// From `git`, a command without arguments yet.
    pub(crate) fn read(mut git: Command) -> Result<Self, GitError> {
        let args = ["config", "-z", "--show-scope", "--list"];
        let output = git
            .env_remove("GIT_CONFIG_NOSYSTEM")
            .args(args)
            .output()
            .map_err(GitError::Spawn)?;
        if !output.status.success() {
            return Err(failed(&args.map(Into::into), &output.stderr));
        }
        Ok(Self(output.stdout))
    }

    /// `(scope, key, value)`, in the order git reads them.
    fn entries(&self) -> impl Iterator<Item = (&[u8], &[u8], Option<&[u8]>)> {
        let mut fields = self.0.split(|byte| *byte == 0);
        std::iter::from_fn(move || {
            let (scope, record) = (fields.next()?, fields.next()?);
            let end = record.iter().position(|byte| *byte == b'\n');
            Some(match end {
                Some(end) => (scope, &record[..end], Some(&record[end + 1..])),
                None => (scope, record, None),
            })
        })
    }

    /// The part of the listing whose keys are `wanted`, written as it is.
    pub(crate) fn of(&self, wanted: impl Fn(&[u8]) -> bool) -> Vec<u8> {
        let mut found = Vec::new();
        for (scope, key, value) in self.entries().filter(|(_, key, _)| wanted(key)) {
            found.extend([scope, b"\0", key].concat());
            if let Some(value) = value {
                found.push(b'\n');
                found.extend_from_slice(value);
            }
            found.push(0);
        }
        found
    }

    /// The settings of the repository's own files that `kept` takes, as a file git reads.
    fn file(&self, kept: impl Fn(&[u8], &[u8]) -> bool) -> Vec<u8> {
        let mut file = Vec::new();
        for (scope, key, value) in self.entries() {
            if !matches!(scope, b"local" | b"worktree") || !kept(scope, key) {
                continue;
            }
            // `section.name`, or `section.subsection.name`, the subsection holding any byte but
            // a line end.
            let dot = |found: Option<usize>| found.unwrap_or(key.len());
            let first = dot(key.iter().position(|byte| *byte == b'.'));
            let last = dot(key.iter().rposition(|byte| *byte == b'.'));
            file.push(b'[');
            file.extend_from_slice(&key[..first]);
            if first < last {
                file.extend_from_slice(b" \"");
                for byte in &key[first + 1..last] {
                    if matches!(byte, b'"' | b'\\') {
                        file.push(b'\\');
                    }
                    file.push(*byte);
                }
                file.push(b'"');
            }
            file.extend_from_slice(b"]\n\t");
            file.extend_from_slice(key.get(last + 1..).unwrap_or_default());
            if let Some(value) = value {
                file.extend_from_slice(b" = \"");
                for byte in value {
                    match byte {
                        b'"' => file.extend_from_slice(b"\\\""),
                        b'\\' => file.extend_from_slice(b"\\\\"),
                        b'\n' => file.extend_from_slice(b"\\n"),
                        _ => file.push(*byte),
                    }
                }
                file.push(b'"');
            }
            file.push(b'\n');
        }
        file
    }

    /// The settings `git worktree add` gives the new worktree where each has its own
    /// (`extensions.worktreeConfig`, which a sparse checkout turns on): those of the one it is
    /// made from. `None`: they share theirs. Git cannot tell on [`Self::frozen`], where they are
    /// one.
    pub(crate) fn of_new_worktree(&self) -> Option<Vec<u8>> {
        let own = self.entries().any(|(scope, key, value)| {
            scope == b"local"
                && key == b"extensions.worktreeconfig"
                && value.is_none_or(|value| {
                    !matches!(
                        value.to_ascii_lowercase().as_slice(),
                        b"false" | b"no" | b"off" | b"0" | b""
                    )
                })
        });
        own.then(|| {
            self.file(|scope, key| {
                scope == b"worktree" && !matches!(key, b"core.worktree" | b"core.bare")
            })
        })
    }

    /// The common directory of a command in the repository whose own is `common`, with these
    /// settings, those of `kept` sections alone. Out of the reach of the tasks, for one command.
    #[cfg(unix)]
    pub(crate) fn frozen(
        &self,
        common: &Path,
        kept: Sections,
    ) -> Result<Option<tempfile::TempDir>, GitError> {
        use std::os::unix::fs::{symlink, OpenOptionsExt};
        /// Read from there, or told from it.
        const SETTINGS: [&str; 4] = ["config", "config.worktree", "commondir", "hooks"];
        /// What git makes the first time it is needed, which it cannot through a link.
        const FOLDERS: [&str; 3] = ["logs", "worktrees", "info"];
        /// Linked before they are there: another git may make them meanwhile.
        const FILES: [&str; 2] = ["packed-refs", "shallow"];
        let make = || {
            let dir = private_dir()?;
            let stores = self.entries().any(|(_, key, value)| {
                key.starts_with(b"filter.")
                    && value.is_some_and(|value| value.windows(7).any(|found| found == b"git-lfs"))
            });
            for name in FOLDERS.into_iter().chain(stores.then_some("lfs")) {
                // Where it cannot be made, the command says what it could not write.
                let _ = std::fs::create_dir(common.join(name));
            }
            for entry in std::fs::read_dir(common)? {
                let name = entry?.file_name();
                if !SETTINGS.iter().any(|setting| name == *setting) {
                    symlink(common.join(&name), dir.path().join(&name))?;
                }
            }
            for name in FILES {
                match symlink(common.join(name), dir.path().join(name)) {
                    Err(error) if error.kind() != std::io::ErrorKind::AlreadyExists => {
                        return Err(error)
                    }
                    _ => {}
                }
            }
            // An address may hold a password.
            let mut file = std::fs::File::options()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(dir.path().join("config"))?;
            std::io::Write::write_all(&mut file, &self.file(|_, key| kept.hold(key)))?;
            Ok(Some(dir))
        };
        make().map_err(GitError::Spawn)
    }

    #[cfg(not(unix))]
    pub(crate) fn frozen(
        &self,
        _: &Path,
        _: Sections,
    ) -> Result<Option<tempfile::TempDir>, GitError> {
        Ok(None)
    }
}

/// The settings of a repository that a command gets.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Sections {
    /// What says how its files are read and written. A list of what is kept: a program that a
    /// later git lets another section name is not in it, nor an address with a password.
    Files,
    /// The remotes and what reaches them too, for a publication, which first refuses the
    /// programs they name (`publish.rs`).
    Remotes,
}

#[cfg(unix)]
impl Sections {
    fn hold(self, key: &[u8]) -> bool {
        const FILES: [&[u8]; 14] = [
            b"apply",
            b"attr",
            b"author",
            b"committer",
            b"core",
            b"diff",
            b"extensions",
            b"feature",
            b"filter",
            b"i18n",
            b"index",
            b"lfs",
            b"merge",
            b"sparse",
        ];
        // Programs, but those of the filters, turned off by their name (`command.rs`); and what
        // git would read in another file.
        let program = key.starts_with(b"hook.")
            || (key.starts_with(b"merge.") && key.ends_with(b".driver"))
            || (key.starts_with(b"diff.")
                && (key.ends_with(b".command")
                    || key.ends_with(b".textconv")
                    || key == b"diff.external"));
        let elsewhere = key.starts_with(b"include.")
            || key.starts_with(b"includeif.")
            || key == b"extensions.worktreeconfig";
        let section = key.split(|byte| *byte == b'.').next().unwrap_or_default();
        let held = match self {
            Self::Files => section == b"user" || FILES.contains(&section),
            Self::Remotes => true,
        };
        held && !program && !elsewhere
    }
}

const PREFIX: &str = "orcharness-git-";
/// One that a stop left behind, which nothing uses any more.
const LEFT: std::time::Duration = std::time::Duration::from_secs(24 * 3600);

static BENEATH: std::sync::Mutex<Option<Place>> = std::sync::Mutex::new(None);

/// Where a harness keeps these directories: in its data, made for the first command that has one.
struct Place {
    data: PathBuf,
    cleared: bool,
}

impl Place {
    /// Refused where the data were moved away since (a reset): they are not made again.
    fn folder(&mut self) -> std::io::Result<PathBuf> {
        let mut dir = self.data.clone();
        // The second is not the name of a task.
        for name in ["scratch", ".git-settings"] {
            dir.push(name);
            match std::fs::create_dir(&dir) {
                Err(e) if e.kind() != std::io::ErrorKind::AlreadyExists => return Err(e),
                _ => {}
            }
        }
        if !self.cleared {
            clear_left(&dir)?;
            self.cleared = true;
        }
        Ok(dir)
    }
}

/// An empty directory for one command, removed with it.
pub(crate) fn private_dir() -> std::io::Result<tempfile::TempDir> {
    let mut dir = tempfile::Builder::new();
    let dir = dir.prefix(PREFIX);
    let place = {
        let mut place = BENEATH.lock().unwrap_or_else(|p| p.into_inner());
        place.as_mut().map(Place::folder)
    };
    match place.map(|place| dir.tempdir_in(place?)) {
        Some(Ok(made)) => Ok(made),
        _ => dir.tempdir(),
    }
}

/// Has the settings of the commands kept in the harness's `data`, which no agent can write,
/// rather than in the system's temporary directory, which the sandbox of another program may
/// leave open. For a program with one harness, once it is open. Writes nothing yet; the first
/// command that needs the folder makes it, and removes what a stop left there.
pub fn keep_settings_beneath(data: &Path) -> std::io::Result<()> {
    // Git reads the path from another folder.
    let data = orcharness_kernel_platform::canonicalize(data)?;
    *BENEATH.lock().unwrap_or_else(|p| p.into_inner()) = Some(Place {
        data,
        cleared: false,
    });
    Ok(())
}

fn clear_left(dir: &Path) -> std::io::Result<()> {
    for entry in std::fs::read_dir(dir)?.flatten() {
        let old = entry
            .metadata()
            .and_then(|info| info.modified())
            .is_ok_and(|made| made.elapsed().is_ok_and(|since| since > LEFT));
        if old && entry.file_name().to_string_lossy().starts_with(PREFIX) {
            let _ = std::fs::remove_dir_all(entry.path());
        }
    }
    Ok(())
}

#[cfg(all(test, unix))]
mod tests;
