//! The accepted extensions on disk: `extensions/index.json`, and the copy of each one in
//! `extensions/copies/{id}/{digest}/`, read-only.
//!
//! A write says in the journal what it is about to do (`extension.index`, `intended`, with the
//! digest of the file before and after), moves the new file in place, then confirms it. Killed
//! in between, either file is one Orcharness wrote, and the next reader confirms the one on
//! disk. Any other file was changed from outside: what the journal last confirmed is read in
//! its place, and none of it is loaded until it is installed again. The write that puts such a
//! file right names it as the one before: killed in between, it is still not one of ours, and the
//! next reader starts again.
use super::hooks::HookDecision;
use super::{ExtensionError, LIMITS};
use crate::harness::fs::{read_beneath, write_beneath};
use crate::harness::systems::Snapshot;
use crate::harness::trust::sha256;
use orcharness_kernel_store::journal::Journal;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeSet;
use std::fs::{File, OpenOptions};
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

pub(in crate::harness) const DIR: &str = "extensions";
/// What the servers of each extension keep (`PLUGIN_DATA`), by its id.
pub(in crate::harness) const DATA: &str = "extension-data";
/// The accepted copies: all a session may read of [`DIR`].
pub(in crate::harness) const COPIES: &str = "copies";
/// What was read and not accepted yet.
pub(super) const REVIEWS: &str = "review";
const INDEX: &str = "index.json";
const LOCK: &str = "index.lock";
/// A copy or a file being written, which only a killed writer leaves.
pub(super) const PART: &str = ".part-";
const FORMAT: u32 = 1;
/// Far more than [`LIST_MAX`]: a list written before that bound is still read, 32 extensions each
/// kept to 200 projects of the longest path there is taking less.
const FILE_LIMIT: u64 = 32 * 1024 * 1024;
/// What installing an extension or choosing its projects may make of the list. The rest of what is
/// written (a suspension, a removal) adds a few bytes an extension, and is never refused.
const LIST_MAX: usize = 1024 * 1024;
/// Extensions kept at once.
pub(super) const EXTENSIONS_MAX: usize = 32;
const EVENT: &str = "extension.index";
/// How long a caller waits for another holder of the index.
const WAIT: Duration = Duration::from_secs(5);

/// Where an extension is read from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum Source {
    /// A Git repository, over https or ssh.
    Git {
        /// Its address, without a user name for https, never with a password.
        url: String,
        /// The branch, tag or commit asked for; the default branch without one.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reference: Option<String>,
        /// The folder of the repository that holds the extension.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        folder: Option<String>,
    },
    /// A folder of this machine.
    Folder {
        /// Absolute and resolved.
        path: PathBuf,
    },
}

impl Source {
    /// The same place, whatever version of it is asked for.
    pub fn same_place(&self, other: &Self) -> bool {
        match (self, other) {
            (
                Self::Git { url, folder, .. },
                Self::Git {
                    url: other,
                    folder: its,
                    ..
                },
            ) => url == other && folder == its,
            _ => self == other,
        }
    }
}

/// The projects an extension is loaded in.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "projects", rename_all = "camelCase")]
pub enum Scope {
    /// Every session, one without a project included.
    All,
    /// These ones, each with all its worktrees.
    Projects(Vec<PathBuf>),
}

impl Scope {
    /// Whether a session of `project` is one of them.
    pub fn holds(&self, project: Option<&Path>) -> bool {
        match self {
            Self::All => true,
            Self::Projects(projects) => {
                project.is_some_and(|project| projects.iter().any(|one| one == project))
            }
        }
    }
}

/// Where an extension stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", tag = "state", content = "why")]
pub enum State {
    /// Loaded in its scope.
    Active,
    /// Kept, not loaded.
    Off,
    /// Not loaded until it is installed again.
    Suspended(Altered),
    /// Its removal has begun and is not over.
    Removing,
}

/// What was changed by something else than Orcharness.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Altered {
    /// A file of the accepted copy.
    Copy,
    /// The list of the accepted extensions.
    Index,
}

