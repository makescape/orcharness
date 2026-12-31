//! Notes kept from one session to the next (`docs/agents/memory.md`, flag `memory.notes`): facts
//! the user wrote or approved, for a project or for all of them, given as data to every engine.
//! No model writes one: an agent proposes, and nothing is given before the user agrees to its
//! exact text.
//!
//! - [`store`]: the files, their lock, their order of writing, and what suspends them
//! - [`check`]: what a note may say
//! - [`block`]: what a model reads, and what a conversation already holds
//! - [`propose`]: a note an agent proposes
//! - [`project`]: the project of a folder, one answer for both harnesses
//! - [`turn`]: the notes of a session's next message
mod block;
mod check;
mod project;
pub(super) mod propose;
mod store;
#[cfg(test)]
mod tests;
mod turn;

pub(super) use block::hide;
pub use block::Received;
pub use propose::{Proposal, Proposed};
pub(super) use store::DIR;
pub use store::{Origin, Why};
pub(super) use turn::TaskMemory;
pub use turn::{Served, SessionNotes};

use super::{Harness, HarnessError};
use crate::flags::Flag;
use crate::secret_values::SecretValues;
use orcharness_kernel_store::journal::Journal;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::Arc;
use std::time::Duration;
use store::{Book, Note, Open, Scope, State};

/// What a conversation of the Kernel was given (task, turn).
const GIVEN: &str = "memory.given";
/// The notes a session of another harness asked for, which it may have given.
const SERVED: &str = "memory.served";
const PROPOSED: &str = "memory.proposed";
/// The notes that left the memory, forgotten, refused or replaced: none comes back by itself.
const FORGOTTEN: &str = "memory.forgotten";
/// How long a user's action waits for the memory.
const WAIT: Duration = Duration::from_secs(5);
/// Moves the memory's clock forward by days, for a test that ages a note; never back.
const DAYS_AHEAD: &str = "ORCHARNESS_MEMORY_DAYS_AHEAD";
const IDS_MAX: usize = 200;
const NEEDS_FOLDER: MemoryError = MemoryError::Invalid("a note of a project needs its folder");

