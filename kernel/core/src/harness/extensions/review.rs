//! A source read before anything of it is accepted: fetched or captured as data, described, and
//! compared with the version installed. Its files wait in `extensions/review/{id}/` for an hour
//! at most; what the user accepts is the fingerprint they saw, checked again when they do.
use super::format::{catalogued, Ignored, Kind, Package, CATALOGUE};
use super::index::{erase, listed, verified, write_copy, REVIEWS};
use super::{failed, now_ms, taken, Component, Contents, ExtensionError, Source, State, LIMITS};
use crate::harness::shown;
use crate::harness::systems::{Limits, Snapshot};
use crate::harness::Harness;
use orcharness_kernel_git::fetch_tree::{self, FetchError, FetchLimits, FetchedFile};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

const FILES: &str = "files";
const REPOSITORY: &str = "repository";
/// How long a source read may be accepted.
pub(super) const KEPT: Duration = Duration::from_secs(60 * 60);
/// Sources read and not accepted, kept at once.
const REVIEWS_MAX: usize = 16;
const FETCH: FetchLimits = FetchLimits {
    time: Duration::from_secs(120),
    disk: 64 * 1024 * 1024,
    files: LIMITS.files,
    file: LIMITS.file as u64,
    bytes: LIMITS.bytes as u64,
};
/// Folders a refusal names, of a repository that lists many extensions.
const FOLDERS_SHOWN: usize = 30;
/// What it says of a package that holds nothing to load.
const REASONS_SHOWN: usize = 5;

/// Whether this system keeps the right to run a file beside it. Windows does not: a copy never has
/// it there, whatever the commit says.
const KEEPS_RIGHT_TO_RUN: bool = cfg!(unix);

/// What to read.
#[derive(Debug, Clone)]
pub enum Ask {
    /// An address or a folder.
    Source(Source),
    /// The source of an installed extension, for a newer version.
    Installed(String),
}

/// A source as it was read, kept until it is accepted.
#[derive(Clone)]
pub(super) struct Read {
    /// What names the extension once it is installed.
    extension: String,
    pub source: Source,
    pub commit: Option<String>,
    pub digest: String,
    /// The name of the package when no manifest gives one.
    pub fallback: String,
    /// The revision of the installed version it was compared with.
    pub replaces: Option<u64>,
    at: i64,
}

/// What the user reads before they accept.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Review {
    /// Names what was read, to accept it.
    pub id: String,
    /// What names the extension once it is installed.
    pub extension: String,
    /// The fingerprint of every path, content and right to run.
    pub digest: String,
    /// Where it was read.
    pub source: Source,
    /// The commit read, for a repository.
    pub commit: Option<String>,
    /// Number of files.
    pub files: usize,
    /// Bytes of all of them.
    pub bytes: usize,
    /// What it holds.
    pub contents: Contents,
    /// Why it cannot be installed as it is: a name another extension has.
    pub taken: Option<String>,
    /// The version it would replace.
    pub installed: Option<Installed>,
    /// When it can no longer be accepted, in Unix milliseconds.
    pub until_ms: i64,
}

/// The installed version a review is compared with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Installed {
    /// Its revision.
    pub revision: u64,
    /// Its fingerprint: the same, and nothing changed.
    pub digest: String,
    /// Its version, as its author writes it.
    pub version: Option<String>,
    /// Its commit.
    pub commit: Option<String>,
    /// What changes; `None` when the installed copy cannot be read any more.
    pub changes: Option<Changes>,
}

/// What a version changes, servers first.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Changes {
    /// Components that were not there.
    pub added: Vec<Component>,
    /// Components as they were, that are no longer there.
    pub removed: Vec<Component>,
    /// Components as they become.
    pub changed: Vec<Component>,
    /// Every file added, removed or changed.
    pub files: Vec<(String, FileChange)>,
}

/// What became of a file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileChange {
    /// It was not there.
    Added,
    /// It is no longer there.
    Removed,
    /// Its content, or the right to run it, is another one.
    Changed,
}

impl From<FetchError> for ExtensionError {
    fn from(error: FetchError) -> Self {
        let text = shown::text(&error.to_string());
        match error {
            FetchError::Invalid(_) => Self::Invalid(text),
            FetchError::Refused(_) => Self::Refused(text),
            FetchError::Unreachable(_) => Self::Unreachable(text),
            FetchError::Failed(_) => Self::Failed(text),
        }
    }
}

