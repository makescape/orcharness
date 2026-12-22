//! A secret file written while a cell runs (DEV-ESC-94). A cell may create or
//! rewrite `.env`, `apps/web/.env.local` or `credentials.json` and print it in
//! the same cell: its value must not reach the journal before the host knows
//! it, in any chunk of the output.
//!
//! A chunk of output is published only after a look that started once it had
//! come, and a host call is journaled after one too: the folders the walk
//! listed and the secret files known are stamped again (`lstat`, nothing
//! read). Writing a file changes its stamp; creating, removing or renaming an
//! entry changes its folder's. A folder that changed is listed again, for a new
//! secret file or a new folder to watch. Whatever wrote the file (`open()`, a
//! subprocess, `shutil.copy`, a rename from a temporary file), the change shows
//! before the output that prints it reaches the host: the kernel need not
//! cooperate. While output pours, looks are spaced ([`LOOK_SPACING`]) and the
//! chunks in between wait for the next one, woken by the kernel's loop.
//!
//! A secret file that changed is read at once (the values so far), and the
//! rest of the cell's output is held back: the write may still sit in a buffer
//! of the cell. At the end of the cell, every secret file it changed is read
//! once more, and only then is the held output published, masked with the
//! values of the task and every value read during the cell.
//!
//! Windows stamps a write with its clock tick (about 15 ms): two writes in one tick
//! leave a file's and a folder's time as they were (measured on 30/11/2026: 204 of 300
//! rewrites, 137 of 300 creations). A file's stamp there holds its NTFS change number
//! instead, which every write moves; a folder's does not move when an entry is created
//! in it, so a folder whose time is within [`RACY`] of its stamp is listed again at the
//! next check, as git treats a racy index entry.
use super::fs::{list_beneath, EntryKind};
use super::secrets::{read, with_seen, MAX_DEPTH, MAX_ENTRIES, MAX_FILES, SKIPPED};
use crate::secret_values::{parse, SecretValues};
use crate::taint::{is_secret_path, may_name};
use orcharness_kernel_frames::Stream;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

/// What `lstat` says of an entry, enough to know it changed without reading it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::harness) struct Stamp {
    modified: Option<SystemTime>,
    len: u64,
    dir: bool,
    link: bool,
    /// Device and inode: a file renamed into place is another file.
    #[cfg(unix)]
    inode: (u64, u64),
    /// The inode's change time, which no code can set back.
    #[cfg(unix)]
    changed: (i64, i64),
    #[cfg(windows)]
    created: u64,
    /// NTFS's change number, moved by every write (`None` without a change journal).
    #[cfg(windows)]
    usn: Option<i64>,
}

/// How recent a time a stamp cannot vouch for: a later write in the same clock tick
/// keeps it. Far above Windows' tick, which a stamp was measured never to trail.
#[cfg(windows)]
const RACY: Duration = Duration::from_secs(1);

/// True when `stamp` may miss a change made right after it (Windows only): its time
/// is too recent, and nothing else of it moves (a folder, or a file without a change
/// number).
fn racy(stamp: Option<&Stamp>) -> bool {
    #[cfg(windows)]
    if let Some(stamp) = stamp {
        let unsure = stamp.dir || stamp.usn.is_none();
        let recent = stamp
            .modified
            .is_some_and(|modified| modified + RACY >= SystemTime::now());
        return unsure && recent;
    }
    let _ = stamp;
    false
}

/// The stamp of `relative` under `root` (`""` for `root`); `None` when it is gone.
/// A link is stamped as a link, never followed.
pub(in crate::harness) fn stamp(root: &Path, relative: &str) -> Option<Stamp> {
    let meta = match relative {
        "" => std::fs::metadata(root),
        relative => std::fs::symlink_metadata(root.join(relative)),
    }
    .ok()?;
    let kind = meta.file_type();
    Some(Stamp {
        modified: meta.modified().ok(),
        len: meta.len(),
        dir: kind.is_dir(),
        link: kind.is_symlink(),
        #[cfg(unix)]
        inode: {
            use std::os::unix::fs::MetadataExt;
            (meta.dev(), meta.ino())
        },
        #[cfg(unix)]
        changed: {
            use std::os::unix::fs::MetadataExt;
            (meta.ctime(), meta.ctime_nsec())
        },
        #[cfg(windows)]
        created: {
            use std::os::windows::fs::MetadataExt;
            meta.creation_time()
        },
        // A folder's does not move with its entries: [`racy`] covers it.
        #[cfg(windows)]
        usn: match kind.is_dir() {
            true => None,
            false => orcharness_kernel_platform::change_number(&root.join(relative)),
        },
    })
}

