//! The detached registration and project lock survive moves. The only
//! off-checkout files made by a release are its own Git lock and loose ref.
//! It never asks Git to remove or prune a worktree.
use super::*;
use identity::Registration;
use inventory::{Image, Inventory, Problem};

pub(super) fn aside(cycle: &Value) -> Checked<String> {
    Ok(format!("held-{}", field(cycle, "nonce")?))
}

pub(super) fn stage(cycle: &Value) -> Checked<&str> {
    let name = field(cycle, "stage")?;
    if !name.starts_with("rebuild-")
        || name.len() != 40
        || !name[8..].bytes().all(|b| b.is_ascii_hexdigit())
    {
        return Err(UNVERIFIED);
    }
    Ok(name)
}

fn marker(cycle: &Value) -> Checked<String> {
    Ok(format!("Bash release {}\n", field(cycle, "nonce")?))
}

fn pin(cycle: &Value) -> Checked<String> {
    Ok(format!("orcharness-bash-{}", field(cycle, "nonce")?))
}

fn remove_marker(dir: &Dir, name: &str, text: &str) -> Checked<()> {
    if dir.absent(name) {
        return Ok(());
    }
    let id = dir.plain_file(name).map_err(|_| CHANGED)?.0;
    if dir.checked_file(name, 256).map_err(|_| CHANGED)?.0 != text.as_bytes() {
        return Err(CHANGED);
    }
    dir.remove_known(name, &id, false).map_err(|_| CHANGED)
}

pub(super) struct Lease<'a> {
    _slot: MutexGuard<'static, ()>,
    lock: File,
    source: Source,
    profile: PathBuf,
    pub(super) snapshot: &'a Snapshot,
    pub(super) runs: Dir,
    pub(super) slot: Registration,
}

impl<'a> Lease<'a> {
    pub(super) fn open(snapshot: &'a Snapshot, data: &Path) -> Checked<Self> {
        let permit = READING.try_lock().map_err(|_| BUSY)?;
        let source = Source::open(&snapshot.origin)?;
        let lock = lock(&source.common, false)?;
        if snapshot.folder != source.target(&snapshot.name)? {
            return Err(CHANGED);
        }
        let slot = source.registration(&snapshot.folder, &snapshot.identity)?;
        if snapshot.proof
            != binding(
                &snapshot.id,
                &snapshot.name,
                snapshot.created,
                &slot.id,
                &snapshot.base,
                &snapshot.image,
            )
        {
            return Err(CHANGED);
        }
        let profile = data.join(&snapshot.name);
        let runs = Dir::root(&profile).map_err(|_| UNVERIFIED)?;
        if !runs.owned().map_err(|_| UNVERIFIED)?
            || !runs.local().map_err(|_| UNVERIFIED)?
            || !runs.same_device(&slot.siblings).map_err(|_| UNVERIFIED)?
        {
            return Err("notLocal");
        }
        // Also rules out a replaced or linked session record.
        runs.plain_file("session.json").map_err(|_| UNVERIFIED)?;
        let lease = Self {
            _slot: permit,
            lock,
            source,
            profile,
            snapshot,
            runs,
            slot,
        };
        lease.current()?;
        Ok(lease)
    }

    pub(super) fn current(&self) -> Checked<()> {
        self.source.current(&self.lock)?;
        if self
            .source
            .registration(&self.snapshot.folder, &self.snapshot.identity)?
            .id
            != self.slot.id
            || Dir::root(&self.profile)
                .and_then(|d| d.identity())
                .map_err(|_| CHANGED)?
                != self.runs.identity().map_err(|_| UNVERIFIED)?
        {
            return Err(CHANGED);
        }
        Ok(())
    }

    pub(super) fn resume_cycle(&self, cycle: &Value) -> Checked<()> {
        self.current()?;
        if self.runs.identity().map_err(|_| UNVERIFIED)? != field(&cycle["evidence"], "profile")? {
            return Err(CHANGED);
        }
        os::sync_dir(&self.profile).map_err(|_| UNAVAILABLE)
    }

    pub(super) fn root(&self, id: &str) -> Checked<Dir> {
        open_known(&self.slot.siblings, &self.slot.name, id)
    }

    pub(super) fn vacant(&self) -> Checked<()> {
        self.current()?;
        if !self.slot.siblings.absent(&self.slot.name) {
            return Err("occupied");
        }
        Ok(())
    }