/// Why a note was not kept, given or read. Never says its text.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum MemoryError {
    /// The flag is off: what was kept can still be read and forgotten.
    #[error("memory_off: notes between sessions are turned off (memory.notes)")]
    Off,
    /// A known token format, or a value of a secret file.
    #[error("memory_secret: this note seems to hold a secret. It was not kept.")]
    Secret,
    /// The secret files could not all be read.
    #[error("memory_secret: a secret file of the project cannot be read, so this note cannot be checked. It was not kept.")]
    Unchecked,
    /// Empty, on several lines, or with characters that hide.
    #[error("memory_text: {0}")]
    Text(&'static str),
    /// Too long for one note.
    #[error("memory_full: this note takes {0} bytes, 1024 at most. Shorten it.")]
    Long(usize),
    /// Too long beside the notes already given.
    #[error("memory_full: {used} of {limit} bytes are taken and this note takes {needed}. Forget or shorten a note.")]
    Full {
        /// Bytes of the notes already given.
        used: usize,
        /// Bytes given at once.
        limit: usize,
        /// Bytes of this note.
        needed: usize,
    },
    /// Kept in several projects, it would be given twice under one identifier.
    #[error("memory_copy: another project keeps this note too. Forget it, then write it again for all your projects.")]
    Copied,
    /// As many notes, or as large a file, as can be read again.
    #[error("memory_full: {0}.")]
    Crowded(&'static str),
    /// The note is not the one that was read, or is gone.
    #[error("memory_version: this note changed since it was read. Read the notes again.")]
    Version,
    /// The note is suspended since it was read.
    #[error("memory_suspended: this note is suspended since it was read. Read the notes again before approving it.")]
    Suspended,
    /// Another holder kept the memory too long.
    #[error("memory_busy: the memory is being written by another program. Try again.")]
    Busy,
    /// A file of `memory/` that is not one of this version: never written over. Named from the
    /// data directory; the listing gives its whole path.
    #[error("memory_unreadable: {} cannot be read. Repair it or delete it.", .0.display())]
    Unreadable(PathBuf),
    /// A request that names nothing.
    #[error("memory_invalid: {0}")]
    Invalid(&'static str),
    /// An agent may not propose this now.
    #[error("memory_refused: {0}")]
    Refused(&'static str),
    /// The disk or the journal failed.
    #[error("memory_failed: {0}")]
    Failed(String),
}

/// What the harness keeps in memory for the notes.
pub(super) struct Runtime {
    /// This opening of the harness, for a disk that cannot tell its folders apart.
    launch: String,
    ahead_ms: AtomicI64,
}

impl MemoryError {
    /// The word a client reads, before the explanation.
    pub fn code(&self) -> String {
        let text = self.to_string();
        text.split_once(':')
            .map_or(text.clone(), |(code, _)| code.to_owned())
    }
}

impl Runtime {
    pub fn open() -> Self {
        let days = std::env::var(DAYS_AHEAD)
            .ok()
            .and_then(|days| days.parse::<u16>().ok())
            .unwrap_or(0);
        let started = format!("{}-{}", std::process::id(), now_ms());
        Self {
            launch: store::random(8).unwrap_or(started),
            ahead_ms: AtomicI64::new(i64::from(days) * 86_400_000),
        }
    }
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as i64)
}

/// Where a note stands, as the user reads it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NoteState {
    /// An agent proposed it: no model has it.
    Proposed,
    /// Given to the sessions of its scope.
    Active,
    /// Not confirmed for 90 days: no longer given.
    Stale,
    /// Approved once, no longer given until it is read again.
    Suspended(Why),
}

/// A note as the user reads it.
#[derive(Clone, PartialEq, Eq)]
pub struct NoteView {
    /// Drawn at random.
    pub id: String,
    /// Changes with the text and with the place: an approval holds for one version.
    pub version: u64,
    /// Word for word, unless a changed file put hidden characters in it, then escaped.
    pub text: String,
    /// Where it stands.
    pub state: NoteState,
    /// Who wrote it.
    pub origin: Origin,
    /// Unix milliseconds.
    pub created_ms: i64,
    /// Its last approval; none for a proposal.
    pub confirmed_ms: Option<i64>,
    /// When it stops being given, or when a proposal is erased.
    pub until_ms: i64,
    /// The note it corrects, with the text it would replace.
    pub replaces: Option<(String, Option<String>)>,
}

impl std::fmt::Debug for NoteView {
    /// Never the text.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NoteView")
            .field("id", &self.id)
            .field("version", &self.version)
            .field("state", &self.state)
            .finish_non_exhaustive()
    }
}

/// The notes of the user, or of one project.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScopeView {
    /// None: the user's, for every project.
    pub project: Option<PathBuf>,
    /// Its folder is there.
    pub present: bool,
    /// Bytes of the notes given.
    pub used: usize,
    /// Bytes given at most.
    pub limit: usize,
    /// Oldest first.
    pub notes: Vec<NoteView>,
}

/// The memory as the user reads it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MemoryView {
    /// Notes are given (flag `memory.notes`).
    pub enabled: bool,
    /// The project of the folder asked about.
    pub project: Option<PathBuf>,
    /// The user's first, then the projects by path.
    pub scopes: Vec<ScopeView>,
    /// Files that cannot be read: their notes are not given.
    pub unreadable: Vec<String>,
}

/// A session that may have received a note.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct Recipient {
    /// `kernel` or `bash`.
    pub harness: String,
    /// Its identifier in that harness.
    pub task_id: String,
}

/// What forgetting did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Forgotten {
    /// Notes whose text left the memory now.
    pub forgotten: usize,
    /// Sessions that may keep them.
    pub sessions: Vec<Recipient>,
    /// Files that cannot be read, where a note asked for may still be.
    pub unreadable: usize,
}

