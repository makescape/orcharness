//! The secret values of a task's folder (DEV-ESC-84): its files marked secret
//! ([`crate::taint::is_secret_path`]), read by the host outside the kernel and
//! without following a link, and their values kept in the harness's memory to
//! mask in everything that reaches the model and the journal
//! ([`crate::secret_values`]).
//!
//! The files are found by a bounded walk when the task opens and before each
//! turn; those known are read again before each cell, and a secret file a cell
//! changed is read after it: the kernel can rewrite `.env`. While a cell runs,
//! the folders of the walk and the files are watched ([`super::secret_watch`]):
//! a secret file written during the cell is read before its output is
//! published. Values change only when a file's sha256 does. `secrets.read`
//! journals the files and how many values each gave, never a value.
//!
//! A secret file the task made itself ([`SecretFiles::own`]) is masked like any other and
//! taints nothing: a cell that named it created it, and its content is what that cell, or
//! a later one that named it, left. Changed by anything else (the user puts a real key in
//! it), it is the user's from then on. Kept in memory only: a task opened again takes
//! every file it finds for the user's.
use super::fs::{list_beneath, read_beneath, EntryKind};
use super::secret_watch::{stamp, CellSecrets, Stamp, Watch};
use super::{Harness, HarnessError, Task};
use crate::secret_values::{parse, SecretValues};
use crate::taint::{is_secret_path, may_name};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{Arc, MutexGuard, OnceLock};

/// Folders walked below the root: `.env`, `apps/web/.env`, `deploy/prod/app/.env`.
/// A secret file deeper than that is not known.
pub(super) const MAX_DEPTH: usize = 3;
/// Entries listed by one walk, folders together: a few milliseconds. Beyond,
/// the walk stops and `secrets.read` says so (`cut`).
pub(super) const MAX_ENTRIES: usize = 20_000;
/// Secret files read for one task.
pub(super) const MAX_FILES: usize = 32;
/// Bytes read of one file: a `.env` or a key is far smaller.
pub(super) const MAX_FILE_BYTES: u64 = 64 * 1024;
/// Folders of dependencies, builds, caches and virtual environments: nobody's
/// secrets, and most of the entries of a repository.
pub(super) const SKIPPED: &[&str] = &[
    ".git",
    "node_modules",
    "target",
    ".venv",
    "venv",
    ".env",
    ".direnv",
    "__pycache__",
    ".tox",
    ".mypy_cache",
    ".pytest_cache",
    "dist",
    "build",
    ".next",
    ".cache",
    ".gradle",
    "vendor",
];

/// The local config of an in-place clone, without following a worktree's gitdir.
const GIT_CONFIG: &str = ".git/config";

/// What a task knows of its secret files.
#[derive(Default)]
pub(super) struct SecretFiles {
    /// Each file read, relative to the task's folder, with the sha256 of what was read.
    files: Vec<(String, [u8; 32])>,
    /// Those of `files` the task made itself, with the sha256 it left.
    own: Vec<(String, [u8; 32])>,
    /// Those a cell of the task changed last, whatever it knew of it, with that sha256.
    left: Vec<(String, [u8; 32])>,
    /// The last walk stopped at its bounds.
    cut: bool,
    /// The values of each file as read.
    found: Vec<(String, Vec<String>)>,
    /// Values the host gave for the task (an instance's API key), by source: no file
    /// holds them, and no walk forgets them ([`Harness::add_known_secrets`]).
    provided: Vec<(String, Vec<String>)>,
    /// `found` then `provided`: what `values` is built from.
    known: Vec<(String, Vec<String>)>,
    values: OnceLock<Arc<SecretValues>>,
    /// The folders of the last walk and the secret files, as last seen.
    watch: Watch,
}

impl std::fmt::Debug for SecretFiles {
    /// Never the values.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SecretFiles")
            .field("files", &self.files)
            .field("cut", &self.cut)
            .field(
                "provided",
                &self.provided.iter().map(|(s, _)| s).collect::<Vec<_>>(),
            )
            .field("values", &self.values)
            .finish()
    }
}

/// The secret files of a task as a cell found them: what its kernel opens or spawns is
/// judged against them while it runs ([`SecretFiles::view`]), its own changes during the
/// cell aside ([`CellSecrets::is_own`]).
#[derive(Debug, Clone)]
pub(super) struct SecretView {
    /// The task's folder, resolved.
    root: PathBuf,
    /// The task's own files, resolved.
    own: Vec<PathBuf>,
}