/// One accepted extension.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(in crate::harness) struct Entry {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub version: Option<String>,
    pub digest: String,
    pub source: Source,
    #[serde(default)]
    pub commit: Option<String>,
    pub scope: Scope,
    #[serde(flatten)]
    pub state: State,
    /// Changes with the entry, and is never one an entry had before.
    pub revision: u64,
    pub installed: i64,
    pub updated: i64,
    /// The review it was accepted from: asked again, the same acceptance answers.
    pub review: String,
    /// The final names it takes.
    pub names: Vec<String>,
    /// Its services, `(final name, address as written)`: whose sign-in a removal erases.
    #[serde(default)]
    pub services: Vec<(String, String)>,
    /// What the user decided of its hooks. A Kernel that does not know them drops them when it
    /// writes the list, and runs none.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub hooks: Vec<HookDecision>,
}

impl Entry {
    fn sound(&self) -> bool {
        let digest = self.digest.len() == 64 && self.digest.bytes().all(|b| b.is_ascii_hexdigit());
        digest && crate::harness::skills::frontmatter::check_name_format(&self.id).is_ok()
    }
}

#[derive(Default, Serialize, Deserialize)]
struct Stored {
    format: u32,
    /// The last revision given to an entry.
    revision: u64,
    /// Drawn at every write: a file put back is not the one Orcharness wrote last.
    nonce: String,
    extensions: Vec<Entry>,
}

/// The digest of the file that `event` leaves in place, once what it says is done.
fn left(event: &Value) -> &Value {
    match event["state"] == "confirmed" {
        true => &event["index"],
        false => &event["after"],
    }
}

/// The extensions as `event` tells them, the file on the disk being that of `digest`: those of a
/// write that is not in place are not kept yet.
fn kept<'e>(event: &'e Value, digest: &Value) -> &'e Value {
    match event["state"] == "confirmed" || event["after"] == *digest {
        true => &event["extensions"],
        false => &event["replaced"],
    }
}

fn failed(error: impl std::fmt::Display) -> ExtensionError {
    let error = error.to_string();
    match error.contains("No space left") || error.contains("os error 28") {
        true => ExtensionError::Failed("the disk is full".into()),
        false => ExtensionError::Failed(error),
    }
}

/// `bytes` random bytes in lowercase hexadecimal.
pub(super) fn random(bytes: usize) -> Result<String, ExtensionError> {
    let mut drawn = vec![0; bytes];
    getrandom::fill(&mut drawn).map_err(|_| failed("the system gives no random number"))?;
    Ok(drawn.iter().map(|byte| format!("{byte:02x}")).collect())
}

/// What a test does in this thread when it gets to a step.
#[cfg(test)]
pub(super) type Meanwhile = Box<dyn Fn(&str)>;

#[cfg(test)]
thread_local! {
    pub(super) static MEANWHILE: std::cell::RefCell<Option<Meanwhile>> =
        const { std::cell::RefCell::new(None) };
}

/// Where a test stops the process, between two steps of a write: `renamed`, or `renamed#2` for
/// the second time it gets there.
pub(super) fn step(name: &str) {
    #[cfg(test)]
    MEANWHILE.with(|at| {
        if let Some(meanwhile) = &*at.borrow() {
            meanwhile(name);
        }
    });
    #[cfg(test)]
    if let Ok(at) = std::env::var("ORCHARNESS_TEST_ABORT_AT") {
        static LEFT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let (step, times) = at.split_once('#').unwrap_or((&at, "1"));
        let seen = match step == name {
            true => LEFT.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1,
            false => 0,
        };
        if times == seen.to_string() {
            std::process::abort();
        }
    }
    let _ = name;
}

/// The index held alone: no other thread or program of Orcharness reads or writes it meanwhile.
pub(super) struct Index<'a> {
    pub root: PathBuf,
    pub entries: Vec<Entry>,
    /// Entries were read from the journal, the file being another one than it confirmed.
    pub altered: bool,
    journal: &'a Journal,
    revision: u64,
    digest: Option<String>,
    /// Bytes of the file.
    length: usize,
    lock: File,
}

