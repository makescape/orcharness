//! Evidence captured by the creator. A conventional name, an old base or
//! a path in the journal alone never confers managed checkout ownership.
use super::*;

fn local_id(dir: &Dir) -> Checked<String> {
    if !dir.local().map_err(|_| UNVERIFIED)? {
        return Err("notLocal");
    }
    if !dir.owned().map_err(|_| UNVERIFIED)? {
        return Err(UNVERIFIED);
    }
    dir.identity().map_err(|_| UNVERIFIED)
}

fn below(dir: &Dir, parent: &Dir) -> Checked<String> {
    if !dir.same_device(parent).map_err(|_| UNVERIFIED)? {
        return Err("notLocal");
    }
    local_id(dir)
}

fn text(path: &Path) -> Checked<&str> {
    path.to_str()
        .filter(|s| !s.chars().any(char::is_control))
        .ok_or(UNVERIFIED)
}

fn equals(dir: &Dir, name: &str, expected: &str) -> Checked<()> {
    let (data, _) = dir.checked_file(name, 8192).map_err(|error| {
        if error.kind() == std::io::ErrorKind::NotFound {
            CHANGED
        } else {
            UNVERIFIED
        }
    })?;
    if data != expected.as_bytes() {
        return Err(CHANGED);
    }
    Ok(())
}

pub(super) fn idle(dir: &Dir) -> Checked<()> {
    idle_with_marker(dir, None)
}

fn idle_with_marker(dir: &Dir, marker: Option<&str>) -> Checked<()> {
    if let Some(marker) = marker {
        equals(dir, "locked", marker)?;
    } else if !dir.absent("locked") {
        return Err("gitOperation");
    }
    if [
        "index.lock",
        "HEAD.lock",
        "MERGE_HEAD",
        "REBASE_HEAD",
        "rebase-apply",
        "rebase-merge",
        "sequencer",
        "BISECT_LOG",
        "CHERRY_PICK_HEAD",
        "REVERT_HEAD",
        "gitdir.lock",
        "config.lock",
        "packed-refs.lock",
        "shallow.lock",
    ]
    .iter()
    .any(|name| !dir.absent(name))
    {
        return Err("gitOperation");
    }
    if !dir.absent("config.worktree") {
        return Err(TRANSFORMS);
    }
    Ok(())
}

pub(super) struct Source {
    pub(super) origin: PathBuf,
    parent: Dir,
    pub(super) common: Dir,
    objects: Dir,
    siblings: String,
    id: String,
}

impl Source {
    pub(super) fn open(origin: &Path) -> Checked<Self> {
        let path = origin.parent().ok_or(UNVERIFIED)?;
        let name = text(origin.file_name().map(Path::new).ok_or(UNVERIFIED)?)?;
        let parent = Dir::root(path).map_err(|_| UNVERIFIED)?;
        let root = parent.child(name).map_err(|_| UNVERIFIED)?;
        if root.absent(".git") {
            return Err("noRepository");
        }
        let common = root.child(".git").map_err(|_| UNVERIFIED)?;
        let objects = common.child("objects").map_err(|_| UNVERIFIED)?;
        let refs = common.child("refs").map_err(|_| UNVERIFIED)?;
        let id = digest(
            &serde_json::to_vec(&[
                text(origin)?.to_owned(),
                local_id(&parent)?,
                below(&root, &parent)?,
                below(&common, &root)?,
                below(&objects, &common)?,
                below(&refs, &common)?,
            ])
            .map_err(|_| UNVERIFIED)?,
        );
        Ok(Self {
            origin: origin.to_owned(),
            parent,
            common,
            objects,
            siblings: format!("{name}.worktrees"),
            id,
        })
    }

    pub(super) fn configuration(&self, git: &Git) -> Checked<Vec<u8>> {
        let dir = &self.common;
        idle(dir)?;
        if !dir.absent("commondir") || !dir.absent("shallow") {
            return Err(TRANSFORMS);
        }
        for (root, names) in [
            (dir, &["attributes", "grafts", "sparse-checkout"][..]),
            (&self.objects, &["alternates", "http-alternates"][..]),
        ] {
            if !root.absent("info") {
                let info = root.child("info").map_err(|_| UNVERIFIED)?;
                below(&info, root)?;
                if names.iter().any(|name| !info.absent(name)) {
                    return Err(TRANSFORMS);
                }
            }
        }
        let (config, _) = dir
            .checked_file("config", 128 << 10)
            .map_err(|_| UNVERIFIED)?;
        git.check_config(&config)?;
        Ok(config)
    }

    pub(super) fn guard(&self, git: &Git) -> Checked<ManagedWorktreeGuard> {
        let config = self.configuration(git)?;
        self.places(false)?;
        let (symbol, _) = self
            .common
            .checked_file("HEAD", 4096)
            .map_err(|_| UNVERIFIED)?;
        let head = git.head()?;
        let proof = digest(
            format!(
                "managed-v1:{}:{head}:{}:{}",
                self.id,
                digest(&symbol),
                digest(&config)
            )
            .as_bytes(),
        );
        Ok(ManagedWorktreeGuard { head, proof })
    }

    /// The two parents are created only after the user chose this checkout.
    pub(super) fn places(&self, create: bool) -> Checked<()> {
        for (parent, name) in [
            (&self.parent, self.siblings.as_str()),
            (&self.common, "worktrees"),
        ] {
            let child = if create {
                parent.ensure_child(name)
            } else if !parent.absent(name) {
                parent.child(name)
            } else {
                continue;
            };
            below(&child.map_err(|_| UNVERIFIED)?, parent)?;
        }
        Ok(())
    }