impl Read {
    fn over(&self) -> bool {
        (now_ms() - self.at).unsigned_abs() > KEPT.as_millis() as u64
    }

    /// The files read, as they are now: those the user saw, or nothing.
    pub fn files(&self, root: &Path, id: &str, digest: &str) -> Result<Snapshot, ExtensionError> {
        if self.digest != digest {
            return Err(ExtensionError::Changed(
                "this is not the fingerprint that was read",
            ));
        }
        verified(&root.join(REVIEWS).join(id).join(FILES), digest)
            .map_err(|_| ExtensionError::Changed("the files that were read changed since"))
    }
}

/// The files of a commit, as a copy of them reads on a system that keeps the right to run or not:
/// the fingerprint the user accepts is the one every later check of that copy finds.
pub(super) fn snapshot_of(
    files: Vec<FetchedFile>,
    keeps_right_to_run: bool,
) -> Result<Snapshot, String> {
    let files = files.into_iter().map(|file| {
        let runs = file.executable && keeps_right_to_run;
        (file.path, file.bytes, runs)
    });
    Snapshot::of_files(files, LIMITS)
}

/// The last word of an address or a path: what names a package without a manifest.
fn last_name(source: &Source) -> String {
    let text = match source {
        Source::Git { url, folder, .. } => folder.clone().unwrap_or_else(|| {
            let url = url.trim_end_matches('/');
            url.strip_suffix(".git").unwrap_or(url).to_owned()
        }),
        Source::Folder { path } => path.to_string_lossy().into_owned(),
    };
    text.rsplit(['/', '\\', ':'])
        .next()
        .unwrap_or_default()
        .to_owned()
}

/// Nothing to load at the root of a repository that lists others: their folders are named.
fn nothing(catalogue: Option<&str>, ignored: &[Ignored]) -> String {
    let folders = catalogue.map(catalogued).unwrap_or_default();
    if folders.is_empty() {
        let why = ignored.iter().take(REASONS_SHOWN);
        let why: Vec<String> = why
            .map(|one| format!("{}: {}", one.path, one.reason))
            .collect();
        let nothing = "it holds no skill, command, MCP server or hook that can be loaded";
        return match why.is_empty() {
            true => nothing.into(),
            false => format!("{nothing} ({})", why.join("; ")),
        };
    }
    let more = folders.len().saturating_sub(FOLDERS_SHOWN);
    let shown = folders[..folders.len() - more].join(", ");
    let rest = if more > 0 {
        format!(" and {more} more")
    } else {
        String::new()
    };
    format!("this repository lists several extensions: name the folder of one ({shown}{rest})")
}

/// Every change from `before` to `after`.
fn changes(before: (&Package, &Snapshot), after: (&Package, &Snapshot)) -> Changes {
    let said = |package: &Package| -> BTreeMap<(Kind, String), Component> {
        let components = package.components();
        components
            .into_iter()
            .map(|one| ((one.kind, one.name.clone()), one))
            .collect()
    };
    let (old, new) = (said(before.0), said(after.0));
    let same = |name: &str| {
        let text = |package: &Package| {
            package
                .texts
                .iter()
                .find(|t| t.name == name)
                .map(|t| t.sha256.clone())
        };
        let server = |package: &Package| {
            package
                .servers
                .iter()
                .find(|s| s.name == name)
                .map(|s| s.kind.clone())
        };
        text(before.0) == text(after.0) && server(before.0) == server(after.0)
    };
    let files = |snapshot: &Snapshot| -> BTreeMap<String, (Vec<u8>, bool)> {
        snapshot
            .files()
            .map(|(path, bytes)| (path.to_owned(), (bytes.to_vec(), snapshot.executable(path))))
            .collect()
    };
    let (were, are) = (files(before.1), files(after.1));
    let mut told: Vec<(String, FileChange)> = are
        .iter()
        .filter_map(|(path, file)| match were.get(path) {
            None => Some((path, FileChange::Added)),
            Some(old) if old != file => Some((path, FileChange::Changed)),
            Some(_) => None,
        })
        .chain(
            were.keys()
                .filter(|path| !are.contains_key(*path))
                .map(|path| (path, FileChange::Removed)),
        )
        .map(|(path, change)| (shown::text(path), change))
        .collect();
    told.sort_by(|a, b| a.0.cmp(&b.0));
    Changes {
        added: new
            .iter()
            .filter(|(key, _)| !old.contains_key(*key))
            .map(|(_, one)| one.clone())
            .collect(),
        removed: old
            .iter()
            .filter(|(key, _)| !new.contains_key(*key))
            .map(|(_, one)| one.clone())
            .collect(),
        changed: new
            .iter()
            .filter(|(key, _)| old.contains_key(*key) && !same(&key.1))
            .map(|(_, one)| one.clone())
            .collect(),
        files: told,
    }
}