impl<'a> Index<'a> {
    /// Waits for another holder, [`WAIT`] at most and not past `limit`. `None` when nothing was ever
    /// kept, unless `create`.
    pub fn hold(
        data_dir: &Path,
        journal: &'a Journal,
        create: bool,
        limit: Option<Instant>,
    ) -> Result<Option<Self>, ExtensionError> {
        let root = orcharness_kernel_platform::canonicalize(data_dir)
            .map_err(failed)?
            .join(DIR);
        match std::fs::symlink_metadata(&root) {
            Ok(meta) if meta.is_dir() => {}
            Ok(_) => return Err(failed("extensions/ is not a folder of its own")),
            Err(error) if error.kind() == ErrorKind::NotFound && !create => return Ok(None),
            Err(error) if error.kind() == ErrorKind::NotFound => {}
            Err(error) => return Err(failed(error)),
        }
        orcharness_kernel_platform::private_dir(&root.join(COPIES)).map_err(failed)?;
        orcharness_kernel_platform::restrict_dir(&root).map_err(failed)?;
        let mut options = OpenOptions::new();
        options.read(true).write(true).create(true).truncate(false);
        let lock = orcharness_kernel_platform::private_file(&mut options)
            .open(root.join(LOCK))
            .map_err(failed)?;
        let deadline = Instant::now() + WAIT;
        let deadline = limit.map_or(deadline, |limit| limit.min(deadline));
        loop {
            match lock.try_lock() {
                Ok(()) => break,
                Err(std::fs::TryLockError::WouldBlock) if Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(10));
                }
                Err(std::fs::TryLockError::WouldBlock) => return Err(ExtensionError::Busy),
                Err(std::fs::TryLockError::Error(error)) => return Err(failed(error)),
            }
        }
        let mut index = Self {
            root,
            entries: Vec::new(),
            altered: false,
            journal,
            revision: 0,
            digest: None,
            length: 0,
            lock,
        };
        index.read()?;
        Ok(Some(index))
    }

    /// The list still held alone, once all is read of it: until the file returned is closed.
    pub fn into_lock(self) -> File {
        self.lock
    }

    fn read(&mut self) -> Result<(), ExtensionError> {
        let bytes = match read_beneath(&self.root, INDEX, FILE_LIMIT) {
            Ok((bytes, false)) => Some(bytes),
            // Too long, a link, a folder: whatever it is, not the file Orcharness wrote.
            Ok((_, true)) => Some(Vec::new()),
            Err(error) if error.kind() == ErrorKind::NotFound => None,
            Err(_) => Some(Vec::new()),
        };
        self.digest = bytes.as_deref().map(sha256);
        self.length = bytes.as_ref().map_or(0, Vec::len);
        let events = self.journal.latest_of_kind(EVENT, 8).map_err(failed)?;
        let told: Vec<&Value> = events
            .iter()
            .filter(|event| event.task_id.is_empty())
            .map(|event| &event.payload)
            .collect();
        let digest = json!(self.digest);
        let known = match told.first() {
            Some(last) if last["state"] == "confirmed" => last["index"] == digest,
            // Stopped between the two: either file is ours, and the one on disk is kept. The one
            // before is ours when the journal had it so already: a write that puts right a file
            // somebody else changed names that file.
            Some(last) => {
                let before = told.get(1).map_or(&Value::Null, |event| left(event));
                let untouched = last["before"] == digest && *before == digest;
                let ours = untouched || last["after"] == digest;
                if ours {
                    let kept = kept(last, &digest);
                    self.tell("confirmed", json!({ "index": digest, "extensions": kept }))?;
                }
                ours
            }
            None => bytes.is_none(),
        };
        let stored = bytes
            .as_deref()
            .filter(|_| known)
            .and_then(|bytes| serde_json::from_slice::<Stored>(bytes).ok())
            .filter(|stored| stored.format == FORMAT);
        if let Some(stored) = stored {
            self.revision = stored.revision;
            self.entries = stored.extensions;
            return Ok(());
        }
        if bytes.is_none() && known {
            return Ok(());
        }
        self.altered = true;
        let confirmed = told.first().map(|event| kept(event, &digest));
        let entries: Vec<Entry> = confirmed
            .and_then(|entries| serde_json::from_value(entries.clone()).ok())
            .unwrap_or_default();
        self.revision = entries
            .iter()
            .map(|entry| entry.revision)
            .max()
            .unwrap_or(0);
        self.entries = entries;
        let mut revision = self.revision;
        for entry in &mut self.entries {
            if entry.state != State::Removing {
                revision += 1;
                entry.state = State::Suspended(Altered::Index);
                entry.revision = revision;
            }
        }
        self.revision = revision;
        // Written at once: the file someone changed is not read a second time.
        self.write()
    }

    fn tell(&self, state: &str, mut payload: Value) -> Result<(), ExtensionError> {
        payload["state"] = json!(state);
        self.journal
            .append("", None, EVENT, payload)
            .map_err(failed)?;
        Ok(())
    }

    pub fn find(&self, id: &str) -> Option<&Entry> {
        self.entries.iter().find(|entry| entry.id == id)
    }

    /// Puts `entry` in the place of the one of its id, under a revision of its own.
    pub fn put(&mut self, mut entry: Entry) -> Entry {
        self.revision += 1;
        entry.revision = self.revision;
        self.entries.retain(|kept| kept.id != entry.id);
        self.entries.push(entry.clone());
        self.entries.sort_by(|a, b| a.id.cmp(&b.id));
        entry
    }

    fn stored(&self, nonce: String) -> Result<Vec<u8>, ExtensionError> {
        let stored = Stored {
            format: FORMAT,
            revision: self.revision,
            nonce,
            extensions: self.entries.clone(),
        };
        serde_json::to_vec_pretty(&stored).map_err(failed)
    }

    /// Refuses the entries as they are now when they make the list longer than [`LIST_MAX`]. One
    /// already past it, which an older version wrote, may still be made shorter.
    pub fn room(&self) -> Result<(), ExtensionError> {
        let length = self.stored("0".repeat(16))?.len();
        if length > LIST_MAX && length > self.length {
            return Err(ExtensionError::Refused(format!(
                "the list of extensions would be longer than {} KiB: keep them to fewer projects, or remove one first",
                LIST_MAX / 1024
            )));
        }
        Ok(())
    }

    /// The entries as they are now, in the place of the file, whole or not at all.
    pub fn write(&mut self) -> Result<(), ExtensionError> {
        self.entries.retain(Entry::sound);
        let bytes = self.stored(random(8)?)?;
        let digest = Some(sha256(&bytes));
        let extensions = json!(self.entries);
        let replaced = self
            .journal
            .latest_of_kind(EVENT, 1)
            .map_err(failed)?
            .first()
            .map_or(json!([]), |last| {
                kept(&last.payload, &json!(self.digest)).clone()
            });
        self.tell(
            "intended",
            json!({ "before": self.digest, "after": digest, "extensions": extensions, "replaced": replaced }),
        )?;
        step("intended");
        let mut part = tempfile::Builder::new()
            .prefix(PART)
            .tempfile_in(&self.root)
            .map_err(failed)?;
        part.write_all(&bytes).map_err(failed)?;
        part.as_file().sync_all().map_err(failed)?;
        // A folder put in the place of the file would refuse it.
        if self
            .root
            .join(INDEX)
            .symlink_metadata()
            .is_ok_and(|meta| meta.is_dir())
        {
            erase(&self.root.join(INDEX)).map_err(failed)?;
        }
        step("written");
        part.persist(self.root.join(INDEX))
            .map_err(|error| failed(error.error))?;
        sync_dir(&self.root).map_err(failed)?;
        self.digest = digest;
        self.length = bytes.len();
        self.altered = false;
        step("renamed");
        // The file is in place: not confirmed, the next reader finds it was meant.
        let _ = self.tell(
            "confirmed",
            json!({ "index": self.digest, "extensions": extensions }),
        );
        step("confirmed");
        Ok(())
    }

    /// Where the copy of `digest` is.
    pub fn copy(&self, id: &str, digest: &str) -> PathBuf {
        copy_of(&self.root, id, digest)
    }

    /// Writes the files of `snapshot` in a read-only folder named after `digest`, whole or not at
    /// all. One already there is kept when it holds the same.
    pub fn publish(
        &self,
        id: &str,
        digest: &str,
        snapshot: &Snapshot,
    ) -> Result<(), ExtensionError> {
        let target = self.copy(id, digest);
        if target.symlink_metadata().is_ok() {
            if verified(&target, digest).is_ok() {
                return Ok(());
            }
            erase(&target).map_err(failed)?;
        }
        let folder = self.root.join(COPIES).join(id);
        orcharness_kernel_platform::private_dir(&folder).map_err(failed)?;
        let part = folder.join(format!("{PART}{}", random(6)?));
        let written = write_copy(&part, snapshot)
            .map_err(failed)
            .and_then(|()| {
                step("copied");
                // The disk gave back what was accepted, or nothing is installed.
                verified(&part, digest)
                    .map(drop)
                    .map_err(|why| ExtensionError::Failed(why.to_owned()))
            })
            .and_then(|()| std::fs::rename(&part, &target).map_err(failed));
        if let Err(error) = written {
            let _ = erase(&part);
            return Err(error);
        }
        seal(&target).map_err(failed)?;
        sync_dir(&folder).map_err(failed)?;
        step("published");
        Ok(())
    }

    /// Removes the copies no entry names, and what a killed writer left.
    pub fn sweep(&self) -> Result<(), ExtensionError> {
        for entry in listed(&self.root)? {
            if name_of(&entry).starts_with(PART) {
                erase(&entry.path()).map_err(failed)?;
            }
        }
        let kept: BTreeSet<(&str, &str)> = self
            .entries
            .iter()
            .map(|entry| (entry.id.as_str(), entry.digest.as_str()))
            .collect();
        for folder in listed(&self.root.join(COPIES))? {
            let id = name_of(&folder);
            let mut left = false;
            for copy in listed(&folder.path())? {
                match kept.contains(&(id.as_str(), name_of(&copy).as_str())) {
                    true => left = true,
                    false => erase(&copy.path()).map_err(failed)?,
                }
            }
            if !left {
                erase(&folder.path()).map_err(failed)?;
            }
        }
        Ok(())
    }
}

