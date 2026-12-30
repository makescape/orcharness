//! The notes on disk: `memory/user.json`, and one file per project in `memory/projects/`,
//! named after its path as a trust decision is. Private, written whole or not at all.
//!
//! A write says in the journal what it is about to do (`memory.intent`, with the digest of
//! the file before and after), moves the new file in place, then confirms it
//! (`memory.confirmed`). Killed in between, either file is one Orcharness wrote, and the next
//! reader confirms the one on disk. Any other file was changed from outside: none of its
//! notes is given until the user reads them again.
use super::{check, MemoryError};
use crate::harness::fs::read_beneath;
use crate::harness::trust::sha256;
use orcharness_kernel_store::journal::Journal;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::fs::{File, OpenOptions};
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

pub(in crate::harness) const DIR: &str = "memory";
const PROJECTS: &str = "projects";
const LOCK: &str = "memory.lock";
/// A file being written, which only a killed writer leaves.
const PART: &str = ".part-";
const FORMAT: u32 = 1;
/// Past it, a file is not one of ours: a full memory stays under a tenth of it.
const FILE_LIMIT: u64 = 1024 * 1024;
const NOTES_MAX: usize = 1000;
/// Versions stay exact in every client's numbers.
const VERSION_MAX: u64 = 1 << 40;
const INTENT: &str = "memory.intent";
const CONFIRMED: &str = "memory.confirmed";

const DAY_MS: i64 = 86_400_000;
/// An approved note is given this long after its last approval.
pub(super) const KEPT_MS: i64 = 90 * DAY_MS;
/// A proposal nobody answered is erased after this long.
pub(super) const WAITS_MS: i64 = 14 * DAY_MS;

/// Where a note holds: every project of the user, or one.
#[derive(Clone, PartialEq, Eq)]
pub(super) enum Scope {
    User,
    Project(PathBuf),
}

impl Scope {
    /// As a client names it.
    pub fn kind(&self) -> &'static str {
        match self {
            Self::User => "user",
            Self::Project(_) => "project",
        }
    }

    pub fn project(&self) -> Option<&Path> {
        match self {
            Self::User => None,
            Self::Project(project) => Some(project),
        }
    }

    /// UTF-8 bytes of the notes given at once.
    pub fn limit(&self) -> usize {
        match self {
            Self::User => 2 * 1024,
            Self::Project(_) => 6 * 1024,
        }
    }

    /// The file under `memory/`, with `/`: also its name in the journal, which so holds no path.
    fn file(&self) -> String {
        match self {
            Self::User => "user.json".into(),
            Self::Project(project) => {
                let digest = sha256(project.as_os_str().as_encoded_bytes());
                format!("{PROJECTS}/{}.json", &digest[..32])
            }
        }
    }
}

/// Where a note stands in its file. Too old ([`KEPT_MS`]) is read from its date, never written.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", tag = "state", content = "why")]
pub(super) enum State {
    Proposed,
    Active,
    Suspended(Why),
}

/// Why a note the user approved waits for them again.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Why {
    /// Something else than Orcharness changed the file.
    File,
    /// Another folder is at the project's path.
    Folder,
    /// This disk cannot tell a folder from its replacement: asked at each launch.
    Launch,
    /// Brought from the path the project had before.
    Moved,
}

/// Who wrote a note, and after what.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Origin {
    /// An agent proposed it; otherwise the user wrote it.
    pub agent: bool,
    /// The session it was proposed in.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<String>,
    /// The harness of that session: `kernel` or `bash`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub harness: Option<String>,
    /// The engine that proposed it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub engine: Option<String>,
    /// The turn it was proposed in.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turn: Option<u32>,
    /// What the session had received from outside its project by then, as shown.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sources: Vec<String>,
    /// `false`: that harness does not record what its session reads.
    pub sources_known: bool,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Note {
    pub id: String,
    pub version: u64,
    pub text: String,
    #[serde(flatten)]
    pub state: State,
    pub origin: Origin,
    pub created: i64,
    pub updated: i64,
    /// The last time the user approved this exact text; none for a proposal.
    #[serde(default)]
    pub confirmed: Option<i64>,
    /// Digest of the request that made it: sent again, the same note answers.
    pub key: String,
    /// The note a proposal corrects.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub replaces: Option<String>,
}

impl std::fmt::Debug for Note {
    /// Never the text.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Note")
            .field("id", &self.id)
            .field("version", &self.version)
            .field("state", &self.state)
            .finish_non_exhaustive()
    }
}

impl Note {
    pub fn stale(&self, now: i64) -> bool {
        self.state == State::Active && self.confirmed.is_none_or(|at| now - at > KEPT_MS)
    }

    /// Whether a model may be given it now.
    pub fn given(&self, now: i64) -> bool {
        self.state == State::Active && !self.stale(now)
    }