/// A folder watched, as last stamped.
#[derive(Debug)]
struct Folder {
    path: String,
    depth: usize,
    stamp: Option<Stamp>,
    /// [`racy`] when stamped: listed again at the next check, whatever its stamp says.
    racy: bool,
}

/// The folders of the last walk, those found since, and the secret files, as
/// last stamped. Paths only: never a value.
#[derive(Debug, Default)]
pub(in crate::harness) struct Watch {
    folders: Vec<Folder>,
    listed: HashSet<String>,
    /// Each with its stamp and whether that stamp was [`racy`].
    files: Vec<(String, Option<Stamp>, bool)>,
}

impl Watch {
    /// The folders a walk listed, each stamped before its listing, and its secret files.
    pub fn new(folders: Vec<(String, usize, Option<Stamp>)>, files: &[String]) -> Self {
        let mut watch = Self::default();
        for (path, depth, stamp) in folders {
            watch.listed.insert(path.clone());
            let racy = racy(stamp.as_ref());
            watch.folders.push(Folder {
                path,
                depth,
                stamp,
                racy,
            });
        }
        for path in files {
            watch.track(path);
        }
        watch
    }

    /// A secret file found otherwise (`kernel.files`): stamped at the next check.
    pub fn track(&mut self, path: &str) {
        if !self.files.iter().any(|(known, _, _)| known == path) {
            self.files.push((path.to_owned(), None, false));
        }
    }

    /// The secret files changed, created, renamed into place or removed since
    /// the last check. One `lstat` per folder and per file; a folder that
    /// changed is listed again.
    pub fn check(&mut self, root: &Path) -> Vec<String> {
        let mut changed = Vec::new();
        for (path, seen, unsure) in &mut self.files {
            let now = stamp(root, path);
            if now != *seen || *unsure {
                *seen = now;
                *unsure = racy(now.as_ref());
                changed.push(path.clone());
            }
        }
        // Folders found by a listing are appended, and listed in turn.
        let mut at = 0;
        while at < self.folders.len() {
            let now = stamp(root, &self.folders[at].path);
            if now != self.folders[at].stamp || self.folders[at].racy {
                // Stamped before the listing: what changes after it shows next time.
                self.folders[at].stamp = now;
                self.folders[at].racy = racy(now.as_ref());
                if now.is_some_and(|s| s.dir) {
                    self.list(root, at, &mut changed);
                }
            }
            at += 1;
        }
        changed
    }

    fn list(&mut self, root: &Path, at: usize, changed: &mut Vec<String>) {
        let (folder, depth) = (self.folders[at].path.clone(), self.folders[at].depth);
        // A folder swapped for a link or gone since its stamp: nothing to list.
        let Ok((entries, _)) = list_beneath(root, &folder, MAX_ENTRIES) else {
            return;
        };
        for entry in entries {
            let path = match folder.as_str() {
                "" => entry.name.clone(),
                folder => format!("{folder}/{}", entry.name),
            };
            match entry.kind {
                EntryKind::File if is_secret_path(&path) => {
                    if self.files.iter().any(|(known, _, _)| *known == path) {
                        continue;
                    }
                    // Beyond the files a task reads, it still holds the output back.
                    if self.files.len() < MAX_FILES {
                        let stamped = stamp(root, &path);
                        let racy = racy(stamped.as_ref());
                        self.files.push((path.clone(), stamped, racy));
                    }
                    changed.push(path);
                }
                EntryKind::Dir
                    if depth < MAX_DEPTH
                        && !SKIPPED.contains(&entry.name.as_str())
                        && self.folders.len() < MAX_ENTRIES
                        && !self.listed.contains(&path) =>
                {
                    self.listed.insert(path.clone());
                    // Not stamped yet: listed when the check reaches it.
                    self.folders.push(Folder {
                        path,
                        depth: depth + 1,
                        stamp: None,
                        racy: false,
                    });
                }
                _ => {}
            }
        }
    }
}