impl Harness {
    /// Reads a source, starting nothing of it. Nothing of it stays when this fails.
    pub fn extension_review(&self, ask: Ask) -> Result<Review, ExtensionError> {
        self.extensions_on()?;
        let index = self.extension_index_held()?;
        let (source, expected) = match ask {
            Ask::Source(source) => (source, None),
            Ask::Installed(id) => {
                let entry = index
                    .find(&id)
                    .filter(|entry| entry.state != State::Removing);
                (
                    entry.ok_or(ExtensionError::Revision)?.source.clone(),
                    Some(id),
                )
            }
        };
        let root = index.root.clone();
        drop(index);
        self.sweep_reviews(&root);
        let id = super::index::random(12)?;
        let folder = root.join(REVIEWS).join(&id);
        orcharness_kernel_platform::private_dir(&folder).map_err(failed)?;
        let read = self.read_source(&root, &id, source, expected.as_deref());
        if read.is_err() {
            let _ = erase(&folder);
        }
        read
    }

    fn read_source(
        &self,
        root: &Path,
        id: &str,
        source: Source,
        expected: Option<&str>,
    ) -> Result<Review, ExtensionError> {
        let folder = root.join(REVIEWS).join(id);
        let (source, snapshot, commit, catalogue) = match source {
            Source::Git {
                url,
                reference,
                folder: within,
            } => {
                let dir = folder.join(REPOSITORY);
                let fetched = fetch_tree::fetch(&url, reference.as_deref(), &dir, FETCH)?;
                let catalogue = fetched.text(CATALOGUE).filter(|_| within.is_none());
                let files = fetched.files(within.as_deref().unwrap_or_default());
                let _ = fetched.remove();
                erase(&dir).map_err(failed)?;
                let files = files.map_err(|error| match (&error, &catalogue) {
                    // Too large as a whole, a catalogue is read one folder at a time.
                    (FetchError::Refused(why), Some(text)) if !catalogued(text).is_empty() => {
                        let why = shown::text(why);
                        ExtensionError::Refused(format!(
                            "{why}. As it is, {}",
                            nothing(Some(text), &[])
                        ))
                    }
                    _ => error.into(),
                })?;
                let snapshot =
                    snapshot_of(files, KEEPS_RIGHT_TO_RUN).map_err(ExtensionError::Refused)?;
                let source = Source::Git {
                    url,
                    reference,
                    folder: within,
                };
                (source, snapshot, Some(fetched.commit.clone()), catalogue)
            }
            Source::Folder { path } => {
                let path = self.extension_folder(&path)?;
                let limits = Limits {
                    checkout: true,
                    ..LIMITS
                };
                let snapshot = Snapshot::capture_within(&path, limits)
                    .map_err(|why| ExtensionError::Refused(shown::text(&why)))?;
                let catalogue = snapshot.text(CATALOGUE).ok().map(str::to_owned);
                (Source::Folder { path }, snapshot, None, catalogue)
            }
        };
        let fallback = last_name(&source);
        let package = Package::read(&snapshot, &fallback).map_err(ExtensionError::Refused)?;
        if package.is_empty() {
            return Err(ExtensionError::Refused(nothing(
                catalogue.as_deref(),
                &package.ignored,
            )));
        }
        if expected.is_some_and(|expected| expected != package.id) {
            return Err(ExtensionError::Refused(format!(
                "its name is now {}: it is another extension, to install as one",
                package.name
            )));
        }
        let digest = snapshot.run_digest();
        write_copy(&folder.join(FILES), &snapshot).map_err(failed)?;
        let index = self.extension_index_held()?;
        let taken = taken(&index, &package, &source);
        let current = index
            .find(&package.id)
            .filter(|entry| entry.source.same_place(&source))
            .cloned();
        let copy = current
            .as_ref()
            .map(|entry| index.copy(&entry.id, &entry.digest));
        drop(index);
        let read = Read {
            extension: package.id.clone(),
            source: source.clone(),
            commit: commit.clone(),
            digest: digest.clone(),
            fallback,
            replaces: current.as_ref().map(|entry| entry.revision),
            at: now_ms(),
        };
        let until_ms = read.at + KEPT.as_millis() as i64;
        let decided = current.as_ref().map(|entry| entry.hooks.clone());
        let decided = decided.unwrap_or_default();
        let installed = current.zip(copy).map(|(entry, copy)| {
            let before = verified(&copy, &entry.digest).ok().and_then(|snapshot| {
                let package = Package::read(&snapshot, &entry.id).ok()?;
                Some((package, snapshot))
            });
            Installed {
                revision: entry.revision,
                digest: entry.digest,
                version: entry.version,
                commit: entry.commit,
                changes: before.map(|(old, files)| changes((&old, &files), (&package, &snapshot))),
            }
        });
        self.reviews().insert(id.to_owned(), read);
        let contents = self.contents_of(&package, &digest, &decided);
        Ok(Review {
            id: id.to_owned(),
            extension: package.id.clone(),
            digest,
            source,
            commit,
            files: snapshot.files().count(),
            bytes: snapshot.size(),
            contents,
            taken,
            installed,
            until_ms,
        })
    }