/// The arguments and the folder of an `audit.spawn` report (`worktree` when it has none).
pub(super) fn audit_spawn(params: &Value, worktree: &Path) -> (Vec<String>, PathBuf, bool) {
    let args = params["args"]
        .as_array()
        .map(|args| {
            args.iter()
                .filter_map(|arg| arg.as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default();
    let cwd = params["cwd"]
        .as_str()
        .map_or_else(|| worktree.to_owned(), PathBuf::from);
    (args, cwd, params["shell"] == true)
}

/// Where a command run in `cwd` finds `name`: from the home for `~` and `~/…`.
pub(super) fn resolve(cwd: &Path, name: &str) -> PathBuf {
    let home = orcharness_kernel_platform::home_dir;
    match (name == "~", name.strip_prefix("~/")) {
        (true, _) => home().unwrap_or_else(|| cwd.to_owned()),
        (false, Some(rest)) => home().map_or_else(|| cwd.join(name), |home| home.join(rest)),
        (false, None) => cwd.join(name),
    }
}

impl SecretView {
    /// The source a read of `path` (absolute, as the kernel opened it) taints the task with:
    /// a file marked secret that exists and is not the task's own, named relative to the
    /// task's folder, from the home (`~/…`) or in full.
    pub fn opened(&self, path: &Path) -> Option<String> {
        if !is_secret_path(&path.to_string_lossy()) || std::fs::symlink_metadata(path).is_err() {
            return None;
        }
        let real = orcharness_kernel_platform::canonicalize(path).ok()?;
        (!self.own.contains(&real)).then(|| self.shown(&real))
    }

    /// The sources what the kernel's audit hook reported taints the task with: a file it
    /// opened to read, or one a command it started reads, resolved in that command's folder
    /// when it starts ([`orcharness_kernel_python::ExecHandler::on_audit`]). A command
    /// cannot read a file that does not exist yet: no other file of that name counts.
    pub fn audited(&self, method: &str, params: &Value, worktree: &Path) -> Vec<String> {
        match method {
            "audit.open" if params["read"] == true => params["path"]
                .as_str()
                .and_then(|path| self.opened(Path::new(path)))
                .into_iter()
                .collect(),
            "audit.spawn" => {
                let (args, cwd, shell) = audit_spawn(params, worktree);
                let mut found: Vec<String> = Vec::new();
                for operand in crate::taint::spawned_operands(&args, shell) {
                    if !operand.read {
                        continue;
                    }
                    let dir = resolve(&cwd, &operand.dir);
                    let paths = match operand.pattern {
                        true => crate::taint::expand(&dir, &operand.name),
                        false => vec![resolve(&dir, &operand.name)],
                    };
                    for source in paths.iter().filter_map(|path| self.opened(path)) {
                        if !found.contains(&source) {
                            found.push(source);
                        }
                    }
                }
                found
            }
            _ => Vec::new(),
        }
    }

    /// `path` relative to the task's folder, when it lies there, whether it exists or not.
    pub fn relative(&self, path: &Path) -> Option<String> {
        let real = orcharness_kernel_platform::canonicalize(path)
            .ok()
            .or_else(|| {
                let parent = orcharness_kernel_platform::canonicalize(path.parent()?).ok()?;
                Some(parent.join(path.file_name()?))
            })?;
        let inside = real.strip_prefix(&self.root).ok()?;
        let parts: Vec<_> = inside.iter().map(|part| part.to_string_lossy()).collect();
        (!parts.is_empty()).then(|| parts.join("/"))
    }

    /// How a source names `real`: relative to the task's folder, beside it (`../x/.env`),
    /// in the home (`~/.aws/credentials`), else in full.
    fn shown(&self, real: &Path) -> String {
        if let Some(inside) = self.relative(real) {
            return inside;
        }
        let home = orcharness_kernel_platform::home_dir()
            .and_then(|home| orcharness_kernel_platform::canonicalize(home).ok());
        let joined = |rest: &Path| {
            let parts: Vec<_> = rest.iter().map(|part| part.to_string_lossy()).collect();
            parts.join("/")
        };
        // Beside the folder, never from the home itself nor from `/`.
        let parent = self
            .root
            .parent()
            .filter(|parent| parent.parent().is_some() && Some(*parent) != home.as_deref());
        if let Some(beside) = parent.and_then(|parent| real.strip_prefix(parent).ok()) {
            return format!("../{}", joined(beside));
        }
        match home
            .as_deref()
            .and_then(|home| real.strip_prefix(home).ok())
        {
            Some(rest) => format!("~/{}", joined(rest)),
            None => real.to_string_lossy().into_owned(),
        }
    }
}

impl SecretFiles {
    pub fn values(&self) -> Arc<SecretValues> {
        Arc::clone(
            self.values
                .get_or_init(|| Arc::new(SecretValues::for_task(&self.known))),
        )
    }

    /// What a cell running in `root` watches and reads of these files. `named`: the files
    /// marked secret its code names, the only ones it can make its own.
    pub fn cell(&mut self, root: PathBuf, named: Vec<String>) -> CellSecrets<'_> {
        let values = self.values();
        let own = self.own.iter().map(|(path, _)| path.clone()).collect();
        let whole = !self.cut && self.files.len() < MAX_FILES;
        CellSecrets::new(root, &mut self.watch, &self.known, values).naming(own, named, whole)
    }

    /// The files that changed since the task left them are the user's again. Before each
    /// cell, once they are read.
    pub fn settle_own(&mut self) {
        let (files, before) = (&self.files, self.own.len());
        self.own.retain(|own| files.contains(own));
        if self.own.len() != before {
            self.rebuild();
        }
    }

    /// After a cell and the reading of what it changed: `own`, among `touched`, are the
    /// task's, as they are now; `by_cell`, those the cell changed itself, as it left them.
    /// A change the cell cannot be said to have made (the user editing `.env` meanwhile) is
    /// nobody's: the file is protected again. `by_user`: it ran a command of the user.
    pub fn keep_own(
        &mut self,
        touched: &[String],
        own: &[String],
        by_cell: &[String],
        by_user: bool,
    ) {
        if touched.is_empty() {
            return;
        }
        for (kept, made) in [(&mut self.own, own), (&mut self.left, by_cell)] {
            kept.retain(|(path, _)| !touched.contains(path));
            let made = self.files.iter().filter(|(path, _)| made.contains(path));
            kept.extend(made.filter(|_| !by_user).cloned());
        }
        self.rebuild();
    }

    /// Whether the task made the secret file `path` and nothing else changed it.
    pub fn is_own(&self, path: &str) -> bool {
        self.own.iter().any(|(own, _)| own == path)
    }

    /// Whether a cell of the task was the last to change the secret file `path`.
    pub fn left_by_task(&self, path: &str) -> bool {
        self.left
            .iter()
            .any(|left| left.0 == path && self.files.contains(left))
    }

    /// Whether `name`, a file marked secret that a cell's code names, may be one the task
    /// did not make: it is there as written, or another folder of `root` holds one of that
    /// name. `wide`: the kernel also reads outside `root`, or not every file is known, and
    /// a name that is not one of the task's own files counts, wherever it may be.
    pub fn foreign(&self, root: &Path, name: &str, wide: bool) -> bool {
        let written = match (
            name.strip_prefix("~/"),
            orcharness_kernel_platform::home_dir(),
        ) {
            (Some(rest), Some(home)) => home.join(rest),
            _ => root.join(name),
        };
        match std::fs::symlink_metadata(&written) {
            Ok(_) => {
                let real = orcharness_kernel_platform::canonicalize(&written);
                let own = |path: &String| {
                    let own = orcharness_kernel_platform::canonicalize(root.join(path));
                    matches!((&real, own), (Ok(real), Ok(own)) if *real == own)
                };
                if !self.own.iter().any(|(path, _)| own(path)) {
                    return true;
                }
                // The task's where it is written; a cell that changed folder reads another of
                // that name all the same (`shop/.env` of the user): looked for below.
            }
            Err(error)
                if !matches!(
                    error.kind(),
                    std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
                ) =>
            {
                return true
            }
            Err(_) => {}
        }
        let named = |(path, _): &&(String, [u8; 32])| may_name(name, path, true);
        let (own, others): (Vec<_>, Vec<_>) = self
            .files
            .iter()
            .filter(named)
            .partition(|(path, _)| self.is_own(path));
        // Not every file known (the walk stopped at its limit): another of that name may be
        // the one read, the task's own beside it or not.
        !others.is_empty() || self.cut || (own.is_empty() && wide)
    }

    /// What a cell's kernel needs of these files while it runs, to judge what its audit hook
    /// reports ([`SecretView`]).
    pub fn view(&self, root: &Path) -> SecretView {
        let canonical = |path: &Path| {
            orcharness_kernel_platform::canonicalize(path).unwrap_or_else(|_| path.to_owned())
        };
        SecretView {
            root: canonical(root),
            own: self
                .own
                .iter()
                .map(|(path, _)| canonical(&root.join(path)))
                .collect(),
        }
    }

    /// These values and `seen`, read while a cell ran: a value a cell wrote,
    /// printed, then removed or replaced is masked all the same.
    pub fn values_with(&self, seen: &[(String, Vec<String>)]) -> Arc<SecretValues> {
        if seen.is_empty() {
            return self.values();
        }
        Arc::new(with_seen(&self.known, seen))
    }

    /// Builds `known` and `values` again from `found` and `provided`. The task's own files
    /// come last: a value the user's file holds too is named after the user's.
    fn rebuild(&mut self) {
        let (own, theirs): (Vec<_>, Vec<_>) =
            self.found.iter().partition(|(path, _)| self.is_own(path));
        self.known = theirs
            .into_iter()
            .chain(&self.provided)
            .chain(own)
            .cloned()
            .collect();
        self.values.take();
    }
}

/// The values of `found` and of `seen` together.
pub(super) fn with_seen(
    found: &[(String, Vec<String>)],
    seen: &[(String, Vec<String>)],
) -> SecretValues {
    let all: Vec<(String, Vec<String>)> = found.iter().chain(seen).cloned().collect();
    SecretValues::for_task(&all)
}

/// Which files [`Harness::refresh_secrets`] reads.
pub(super) enum Look<'a> {
    /// Walk the task's folder.
    Walk,
    /// Those already known.
    Known,
    /// Those known and the secret ones of these paths, which a cell changed.
    Changed(&'a [String]),
}

impl Harness {
    /// Reads the task's secret files again and, when one changed, its values.
    pub(super) fn refresh_secrets(
        &self,
        task: &mut Task,
        look: Look<'_>,
    ) -> Result<(), HarnessError> {
        let root = task.kernel.config.worktree.clone();
        let mut paths: Vec<String> = task.secrets.files.iter().map(|(p, _)| p.clone()).collect();
        let mut cut = task.secrets.cut;
        let add = |paths: &mut Vec<String>, path: &String| {
            if is_secret_path(path) && !paths.contains(path) && paths.len() < MAX_FILES {
                paths.push(path.clone());
            }
        };
        match look {
            Look::Walk => {
                let walked = walk(&root);
                (paths, cut) = (walked.files, walked.cut);
                task.secrets.watch = Watch::new(walked.dirs, &paths);
                // The files stamped before they are read.
                task.secrets.watch.check(&root);
            }
            // Those known, and a secret file created since the last look.
            Look::Known => {
                for path in task.secrets.watch.check(&root) {
                    add(&mut paths, &path);
                }
            }
            Look::Changed(changed) => {
                let before = paths.len();
                for path in changed {
                    add(&mut paths, path);
                }
                if paths.len() == before {
                    return self.refresh_secrets(task, Look::Known);
                }
                for path in &paths[before..] {
                    task.secrets.watch.track(path);
                }
            }
        }
        let read: Vec<(String, [u8; 32], Vec<String>)> = paths
            .iter()
            .map(String::as_str)
            .filter(|path| *path != GIT_CONFIG)
            .chain(std::iter::once(GIT_CONFIG))
            .filter_map(|path| read(&root, path))
            .collect();
        let files: Vec<(String, [u8; 32])> = read
            .iter()
            .map(|(path, digest, _)| (path.clone(), *digest))
            .collect();
        if files == task.secrets.files && cut == task.secrets.cut {
            return Ok(());
        }
        let found: Vec<(String, Vec<String>)> = read
            .into_iter()
            .map(|(path, _, values)| (path, values))
            .collect();
        let had_files = !task.secrets.files.is_empty();
        let secrets = &mut task.secrets;
        (secrets.files, secrets.cut, secrets.found) = (files, cut, found);
        secrets.rebuild();
        // In use before it is journaled: a journal that fails leaves the values masked.
        self.use_secret_values(&task.id, task.secrets.values());
        let found = &task.secrets.found;
        if had_files || !found.is_empty() || cut {
            let files: Vec<Value> = found
                .iter()
                .map(|(path, values)| json!({ "path": path, "values": values.len() }))
                .collect();
            let turn = (task.turn > 0).then_some(task.turn);
            self.record(
                &task.id,
                turn,
                "secrets.read",
                json!({ "files": files, "cut": cut }),
            )?;
        }
        Ok(())
    }

    /// Values the host knows are secret for this task, though no file of its folder
    /// holds them: the API key its engine gets from the machine's vault. From now on,
    /// for the task's life in this harness, they are masked like the values of its
    /// secret files, in every form, in every event and in what reaches the model, and
    /// a masking taints the task, naming `source` (a variable's name) as its file.
    /// Given again with the same `source`, the values add up: a rotated key stays
    /// masked. Call it before the engine starts, at every opening of the task: the
    /// values live in memory only, never journaled. A value shorter than 8 bytes has no
    /// form long enough to mask and is refused.
    pub fn add_known_secrets<'a, I>(
        &self,
        task: &mut Task,
        source: &str,
        values: I,
    ) -> Result<(), HarnessError>
    where
        I: IntoIterator<Item = &'a crate::engine_env::SecretValue>,
    {
        let values: Vec<String> = values.into_iter().map(|v| v.expose().to_owned()).collect();
        if values
            .iter()
            .any(|v| v.chars().count() < crate::secret_values::forms::MIN_FORM_CHARS)
        {
            return Err(HarnessError::Engine(crate::engine::EngineError(format!(
                "secret value of {source} too short to be masked"
            ))));
        }
        let provided = &mut task.secrets.provided;
        match provided.iter_mut().find(|(s, _)| s == source) {
            Some((_, known)) => {
                for value in values {
                    if !known.contains(&value) {
                        known.push(value);
                    }
                }
            }
            None => provided.push((source.to_owned(), values)),
        }
        task.secrets.rebuild();
        self.use_secret_values(&task.id, task.secrets.values());
        Ok(())
    }

    /// The values masked in every event journaled under `task_id`; `None` without any.
    pub(super) fn secret_values(&self, task_id: &str) -> Option<Arc<SecretValues>> {
        self.secret_registry().get(task_id).cloned()
    }

    /// The values of every task open now.
    pub(super) fn open_secret_values(&self) -> Vec<Arc<SecretValues>> {
        self.secret_registry().values().cloned().collect()
    }

    /// The values masked in every event journaled under `task_id` from now on.
    /// A cell that wrote a secret file sets them before `secrets.read` is journaled.
    pub(super) fn use_secret_values(&self, task_id: &str, values: Arc<SecretValues>) {
        let mut registry = self.secret_registry();
        if values.is_empty() {
            registry.remove(task_id);
        } else {
            registry.insert(task_id.to_owned(), values);
        }
    }

    /// The task is closed or deleted: its values leave the harness's memory.
    pub(super) fn forget_secrets(&self, task_id: &str) {
        self.secret_registry().remove(task_id);
    }

    fn secret_registry(&self) -> MutexGuard<'_, HashMap<String, Arc<SecretValues>>> {
        self.secrets.lock().unwrap_or_else(|p| p.into_inner())
    }
}

