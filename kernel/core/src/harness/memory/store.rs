//! The notes on disk: `memory/user.json`, and one file per project in `memory/projects/`,
//! named after its path as a trust decision is. Private, written whole or not at all.
//!
//! A write makes its files ready beside those they replace, then says in the journal, in one
//! commit, what it is about to do: `memory.intent` for each file, with its digest before and
//! after, and what the change says besides, such as the notes that leave. From there on it is
//! done: the files are moved in place, then confirmed (`memory.confirmed`), and the next holder
//! of the lock finishes what a killed one had left. Any other file was changed from outside:
//! none of its notes is given until the user reads them again.
use super::{block, check, MemoryError, FORGOTTEN};
use crate::harness::fs::read_beneath;
use crate::harness::trust::sha256;
use orcharness_kernel_store::journal::{Event, Journal};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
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
/// Past them, a file is not one of ours: no write goes there ([`Open::stage`]).
const FILE_LIMIT: u64 = 1024 * 1024;
const NOTES_MAX: usize = 1000;
/// Bytes of a file that no new note takes: suspending all of them needs some.
const SPARE: u64 = 64 * 1024;
/// Versions stay exact in every client's numbers.
const VERSION_MAX: u64 = 1 << 40;
/// The writes a reading makes, of what it found: they add no note.
const SUSPENDED: &str = "suspended";
const FOLLOWED: &str = "followed";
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

    /// UTF-8 bytes of the notes given at once, as the model reads them ([`block::cost`]): counted
    /// on their texts alone, many short notes would cost a session twice as much as a few long ones.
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
    /// That note as it was when this one got its version ([`Open::follow`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub replaced: Option<Replaced>,
    /// Its version changed with its place alone: the text is that of the version before.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub moved: bool,
}

/// The very note that approving a correction erases.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Replaced {
    /// It is the user's, not the project's.
    pub user: bool,
    /// 0 once it is gone.
    pub version: u64,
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
    /// The digest and the size of the file they were read from, and the notes it holds.
    digest: Option<String>,
    size: u64,
    kept: BTreeSet<String>,
}

impl Book {
    /// The time its notes are read at: `clock`, or the last approval it holds when the clock was
    /// set back since. The notes that were too old then do not come back beside those that took
    /// their room.
    pub fn now(&self, clock: i64) -> i64 {
        let active = self.notes.iter().filter(|note| note.state == State::Active);
        active
            .filter_map(|note| note.confirmed)
            .fold(clock, i64::max)
    }

    /// Bytes given at once, `but` apart.
    pub fn used(&self, clock: i64, but: Option<&str>) -> usize {
        let now = self.now(clock);
        self.notes
            .iter()
            .filter(|note| note.given(now) && Some(note.id.as_str()) != but)
            .map(|note| block::cost(&note.id, &note.text))
            .sum()
    }

    pub fn find(&self, id: &str) -> Option<&Note> {
        self.notes.iter().find(|note| note.id == id)
    }
}

/// Every scope kept ([`Open::books`]).
pub(super) struct Kept {
    /// The user's first, unless it cannot be read, then the projects by path.
    pub books: Vec<Book>,
    /// Files that are not a memory of this version: neither given nor written over.
    pub unreadable: Vec<PathBuf>,
}

/// The note `id` as a correction kept in `scope` erases it: the project's own, else the user's.
pub(super) fn corrected<'b>(
    books: &'b [Book],
    scope: &Scope,
    id: &str,
) -> Option<(&'b Scope, &'b Note)> {
    [scope, &Scope::User].into_iter().find_map(|scope| {
        let book = books.iter().find(|book| book.scope == *scope)?;
        Some((&book.scope, book.find(id)?))
    })
}