    pub(super) fn proof(&self, id: &str) -> Checked<String> {
        let s = self.snapshot;
        let slot = self.source.registration(&s.folder, id)?;
        Ok(binding(
            &s.id, &s.name, s.created, &slot.id, &s.base, &s.image,
        ))
    }

    pub(super) fn protect(&self, cycle: &Value) -> Checked<()> {
        self.current()?;
        self.slot
            .admin
            .new_file("locked", marker(cycle)?.as_bytes(), 0o600)
            .map_err(|_| CHANGED)?;
        let refs = self.source.common.child("refs").map_err(|_| UNVERIFIED)?;
        let value = format!("{}\n", self.snapshot.base);
        refs.new_file(&pin(cycle)?, value.as_bytes(), 0o600)
            .map_err(|_| CHANGED)?;
        self.current()
    }

    pub(super) fn unprotect(&self, cycle: &Value) -> Checked<()> {
        self.current()?;
        let refs = self.source.common.child("refs").map_err(|_| UNVERIFIED)?;
        // A packed reference no longer has a loose file of ours to remove.
        // Leave the pack to the project. Never rewrite its other references.
        remove_marker(&self.slot.admin, "locked", &marker(cycle)?)?;
        remove_marker(&refs, &pin(cycle)?, &format!("{}\n", self.snapshot.base))?;
        self.current()
    }

    pub(super) fn hold(&self, cycle: &Value) -> Checked<()> {
        self.resume_cycle(cycle)?;
        self.root(&self.snapshot.identity)?;
        self.slot
            .siblings
            .move_new(&self.slot.name, &self.runs, &aside(cycle)?)
            .map_err(|_| CHANGED)?;
        self.vacant()
    }

    /// Before DONE the old directory is the only one that can be put back.
    /// Even a late edit follows it back. Never move a replacement out of the way.
    pub(super) fn cancel(&self, cycle: &Value) -> Checked<()> {
        self.resume_cycle(cycle)?;
        let name = aside(cycle)?;
        if !self.runs.absent(&name) {
            self.vacant()?;
            open_known(&self.runs, &name, &self.snapshot.identity)?;
            self.runs
                .move_new(&name, &self.slot.siblings, &self.slot.name)
                .map_err(|_| CHANGED)?;
        }
        self.root(&self.snapshot.identity)?;
        self.unprotect(cycle)?;
        self.root(&self.snapshot.identity)?;
        Ok(())
    }

    pub(super) fn checks(&self) -> Checked<Checks<'_>> {
        self.current()?;
        let git = Git::open(&self.source.origin, Arc::default())?;
        let config = digest(&self.source.configuration(&git)?);
        let mut tree = git.tree(&self.snapshot.base)?;
        git.load(&mut tree)?;
        if tree.digest != self.snapshot.image {
            return Err(CHANGED);
        }
        Ok(Checks {
            lease: self,
            git,
            tree,
            config,
        })
    }
}

fn open_known(parent: &Dir, name: &str, id: &str) -> Checked<Dir> {
    let dir = parent.child(name).map_err(|_| CHANGED)?;
    if dir.identity().map_err(|_| CHANGED)? != id {
        return Err(CHANGED);
    }
    Ok(dir)
}

pub(super) struct Checks<'a> {
    lease: &'a Lease<'a>,
    git: Git,
    tree: Tree,
    config: String,
}