/// What a running cell knows of the task's secret files.
pub(in crate::harness) struct CellSecrets<'a> {
    root: PathBuf,
    watch: &'a mut Watch,
    /// The task's values when the cell started, by file.
    known: &'a [(String, Vec<String>)],
    /// Values read while the cell ran, by file: gone from the file by its end, maybe.
    seen: Vec<(String, Vec<String>)>,
    /// The secret files the cell changed.
    touched: Vec<String>,
    /// Values the host learned are secret during the cell, no file holding them (an
    /// identity's credential sent by `orcharness.service`): masked for the rest of the cell,
    /// then for the rest of the task ([`Self::take_provided`]).
    provided: Vec<(String, Vec<String>)>,
    /// The output not published yet, in order: until the next look, or, once a
    /// secret file changed (`held`), until the end of the cell.
    waiting: Vec<(Stream, String)>,
    held: bool,
    /// When the last look started, and what it cost.
    looked: Option<Instant>,
    cost: Duration,
    /// `known` and `seen` together.
    values: Arc<SecretValues>,
    /// `seen` grew since `values` was built.
    stale: bool,
    /// The secret files the task made itself before this cell, and those this cell may
    /// make: `named` by its code or written by the host for it, and `whole`, every file
    /// there before is in `known`.
    own: Vec<String>,
    named: Vec<String>,
    whole: bool,
}

/// How long output may wait for the next look, as a multiple of what a look
/// costs: looking takes at most a tenth of the time while output pours, and
/// output waits a few milliseconds at most in a usual repository (one look:
/// 0.16 ms for 160 folders, 2 ms for 2,000).
const LOOK_SPACING: u32 = 10;
const MAX_WAIT: Duration = Duration::from_millis(200);

impl<'a> CellSecrets<'a> {
    pub fn new(
        root: PathBuf,
        watch: &'a mut Watch,
        known: &'a [(String, Vec<String>)],
        values: Arc<SecretValues>,
    ) -> Self {
        Self {
            root,
            watch,
            known,
            seen: Vec::new(),
            touched: Vec::new(),
            provided: Vec::new(),
            waiting: Vec::new(),
            held: false,
            looked: None,
            cost: Duration::ZERO,
            values,
            stale: false,
            own: Vec::new(),
            named: Vec::new(),
            whole: false,
        }
    }

    /// Which files are the task's own ([`super::secrets::SecretFiles::cell`]).
    pub fn naming(mut self, own: Vec<String>, named: Vec<String>, whole: bool) -> Self {
        (self.own, self.named, self.whole) = (own, named, whole);
        self
    }

    /// Whether the secret file `path` is the task's own now: made before this cell and left
    /// alone, or created or rewritten by this cell, which names it, with no value of a file
    /// that is not (a copy, a folder renamed around it).
    pub fn is_own(&self, path: &str) -> bool {
        let own = self.own.iter().any(|own| own == path);
        if !self.touched.iter().any(|touched| touched == path) {
            return own;
        }
        let created = self.whole && !self.known.iter().any(|(known, _)| known == path);
        let copied = || {
            let theirs = |(file, values): &(String, Vec<String>), value: &String| {
                file != path && !self.own.contains(file) && values.contains(value)
            };
            let mut seen = self.seen.iter().filter(|(file, _)| file == path);
            seen.any(|(_, values)| {
                values
                    .iter()
                    .any(|value| self.known.iter().any(|known| theirs(known, value)))
            })
        };
        (own || created) && self.named.iter().any(|name| may_name(name, path, false)) && !copied()
    }

    /// What to mask with: the task's values and those read during the cell.
    pub fn values(&self) -> &Arc<SecretValues> {
        &self.values
    }