/// What the user decides about a note.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    /// They agree to its text, as it was read or as they send it.
    Approve,
    /// They do not want it.
    Refuse,
}

/// The user's decision, about the version they read.
#[derive(Clone, Copy)]
pub struct Decision<'a> {
    /// The note.
    pub id: &'a str,
    /// The version they read.
    pub version: u64,
    /// What they decide.
    pub verdict: Verdict,
    /// Their own wording.
    pub text: Option<&'a str>,
    /// For every project (`Some(true)`), for one (`Some(false)`), or where it is.
    pub user: Option<bool>,
    /// The project's folder: which one of two copies, or where a user's note goes.
    pub folder: Option<&'a Path>,
}

impl Harness {
    /// Whether notes are given and kept.
    pub fn memory_enabled(&self) -> bool {
        self.config.flags.on(Flag::MemoryNotes)
    }

    fn memory_on(&self) -> Result<(), MemoryError> {
        match self.memory_enabled() {
            true => Ok(()),
            false => Err(MemoryError::Off),
        }
    }

    fn memory_open(&self, wait: Duration, create: bool) -> Result<Option<Open<'_>>, MemoryError> {
        let now = now_ms() + self.memory.ahead_ms.load(Ordering::Relaxed);
        let launch = self.memory.launch.as_str();
        let (data, journal): (_, &Journal) = (&self.config.data_dir, &self.journal);
        Open::lock(data, journal, (now, launch), wait, create)
    }

    /// The memory held for a change, made when it is the first.
    fn memory_held(&self) -> Result<Open<'_>, MemoryError> {
        let open = self.memory_open(WAIT, true)?;
        open.ok_or_else(|| MemoryError::Failed("the memory could not be made".into()))
    }

    /// What the values of a note are compared with: the secret files of `projects`, and those
    /// of every session open now.
    fn memory_secrets<'a>(
        &self,
        projects: impl IntoIterator<Item = &'a Path>,
    ) -> Result<Vec<Arc<SecretValues>>, MemoryError> {
        let mut known = self.open_secret_values();
        for project in projects.into_iter().filter(|project| project.is_dir()) {
            known.push(check::known(project)?);
        }
        Ok(known)
    }

    /// Every note kept, or those of the user and of the project of `folder`. Works with the
    /// flag off.
    pub fn memory(&self, folder: Option<&Path>) -> Result<MemoryView, HarnessError> {
        let project = folder
            .map(|folder| self.memory_project(folder))
            .transpose()?
            .flatten();
        let mut view = MemoryView {
            enabled: self.memory_enabled(),
            project: project.clone(),
            scopes: Vec::new(),
            unreadable: Vec::new(),
        };
        let Some(open) = self.memory_open(WAIT, false)? else {
            view.scopes.push(empty(Scope::User));
            view.scopes.extend(project.map(Scope::Project).map(empty));
            return Ok(view);
        };
        let kept = open.books()?;
        for file in kept.unreadable {
            let file = self.config.data_dir.join(file);
            view.unreadable.push(file.display().to_string());
        }
        for book in &kept.books {
            let asked = folder.is_none()
                || book.scope == Scope::User
                || book.scope.project() == project.as_deref();
            if asked {
                view.scopes.push(scope_view(book, &kept.books, open.now));
            }
        }
        if let Some(project) = project {
            let known = view
                .scopes
                .iter()
                .any(|s| s.project.as_ref() == Some(&project));
            if !known {
                view.scopes.push(empty(Scope::Project(project)));
            }
        }
        Ok(view)
    }

    /// Keeps a note the user wrote, for every project (`user`) or for that of `folder`, given
    /// from the next message on. The same `key` answers the same note, whatever became of it.
    pub fn memory_add(
        &self,
        key: &str,
        user: bool,
        folder: Option<&Path>,
        text: &str,
    ) -> Result<NoteView, HarnessError> {
        self.memory_on()?;
        let (id, key) = named_by(key)?;
        let place = folder.map(|folder| self.memory_scope(folder)).transpose()?;
        let text = {
            let project = place.iter().filter_map(Scope::project);
            check::note(text, &self.memory_secrets(project)?)?
        };
        let scope = match (user, place) {
            (true, _) => Scope::User,
            (false, Some(place)) => place,
            (false, None) => return Err(NEEDS_FOLDER.into()),
        };
        let open = self.memory_held()?;
        for book in open.books()?.books {
            if let Some(note) = book.notes.iter().find(|note| note.key == key) {
                return Ok(note_view(note, None, book.now(open.now)));
            }
            if book.find(&id).is_some() {
                return Err(MemoryError::Invalid("send this note with another key").into());
            }
        }
        // Sent again after it was forgotten, refused or replaced: it does not come back by itself.
        if self.memory_was_forgotten(&id)? {
            return Err(MemoryError::Version.into());
        }
        let mut book = open.read(&scope)?;
        room(&book, open.now, None, &id, &text)?;
        let note = Note {
            id: id.clone(),
            version: 1,
            text,
            state: State::Active,
            origin: Origin {
                sources_known: true,
                ..Origin::default()
            },
            created: open.now,
            updated: open.now,
            confirmed: Some(book.now(open.now)),
            key,
            replaces: None,
            replaced: None,
            moved: false,
        };
        book.notes.push(note);
        open.write(&mut [&mut book], "added", Vec::new())?;
        view_of(&book, &id, open.now)
    }

    /// The project a request names by any folder of it.
    fn memory_scope(&self, folder: &Path) -> Result<Scope, MemoryError> {
        self.memory_project(folder)?
            .map(Scope::Project)
            .ok_or(MemoryError::Invalid("this folder is no project"))
    }

    fn memory_was_forgotten(&self, id: &str) -> Result<bool, HarnessError> {
        let events = self.journal.task_kinds(&[""], &[FORGOTTEN])?;
        Ok(events.iter().any(|event| names(&event.payload["ids"], id)))
    }

    /// The user's decision on a note; `None` once it is refused. Sent again, it answers what
    /// the note became. Approving checks the text again and never cuts it.
    pub fn memory_decide(&self, call: Decision<'_>) -> Result<Option<NoteView>, HarnessError> {
        if call.verdict == Verdict::Approve {
            self.memory_on()?;
        }
        let asked = call
            .folder
            .map(|folder| self.memory_scope(folder))
            .transpose()?;
        // The secret files are read before the memory is held: a project can be large.
        let known = match call.verdict {
            Verdict::Approve => {
                let origin = self.memory_project_of_note(call.id)?;
                let projects = asked.iter().filter_map(Scope::project);
                self.memory_secrets(projects.chain(origin.as_deref()))?
            }
            Verdict::Refuse => Vec::new(),
        };
        let open = self.memory_held()?;
        let mut books = open.books()?.books;
        let Some(at) = pick(&books, &call, asked.as_ref()) else {
            return match call.verdict {
                Verdict::Refuse => Ok(None),
                Verdict::Approve => Err(MemoryError::Version.into()),
            };
        };
        let found = books[at].find(call.id).expect("picked by its id").clone();
        // Said again, it left the note as it is: that text, in the place it asked for.
        let same_text = match call.text {
            Some(text) => text.trim() == found.text,
            None => found.moved,
        };
        let same_place = match (call.user, &books[at].scope) {
            (None, _) => !found.moved,
            (Some(true), scope) => *scope == Scope::User,
            (Some(false), Scope::User) => false,
            (Some(false), scope) => asked.as_ref().is_none_or(|asked| asked == scope),
        };
        let replayed = call.verdict == Verdict::Approve
            && found.state == State::Active
            && found.version == call.version.saturating_add(1)
            && same_text
            && same_place;
        if found.version != call.version && !replayed {
            return Err(match found.state {
                State::Suspended(_) => MemoryError::Suspended,
                _ => MemoryError::Version,
            }
            .into());
        }
        if call.verdict == Verdict::Refuse {
            if found.state == State::Active {
                return Err(MemoryError::Version.into());
            }
            books[at].notes.retain(|note| note.id != call.id);
            open.write(&mut [&mut books[at]], "refused", Vec::new())?;
            return Ok(None);
        }
        let from = books[at].scope.clone();
        let target = match (call.user, &from) {
            (Some(true), _) => Scope::User,
            (Some(false), Scope::User) => asked.ok_or(NEEDS_FOLDER)?,
            (_, scope) => scope.clone(),
        };
        let text = check::note(call.text.unwrap_or(&found.text), &known)?;
        // What it corrects, where the user was shown it: a copy elsewhere is another note. In a
        // file of the user that cannot be read, it would come back beside its correction.
        let erased = match &found.replaces {
            Some(old) => {
                let shown = store::corrected(&books, &from, old);
                if shown.is_none() && !books.iter().any(|book| book.scope == Scope::User) {
                    open.read(&Scope::User)?;
                }
                shown.map(|(scope, old)| (scope.clone(), old.id.clone()))
            }
            None => None,
        };
        let mut home = match books.iter().position(|book| book.scope == target) {
            Some(to) => books.remove(to),
            None => open.read(&target)?,
        };
        let now = home.now(open.now);
        let mut note = found.clone();
        // Another text or another place is another version: an open session is told of it, and an
        // earlier decision no longer names it.
        if text != note.text || target != from {
            let there = home.find(&note.id).map_or(0, |held| held.version);
            note.moved = text == note.text;
            (note.text, note.updated) = (text, now);
            note.version = note.version.max(there) + 1;
        }
        (note.replaces, note.replaced) = (None, None);
        (note.state, note.confirmed) = (State::Active, Some(now));
        let corrects = |scope: &Scope, held: &Note| {
            let erased = erased.as_ref();
            erased.is_some_and(|(place, old)| place == scope && *old == held.id)
        };
        let freed = home.notes.iter().find(|held| corrects(&target, held));
        let freed = freed.map_or(note.id.clone(), |old| old.id.clone());
        room(&home, open.now, Some(&freed), &note.id, &note.text)?;
        let place = home.notes.iter().position(|held| held.id == note.id);
        home.notes
            .retain(|held| held.id != note.id && !corrects(&target, held));
        let place = place.unwrap_or(usize::MAX).min(home.notes.len());
        home.notes.insert(place, note.clone());
        // Where it goes, then where it was: one write.
        let widened = target == Scope::User && from != Scope::User;
        let mut changed = vec![&mut home];
        for book in &mut books {
            let (scope, present) = (&book.scope, book.present);
            // The copy it was brought from, once it holds here; the place it left, even by a
            // move that an earlier version left half done.
            let leaves = |held: &Note| {
                held.id == note.id
                    && (!present
                        || *scope == from
                        || held.state == State::Suspended(Why::Folder)
                        || (call.user == Some(false)
                            && *scope == Scope::User
                            && held.version == call.version))
            };
            let before = book.notes.len();
            book.notes
                .retain(|held| !leaves(held) && !corrects(scope, held));
            if widened && book.find(&note.id).is_some() {
                return Err(MemoryError::Copied.into());
            }
            if book.notes.len() != before {
                changed.push(book);
            }
        }
        open.write(&mut changed, "approved", Vec::new())?;
        view_of(&home, call.id, open.now).map(Some)
    }

    /// The project whose secrets a note is compared with: that of its file, or of the session
    /// that proposed it.
    fn memory_project_of_note(&self, id: &str) -> Result<Option<PathBuf>, HarnessError> {
        let Some(open) = self.memory_open(WAIT, false)? else {
            return Ok(None);
        };
        let mut books = open.books()?.books.into_iter();
        Ok(books.find_map(|book| {
            book.find(id)?;
            book.scope.project().map(Path::to_path_buf)
        }))
    }

    /// Erases the text of these notes wherever they are, and names the sessions that may keep
    /// them. Works with the flag off, and again on notes already forgotten.
    pub fn memory_forget(&self, ids: &[String]) -> Result<Forgotten, HarnessError> {
        if ids.is_empty() || ids.len() > IDS_MAX {
            return Err(MemoryError::Invalid("name 1 to 200 notes").into());
        }
        let mut gone = std::collections::BTreeSet::new();
        let mut unreadable = 0;
        if let Some(open) = self.memory_open(WAIT, false)? {
            let mut kept = open.books()?;
            unreadable = kept.unreadable.len();
            let mut changed = Vec::new();
            for book in &mut kept.books {
                let before = book.notes.len();
                book.notes.retain(|note| {
                    let forgotten = ids.contains(&note.id);
                    if forgotten {
                        gone.insert(note.id.clone());
                    }
                    !forgotten
                });
                if book.notes.len() != before {
                    changed.push(book);
                }
            }
            if !changed.is_empty() {
                open.write(&mut changed, "forgotten", Vec::new())?;
            }
        }
        Ok(Forgotten {
            forgotten: gone.len(),
            sessions: self.memory_recipients(ids)?,
            unreadable,
        })
    }

    /// The sessions one of these notes was given to, asked by, or proposed in.
    fn memory_recipients(&self, ids: &[String]) -> Result<Vec<Recipient>, HarnessError> {
        let mut found = std::collections::BTreeSet::new();
        for event in self.journal.every_of(&[GIVEN, SERVED, PROPOSED])? {
            let said = &event.payload;
            let named = ids
                .iter()
                .any(|id| names(&said["notes"], id) || said["id"] == id.as_str());
            if !named {
                continue;
            }
            // A session of another harness is journaled outside any task, by its name.
            let (harness, task) = match said["session"].as_str() {
                Some(session) if event.task_id.is_empty() => {
                    (said["harness"].as_str().unwrap_or("bash"), session)
                }
                _ => ("kernel", event.task_id.as_str()),
            };
            found.insert(Recipient {
                harness: harness.to_owned(),
                task_id: task.to_owned(),
            });
        }
        Ok(found.into_iter().collect())
    }

    /// Brings the approved notes of `from`, a project no longer at its path, to the project of
    /// `folder`: copied there suspended, each given once the user approves it. Again, it copies
    /// only what is missing.
    pub fn memory_resume(&self, from: &Path, folder: &Path) -> Result<ScopeView, HarnessError> {
        self.memory_on()?;
        let target = self.memory_scope(folder)?;
        let from = Scope::Project(from.to_path_buf());
        if from == target {
            return Err(MemoryError::Invalid("the project is already there").into());
        }
        let open = self.memory_held()?;
        let source = open.read(&from)?;
        let mut book = open.read(&target)?;
        let away = |note: &&Note| {
            note.state != State::Proposed
                && (!source.present || note.state == State::Suspended(Why::Folder))
        };
        let versions = open.versions()?;
        let moved: Vec<Note> = source
            .notes
            .iter()
            .filter(away)
            .filter(|note| book.find(&note.id).is_none())
            .map(|note| Note {
                version: versions.after(note),
                state: State::Suspended(Why::Moved),
                moved: false,
                ..note.clone()
            })
            .collect();
        if !moved.is_empty() {
            book.notes.extend(moved);
            open.write(&mut [&mut book], "resumed", Vec::new())?;
        } else if !source.notes.iter().any(|note| away(&note)) {
            return Err(MemoryError::Invalid("no note waits at that path").into());
        }
        // Beside the others: a correction that waits there can be of a user's note.
        let books = open.books()?.books;
        let there = books.iter().find(|there| there.scope == target);
        Ok(scope_view(there.unwrap_or(&book), &books, open.now))
    }

    /// Moves the memory's clock, for a test.
    #[doc(hidden)]
    pub fn age_memory(&self, days: u16) {
        let ahead = i64::from(days) * 86_400_000;
        self.memory.ahead_ms.fetch_add(ahead, Ordering::Relaxed);
    }
}

