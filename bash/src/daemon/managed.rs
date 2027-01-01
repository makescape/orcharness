//! Opt-in, detached, local Bash checkouts. A check proves the current
//! inventory only. It never grants removal rights or changes session state.
use super::*;
use crate::os::preview::Dir;
use git::{Git, Tree};
use identity::{Checkout, Source};
use orcharness_rpc::files::Kind;
use orcharness_rpc::session::{
    ManagedWorktreeCheck, ManagedWorktreeGuard, ManagedWorktreeReport, ManagedWorktreeStatus,
};
use sha2::{Digest, Sha256};

mod git;
mod identity;
pub(super) mod release;
#[cfg(test)]
mod tests;

type Checked<T> = Result<T, &'static str>;
const BUSY: &str = "busy";
const CHANGED: &str = "changed";
const UNVERIFIED: &str = "unverified";
const UNAVAILABLE: &str = "unavailable";
const TRANSFORMS: &str = "transforms";
const LARGE_TREE: &str = "tooLarge";
const SPECIAL: &str = "special";
const INDEX: &str = "index";
const MODIFIED: &str = "modified";
const UNTRACKED: &str = "untracked";

// Bound aggregate memory even across independent connections.
static READING: Mutex<()> = Mutex::new(());

fn digest(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

pub(super) fn refusal(reason: &str) -> String {
    format!("Managed worktree: {reason}")
}

fn lock(dir: &Dir, create: bool) -> Checked<File> {
    dir.project_lock(create).map_err(|error| {
        if error.kind() == std::io::ErrorKind::WouldBlock {
            BUSY
        } else {
            UNVERIFIED
        }
    })
}

pub(super) fn requested(params: &Value, keyed: bool) -> Result<ManagedWorktreeGuard, String> {
    if !os::preview::SUPPORTED
        || !keyed
        || params["placement"] != "worktree"
        || params["ephemeral"] == true
        || !params["repo"]
            .as_str()
            .is_some_and(|s| Path::new(s).is_absolute())
    {
        return Err(refusal(UNVERIFIED));
    }
    serde_json::from_value(params["managedWorktree"].clone()).map_err(|_| refusal(UNVERIFIED))
}

impl Daemon {
    /// File and comparison RPCs already validate their own inputs and
    /// response freshness. For these checkouts also verify the registration
    /// before and after the read, outside the daemon-wide session lock.
    pub(super) fn managed_for_read(
        &self,
        method: &str,
        params: &Value,
    ) -> Result<Option<Snapshot>, String> {
        if !matches!(
            method,
            "harness_session_folder"
                | "harness_read_file"
                | "harness_list_dir"
                | "harness_changes"
                | "harness_turn_attachments"
                | orcharness_rpc::methods::TURN_CHANGES
                | orcharness_rpc::methods::SET_TURN_RETENTION
        ) {
            return Ok(None);
        }
        let snapshot = {
            let state = self.state.lock().unwrap();
            let Some(id) = params["taskId"].as_str() else {
                return Ok(None);
            };
            let Some(task) = state.sessions.get(id) else {
                return Ok(None);
            };
            let Some(receipt) = task.managed.as_ref() else {
                return Ok(None);
            };
            Snapshot::read(id, task, &self.data, receipt).map_err(refusal)?
        };
        let source = Source::open(&snapshot.origin).map_err(refusal)?;
        snapshot.checkout(&source).map_err(refusal)?;
        Ok(Some(snapshot))
    }

    pub(super) fn managed_probe(&self, params: &Value) -> Value {
        let probe = || {
            let _slot = READING.try_lock().map_err(|_| BUSY)?;
            let path = params["folder"]
                .as_str()
                .map(Path::new)
                .filter(|p| p.is_absolute())
                .ok_or(UNVERIFIED)?;
            let path = path.canonicalize().map_err(|_| UNVERIFIED)?;
            validate_project(&path, &self.data).map_err(|_| UNVERIFIED)?;
            let source = Source::open(&path)?;
            let _reservation = if source.common.absent("termorch-apply.lock") {
                None
            } else {
                Some(lock(&source.common, false)?)
            };
            let git = Git::open(&path, Arc::default())?;
            let guard = source.guard(&git)?;
            git.tree(&guard.head)?;
            if Source::open(&path)?.guard(&git)? != guard {
                return Err(CHANGED);
            }
            Ok(guard)
        };
        match probe() {
            Ok(guard) => json!({"kind":"folder","managedWorktree":guard}),
            Err(reason) => json!({"kind":"folder","managedWorktreeBlocked":reason}),
        }
    }

    pub(super) fn managed_check(&self, params: &Value) -> Answer {
        let request: ManagedWorktreeCheck =
            serde_json::from_value(params.clone()).map_err(|_| refusal(UNVERIFIED))?;
        let current = || {
            let state = self.state.lock().unwrap();
            let task = session(&state, params)?;
            if (task.created, task.created_ms)
                != (request.expected_created, request.expected_created_ms)
            {
                return Err(refusal(CHANGED));
            }
            Ok::<_, String>(Snapshot::of(&state, &request.task_id, task, &self.data))
        };
        let result = current()?.and_then(|snapshot| {
            let _slot = READING.try_lock().map_err(|_| BUSY)?;
            let source = Source::open(&snapshot.origin)?;
            let lock = lock(&source.common, false)?;
            let copy = snapshot.checkout(&source)?;
            let git = Git::open(&source.origin, Arc::default())?;
            let config = source.configuration(&git)?;
            let mut tree = git.tree(&snapshot.base)?;
            git.load(&mut tree)?;
            if tree.digest != snapshot.image {
                return Err(CHANGED);
            }
            verify(&copy, &snapshot.folder, &snapshot.base, &tree, &git)?;
            if config != source.configuration(&git)? {
                return Err(CHANGED);
            }
            source.current(&lock)?;
            snapshot.checkout(&source)?;
            if current().map_err(|_| CHANGED)?? != snapshot {
                return Err(CHANGED);
            }
            Ok((tree.files.len() as u64, tree.bytes as u64))
        });
        let (files, bytes) = result.unwrap_or_default();
        Ok(json!(ManagedWorktreeReport {
            task_id: request.task_id,
            created: request.expected_created,
            created_ms: request.expected_created_ms,
            status: if result.is_ok() {
                ManagedWorktreeStatus::Verified
            } else {
                ManagedWorktreeStatus::Blocked
            },
            reason: result.err().map(str::to_owned),
            paths: Vec::new(),
            files,
            bytes
        }))
    }
}

/// The start reservation is durable before Git creates any checkout. All
/// source-only checks, including reading every blob, come before that point.
pub(super) struct Plan {
    _slot: MutexGuard<'static, ()>,
    lock: File,
    source: Source,
    guard: ManagedWorktreeGuard,
    git: Git,
    tree: Tree,
}

impl Plan {
    pub(super) fn prepare(
        origin: &Path,
        guard: ManagedWorktreeGuard,
        stop: Arc<AtomicBool>,
    ) -> Checked<Self> {
        let slot = READING.try_lock().map_err(|_| BUSY)?;
        let source = Source::open(origin)?;
        let git = Git::open(origin, stop)?;
        if guard != source.guard(&git)? {
            return Err(CHANGED);
        }
        let lock = lock(&source.common, true)?;
        source.current(&lock)?;
        if guard != source.guard(&git)? {
            return Err(CHANGED);
        }
        let mut tree = git.tree(&guard.head)?;
        git.load(&mut tree)?;
        Ok(Self {
            _slot: slot,
            lock,
            source,
            guard,
            git,
            tree,
        })
    }

    pub(super) fn create(
        self,
        id: &str,
        name: &str,
        created: u64,
        started: &mut bool,
    ) -> Checked<(PathBuf, String, Value)> {
        let folder = self.source.target(name)?;
        self.source.current(&self.lock)?;
        if self.guard != self.source.guard(&self.git)? {
            return Err(CHANGED);
        }
        self.source.places(true)?;
        self.source.vacant(&folder)?;
        *started = true;
        self.git.add(&folder, &self.guard.head)?;
        self.source.current(&self.lock)?;
        let copy = self.source.checkout(&folder)?;
        identity::idle(&copy.admin)?;
        if !copy.admin.absent("index") {
            return Err(INDEX);
        }
        self.git
            .write(&folder, &copy.admin_path, &self.guard.head)?;
        verify(&copy, &folder, &self.guard.head, &self.tree, &self.git)?;
        self.source.current(&self.lock)?;
        if self.guard != self.source.guard(&self.git)?
            || self.source.checkout(&folder)?.id != copy.id
        {
            return Err(CHANGED);
        }
        let proof = binding(
            id,
            name,
            created,
            &copy.id,
            &self.guard.head,
            &self.tree.digest,
        );
        let receipt = json!({"version":1,"proof":proof,"image":self.tree.digest});
        Ok((folder, self.guard.head, receipt))
    }
}

fn binding(id: &str, name: &str, created: u64, checkout: &str, base: &str, image: &str) -> String {
    digest(
        json!(["managed-v1", id, name, created, checkout, base, image])
            .to_string()
            .as_bytes(),
    )
}

#[derive(Clone, PartialEq)]
pub(super) struct Snapshot {
    id: String,
    name: String,
    origin: PathBuf,
    folder: PathBuf,
    base: String,
    identity: String,
    proof: String,
    image: String,
    created: u64,
    created_ms: u64,
    turns: usize,
}

impl Snapshot {
    fn of(state: &State, id: &str, task: &Session, data: &Path) -> Checked<Self> {
        release::available(task)?;
        let receipt = task.managed.as_ref().ok_or("notManaged")?;
        if state.is_making(id) || task.state == "running" {
            return Err(BUSY);
        }
        if shared(state, id, task) {
            return Err("shared");
        }
        Self::read(id, task, data, receipt)
    }

    fn read(id: &str, task: &Session, data: &Path, receipt: &Value) -> Checked<Self> {
        if !marked(task)
            || task.created == 0
            || task.created_ms == 0
            || task.runs.parent() != Some(data)
            || task.origin.starts_with(data)
            || data.starts_with(&task.origin)
            || task.folder.starts_with(data)
            || data.starts_with(&task.folder)
        {
            return Err(UNVERIFIED);
        }
        Ok(Self {
            id: id.to_owned(),
            name: task
                .runs
                .file_name()
                .and_then(|n| n.to_str())
                .ok_or(UNVERIFIED)?
                .to_owned(),
            origin: task.origin.clone(),
            folder: task.folder.clone(),
            created: task.created,
            created_ms: task.created_ms,
            identity: task.folder_identity.clone().ok_or(UNVERIFIED)?,
            base: task.base.clone().ok_or(UNVERIFIED)?,
            turns: task.turns,
            proof: receipt["proof"].as_str().ok_or(UNVERIFIED)?.to_owned(),
            image: receipt["image"].as_str().ok_or(UNVERIFIED)?.to_owned(),
        })
    }

    fn checkout(&self, source: &Source) -> Checked<Checkout> {
        if self.folder != source.target(&self.name)? {
            return Err(CHANGED);
        }
        let copy = source.checkout(&self.folder)?;
        if self.identity != copy.root.identity().map_err(|_| UNVERIFIED)?
            || self.proof
                != binding(
                    &self.id,
                    &self.name,
                    self.created,
                    &copy.id,
                    &self.base,
                    &self.image,
                )
        {
            return Err(CHANGED);
        }
        Ok(copy)
    }
}

pub(super) fn marked(session: &Session) -> bool {
    session.managed.as_ref().is_some_and(|receipt| {
        receipt["version"] == 1
            && ["image", "proof"].iter().all(|key| {
                receipt[*key]
                    .as_str()
                    .is_some_and(|s| s.len() == 64 && s.bytes().all(|c| c.is_ascii_hexdigit()))
            })
    })
}

fn shared(state: &State, id: &str, task: &Session) -> bool {
    let overlaps =
        |folder: &Path| folder.starts_with(&task.folder) || task.folder.starts_with(folder);
    state
        .sessions
        .iter()
        .any(|(other, s)| other != id && overlaps(&s.folder))
        || state
            .aside
            .iter()
            .any(|s| s.folder.as_deref().is_none_or(overlaps))
}

#[test]
fn quarantine_cannot_grant_exclusive_access_to_a_checkout() {
    let (mut owner, _guard) = fixture_session("shared-owner");
    owner.managed = Some(json!({}));
    let data = tempfile::tempdir().unwrap();
    let runs = data.path().join("other");
    fs::create_dir(&runs).unwrap();
    fs::write(runs.join("1.jsonl"), "broken\n").unwrap();
    let record = json!({"taskId":"other","created":2,"running":true,"turns":1,
        "folder":owner.folder.join("src")});
    let mut suspended = record.clone();
    suspended["folder"] = json!(runs.join("session.json"));
    suspended["managedWorktree"] = json!({"release":{"path":owner.folder}});
    for contents in [record.to_string(), suspended.to_string(), "{".into()] {
        fs::write(runs.join("session.json"), contents).unwrap();
        let mut state = read_sessions(data.path()).unwrap();
        assert!(shared(&state, "owner", &owner));
        state.sessions.insert("owner".into(), owner);
        assert_eq!(
            before_delete(&state, "owner", data.path()).unwrap_err(),
            refusal("shared")
        );
        owner = state.sessions.remove("owner").unwrap();
    }
    let mut other = record;
    other["folder"] = json!(data.path().join("elsewhere"));
    fs::write(runs.join("session.json"), other.to_string()).unwrap();
    assert!(!shared(
        &read_sessions(data.path()).unwrap(),
        "owner",
        &owner
    ));
}

/// Only the existing explicit session deletion can take this path. Keep
/// the same project reservation until it finishes. No lock is created.
pub(super) fn before_delete(state: &State, id: &str, data: &Path) -> Result<Option<File>, String> {
    let Some(task) = state.sessions.get(id).filter(|s| s.managed.is_some()) else {
        return Ok(None);
    };
    let snapshot = Snapshot::of(state, id, task, data).map_err(refusal)?;
    let source = Source::open(&task.origin).map_err(refusal)?;
    let reservation = lock(&source.common, false).map_err(refusal)?;
    let copy = snapshot.checkout(&source).map_err(refusal)?;
    identity::idle(&copy.admin).map_err(refusal)?;
    source.current(&reservation).map_err(refusal)?;
    Ok(Some(reservation))
}

/// A normal turn may work on a modified copy. It still has to be the
/// original directory and the original worktree registration.
pub(super) fn check_identity(id: &str, task: &Session, data: &Path) -> Result<(), String> {
    release::available(task).map_err(refusal)?;
    if let Some(receipt) = &task.managed {
        let snapshot = Snapshot::read(id, task, data, receipt).map_err(refusal)?;
        let source = Source::open(&task.origin).map_err(refusal)?;
        snapshot.checkout(&source).map_err(refusal)?;
    }
    Ok(())
}

fn verify(copy: &Checkout, folder: &Path, base: &str, tree: &Tree, git: &Git) -> Checked<()> {
    let index = copy.index(base)?;
    git.check_index(folder, &copy.admin_path, tree)?;
    let mut remaining = tree.files.len() + tree.dirs.len();
    walk(&copy.root, "", tree, &mut remaining)?;
    if remaining != 0 {
        return Err(MODIFIED);
    }
    if copy.index(base)? != index {
        return Err(INDEX);
    }
    Ok(())
}

/// Never rely on status, excludes or ignore rules. Missing, ignored and
/// generated paths count too, even a directory containing no files.
fn walk(dir: &Dir, prefix: &str, tree: &Tree, remaining: &mut usize) -> Checked<()> {
    let before = dir.changed_at().map_err(|_| UNVERIFIED)?;
    let (entries, cut) = dir.inventory(git::ENTRIES + 1).map_err(|_| SPECIAL)?;
    if cut {
        return Err(LARGE_TREE);
    }
    for (name, kind) in entries {
        if prefix.is_empty() && name == ".git" {
            continue;
        }
        let path = format!("{prefix}{name}");
        *remaining = remaining.checked_sub(1).ok_or(UNTRACKED)?;
        match kind {
            Kind::Dir => {
                if !tree.dirs.contains(&path) {
                    return Err(UNTRACKED);
                }
                let child = dir.child(&name).map_err(|_| SPECIAL)?;
                if !child.owned().map_err(|_| SPECIAL)?
                    || !child.same_device(dir).map_err(|_| SPECIAL)?
                {
                    return Err(SPECIAL);
                }
                walk(&child, &format!("{path}/"), tree, remaining)?;
            }
            Kind::File => {
                let blob = tree.files.get(&path).ok_or(UNTRACKED)?;
                let (bytes, executable) = dir.checked_file(&name, blob.size).map_err(|e| {
                    if e.kind() == std::io::ErrorKind::FileTooLarge {
                        MODIFIED
                    } else {
                        SPECIAL
                    }
                })?;
                if executable != blob.executable || digest(&bytes) != blob.digest {
                    return Err(MODIFIED);
                }
            }
            Kind::Symlink => return Err(SPECIAL),
        }
    }
    if dir.changed_at().map_err(|_| UNVERIFIED)? != before {
        return Err(CHANGED);
    }
    Ok(())
}