impl Checks<'_> {
    fn image(&self) -> Checked<Image<'_>> {
        Ok(Image {
            tree: &self.tree,
            pointer: self.lease.slot.pointer()?,
        })
    }

    fn index(&self, cycle: Option<&Value>) -> Checked<String> {
        let lease = self.lease;
        lease.current()?;
        if digest(&lease.source.configuration(&self.git)?) != self.config {
            return Err(CHANGED);
        }
        let marker = cycle.map(marker).transpose()?;
        let index = lease.slot.index(&lease.snapshot.base, marker.as_deref())?;
        if let Some(cycle) = cycle {
            if index != field(&cycle["evidence"], "index")? {
                return Err(INDEX);
            }
            self.git.pinned(&pin(cycle)?, &lease.snapshot.base)?;
        }
        Ok(index)
    }

    fn inspect(&self, root: &Dir, path: &Path, cycle: Option<&Value>) -> Result<Value, Problem> {
        let lease = self.lease;
        let index = self.index(cycle)?;
        self.git
            .check_index(path, &lease.slot.admin_path, &self.tree)?;
        let entries = self.image()?.all(root)?;
        if self.index(cycle)? != index {
            return Err(INDEX.into());
        }
        let current = Dir::root(path)
            .and_then(|dir| dir.identity())
            .map_err(|_| CHANGED)?;
        if root.identity().map_err(|_| CHANGED)? != current {
            return Err(CHANGED.into());
        }
        Ok(
            json!({"index":index,"profile":lease.runs.identity().map_err(|_|UNVERIFIED)?,
            "config":self.config,"entries":entries}),
        )
    }

    pub(super) fn original(&self, cycle: Option<&Value>) -> Result<Value, Problem> {
        let s = self.lease.snapshot;
        let root = self.lease.root(&s.identity)?;
        self.inspect(&root, &s.folder, cycle)
    }

    pub(super) fn held(&self, cycle: &Value) -> Result<Value, Problem> {
        let lease = self.lease;
        let name = aside(cycle)?;
        let root = open_known(&lease.runs, &name, &lease.snapshot.identity)?;
        let evidence = self.inspect(&root, &lease.profile.join(name), Some(cycle))?;
        lease.vacant()?;
        Ok(evidence)
    }

    pub(super) fn clear(&self, cycle: &Value) -> Checked<()> {
        let lease = self.lease;
        lease.resume_cycle(cycle)?;
        let name = aside(cycle)?;
        if lease.runs.absent(&name) {
            if cycle.get("stage").is_some() {
                let stage = stage(cycle)?;
                if lease.runs.absent(stage) {
                    return Ok(());
                }
                let id = field(cycle, "newIdentity")?;
                self.index(Some(cycle))?;
                let root = open_known(&lease.runs, stage, id)?;
                let entries =
                    serde_json::from_value(cycle["newEntries"].clone()).map_err(|_| UNVERIFIED)?;
                self.image()?.clear(&root, &entries)?;
                return lease
                    .runs
                    .remove_known(stage, id, true)
                    .map_err(|_| CHANGED);
            }
            return Ok(());
        }
        self.index(Some(cycle))?;
        let root = open_known(&lease.runs, &name, &lease.snapshot.identity)?;
        self.image()?.clear(&root, &known(cycle)?)?;
        lease
            .runs
            .remove_known(&name, &lease.snapshot.identity, true)
            .map_err(|_| CHANGED)
    }

    pub(super) fn build(&self, cycle: &mut Value) -> Checked<()> {
        let lease = self.lease;
        lease.vacant()?;
        self.index(Some(cycle))?;
        let known = known(cycle)?;
        let name = format!("rebuild-{}", os::random_hex(16).map_err(|_| UNAVAILABLE)?);
        let root = lease
            .runs
            .new_dir(&name, known.get("").ok_or(UNVERIFIED)?.1)
            .map_err(|_| UNAVAILABLE)?;
        let id = root.identity().map_err(|_| UNVERIFIED)?;
        let made = inventory::materialize(
            &self.git,
            lease.snapshot,
            &root,
            &lease.slot.pointer()?,
            &known,
        )?;
        cycle["stage"] = json!(name);
        cycle["newIdentity"] = json!(id);
        cycle["newProof"] = json!(lease.proof(&id)?);
        cycle["newEntries"] = json!(made);
        self.rebuilt(cycle, false, true)
    }

    /// After a crash during publication, it is possible for the marker to
    /// be gone already. In that case the *new* directory still has to match
    /// the pre-publication evidence and original registration.
    pub(super) fn rebuilt(&self, cycle: &Value, published: bool, protected: bool) -> Checked<()> {
        let lease = self.lease;
        let id = field(cycle, "newIdentity")?;
        if lease.proof(id)? != field(cycle, "newProof")? {
            return Err(CHANGED);
        }
        let stage = stage(cycle)?;
        let (root, path) = if published {
            if !lease.runs.absent(stage) {
                return Err(CHANGED);
            }
            (lease.root(id)?, lease.snapshot.folder.clone())
        } else {
            lease.vacant()?;
            (
                open_known(&lease.runs, stage, id)?,
                lease.profile.join(stage),
            )
        };
        let evidence = self
            .inspect(&root, &path, protected.then_some(cycle))
            .map_err(|e| e.reason)?;
        if evidence["entries"] != cycle["newEntries"]
            || evidence["index"] != cycle["evidence"]["index"]
        {
            return Err(CHANGED);
        }
        Ok(())
    }
}

fn known(cycle: &Value) -> Checked<Inventory> {
    serde_json::from_value(cycle["evidence"]["entries"].clone()).map_err(|_| UNVERIFIED)
}