/// The identifier and the digest a client's key gives its note.
fn named_by(key: &str) -> Result<(String, String), MemoryError> {
    if key.len() < 8 || key.len() > 200 {
        return Err(MemoryError::Invalid(
            "the key of a note takes 8 to 200 bytes",
        ));
    }
    let digest = super::trust::sha256(format!("orcharness-memory\0{key}").as_bytes());
    Ok((format!("m{}", &digest[..8]), digest[..32].to_owned()))
}

/// Whether `list`, identifiers or notes, names `id`.
fn names(list: &serde_json::Value, id: &str) -> bool {
    let mut items = list.as_array().into_iter().flatten();
    items.any(|item| item == id || item["id"] == id)
}

/// Which of the books that hold the note a decision is about: the project named, else the
/// version read, else one whose folder is there.
fn pick(books: &[Book], call: &Decision<'_>, asked: Option<&Scope>) -> Option<usize> {
    (0..books.len())
        .filter(|at| books[*at].find(call.id).is_some())
        .max_by_key(|at| {
            let book = &books[*at];
            let same = book
                .find(call.id)
                .is_some_and(|n| n.version == call.version);
            (Some(&book.scope) == asked, same, book.present)
        })
}

/// Refuses a note that does not fit beside those given, `but` apart. A memory already past its
/// limit, kept when only the texts were counted, is still given whole: it takes no other note,
/// and one it gives already may be approved again or shortened.
fn room(
    book: &Book,
    clock: i64,
    but: Option<&str>,
    id: &str,
    text: &str,
) -> Result<(), MemoryError> {
    let (used, limit) = (book.used(clock, but), book.scope.limit());
    let needed = block::cost(id, text);
    let held = book
        .find(id)
        .is_some_and(|note| note.given(book.now(clock)));
    let most = match held {
        true => limit.max(book.used(clock, None)),
        false => limit,
    };
    match used + needed > most {
        true => Err(MemoryError::Full {
            used,
            limit,
            needed,
        }),
        false => Ok(()),
    }
}