    /// A folder of the user's, resolved: never one of the harness's own data.
    fn extension_folder(&self, path: &Path) -> Result<PathBuf, ExtensionError> {
        let invalid = |why: &str| ExtensionError::Invalid(why.into());
        if !path.is_absolute() {
            return Err(invalid("the folder needs an absolute path"));
        }
        let path = orcharness_kernel_platform::canonicalize(path)
            .ok()
            .filter(|path| path.is_dir())
            .ok_or_else(|| invalid("no folder at this path"))?;
        let data =
            orcharness_kernel_platform::canonicalize(&self.config.data_dir).map_err(failed)?;
        if path.starts_with(&data) || data.starts_with(&path) {
            return Err(invalid("this folder is one of Orcharness's own"));
        }
        Ok(path)
    }

    fn reviews(&self) -> std::sync::MutexGuard<'_, std::collections::HashMap<String, Read>> {
        self.extensions
            .reviews
            .lock()
            .unwrap_or_else(|p| p.into_inner())
    }

    pub(super) fn read_review(&self, id: &str) -> Result<Read, ExtensionError> {
        let read = self.reviews().get(id).cloned();
        read.filter(|read| !read.over())
            .ok_or(ExtensionError::Changed("what was read is no longer kept"))
    }

    pub(super) fn forget_review(&self, root: &Path, id: &str) {
        self.reviews().remove(id);
        // What stays goes at the next review or launch.
        let _ = erase(&root.join(REVIEWS).join(id));
    }

    /// Forgets what was read of `extension`: removed, nothing of it stays, not even a version its
    /// user read and did not install.
    pub(super) fn forget_reviews_of(&self, root: &Path, extension: &str) {
        let of_it =
            |(id, read): (&String, &Read)| (read.extension == extension).then(|| id.clone());
        let read: Vec<String> = self.reviews().iter().filter_map(of_it).collect();
        for id in read {
            self.forget_review(root, &id);
        }
    }

    /// Erases what was read more than an hour ago, and the oldest past [`REVIEWS_MAX`].
    pub(super) fn sweep_reviews(&self, root: &Path) {
        let mut kept: Vec<(i64, String)> = Vec::new();
        for entry in listed(&root.join(REVIEWS)).unwrap_or_default() {
            let id = entry.file_name().to_string_lossy().into_owned();
            let read = self.reviews().get(&id).cloned();
            // One that is being read, or that another process read.
            let old = || {
                let made = entry.metadata().and_then(|meta| meta.modified()).ok();
                made.is_none_or(|made| made.elapsed().is_ok_and(|age| age > KEPT))
            };
            match &read {
                Some(read) if !read.over() => kept.push((read.at, id)),
                None if !old() => {}
                _ => self.forget_review(root, &id),
            }
        }
        kept.sort();
        for (_, id) in kept.iter().take(kept.len().saturating_sub(REVIEWS_MAX - 1)) {
            self.forget_review(root, id);
        }
    }

    /// Makes what was read as old as `age`, for a test that waits an hour.
    #[cfg(test)]
    pub(super) fn age_reviews(&self, age: Duration) {
        for read in self.reviews().values_mut() {
            read.at -= age.as_millis() as i64;
        }
    }
}
