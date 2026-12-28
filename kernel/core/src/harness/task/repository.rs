//! Whose is the Git repository around a folder worked in place: the user's when it was there
//! before the first session of the folder, unknown when it appeared since. What a session
//! made names programs that Git would run outside the sandbox, so its settings are never used
//! there: only the repository of the user is given a worktree
//! (`checkpoints/copy.rs`).
//!
//! Decided once per folder, before a kernel of this version writes there, and kept in the
//! data directory beside the folder's mark. The same `.git` entry must then still be there: one
//! made again since may be of a session's making.

use super::{folder_history, worked_mark, FOLDER_HISTORY};
use crate::harness::{Harness, HarnessError};
use orcharness_kernel_sandbox::GIT_ENTRY;
use serde::{Deserialize, Serialize};
use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};

/// The nearest `.git` entry around a folder.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Marker {
    /// The folder it is in.
    root: PathBuf,
    /// What tells this entry from another made in its place.
    node: (u64, u64),
    /// Of a linked worktree, what its `.git` file says.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    link: Option<String>,
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Noted {
    marker: Option<Marker>,
    /// It was there before any session of the folder.
    users: bool,
}

/// Why the repository of a folder is not used.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::harness) enum NotTheirs {
    /// The folder is in none.
    NoRepository,
    /// It appeared, or was made again, once a session had worked there.
    AppearedSince,
}

#[cfg(unix)]
fn node(meta: &std::fs::Metadata) -> (u64, u64) {
    use std::os::unix::fs::MetadataExt;
    (meta.dev(), meta.ino())
}

/// Windows gives no stable identity there without opening the entry: its creation time.
#[cfg(not(unix))]
fn node(meta: &std::fs::Metadata) -> (u64, u64) {
    (
        0,
        u64::try_from(born(meta).unwrap_or_default()).unwrap_or_default(),
    )
}

/// When the entry was made, where the system keeps it.
fn born(meta: &std::fs::Metadata) -> Option<i64> {
    let made = meta.created().ok()?;
    let since = made.duration_since(std::time::UNIX_EPOCH).ok()?;
    i64::try_from(since.as_millis()).ok()
}

impl Marker {
    fn around(folder: &Path) -> std::io::Result<Option<(Self, std::fs::Metadata)>> {
        for root in folder.ancestors() {
            let entry = root.join(GIT_ENTRY);
            let meta = match entry.symlink_metadata() {
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
                meta => meta?,
            };
            let link = match meta.is_file() {
                true => Some(std::fs::read_to_string(&entry)?),
                false => None,
            };
            let marker = Self {
                root: root.to_path_buf(),
                node: node(&meta),
                link,
            };
            return Ok(Some((marker, meta)));
        }
        Ok(None)
    }
}

pub(super) fn note_of(data: &Path, history: &OsStr) -> PathBuf {
    let mut name = OsString::from(history);
    name.push(".git");
    worked_mark(data, &name)
}

fn read(data: &Path, history: &OsStr) -> std::io::Result<Option<Noted>> {
    match std::fs::read(note_of(data, history)) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        // One that does not read trusts nothing.
        text => Ok(Some(serde_json::from_slice(&text?).unwrap_or(Noted {
            marker: None,
            users: false,
        }))),
    }
}

/// Decides for `folder`, whose private history is named `history`, unless it is done already.
/// `since`: when its first session began, `None` when that is the one which starts. Called
/// under `FOLDER_HISTORY`, before a kernel starts there.
pub(in crate::harness) fn note(
    data: &Path,
    folder: &Path,
    history: &OsStr,
    since: Option<i64>,
) -> std::io::Result<()> {
    let file = note_of(data, history);
    if file.exists() {
        return Ok(());
    }
    // One that cannot be read is nobody's we know: the session starts all the same.
    let found = Marker::around(folder).unwrap_or_default();
    let users = match &found {
        None => false,
        Some((marker, meta)) => {
            // Sessions of an earlier version left no note: the entry is older than them, or
            // may be theirs.
            since.is_none_or(|since| born(meta).is_some_and(|born| born < since))
                && not_of_others(data, folder, marker)?
        }
    };
    let noted = Noted {
        marker: found.map(|(marker, _)| marker),
        users,
    };
    if let Some(marks) = file.parent() {
        std::fs::create_dir_all(marks)?;
    }
    std::fs::write(file, serde_json::to_vec(&noted).unwrap_or_default())
}