    fn sound(&self) -> bool {
        self.id.strip_prefix('m').is_some_and(|hex| {
            (8..=32).contains(&hex.len()) && hex.bytes().all(|b| b.is_ascii_hexdigit())
        }) && (1..VERSION_MAX).contains(&self.version)
    }
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Stored {
    format: u32,
    revision: u64,
    project: Option<PathBuf>,
    /// The folder at that path when the file was last written ([`identity`]).
    identity: Option<String>,
    /// Without an identity, the launch the approvals hold for.
    launch: Option<String>,
    /// Drawn at every write: the digest the journal keeps says nothing of a short text, and a
    /// file put back is not the one Orcharness wrote last.
    nonce: String,
    notes: Vec<Note>,
}

/// The notes of one scope, as read under the lock.
pub(super) struct Book {
    pub scope: Scope,
    pub notes: Vec<Note>,
    /// Its folder is there (always, for the user's).
    pub present: bool,
    revision: u64,
    /// The folder and the launch its file vouches for, kept while the folder is away.
    held: (Option<String>, Option<String>),
    /// The digest of the file they were read from.
    digest: Option<String>,
}

impl Book {
    /// Bytes given at once, `but` apart.
    pub fn used(&self, now: i64, but: Option<&str>) -> usize {
        self.notes
            .iter()
            .filter(|note| note.given(now) && Some(note.id.as_str()) != but)
            .map(|note| note.text.len())
            .sum()
    }

    pub fn find(&self, id: &str) -> Option<&Note> {
        self.notes.iter().find(|note| note.id == id)
    }
}

/// One scope of [`Open::books`].
pub(super) enum Read {
    Book(Book),
    /// A file that is not a memory of this version: neither given nor written over.
    Unreadable(PathBuf),
}

/// What tells a folder from another one put at its path: its inode and the moment it was
/// made. Not the volume's number, which changes when disks are attached in another order.
/// `None` where the file system does not say when.
pub(super) fn identity(folder: &Path) -> Option<String> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let meta = folder.symlink_metadata().ok()?;
        let made = meta.created().ok()?;
        let made = made.duration_since(std::time::UNIX_EPOCH).ok()?;
        (meta.is_dir() && meta.ino() != 0 && !made.is_zero())
            .then(|| format!("{}:{}", meta.ino(), made.as_nanos()))
    }
    #[cfg(not(unix))]
    {
        let _ = folder;
        None
    }
}

/// `bytes` random bytes in lowercase hexadecimal.
pub(super) fn random(bytes: usize) -> Result<String, MemoryError> {
    let mut drawn = vec![0; bytes];
    getrandom::fill(&mut drawn)
        .map_err(|_| MemoryError::Failed("the system gives no random number".into()))?;
    Ok(drawn.iter().map(|byte| format!("{byte:02x}")).collect())
}

fn failed(error: impl std::fmt::Display) -> MemoryError {
    MemoryError::Failed(error.to_string())
}

/// The memory of a data directory, held alone: no other thread or program of Orcharness reads
/// or writes it meanwhile.
pub(super) struct Open<'a> {
    root: PathBuf,
    journal: &'a Journal,
    pub now: i64,
    launch: &'a str,
    _lock: File,
}