/// What a walk found.
pub(super) struct Walked {
    /// The secret files, breadth first.
    pub files: Vec<String>,
    /// Each folder listed, its depth and its stamp, taken before it was listed.
    pub dirs: Vec<(String, usize, Option<Stamp>)>,
    /// The walk stopped at its bounds.
    pub cut: bool,
}

/// The secret files of `root`, breadth first, the folders listed, and whether
/// the walk stopped at its bounds.
pub(super) fn walk(root: &Path) -> Walked {
    walk_with(root, false).expect("only a strict walk fails")
}

/// The values of every secret file of `root`, for a task that is not open here (a
/// worker of an earlier launch, DEV-ESC-115): a folder that cannot be listed, or a
/// secret file that cannot be read whole, is an error, never a value left unmasked.
/// Within the same bounds as an open task's walk. Also for a note the user writes while no
/// session of its project is open ([`super::memory`]).
pub(super) fn values_strict(root: &Path) -> Result<Vec<(String, Vec<String>)>, String> {
    let walked = walk_with(root, true)?;
    walked
        .files
        .iter()
        .map(|path| {
            let (bytes, cut) = read_beneath(root, path, MAX_FILE_BYTES)
                .map_err(|e| format!("{path} cannot be read: {e}"))?;
            if cut {
                return Err(format!(
                    "{path} is over {MAX_FILE_BYTES} bytes and cannot be read whole"
                ));
            }
            let values = match std::str::from_utf8(&bytes) {
                Ok(text) => parse::values_of(path, text),
                Err(_) => Vec::new(),
            };
            Ok((path.clone(), values))
        })
        .collect()
}