    /// Output of the cell, published after the next look at the earliest.
    pub fn push(&mut self, stream: Stream, text: &str) {
        self.waiting.push((stream, text.to_owned()));
    }

    /// How long until the next look is due; `None` when no output waits for
    /// one: none waits, or it is held to the end of the cell.
    pub fn wake_in(&self) -> Option<Duration> {
        if self.held || self.waiting.is_empty() {
            return None;
        }
        Some(self.next_look())
    }

    /// Whether a look is due now: to publish what waits, or, once held, to
    /// read again a secret file the cell keeps rewriting.
    pub fn due(&self) -> bool {
        !self.waiting.is_empty() && self.next_look().is_zero()
    }

    fn next_look(&self) -> Duration {
        let spacing = (self.cost * LOOK_SPACING).min(MAX_WAIT);
        let since = self.looked.map(|at| at.elapsed()).unwrap_or(spacing);
        spacing.saturating_sub(since)
    }

    /// Looks at the secret files. One that changed is read now, and the rest of
    /// the cell's output is held back. True when the values changed.
    pub fn look(&mut self) -> bool {
        let started = Instant::now();
        let changed = self.watch.check(&self.root);
        self.looked = Some(started);
        self.cost = started.elapsed();
        for path in &changed {
            self.touch(path);
            self.read(path);
        }
        self.rebuild()
    }

    /// The output that waited, now that a look started after it came; nothing
    /// once a secret file changed.
    pub fn release(&mut self) -> Vec<(Stream, String)> {
        match self.held {
            true => Vec::new(),
            false => std::mem::take(&mut self.waiting),
        }
    }

    /// A secret file the cell's kernel opened to write, or a command it started names: one
    /// it may make its own.
    pub fn name(&mut self, path: String) {
        if !self.named.contains(&path) {
            self.named.push(path);
        }
    }

    /// `orcharness.write_file` of a secret file: its values are known before the
    /// call is journaled. True when the values changed.
    pub fn written(&mut self, path: &str, text: &str) -> bool {
        self.touch(path);
        self.named.push(path.to_owned());
        self.add(path, parse::values_of(path, text));
        self.rebuild()
    }

    /// At the end of the cell: a last look, then every secret file the cell
    /// changed read once more, its writes over. True when the values changed,
    /// and every output that waited, to publish now.
    pub fn finish(&mut self) -> (bool, Vec<(Stream, String)>) {
        let mut changed = self.look();
        for path in self.touched.clone() {
            self.read(&path);
        }
        changed |= self.rebuild();
        (changed, std::mem::take(&mut self.waiting))
    }

    /// A value the host knows is secret, under `source`: masked in the rest of the
    /// cell's output at once. True when the values changed.
    pub fn provide(&mut self, source: &str, value: String) -> bool {
        match self.provided.iter_mut().find(|(s, _)| s == source) {
            Some((_, values)) if values.contains(&value) => {}
            Some((_, values)) => values.push(value.clone()),
            None => self.provided.push((source.to_owned(), vec![value.clone()])),
        }
        self.add(source, vec![value]);
        self.rebuild()
    }

    /// What [`Self::provide`] got, for the task to keep once the cell is over.
    pub fn take_provided(&mut self) -> Vec<(String, Vec<String>)> {
        std::mem::take(&mut self.provided)
    }

    /// The secret files the cell changed, those of them that are the task's own, those it
    /// can be said to have changed itself, and the values read during it.
    #[allow(clippy::type_complexity)]
    pub fn into_parts(
        self,
    ) -> (
        Vec<String>,
        Vec<String>,
        Vec<String>,
        Vec<(String, Vec<String>)>,
    ) {
        let own = self.touched.iter().filter(|path| self.is_own(path));
        let own = own.cloned().collect();
        let by_cell = self.touched.iter().filter(|path| self.by_cell(path));
        let by_cell = by_cell.cloned().collect();
        (self.touched, own, by_cell, self.seen)
    }