fn empty(scope: Scope) -> ScopeView {
    ScopeView {
        present: true,
        used: 0,
        limit: scope.limit(),
        notes: Vec::new(),
        project: scope.project().map(Path::to_path_buf),
    }
}

fn scope_view(book: &Book, books: &[Book], clock: i64) -> ScopeView {
    let now = book.now(clock);
    let view = |note: &Note| {
        let old = note.replaces.as_deref();
        let old = old.and_then(|old| store::corrected(books, &book.scope, old));
        note_view(note, old.map(|(_, old)| old), now)
    };
    ScopeView {
        project: book.scope.project().map(Path::to_path_buf),
        present: book.present,
        used: book.used(clock, None),
        limit: book.scope.limit(),
        notes: book.notes.iter().map(view).collect(),
    }
}

fn view_of(book: &Book, id: &str, clock: i64) -> Result<NoteView, HarnessError> {
    let note = book.find(id).ok_or(MemoryError::Version)?;
    Ok(note_view(note, None, book.now(clock)))
}

/// `old`: the note it corrects, if it is still there.
fn note_view(note: &Note, old: Option<&Note>, now: i64) -> NoteView {
    let old = old.map(|old| store::shown(&old.text));
    NoteView {
        id: note.id.clone(),
        version: note.version,
        text: store::shown(&note.text),
        state: match note.state {
            State::Proposed => NoteState::Proposed,
            State::Suspended(why) => NoteState::Suspended(why),
            State::Active if note.stale(now) => NoteState::Stale,
            State::Active => NoteState::Active,
        },
        origin: note.origin.clone(),
        created_ms: note.created,
        confirmed_ms: note.confirmed,
        until_ms: match note.state {
            State::Proposed => note.created + store::WAITS_MS,
            _ => note.confirmed.unwrap_or(note.updated) + store::KEPT_MS,
        },
        replaces: note.replaces.clone().map(|id| (id, old)),
    }
}