impl<'a> Open<'a> {
    /// Waits `wait` at most for another holder. `None` when nothing was ever kept, unless
    /// `create`.
    pub fn lock(
        data_dir: &Path,
        journal: &'a Journal,
        (now, launch): (i64, &'a str),
        wait: Duration,
        create: bool,
    ) -> Result<Option<Self>, MemoryError> {
        let root = data_dir.join(DIR);
        match std::fs::symlink_metadata(&root) {
            Ok(meta) if meta.is_dir() => {}
            Ok(_) => return Err(MemoryError::Unreadable(DIR.into())),
            Err(error) if error.kind() == ErrorKind::NotFound && !create => return Ok(None),
            Err(error) if error.kind() == ErrorKind::NotFound => {}
            Err(error) => return Err(failed(error)),
        }
        orcharness_kernel_platform::private_dir(&root.join(PROJECTS)).map_err(failed)?;
        orcharness_kernel_platform::restrict_dir(&root).map_err(failed)?;
        let mut options = OpenOptions::new();
        options.read(true).write(true).create(true).truncate(false);
        let lock = orcharness_kernel_platform::private_file(&mut options)
            .open(root.join(LOCK))
            .map_err(failed)?;
        let deadline = Instant::now() + wait;
        loop {
            match lock.try_lock() {
                Ok(()) => break,
                Err(std::fs::TryLockError::WouldBlock) if Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(10));
                }
                Err(std::fs::TryLockError::WouldBlock) => return Err(MemoryError::Busy),
                Err(std::fs::TryLockError::Error(error)) => return Err(failed(error)),
            }
        }
        let open = Self {
            root,
            journal,
            now,
            launch,
            _lock: lock,
        };
        open.sweep()?;
        Ok(Some(open))
    }

    /// Removes what a killed writer left: it can hold a text the user forgot since.
    fn sweep(&self) -> Result<(), MemoryError> {
        for dir in [self.root.clone(), self.root.join(PROJECTS)] {
            for entry in std::fs::read_dir(&dir).map_err(failed)? {
                let entry = entry.map_err(failed)?;
                if entry.file_name().to_string_lossy().starts_with(PART) {
                    std::fs::remove_file(entry.path()).map_err(failed)?;
                }
            }
        }
        Ok(())
    }

    /// Every scope kept, the user's first, then the projects by path.
    pub fn books(&self) -> Result<Vec<Read>, MemoryError> {
        let mut read = vec![self.read_listed(&Scope::User)?];
        let mut projects = Vec::new();
        let mut unreadable = Vec::new();
        for entry in std::fs::read_dir(self.root.join(PROJECTS)).map_err(failed)? {
            let name = entry.map_err(failed)?.file_name();
            let name = format!("{PROJECTS}/{}", name.to_string_lossy());
            if !name.ends_with(".json") {
                continue;
            }
            // Named after its project, or not one of ours.
            let project = self
                .bytes(&name)?
                .and_then(|bytes| parse(&bytes)?.project)
                .filter(|project| Scope::Project(project.clone()).file() == name);
            match project {
                Some(project) => projects.push(project),
                None => unreadable.push(Read::Unreadable(Path::new(DIR).join(&name))),
            }
        }
        projects.sort();
        for project in projects {
            read.push(self.read_listed(&Scope::Project(project))?);
        }
        read.extend(unreadable);
        Ok(read)
    }

    fn read_listed(&self, scope: &Scope) -> Result<Read, MemoryError> {
        match self.read(scope) {
            Ok(book) => Ok(Read::Book(book)),
            Err(MemoryError::Unreadable(file)) => Ok(Read::Unreadable(file)),
            Err(error) => Err(error),
        }
    }

    /// `None` without a file; an empty text for one that is not an ordinary, small file.
    fn bytes(&self, name: &str) -> Result<Option<Vec<u8>>, MemoryError> {
        match read_beneath(&self.root, name, FILE_LIMIT) {
            Ok((bytes, false)) => Ok(Some(bytes)),
            Ok((_, true)) => Ok(Some(Vec::new())),
            Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
            Err(_) => Ok(Some(Vec::new())),
        }
    }

    /// The notes of `scope`, each in the state it is really in: a file changed from outside, or
    /// a folder that is another one, suspends them, and an old proposal is gone. What this
    /// changes is written at once, so an approval is always about the version it was read at.
    pub fn read(&self, scope: &Scope) -> Result<Book, MemoryError> {
        let name = scope.file();
        let (present, identity) = match scope {
            Scope::User => (true, None),
            Scope::Project(project) => (project.is_dir(), identity(project)),
        };
        let mut book = Book {
            scope: scope.clone(),
            notes: Vec::new(),
            present,
            revision: 0,
            held: Default::default(),
            digest: None,
        };
        let bytes = self.bytes(&name)?;
        book.digest = bytes.as_deref().map(sha256);
        let ours = self.settle(&name, book.digest.as_deref())?;
        let Some(bytes) = bytes else {
            return Ok(book);
        };
        let stored = parse(&bytes)
            .filter(|stored| stored.project.as_deref() == scope.project())
            .ok_or_else(|| MemoryError::Unreadable(Path::new(DIR).join(&name)))?;
        (book.revision, book.notes) = (stored.revision, stored.notes);
        book.held = (stored.identity.clone(), stored.launch.clone());
        let why = match scope {
            _ if !ours => Some(Why::File),
            Scope::Project(_) if present && stored.identity != identity => Some(Why::Folder),
            Scope::Project(_)
                if present
                    && identity.is_none()
                    && stored.launch.as_deref() != Some(self.launch) =>
            {
                Some(Why::Launch)
            }
            _ => None,
        };
        let mut op = None;
        if let Some(why) = why {
            op = Some("suspended");
            for note in &mut book.notes {
                // The text may be another one: what was read of it before is worth nothing.
                note.version += 1;
                if note.state != State::Proposed {
                    note.state = State::Suspended(why);
                }
            }
        }
        let before = book.notes.len();
        let now = self.now;
        book.notes
            .retain(|note| note.state != State::Proposed || now - note.created <= WAITS_MS);
        if book.notes.len() != before {
            op = op.or(Some("expired"));
        }
        if let Some(op) = op {
            self.write(&mut book, op)?;
        }
        Ok(book)
    }

    /// Whether the file `digest` is one Orcharness wrote, the intent of a killed writer
    /// decided on the way.
    fn settle(&self, name: &str, digest: Option<&str>) -> Result<bool, MemoryError> {
        let last = self
            .journal
            .latest_about(&[INTENT, CONFIRMED], "file", name)
            .map_err(failed)?;
        let Some(last) = last else {
            return Ok(digest.is_none());
        };
        if last.kind == CONFIRMED {
            return Ok(last.payload["digest"].as_str() == digest);
        }
        let known = ["before", "after"].map(|side| last.payload[side].as_str());
        if !known.contains(&digest) {
            return Ok(false);
        }
        self.confirm(name, digest)?;
        Ok(true)
    }

    fn confirm(&self, name: &str, digest: Option<&str>) -> Result<(), MemoryError> {
        let said = json!({ "file": name, "digest": digest });
        self.journal
            .append("", None, CONFIRMED, said)
            .map(drop)
            .map_err(failed)
    }

    /// Writes `book` whole, or removes its file once it holds nothing. `op`: what for.
    pub fn write(&self, book: &mut Book, op: &str) -> Result<(), MemoryError> {
        let name = book.scope.file();
        let path = self.root.join(&name);
        let folder = path.parent().unwrap_or(&self.root);
        if book.present {
            let identity = book.scope.project().and_then(identity);
            let launch = identity.is_none().then(|| self.launch.to_owned());
            book.held = (identity, launch);
        }
        let staged = match book.notes.is_empty() {
            true => None,
            false => {
                let stored = Stored {
                    format: FORMAT,
                    revision: book.revision + 1,
                    project: book.scope.project().map(Path::to_path_buf),
                    identity: book.held.0.clone(),
                    launch: book.held.1.clone(),
                    nonce: random(16)?,
                    notes: std::mem::take(&mut book.notes),
                };
                let bytes = serde_json::to_vec_pretty(&stored).map_err(failed);
                book.notes = stored.notes;
                let bytes = bytes?;
                let mut file = tempfile::Builder::new()
                    .prefix(PART)
                    .tempfile_in(folder)
                    .map_err(failed)?;
                file.write_all(&bytes).map_err(failed)?;
                file.as_file().sync_all().map_err(failed)?;
                Some((file, sha256(&bytes)))
            }
        };
        step("staged");
        let after = staged.as_ref().map(|(_, digest)| digest.clone());
        let notes: Vec<_> = book
            .notes
            .iter()
            .map(|note| json!({ "id": note.id, "version": note.version }))
            .collect();
        let intent = json!({
            "file": name, "before": book.digest, "after": after, "op": op, "notes": notes,
        });
        self.journal
            .append("", None, INTENT, intent)
            .map_err(failed)?;
        step("intent");
        match staged {
            Some((file, _)) => {
                file.persist(&path).map_err(|error| failed(error.error))?;
            }
            None => match std::fs::remove_file(&path) {
                Err(error) if error.kind() != ErrorKind::NotFound => return Err(failed(error)),
                _ => {}
            },
        }
        step("moved");
        #[cfg(unix)]
        File::open(folder)
            .and_then(|dir| dir.sync_all())
            .map_err(failed)?;
        book.digest = after;
        book.revision += 1;
        // The intent already vouches for the file: the next reader confirms it if this fails.
        let _ = self.confirm(&name, book.digest.as_deref());
        step("confirmed");
        Ok(())
    }
}