    /// Whether the cell can be said to have changed `path`: its code names it. A file it
    /// never named, made or changed while it ran, may be the user's hand (their editor
    /// creating `.env` meanwhile): theirs, protected again. A tool that writes it without the
    /// cell naming it (`prisma init`) loses it the same way, which costs a card.
    fn by_cell(&self, path: &str) -> bool {
        self.named.iter().any(|name| may_name(name, path, false))
    }

    fn touch(&mut self, path: &str) {
        self.held = true;
        if !self.touched.iter().any(|known| known == path) {
            self.touched.push(path.to_owned());
        }
    }

    fn read(&mut self, path: &str) {
        if let Some((_, _, values)) = read(&self.root, path) {
            self.add(path, values);
        }
    }

    fn add(&mut self, path: &str, values: Vec<String>) {
        let known = |value: &String| {
            let mut all = self.known.iter().chain(&self.seen);
            all.any(|(file, values)| file == path && values.contains(value))
        };
        let new: Vec<String> = values.into_iter().filter(|v| !known(v)).collect();
        if new.is_empty() {
            return;
        }
        match self.seen.iter_mut().find(|(file, _)| file == path) {
            Some((_, values)) => values.extend(new),
            None => self.seen.push((path.to_owned(), new)),
        }
        self.stale = true;
    }

    fn rebuild(&mut self) -> bool {
        if !std::mem::take(&mut self.stale) {
            return false;
        }
        self.values = Arc::new(with_seen(self.known, &self.seen));
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn watched(root: &Path) -> Watch {
        let folders = [("", 0), ("apps", 1)]
            .into_iter()
            .map(|(dir, depth)| (dir.to_owned(), depth, stamp(root, dir)))
            .collect();
        let mut watch = Watch::new(folders, &[]);
        assert!(watch.check(root).is_empty());
        watch
    }

    #[test]
    fn a_secret_file_created_rewritten_or_renamed_into_place_is_seen() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::create_dir(root.join("apps")).unwrap();
        let mut watch = watched(root);

        std::fs::write(root.join("notes.txt"), "rien").unwrap();
        assert!(
            watch.check(root).is_empty(),
            "an ordinary file is not a secret"
        );

        std::fs::write(root.join(".env"), "A=1").unwrap();
        assert_eq!(watch.check(root), [".env"]);
        assert!(
            watch.check(root).is_empty(),
            "once seen, until it changes again"
        );

        std::fs::write(root.join(".env"), "A=12").unwrap();
        assert_eq!(watch.check(root), [".env"]);

        // Renamed from a temporary file: the folder changes, the file is another one.
        std::fs::write(root.join("apps/env.tmp"), "B=2").unwrap();
        std::fs::rename(root.join("apps/env.tmp"), root.join("apps/.env.local")).unwrap();
        assert_eq!(watch.check(root), ["apps/.env.local"]);

        // A new folder, and a secret file in it, in the same check.
        std::fs::create_dir_all(root.join("apps/web/config")).unwrap();
        std::fs::write(root.join("apps/web/config/credentials.json"), "{}").unwrap();
        assert_eq!(watch.check(root), ["apps/web/config/credentials.json"]);

        // Too deep for the walk: not watched either.
        std::fs::create_dir_all(root.join("apps/web/config/deep")).unwrap();
        std::fs::write(root.join("apps/web/config/deep/.env"), "C=3").unwrap();
        assert!(watch.check(root).is_empty());

        std::fs::remove_file(root.join(".env")).unwrap();
        assert_eq!(watch.check(root), [".env"], "a removal is a change too");
    }

    #[test]
    fn the_cell_holds_its_output_once_a_secret_file_changed_and_knows_every_value_read() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::create_dir(root.join("apps")).unwrap();
        let mut watch = watched(root);
        let known = vec![];
        let mut cell = CellSecrets::new(root.into(), &mut watch, &known, Default::default());
        assert_eq!(cell.wake_in(), None, "nothing waits");
        assert!(!cell.due());
        cell.push(Stream::Stdout, "before\n");
        assert_eq!(
            cell.wake_in(),
            Some(Duration::ZERO),
            "never looked: due now"
        );
        assert!(cell.due());
        assert!(!cell.look());
        assert_eq!(cell.release(), [(Stream::Stdout, "before\n".to_owned())]);
        assert_eq!(cell.wake_in(), None);