pub(super) fn copy_of(root: &Path, id: &str, digest: &str) -> PathBuf {
    root.join(COPIES).join(id).join(digest)
}

fn name_of(entry: &std::fs::DirEntry) -> String {
    entry.file_name().to_string_lossy().into_owned()
}

/// The entries of `dir`; none when it is not a folder.
pub(super) fn listed(dir: &Path) -> Result<Vec<std::fs::DirEntry>, ExtensionError> {
    match std::fs::read_dir(dir) {
        Ok(entries) => entries.collect::<Result<_, _>>().map_err(failed),
        Err(error) if matches!(error.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) => {
            Ok(Vec::new())
        }
        Err(error) => Err(failed(error)),
    }
}

/// The accepted copy at `folder`, read whole, when it is still what the user accepted.
pub(super) fn verified(folder: &Path, digest: &str) -> Result<Snapshot, &'static str> {
    const CHANGED: &str = "a file of the copy is not the one that was accepted";
    let snapshot = Snapshot::capture_own(folder, LIMITS).map_err(|_| CHANGED)?;
    match snapshot.run_digest() == digest {
        true => Ok(snapshot),
        false => Err(CHANGED),
    }
}

/// `snapshot` written under `folder`, which is made: each file on the disk before this ends.
pub(super) fn write_copy(folder: &Path, snapshot: &Snapshot) -> std::io::Result<()> {
    orcharness_kernel_platform::private_dir(folder)?;
    let mut dirs = BTreeSet::from([folder.to_path_buf()]);
    for (path, bytes) in snapshot.files() {
        write_beneath(folder, path, bytes)?;
        let file = folder.join(path);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = if snapshot.executable(path) {
                0o700
            } else {
                0o600
            };
            std::fs::set_permissions(&file, PermissionsExt::from_mode(mode))?;
        }
        orcharness_kernel_platform::sync_file(&file)?;
        dirs.extend(
            file.ancestors()
                .skip(1)
                .take_while(|dir| *dir != folder)
                .map(Path::to_path_buf),
        );
    }
    dirs.iter().rev().try_for_each(|dir| sync_dir(dir))
}