fn parse(bytes: &[u8]) -> Option<Stored> {
    let stored: Stored = serde_json::from_slice(bytes).ok()?;
    let ids: std::collections::BTreeSet<_> = stored.notes.iter().map(|note| &note.id).collect();
    (stored.format == FORMAT
        && stored.notes.len() <= NOTES_MAX
        && ids.len() == stored.notes.len()
        && stored.notes.iter().all(Note::sound))
    .then_some(stored)
}

/// A text as the window shows it: one that hides something, which only a file changed from
/// outside can hold, is escaped, and refused if it is approved as it is.
pub(super) fn shown(text: &str) -> String {
    match check::plain(text) {
        true => text.to_owned(),
        false => orcharness_kernel_mcp::redact::printable(text),
    }
}

/// Where a test kills the process: at the nth time it passes the step it names.
#[cfg(test)]
fn step(name: &str) {
    use std::sync::atomic::{AtomicUsize, Ordering};
    static PASSED: AtomicUsize = AtomicUsize::new(0);
    let Ok(asked) = std::env::var(super::tests::DIE_AT) else {
        return;
    };
    let (at, nth) = asked.split_once('#').unwrap_or((&asked, "1"));
    if at == name && (PASSED.fetch_add(1, Ordering::SeqCst) + 1).to_string() == nth {
        std::process::abort();
    }
}

#[cfg(not(test))]
fn step(_: &str) {}