/// The passwords in the addresses of the remotes of the repository at `root`.
pub(super) fn remote_passwords(root: &Path) -> Option<(String, Vec<String>)> {
    read(root, GIT_CONFIG).map(|(path, _, values)| (path, values))
}

/// [`walk`]; `strict`, a folder that cannot be listed stops it with an error instead
/// of being passed over.
fn walk_with(root: &Path, strict: bool) -> Result<Walked, String> {
    let mut walked = Walked {
        files: Vec::new(),
        dirs: Vec::new(),
        cut: true,
    };
    let mut folders = VecDeque::from([(String::new(), 0)]);
    let mut listed = 0;
    while let Some((folder, depth)) = folders.pop_front() {
        // Before the listing: what changes after it changes the stamp too.
        let stamped = stamp(root, &folder);
        // A folder that cannot be listed (a link swapped in, rights) is passed over.
        let (mut entries, more) = match list_beneath(root, &folder, MAX_ENTRIES - listed) {
            Ok(listed) => listed,
            Err(error) if strict => {
                return Err(format!("the folder `{folder}` cannot be listed: {error}"))
            }
            Err(_) => continue,
        };
        walked.dirs.push((folder.clone(), depth, stamped));
        listed += entries.len();
        entries.sort_by(|a, b| a.name.cmp(&b.name));
        for entry in entries {
            let path = match folder.as_str() {
                "" => entry.name.clone(),
                folder => format!("{folder}/{}", entry.name),
            };
            match entry.kind {
                EntryKind::File if is_secret_path(&path) => {
                    if walked.files.len() == MAX_FILES {
                        return Ok(walked);
                    }
                    walked.files.push(path);
                }
                EntryKind::Dir if depth < MAX_DEPTH && !SKIPPED.contains(&entry.name.as_str()) => {
                    folders.push_back((path, depth + 1));
                }
                _ => {}
            }
        }
        if more || listed >= MAX_ENTRIES {
            return Ok(walked);
        }
    }
    walked.cut = false;
    Ok(walked)
}