/// Takes the right to write away from everything beneath `folder`: a server that keeps a file
/// beside its code would change what was accepted.
fn seal(folder: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        for entry in std::fs::read_dir(folder)? {
            let entry = entry?;
            let meta = entry.metadata()?;
            if meta.is_dir() {
                seal(&entry.path())?;
            } else {
                let mode = meta.permissions().mode() & 0o500;
                std::fs::set_permissions(entry.path(), PermissionsExt::from_mode(mode))?;
            }
        }
        std::fs::set_permissions(folder, PermissionsExt::from_mode(0o500))?;
    }
    #[cfg(not(unix))]
    let _ = folder;
    Ok(())
}

/// Removes `path` whatever its rights are, links never followed. Nothing there is no error.
pub(super) fn erase(path: &Path) -> std::io::Result<()> {
    let meta = match path.symlink_metadata() {
        Ok(meta) => meta,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error),
    };
    if !meta.is_dir() {
        return std::fs::remove_file(path);
    }
    #[cfg(unix)]
    std::fs::set_permissions(path, std::os::unix::fs::PermissionsExt::from_mode(0o700))?;
    for entry in std::fs::read_dir(path)? {
        erase(&entry?.path())?;
    }
    std::fs::remove_dir(path)
}

pub(super) fn sync_dir(path: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    File::open(path)?.sync_all()?;
    #[cfg(not(unix))]
    let _ = path;
    Ok(())
}