/// The sessions of the folders around, which could write the entry, say it is the user's.
fn not_of_others(data: &Path, folder: &Path, marker: &Marker) -> std::io::Result<bool> {
    for above in marker.root.ancestors().filter(|above| *above != folder) {
        let history = folder_history(data, above)?;
        let Some(name) = history.file_name() else {
            continue;
        };
        if !history.exists() && !worked_mark(data, name).exists() {
            continue;
        }
        let theirs = read(data, name)?
            .is_some_and(|noted| noted.users && noted.marker.as_ref() == Some(marker));
        if !theirs {
            return Ok(false);
        }
    }
    Ok(true)
}

/// The root of the user's checkout around `folder`, as [`note`] decided.
pub(in crate::harness) fn users_checkout(
    data: &Path,
    folder: &Path,
    history: &OsStr,
) -> std::io::Result<Result<PathBuf, NotTheirs>> {
    let Some((now, _)) = Marker::around(folder)? else {
        return Ok(Err(NotTheirs::NoRepository));
    };
    Ok(match read(data, history)? {
        Some(noted) if noted.users && noted.marker.as_ref() == Some(&now) => Ok(now.root),
        _ => Err(NotTheirs::AppearedSince),
    })
}

/// [`users_checkout`] of a folder no session worked in, inside one where some did: as [`note`]
/// would decide for its first session. Nothing is written.
fn unworked_checkout(data: &Path, folder: &Path) -> std::io::Result<Result<PathBuf, NotTheirs>> {
    Ok(match Marker::around(folder)? {
        None => Err(NotTheirs::NoRepository),
        Some((marker, _)) if not_of_others(data, folder, &marker)? => Ok(marker.root),
        Some(_) => Err(NotTheirs::AppearedSince),
    })
}

/// Decides again for a copy the harness made again: its `.git` entry is another one.
pub(in crate::harness) fn renew(
    data: &Path,
    folder: &Path,
    history: &OsStr,
) -> std::io::Result<()> {
    match std::fs::remove_file(note_of(data, history)) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e),
        _ => {}
    }
    note(data, folder, history, None)
}

impl Harness {
    /// The root of the user's checkout around `folder`, worked in place or not.
    pub(in crate::harness) fn checkout_of_user(
        &self,
        folder: &Path,
    ) -> Result<Result<PathBuf, NotTheirs>, HarnessError> {
        let data = &self.config.data_dir;
        let _history = FOLDER_HISTORY.lock().unwrap_or_else(|p| p.into_inner());
        let git_dir = folder_history(data, folder)?;
        let Some(name) = git_dir.file_name() else {
            return Ok(Err(NotTheirs::NoRepository));
        };
        if !git_dir.exists() && !worked_mark(data, name).exists() {
            return Ok(unworked_checkout(data, folder)?);
        }
        self.note_repository(folder, &git_dir, false)?;
        Ok(users_checkout(data, folder, name)?)
    }