/// Read whole for its digest only: a secret file larger is never the task's own.
const MAX_DIGEST_BYTES: u64 = 8 * 1024 * 1024;

/// The sha256 of `path` and its values; `None` when it is gone, a link or unreadable.
/// A file that is not text (`.p12`, `.jks`) has no value to read.
pub(super) fn read(root: &Path, path: &str) -> Option<(String, [u8; 32], Vec<String>)> {
    let (bytes, cut) = read_beneath(root, path, MAX_FILE_BYTES).ok()?;
    let digest: [u8; 32] = match cut {
        false => Sha256::digest(&bytes).into(),
        // The digest says whether the task left the file as it was (`own`, `left`): of the
        // whole file. Past `MAX_DIGEST_BYTES`, a digest no other read gives: never the
        // task's, always protected again.
        true => match read_beneath(root, path, MAX_DIGEST_BYTES).ok()? {
            (whole, false) => Sha256::digest(&whole).into(),
            (_, true) => {
                static READS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
                let read = READS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                Sha256::digest(format!("{path} too large to own, read {read}")).into()
            }
        },
    };
    let values = match std::str::from_utf8(&bytes) {
        Ok(text) if path == GIT_CONFIG => {
            orcharness_kernel_store::redact::url_password_ranges(text)
                .map(|range| text[range].to_owned())
                .collect()
        }
        Ok(text) => parse::values_of(path, text),
        Err(_) => Vec::new(),
    };
    if path == GIT_CONFIG && values.is_empty() {
        return None;
    }
    Some((path.to_owned(), digest, values))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[cfg(unix)]
    #[ignore = "set ORCHARNESS_MASK_HOST=1 with the login environment of the real account"]
    fn real_directory_listing_hides_the_local_owner() {
        use std::process::Command;

        assert_eq!(std::env::var("ORCHARNESS_MASK_HOST").as_deref(), Ok("1"));
        let id = Command::new("id").arg("-un").output().unwrap();
        assert!(id.status.success());
        let login = std::str::from_utf8(&id.stdout).unwrap().trim();
        assert!(!login.is_empty());
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("app.py"), "pass\n").unwrap();
        let ls = Command::new("ls")
            .current_dir(dir.path())
            .args(["-l", "app.py"])
            .output()
            .unwrap();
        assert!(ls.status.success());
        let listing = std::str::from_utf8(&ls.stdout).unwrap();
        assert!(listing.contains(login));
        let clean = SecretFiles::default().values().sanitize(listing).text;
        assert!(clean.contains("app.py") && !clean.contains(login));
    }

    #[test]
    fn local_identity_is_masked_in_opted_in_tool_results() {
        // Keep the runner's identity and environment out of the test data.
        if std::env::var("USER").as_deref() != Ok("noya")
            || std::env::var("ORCHARNESS_MASK_HOST").as_deref() != Ok("1")
        {
            let status = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", std::thread::current().name().unwrap()])
                .env("USER", "noya")
                .env("LOGNAME", "noya")
                .env("HOME", "/home/noya")
                .env("EMAIL", "test@example.invalid")
                .env("ORCHARNESS_MASK_HOST", "1")
                .status()
                .unwrap();
            assert!(status.success());
            return;
        }
        let line = "-rw-r--r-- 1 noya staff 40 app.py\n/home/noya test@example.invalid";
        let mut files = SecretFiles::default();
        let safe = files.values().sanitize(line);
        assert!(safe.text.contains("app.py") && !safe.text.contains("noya"));
        assert!(!safe.text.contains("/home") && !safe.text.contains("@example"));
        let mut stream = crate::secret_values::StreamMasker::default();
        let (mut text, _) = stream.push(&files.values(), 0, "1 no");
        text.push_str(&stream.push(&files.values(), 0, "ya staff").0);
        for (_, tail, _) in stream.finish(&files.values()) {
            text.push_str(&tail);
        }
        assert!(!text.contains("noya"));
        files
            .provided
            .push(("source".into(), vec!["fixture-value".into()]));
        files.rebuild();
        for values in [
            files.values(),
            files.values_with(&[("a".into(), vec!["seen-value".into()])]),
        ] {
            let safe = values.sanitize("noya fixture-value");
            assert!(!safe.text.contains("noya") && !safe.text.contains("fixture-value"));
        }
    }

    #[test]
    fn the_walk_finds_secret_files_within_its_bounds() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let write = |path: &str| {
            let path = root.join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, "TOKEN=abcdefgh12345678\n").unwrap();
        };
        write(".env");
        write(".env.example");
        write("apps/web/.env.local");
        write("a/b/c/.npmrc");
        write("a/b/c/d/.env");
        write("node_modules/pkg/.env");
        write(".venv/lib/.env");
        write("src/main.rs");
        let walked = walk(root);
        // Breadth first: the shallowest first.
        assert_eq!(
            walked.files,
            [".env", "apps/web/.env.local", "a/b/c/.npmrc"]
        );
        assert!(!walked.cut);
        // The folders a cell's writes are watched in, each stamped.
        let dirs: Vec<(&str, usize)> = walked
            .dirs
            .iter()
            .map(|(dir, depth, stamp)| {
                assert!(stamp.is_some());
                (dir.as_str(), *depth)
            })
            .collect();
        assert_eq!(
            dirs,
            [
                ("", 0),
                ("a", 1),
                ("apps", 1),
                ("src", 1),
                ("a/b", 2),
                ("apps/web", 2),
                ("a/b/c", 3)
            ]
        );
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(root.join(".env"), root.join(".env.linked")).unwrap();
            assert_eq!(walk(root).files.len(), 3, "a link is never read");
            assert!(read(root, ".env.linked").is_none());
        }
        let (path, _, values) = read(root, ".env").unwrap();
        assert_eq!((path.as_str(), values.len()), (".env", 1));
    }

    #[test]
    fn in_place_git_config_supplies_only_remote_url_passwords() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join(".git")).unwrap();
        std::fs::write(
            dir.path().join(GIT_CONFIG),
            "[remote \"origin\"]\n  url = https://u:test-remote-password@host/repo\n  pushurl = user@host:r/path.git\n",
        )
        .unwrap();
        let (_, _, values) = read(dir.path(), GIT_CONFIG).unwrap();
        assert_eq!(values, ["test-remote-password"]);
    }

    /// DEV-ESC-84 for a value no file holds: an instance's API key, given by the host.
    #[test]
    fn a_value_the_host_gives_is_masked_everywhere_and_taints() {
        use crate::engine::{EngineStep, ScriptedEngine};
        use crate::engine_env::SecretValue;
        use crate::harness::{HarnessConfig, NullSink};
        use crate::permissions::{Decision, StaticApprover};
        use crate::taint::TaintSource;
        if orcharness_kernel_sandbox::testing::backend_or_skip().is_none()
            || orcharness_kernel_python::find_python().is_none()
        {
            return;
        }
        // Fake, and of no known token format: only its registration makes it secret.
        const KEY: &str = "fake-instance-key-Q7w9Zr2Lp4";
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        let git = |args: &[&str]| {
            let status = std::process::Command::new("git")
                .args(args)
                .current_dir(&repo)
                .env("GIT_AUTHOR_NAME", "t")
                .env("GIT_AUTHOR_EMAIL", "t@t")
                .env("GIT_COMMITTER_NAME", "t")
                .env("GIT_COMMITTER_EMAIL", "t@t")
                .status()
                .unwrap();
            assert!(status.success(), "{args:?}");
        };
        git(&["init", "-q", "-b", "main"]);
        // A secret file of its own: its values and the key are masked together.
        std::fs::write(repo.join(".env"), "TOKEN=Tr0ub4dor-and-3-horses\n").unwrap();
        git(&["add", "."]);
        git(&["commit", "-q", "-m", "init"]);
        let harness = Harness::open(
            HarnessConfig::new(dir.path().join("data")),
            Arc::new(StaticApprover(Decision::Allow)),
            Arc::new(NullSink),
        )
        .unwrap();
        let mut task = harness.create_task(&repo, "keyed-1", "HEAD").unwrap();
        let key = SecretValue::new(KEY.into());
        let short = SecretValue::new("short".into());
        assert!(harness
            .add_known_secrets(&mut task, "ANTHROPIC_API_KEY", [&short])
            .is_err());
        harness
            .add_known_secrets(&mut task, "ANTHROPIC_API_KEY", [&key])
            .unwrap();
        let cell = format!(
            "import base64\nk = {KEY:?}\nprint(k)\nprint(k[::-1])\nprint(base64.b64encode(k.encode()).decode())"
        );
        let mut engine = ScriptedEngine::new(vec![
            EngineStep::UseTool {
                id: "cell-1".into(),
                name: "run_code".into(),
                input: serde_json::json!({ "code": "print(open('.env').read())" }),
            },
            EngineStep::UseTool {
                id: "cell-2".into(),
                name: "run_code".into(),
                input: serde_json::json!({ "code": cell }),
            },
            EngineStep::Say {
                text: format!("The key is {KEY}"),
            },
        ]);
        // A turn walks the folder again: the key is not forgotten by it.
        harness.run_turn(&mut task, "Show", &mut engine).unwrap();
        let forms: Vec<String> = task
            .taint()
            .iter()
            .filter_map(|source| match source {
                TaintSource::Masked { file, form, .. } if file == "ANTHROPIC_API_KEY" => {
                    Some(format!("{form:?}"))
                }
                _ => None,
            })
            .collect();
        for form in ["Raw", "Reversed", "Base64"] {
            assert!(forms.iter().any(|f| f.contains(form)), "{form} absent");
        }
        let env_masked = task
            .taint()
            .iter()
            .any(|s| matches!(s, TaintSource::Masked { file, .. } if file == ".env"));
        assert!(env_masked, "the file's values stay masked beside the key");
        let reversed: String = KEY.chars().rev().collect();
        for event in harness.journal().task_events("keyed-1").unwrap() {
            let text = event.payload.to_string();
            // The code of cell 2 names the key itself: masked like the rest.
            assert!(
                !text.contains(KEY) && !text.contains(&reversed),
                "the key in {}",
                event.kind
            );
        }
        // The values never show in `Debug`.
        assert!(!format!("{:?}", task.secrets).contains(KEY));
        harness.close_task(task).unwrap();
    }

    #[test]
    fn a_walk_stops_at_its_bounds_and_says_so() {
        let dir = tempfile::tempdir().unwrap();
        for i in 0..=MAX_FILES {
            let folder = dir.path().join(format!("p{i:02}"));
            std::fs::create_dir_all(&folder).unwrap();
            std::fs::write(folder.join(".env"), "A=b\n").unwrap();
        }
        let walked = walk(dir.path());
        assert_eq!(walked.files.len(), MAX_FILES);
        assert!(walked.cut);
    }
}