/// An event a write journals with its files, as `Journal::append_batch` takes it.
pub(super) type Said<'a> = (&'a str, Option<u32>, &'a str, Value);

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
        open.finish()?;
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

    /// Finishes the last write if its writer was killed after it said it: its files in their
    /// order, up to one that something else changed since, or that was not ready any more. The
    /// rest is told apart when it is read ([`Self::settle`]), as for a write of an earlier
    /// version, which said nothing of the files it had made ready.
    fn finish(&self) -> Result<(), MemoryError> {
        let last = self.journal.latest_of_kind(INTENT, 1).map_err(failed)?;
        let Some(last) = last.first() else {
            return Ok(());
        };
        let Some(write) = last.payload["write"].as_str() else {
            return Ok(());
        };
        let kinds = &[INTENT, CONFIRMED];
        let said = self.journal.kinds_between(last.ts_ms, i64::MAX, kinds);
        let mut said = said.map_err(failed)?;
        said.retain(|event| event.payload["write"] == write);
        if said.iter().any(|event| event.kind == CONFIRMED) {
            return Ok(());
        }
        let digest = |name: &str| Ok(self.bytes(name)?.as_deref().map(sha256));
        let mut done = Vec::new();
        for intent in &said {
            let [name, before, after, part] =
                ["file", "before", "after", "part"].map(|field| intent.payload[field].as_str());
            let name = name.unwrap_or_default();
            let now = digest(name)?;
            if now.as_deref() != after {
                let ready = part.map(digest).transpose()?.flatten();
                if now.as_deref() != before || ready.as_deref() != after {
                    break;
                }
                self.place(name, part)?;
            }
            done.push((name.to_owned(), after.map(str::to_owned)));
        }
        self.confirm(&done, Some(write))
    }

    /// Every scope kept, each correction beside the note it erases as that one is now.
    pub fn books(&self) -> Result<Kept, MemoryError> {
        let mut kept = Kept {
            books: Vec::new(),
            unreadable: Vec::new(),
        };
        self.read_into(&mut kept, &Scope::User)?;
        let mut projects = Vec::new();
        let mut foreign = Vec::new();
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
                None => foreign.push(Path::new(DIR).join(&name)),
            }
        }
        projects.sort();
        for project in projects {
            self.read_into(&mut kept, &Scope::Project(project))?;
        }
        kept.unreadable.extend(foreign);
        self.follow(&mut kept)?;
        Ok(kept)
    }

    fn read_into(&self, kept: &mut Kept, scope: &Scope) -> Result<(), MemoryError> {
        match self.read(scope) {
            Ok(book) => kept.books.push(book),
            Err(MemoryError::Unreadable(file)) => kept.unreadable.push(file),
            Err(error) => return Err(error),
        }
        Ok(())
    }

    /// Gives another version to each correction whose note changed, moved or went since it got
    /// its own: approving it would no longer erase what the user read. Written at once, as in
    /// [`Self::read`].
    fn follow(&self, kept: &mut Kept) -> Result<(), MemoryError> {
        let books = &mut kept.books;
        let user_read = books.iter().any(|book| book.scope == Scope::User);
        for at in (0..books.len()).rev() {
            let mut changed = Vec::new();
            for (place, note) in books[at].notes.iter().enumerate() {
                let Some(old) = &note.replaces else {
                    continue;
                };
                let now = match corrected(books, &books[at].scope, old) {
                    Some((scope, old)) => Replaced {
                        user: *scope == Scope::User,
                        version: old.version,
                    },
                    None if user_read => Replaced {
                        user: false,
                        version: 0,
                    },
                    // It may be in the file that cannot be read.
                    None => continue,
                };
                if note.replaced != Some(now) {
                    changed.push((place, now));
                }
            }
            if changed.is_empty() {
                continue;
            }
            for (place, now) in changed {
                let note = &mut books[at].notes[place];
                (note.version, note.replaced) = (note.version + 1, Some(now));
                note.moved = false;
            }
            match self.write(&mut [&mut books[at]], FOLLOWED, Vec::new()) {
                // As in `read`: such a file is not one of ours.
                Err(MemoryError::Crowded(_)) => {
                    let file = Path::new(DIR).join(books.remove(at).scope.file());
                    kept.unreadable.push(file);
                }
                done => drop(done?),
            }
        }
        Ok(())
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
            size: 0,
            kept: BTreeSet::new(),
        };
        let bytes = self.bytes(&name)?;
        book.digest = bytes.as_deref().map(sha256);
        let ours = self.settle(&name, book.digest.as_deref())?;
        let Some(bytes) = bytes else {
            return Ok(book);
        };
        let unreadable = || MemoryError::Unreadable(Path::new(DIR).join(&name));
        let stored = parse(&bytes)
            .filter(|stored| stored.project.as_deref() == scope.project())
            .ok_or_else(unreadable)?;
        (book.revision, book.notes) = (stored.revision, stored.notes);
        book.size = bytes.len() as u64;
        book.kept = book.notes.iter().map(|note| note.id.clone()).collect();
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
            op = Some(SUSPENDED);
            let versions = self.versions()?;
            for note in &mut book.notes {
                // The text may be another one: what was read of it before is worth nothing.
                note.version = versions.after(note);
                note.moved = false;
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
            match self.write(&mut [&mut book], op, Vec::new()) {
                // Only a file changed from outside leaves no room to say so.
                Err(MemoryError::Crowded(_)) => return Err(unreadable()),
                done => drop(done?),
            }
        }
        Ok(book)
    }

    /// The last version journaled for each note, in whatever file.
    pub fn versions(&self) -> Result<Versions, MemoryError> {
        let mut versions = BTreeMap::new();
        for intent in self.journal.task_kinds(&[""], &[INTENT]).map_err(failed)? {
            for note in intent.payload["notes"].as_array().into_iter().flatten() {
                if let (Some(id), Some(version)) = (note["id"].as_str(), note["version"].as_u64()) {
                    let last = versions.entry(id.to_owned()).or_insert(0);
                    *last = version.max(*last);
                }
            }
        }
        Ok(Versions(versions))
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
        let (before, after) = (
            last.payload["before"].as_str(),
            last.payload["after"].as_str(),
        );
        let ours = after == digest || (before == digest && self.knew(name, &last)?);
        if ours {
            let file = (name.to_owned(), digest.map(str::to_owned));
            self.confirm(&[file], last.payload["write"].as_str())?;
        }
        Ok(ours)
    }

    /// Whether the file `intent` was about to replace was itself one of ours, and not one changed
    /// from outside that it was to suspend.
    fn knew(&self, name: &str, intent: &Event) -> Result<bool, MemoryError> {
        let events = self.journal.task_kinds(&[""], &[INTENT, CONFIRMED]);
        let events = events.map_err(failed)?;
        let mut ours = vec![None];
        for event in &events {
            let said = &event.payload;
            if event.seq >= intent.seq || said["file"] != name {
                continue;
            }
            if event.kind == CONFIRMED {
                ours = vec![said["digest"].as_str()];
                continue;
            }
            ours.retain(|digest| *digest == said["before"].as_str());
            ours.push(said["after"].as_str());
        }
        Ok(ours.contains(&intent.payload["before"].as_str()))
    }

    /// Says that these files are ours, and that nothing of `write` is left to finish.
    fn confirm(
        &self,
        files: &[(String, Option<String>)],
        write: Option<&str>,
    ) -> Result<(), MemoryError> {
        let said = files.iter().map(|(name, digest)| {
            let mut said = json!({ "file": name, "digest": digest });
            if let Some(write) = write {
                said["write"] = json!(write);
            }
            ("", None, CONFIRMED, said)
        });
        match files.is_empty() {
            true => Ok(()),
            false => self.journal.append_batch(said).map(drop).map_err(failed),
        }
    }

    /// Makes ready beside its place the file `book` becomes, with its digest; none once it holds
    /// nothing. Refuses one that no reader would take, and a note that would leave no room to
    /// suspend the others.
    fn stage(&self, book: &mut Book, op: &str) -> Result<Option<Ready>, MemoryError> {
        if book.present {
            let identity = book.scope.project().and_then(identity);
            let launch = identity.is_none().then(|| self.launch.to_owned());
            book.held = (identity, launch);
        }
        if book.notes.is_empty() {
            book.size = 0;
            return Ok(None);
        }
        if book.notes.len() > NOTES_MAX {
            return Err(MemoryError::Crowded(
                "1000 notes are kept here, the most there can be. Forget one, then try again",
            ));
        }
        if !book.notes.iter().all(Note::sound) {
            return Err(MemoryError::Crowded(
                "this note changed too many times. Forget it, then write it again",
            ));
        }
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
        let size = bytes.len() as u64;
        let most = match op {
            SUSPENDED | FOLLOWED => FILE_LIMIT,
            _ => FILE_LIMIT - SPARE,
        };
        if size > most && size > book.size {
            return Err(MemoryError::Crowded(
                "the file of these notes is full. Forget one you no longer need, then try again",
            ));
        }
        book.size = size;
        let path = self.root.join(book.scope.file());
        let mut file = tempfile::Builder::new()
            .prefix(PART)
            .tempfile_in(path.parent().unwrap_or(&self.root))
            .map_err(failed)?;
        file.write_all(&bytes).map_err(failed)?;
        file.as_file().sync_all().map_err(failed)?;
        let digest = sha256(&bytes);
        Ok(Some(Ready { file, digest }))
    }

    /// Moves the file made ready as `part` to its place, or removes the one that is there.
    fn place(&self, name: &str, part: Option<&str>) -> Result<(), MemoryError> {
        let path = self.root.join(name);
        match part {
            Some(part) => std::fs::rename(self.root.join(part), &path).map_err(failed)?,
            None => match std::fs::remove_file(&path) {
                Err(error) if error.kind() != ErrorKind::NotFound => return Err(failed(error)),
                _ => {}
            },
        }
        self.sync(name)
    }

    /// Makes what happened to the names beside `name` survive a power cut.
    fn sync(&self, name: &str) -> Result<(), MemoryError> {
        #[cfg(unix)]
        File::open(self.root.join(name).parent().unwrap_or(&self.root))
            .and_then(|dir| dir.sync_all())
            .map_err(failed)?;
        #[cfg(not(unix))]
        let _ = name;
        Ok(())
    }

    /// Writes each of `books` whole, or removes its file once it holds nothing: all of them, or
    /// none. In that order: where a note goes comes before where it was. `op`: what for. `also`:
    /// what the journal says in the same commit, answered as it was journaled. The notes that
    /// leave are said there too, so that a late request does not bring one back.
    pub fn write(
        &self,
        books: &mut [&mut Book],
        op: &str,
        also: Vec<Said<'_>>,
    ) -> Result<Vec<Event>, MemoryError> {
        let write = random(8)?;
        let mut ready = Vec::new();
        for book in books.iter_mut() {
            ready.push(self.stage(book, op)?);
        }
        step("staged");
        let mut said: Vec<Said<'_>> = Vec::new();
        let mut files = Vec::new();
        for (book, ready) in books.iter().zip(&ready) {
            let name = book.scope.file();
            let part = ready.as_ref().map(|ready| ready.name(&self.root));
            let after = ready.as_ref().map(|ready| ready.digest.clone());
            let notes = book.notes.iter();
            let notes = notes.map(|note| json!({ "id": note.id, "version": note.version }));
            let intent = json!({
                "file": name, "before": book.digest, "after": after, "op": op,
                "notes": notes.collect::<Vec<_>>(), "write": write, "part": part,
            });
            said.push(("", None, INTENT, intent));
            if part.is_some() {
                self.sync(&name)?;
            }
            files.push((name, after, part));
        }
        let held = |id: &String| books.iter().any(|book| book.find(id).is_some());
        let left: BTreeSet<_> = books.iter().flat_map(|book| &book.kept).collect();
        let left: Vec<_> = left.into_iter().filter(|id| !held(id)).collect();
        if !left.is_empty() {
            said.push(("", None, FORGOTTEN, json!({ "ids": left })));
        }
        let own = said.len();
        said.extend(also);
        let mut journaled = self.journal.append_batch(said).map_err(failed)?;
        step("intent");
        // Said, so done: from here on a failure leaves what `finish` needs.
        for ready in ready.into_iter().flatten() {
            ready.file.keep().map_err(|error| failed(error.error))?;
        }
        for (name, _, part) in &files {
            self.place(name, part.as_deref())?;
            step("moved");
        }
        let files: Vec<_> = files
            .into_iter()
            .map(|(name, after, _)| (name, after))
            .collect();
        for (book, (_, after)) in books.iter_mut().zip(&files) {
            book.digest.clone_from(after);
            book.kept = book.notes.iter().map(|note| note.id.clone()).collect();
            book.revision += 1;
        }
        // The next holder of the memory confirms them if this fails.
        let _ = self.confirm(&files, Some(&write));
        step("confirmed");
        Ok(journaled.split_off(own))
    }
}

/// A file made ready, removed unless it is kept.
struct Ready {
    file: tempfile::NamedTempFile,
    digest: String,
}

impl Ready {
    /// As the journal names it, from `root`.
    fn name(&self, root: &Path) -> String {
        let name = self.file.path().strip_prefix(root);
        let name = name.unwrap_or(self.file.path());
        name.to_string_lossy().replace('\\', "/")
    }
}

/// [`Open::versions`].
pub(super) struct Versions(BTreeMap<String, u64>);

impl Versions {
    /// A version of `note` that nobody read, even if its file is an earlier one put back.
    pub fn after(&self, note: &Note) -> u64 {
        let last = self.0.get(&note.id).copied().unwrap_or(0);
        note.version.max(last) + 1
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