        std::fs::write(root.join(".env"), "TOKEN=Q9wFirst-value-123\n").unwrap();
        cell.push(Stream::Stdout, "first\n");
        assert!(
            cell.wake_in().unwrap() <= MAX_WAIT,
            "within the spacing of the last look"
        );
        assert!(cell.look(), "the value is read at once");
        assert!(cell.release().is_empty(), "held to the end of the cell");
        assert_eq!(cell.wake_in(), None, "no wake for held output");
        assert!(cell.values().mask("Q9wFirst-value-123").is_some());

        // Rewritten, then removed before the end: both values stay known.
        std::fs::write(root.join(".env"), "TOKEN=Q9wSecond-value-456\n").unwrap();
        assert!(cell.look());
        std::fs::remove_file(root.join(".env")).unwrap();
        cell.push(Stream::Stderr, "second\n");
        let (changed, held) = cell.finish();
        assert!(!changed, "nothing left to read");
        assert_eq!(
            held,
            [
                (Stream::Stdout, "first\n".to_owned()),
                (Stream::Stderr, "second\n".to_owned())
            ]
        );
        for value in ["Q9wFirst-value-123", "Q9wSecond-value-456"] {
            assert!(cell.values().mask(value).is_some());
        }
        let (touched, own, _, seen) = cell.into_parts();
        assert_eq!(touched, [".env"]);
        assert!(own.is_empty(), "the cell's code names no file");
        assert_eq!(seen.len(), 1);
        assert_eq!(seen[0].1.len(), 2);
    }

    /// A cell owns the file it names and makes; not a copy of the user's, nor what it writes
    /// without naming it.
    #[test]
    fn a_cell_owns_the_secret_file_it_names_unless_it_holds_a_value_of_the_users() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::create_dir(root.join("apps")).unwrap();
        let theirs = "TOKEN=Zx9the-key-of-the-user\n";
        std::fs::write(root.join(".env.local"), theirs).unwrap();
        let known = vec![(
            ".env.local".to_owned(),
            vec!["Zx9the-key-of-the-user".to_owned()],
        )];
        for (named, text, own) in [
            (vec!["/.env"], "TOKEN=Zx9made-by-the-cell-1\n", true),
            (vec!["/.env"], theirs, false),
            (vec![], "TOKEN=Zx9made-by-the-cell-2\n", false),
        ] {
            let _ = std::fs::remove_file(root.join("apps/.env"));
            let mut watch = Watch::new(
                [("", 0), ("apps", 1)]
                    .map(|(folder, depth)| (folder.to_owned(), depth, stamp(root, folder)))
                    .into(),
                &[".env.local".to_owned()],
            );
            watch.check(root);
            let named = named.into_iter().map(str::to_owned).collect();
            let mut cell = CellSecrets::new(root.into(), &mut watch, &known, Default::default())
                .naming(vec![], named, true);
            std::fs::write(root.join("apps/.env"), text).unwrap();
            cell.finish();
            assert_eq!(cell.is_own("apps/.env"), own, "{text}");
            assert!(!cell.is_own(".env.local"));
        }
    }

    /// What one look costs per chunk of output, for a repository's usual tree
    /// and a large one. Measured with
    /// `cargo test --release -p orcharness-kernel-core a_look_per_chunk -- --nocapture`.
    #[test]
    fn a_look_per_chunk_stays_cheap() {
        for (top, sub) in [(10, 15), (40, 50)] {
            let dir = tempfile::tempdir().unwrap();
            let root = dir.path();
            for a in 0..top {
                for b in 0..sub {
                    std::fs::create_dir_all(root.join(format!("d{a}/e{b}"))).unwrap();
                }
            }
            std::fs::write(root.join(".env"), "TOKEN=Q9wSome-value-123\n").unwrap();
            let walked = super::super::secrets::walk(root);
            let folders = walked.dirs.len();
            let mut watch = Watch::new(walked.dirs, &walked.files);
            watch.check(root);
            let runs = 200;
            let started = std::time::Instant::now();
            for _ in 0..runs {
                assert!(watch.check(root).is_empty());
            }
            let each = started.elapsed() / runs;
            println!("{folders} folders, 1 file: {each:?} per look");
            // One stamp per folder is one metadata call. NTFS answers one in about 25 µs
            // (30/11/2026, Windows 11, Defender on: 2041 folders took 62 ms per look in
            // release, 47 ms through GetFileAttributesExW), several times the cost of an
            // lstat on macOS or Linux.
            let bound = if cfg!(windows) { 150 } else { 50 };
            assert!(each.as_millis() < bound, "{each:?}");
        }
    }

    /// Without a change number (a volume with no change journal), a recently changed secret
    /// file is reported again until its time is old enough to vouch for it: never missed.
    #[cfg(windows)]
    #[test]
    fn a_recent_file_without_change_number_is_unsure_and_a_folder_always_is() {
        let now = Some(SystemTime::now());
        let file = |usn| Stamp {
            modified: now,
            len: 1,
            dir: false,
            link: false,
            created: 0,
            usn,
        };
        assert!(racy(Some(&file(None))));
        assert!(!racy(Some(&file(Some(7)))));
        let folder = Stamp {
            dir: true,
            ..file(None)
        };
        assert!(racy(Some(&folder)));
        let old = Stamp {
            modified: Some(SystemTime::now() - Duration::from_secs(5)),
            ..file(None)
        };
        assert!(!racy(Some(&old)));
        assert!(!racy(None));
    }

    /// True when this volume gives change numbers: without them a recently changed secret
    /// file is reported again on purpose, so an exact list of changes cannot be expected.
    fn exact(root: &Path) -> bool {
        #[cfg(windows)]
        {
            let probe = root.join(".probe-usn");
            std::fs::write(&probe, "x").unwrap();
            let exact = orcharness_kernel_platform::change_number(&probe).is_some();
            std::fs::remove_file(probe).unwrap();
            exact
        }
        #[cfg(not(windows))]
        {
            let _ = root;
            true
        }
    }

    /// `changed` holds `expected`, and nothing else where the volume allows an exact list.
    #[track_caller]
    fn seen(exact: bool, changed: Vec<String>, expected: &[&str]) {
        if exact {
            assert_eq!(changed, expected);
        } else {
            for path in expected {
                assert!(
                    changed.iter().any(|c| c == path),
                    "{path} missing from {changed:?}"
                );
            }
        }
    }

    /// Writes closer together than a clock tick (Windows stamps a write with its tick,
    /// about 15 ms): every same-size rewrite, every creation is still seen.
    #[test]
    fn writes_within_one_clock_tick_are_all_seen() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::create_dir(root.join("apps")).unwrap();
        let mut watch = watched(root);
        let exact = exact(root);
        std::fs::write(root.join(".env"), "A=0").unwrap();
        seen(exact, watch.check(root), &[".env"]);
        for i in 1..200 {
            std::fs::write(root.join(".env"), format!("A={}", i % 10)).unwrap();
            seen(exact, watch.check(root), &[".env"]);
        }
        // Under `MAX_FILES` with `.env`: past it, a file is not followed, only reported.
        for i in 0..MAX_FILES - 1 {
            let name = format!("apps/.env.n{i}");
            std::fs::write(root.join(&name), "B=1").unwrap();
            seen(exact, watch.check(root), &[name.as_str()]);
        }
    }

    #[test]
    fn a_write_file_of_a_secret_file_is_known_before_it_runs() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::create_dir(root.join("apps")).unwrap();
        let mut watch = watched(root);
        let known = vec![];
        let mut cell = CellSecrets::new(root.into(), &mut watch, &known, Default::default());
        assert!(cell.written("apps/.env", "API_KEY=Kx7-written-by-the-host\n"));
        assert!(cell.values().mask("Kx7-written-by-the-host").is_some());
        cell.push(Stream::Stdout, "held\n");
        assert!(cell.release().is_empty(), "held to the end of the cell");
        assert!(!cell.written("apps/.env", "API_KEY=Kx7-written-by-the-host\n"));
    }
}