    pub(super) fn target(&self, name: &str) -> Checked<PathBuf> {
        if name.len() != 36 || !name.bytes().all(|c| c.is_ascii_hexdigit() || c == b'-') {
            return Err(UNVERIFIED);
        }
        let path = self.origin.parent().ok_or(UNVERIFIED)?.join(&self.siblings);
        Ok(path.join(format!("bash-{name}")))
    }

    pub(super) fn vacant(&self, folder: &Path) -> Checked<()> {
        let name = text(folder.file_name().map(Path::new).ok_or(UNVERIFIED)?)?;
        let siblings = self.parent.child(&self.siblings).map_err(|_| UNVERIFIED)?;
        let registry = self.common.child("worktrees").map_err(|_| UNVERIFIED)?;
        if !siblings.absent(name) || !registry.absent(name) {
            return Err(CHANGED);
        }
        Ok(())
    }

    pub(super) fn checkout(&self, folder: &Path) -> Checked<Checkout> {
        let name = text(folder.file_name().map(Path::new).ok_or(UNVERIFIED)?)?;
        let siblings = self.parent.child(&self.siblings).map_err(|_| UNVERIFIED)?;
        let root = siblings.child(name).map_err(|_| CHANGED)?;
        let initial = below(&root, &siblings)?;
        let registration = self.registration(folder, &initial)?;
        equals(&root, ".git", &registration.pointer()?)?;
        if registration
            .siblings
            .child(name)
            .and_then(|current| current.identity())
            .map_err(|_| CHANGED)?
            != initial
        {
            return Err(CHANGED);
        }
        Ok(Checkout {
            root,
            admin: registration.admin,
            admin_path: registration.admin_path,
            id: registration.id,
        })
    }

    /// A released worktree keeps its detached registration. Reconstruct the
    /// original binding even while the checkout itself is absent.
    pub(super) fn registration(&self, folder: &Path, root_id: &str) -> Checked<Registration> {
        let name = text(folder.file_name().map(Path::new).ok_or(UNVERIFIED)?)?;
        let siblings = self.parent.child(&self.siblings).map_err(|_| UNVERIFIED)?;
        let registry = self.common.child("worktrees").map_err(|_| UNVERIFIED)?;
        let admin = registry.child(name).map_err(|_| CHANGED)?;
        let admin_path = self.origin.join(".git/worktrees").join(name);
        let id = digest(
            &serde_json::to_vec(&[
                self.id.clone(),
                text(folder)?.to_owned(),
                below(&siblings, &self.parent)?,
                below(&registry, &self.common)?,
                root_id.to_owned(),
                below(&admin, &registry)?,
            ])
            .map_err(|_| UNVERIFIED)?,
        );
        equals(&admin, "gitdir", &format!("{}/.git\n", text(folder)?))?;
        equals(&admin, "commondir", "../..\n")?;
        Ok(Registration {
            name: name.to_owned(),
            siblings,
            admin,
            admin_path,
            id,
        })
    }

    pub(super) fn current(&self, lock: &File) -> Checked<()> {
        let source = Self::open(&self.origin)?;
        if self.id != source.id {
            return Err(CHANGED);
        }
        source.common.check_lock(lock).map_err(|_| CHANGED)
    }
}

pub(super) struct Checkout {
    pub(super) root: Dir,
    pub(super) admin: Dir,
    pub(super) admin_path: PathBuf,
    pub(super) id: String,
}

impl Checkout {
    pub(super) fn index(&self, base: &str) -> Checked<String> {
        index(&self.admin, base, None)
    }
}

pub(super) struct Registration {
    pub(super) name: String,
    pub(super) siblings: Dir,
    pub(super) admin: Dir,
    pub(super) admin_path: PathBuf,
    pub(super) id: String,
}

impl Registration {
    pub(super) fn pointer(&self) -> Checked<String> {
        Ok(format!("gitdir: {}\n", text(&self.admin_path)?))
    }

    pub(super) fn index(&self, base: &str, marker: Option<&str>) -> Checked<String> {
        index(&self.admin, base, marker)
    }
}

fn index(admin: &Dir, base: &str, marker: Option<&str>) -> Checked<String> {
    idle_with_marker(admin, marker)?;
    equals(admin, "HEAD", &format!("{base}\n"))?;
    // A linked worktree may have refs or other private state of its
    // own. Nothing outside this small standard layout is reconstructed.
    let (items, cut) = admin.inventory(8).map_err(|_| SPECIAL)?;
    if cut {
        return Err("gitOperation");
    }
    for (name, kind) in items {
        match (name.as_str(), kind) {
            ("index" | "HEAD" | "gitdir" | "commondir", Kind::File) => {}
            ("locked", Kind::File) if marker.is_some() => {}
            ("logs" | "refs", Kind::Dir) => {
                let dir = admin.child(&name).map_err(|_| SPECIAL)?;
                below(&dir, admin)?;
                let (entries, cut) = dir.inventory(1).map_err(|_| SPECIAL)?;
                if cut
                    || entries.iter().any(|(entry, kind)| {
                        name != "logs" || entry != "HEAD" || *kind != Kind::File
                    })
                {
                    return Err("gitOperation");
                }
            }
            _ => return Err("gitOperation"),
        }
    }
    let (bytes, _) = admin.checked_file("index", 4 << 20).map_err(|_| INDEX)?;
    Ok(digest(&bytes))
}