    /// [`note`] for the folder of the private history `git_dir`, which keeps its mark (that
    /// of a session without a project keeps none). `fresh`: its first session starts.
    pub(in crate::harness) fn note_repository(
        &self,
        folder: &Path,
        git_dir: &Path,
        fresh: bool,
    ) -> Result<(), HarnessError> {
        let data = &self.config.data_dir;
        let Some(name) = git_dir.file_name() else {
            return Ok(());
        };
        let mark = worked_mark(data, name);
        if !mark.exists() || note_of(data, name).exists() {
            return Ok(());
        }
        // Its first session, as far as anything still tells: a task of the journal, or what
        // was made for one deleted since. Unknown, any repository may be a session's.
        let since = if fresh {
            None
        } else {
            let tasks = self.journal.task_creations()?;
            let tasks = tasks.iter().filter(|event| {
                let history = event.payload["gitDir"].as_str().map(Path::new);
                history.and_then(Path::file_name) == Some(name)
            });
            let made = [git_dir, &mark].map(|path| born(&path.metadata().ok()?));
            let first = tasks.map(|event| event.ts_ms);
            Some(first.chain(made.into_iter().flatten()).min().unwrap_or(0))
        };
        Ok(note(data, folder, name, since)?)
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    struct Bench {
        _dir: tempfile::TempDir,
        data: PathBuf,
        project: PathBuf,
    }

    fn bench() -> Bench {
        let dir = tempfile::tempdir().unwrap();
        let root = orcharness_kernel_platform::canonicalize(dir.path()).unwrap();
        let (data, project) = (root.join("data"), root.join("project"));
        std::fs::create_dir_all(project.join("sub")).unwrap();
        Bench {
            _dir: dir,
            data,
            project,
        }
    }

    impl Bench {
        fn name(&self, folder: &Path) -> OsString {
            let history = folder_history(&self.data, folder).unwrap();
            history.file_name().unwrap().to_owned()
        }

        /// A session begins in `folder`.
        fn session(&self, folder: &Path, since: Option<i64>) {
            let name = self.name(folder);
            note(&self.data, folder, &name, since).unwrap();
            std::fs::create_dir_all(self.data.join("worked-folders")).unwrap();
            std::fs::write(worked_mark(&self.data, &name), "").unwrap();
        }

        fn users(&self, folder: &Path) -> Result<PathBuf, NotTheirs> {
            users_checkout(&self.data, folder, &self.name(folder)).unwrap()
        }

        fn init(&self) {
            std::fs::create_dir(self.project.join(".git")).unwrap();
        }
    }

    #[test]
    fn a_repository_there_before_the_first_session_is_the_users() {
        let bench = bench();
        bench.init();
        assert_eq!(bench.users(&bench.project), Err(NotTheirs::AppearedSince));
        bench.session(&bench.project, None);
        assert_eq!(bench.users(&bench.project), Ok(bench.project.clone()));
        // Made again since, whoever did it.
        std::fs::rename(bench.project.join(".git"), bench.project.join("former")).unwrap();
        assert_eq!(bench.users(&bench.project), Err(NotTheirs::NoRepository));
        bench.init();
        bench.session(&bench.project, None);
        assert_eq!(bench.users(&bench.project), Err(NotTheirs::AppearedSince));
    }

    #[test]
    fn a_repository_a_session_may_have_made_is_never_the_users() {
        let bench = bench();
        bench.session(&bench.project, None);
        bench.init();
        bench.session(&bench.project, None);
        assert_eq!(bench.users(&bench.project), Err(NotTheirs::AppearedSince));
        // Nor for the first session of a folder in it.
        let sub = bench.project.join("sub");
        bench.session(&sub, None);
        assert_eq!(bench.users(&sub), Err(NotTheirs::AppearedSince));
    }

    #[test]
    fn a_folder_of_the_repository_has_it_when_its_other_sessions_found_it_there() {
        let bench = bench();
        bench.init();
        bench.session(&bench.project, None);
        let sub = bench.project.join("sub");
        bench.session(&sub, None);
        assert_eq!(bench.users(&sub), Ok(bench.project.clone()));
    }

    /// A folder worked in before the notes existed: the age of the entry decides.
    #[test]
    fn sessions_of_an_earlier_version_are_told_by_the_age_of_the_repository() {
        let bench = bench();
        bench.init();
        let made = std::fs::metadata(bench.project.join(".git")).unwrap();
        let Some(born) = born(&made) else {
            return;
        };
        bench.session(&bench.project, Some(born));
        assert_eq!(bench.users(&bench.project), Err(NotTheirs::AppearedSince));
        std::fs::remove_file(note_of(&bench.data, &bench.name(&bench.project))).unwrap();
        bench.session(&bench.project, Some(born + 1));
        assert_eq!(bench.users(&bench.project), Ok(bench.project.clone()));
    }
}
