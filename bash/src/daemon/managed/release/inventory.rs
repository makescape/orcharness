//! Match physical names and raw bytes including the worktree backpointer.
//! The private manifest lets a restarted cleanup recognize the exact files
//! it moved aside. A new or changed entry never becomes cleanup material.
use super::*;
use std::collections::BTreeMap;

pub(super) type Inventory = BTreeMap<String, (String, u32)>;

pub(super) struct Problem {
    pub(super) reason: &'static str,
    pub(super) path: Option<String>,
}

impl From<&'static str> for Problem {
    fn from(reason: &'static str) -> Self {
        Self { reason, path: None }
    }
}

impl Problem {
    fn at(reason: &'static str, path: &str) -> Self {
        let path =
            (path.len() <= 200 && path.split('/').all(files::shown) && !path.contains(['\\', ':']))
                .then(|| path.to_owned());
        Self { reason, path }
    }
}

pub(super) struct Image<'a> {
    pub(super) tree: &'a Tree,
    pub(super) pointer: String,
}

impl Image<'_> {
    fn file(&self, dir: &Dir, name: &str, path: &str) -> Checked<(String, u32)> {
        let before = dir.plain_file(name).map_err(|_| SPECIAL)?;
        let (size, expected, executable) = if path == ".git" {
            (self.pointer.len(), digest(self.pointer.as_bytes()), false)
        } else {
            let blob = self.tree.files.get(path).ok_or(UNTRACKED)?;
            (blob.size, blob.digest.clone(), blob.executable)
        };
        let (bytes, mode) = dir.checked_file(name, size).map_err(|_| MODIFIED)?;
        if mode != executable
            || digest(&bytes) != expected
            || dir.plain_file(name).map_err(|_| SPECIAL)? != before
        {
            return Err(MODIFIED);
        }
        Ok(before)
    }

    fn visit(&self, dir: &Dir, prefix: &str, out: &mut Inventory) -> Result<(), Problem> {
        let before = dir.changed_at().map_err(|_| UNVERIFIED)?;
        let (entries, cut) = dir.inventory(git::ENTRIES + 1).map_err(|_| SPECIAL)?;
        if cut {
            return Err(LARGE_TREE.into());
        }
        for (name, kind) in entries {
            let path = format!("{prefix}{name}");
            let key = match kind {
                Kind::Dir if self.tree.dirs.contains(&path) => {
                    let child = dir.child(&name).map_err(|_| SPECIAL)?;
                    if !child.same_device(dir).map_err(|_| SPECIAL)? {
                        return Err(SPECIAL.into());
                    }
                    let info = child.plain_dir().map_err(|_| SPECIAL)?;
                    if info.1 & 0o700 != 0o700 {
                        return Err(SPECIAL.into());
                    }
                    self.visit(&child, &format!("{path}/"), out)?;
                    if dir
                        .child(&name)
                        .and_then(|d| d.plain_dir())
                        .map_err(|_| SPECIAL)?
                        != info
                    {
                        return Err(CHANGED.into());
                    }
                    info
                }
                Kind::Dir => return Err(Problem::at(UNTRACKED, &path)),
                Kind::File => self
                    .file(dir, &name, &path)
                    .map_err(|reason| Problem::at(reason, &path))?,
                Kind::Symlink => return Err(SPECIAL.into()),
            };
            if out.insert(path, key).is_some() {
                return Err(CHANGED.into());
            }
        }
        if dir.changed_at().map_err(|_| UNVERIFIED)? != before {
            return Err(CHANGED.into());
        }
        Ok(())
    }

    fn scan(&self, root: &Dir) -> Result<Inventory, Problem> {
        let mut out = Inventory::new();
        let info = root.plain_dir().map_err(|_| SPECIAL)?;
        if info.1 & 0o700 != 0o700 {
            return Err(SPECIAL.into());
        }
        out.insert(String::new(), info);
        self.visit(root, "", &mut out)?;
        Ok(out)
    }

    pub(super) fn all(&self, root: &Dir) -> Result<Inventory, Problem> {
        let map = self.scan(root)?;
        if !map.contains_key(".git") {
            return Err(CHANGED.into());
        }
        if map.len() != self.tree.dirs.len() + self.tree.files.len() + 2 {
            let missing = self.tree.files.keys().find(|p| !map.contains_key(*p));
            return Err(missing.map_or_else(|| MODIFIED.into(), |p| Problem::at(MODIFIED, p)));
        }
        Ok(map)
    }

    /// The caller has moved this tree out of the public namespace and
    /// made the release durable. Allow missing names only on this path,
    /// to complete an interrupted cleanup one verified entry at a time.
    pub(super) fn clear(&self, root: &Dir, known: &Inventory) -> Checked<()> {
        let left = self.scan(root).map_err(|e| e.reason)?;
        if left
            .iter()
            .any(|(path, item)| known.get(path) != Some(item))
        {
            return Err(CHANGED);
        }
        let mut last = None;
        for (path, item) in left.iter().rev() {
            if path == ".git" {
                last = Some(item);
                continue;
            }
            if path.is_empty() {
                continue;
            }
            let (parent, name) = parent(root, path, &left)?;
            let dir = self.tree.dirs.contains(path);
            let actual = if dir {
                parent
                    .child(name)
                    .and_then(|child| child.plain_dir())
                    .map_err(|_| CHANGED)?
            } else {
                self.file(&parent, name, path)?
            };
            if actual != *item {
                return Err(CHANGED);
            }
            parent
                .remove_known(name, &item.0, dir)
                .map_err(|_| CHANGED)?;
        }
        if let Some(item) = last {
            if self.file(root, ".git", ".git")? != *item {
                return Err(CHANGED);
            }
            root.remove_known(".git", &item.0, false)
                .map_err(|_| CHANGED)?;
        }
        Ok(())
    }
}

fn parent<'a>(root: &Dir, path: &'a str, map: &Inventory) -> Checked<(Dir, &'a str)> {
    let (parent, name) = path.rsplit_once('/').unwrap_or(("", path));
    let mut directory = root.duplicate().map_err(|_| UNAVAILABLE)?;
    let mut prefix = String::new();
    for part in parent.split('/').filter(|part| !part.is_empty()) {
        if !prefix.is_empty() {
            prefix.push('/');
        }
        prefix.push_str(part);
        directory = directory.child(part).map_err(|_| CHANGED)?;
        if map.get(&prefix) != Some(&directory.plain_dir().map_err(|_| SPECIAL)?) {
            return Err(CHANGED);
        }
    }
    Ok((directory, name))
}

/// Reconstruct without checkout, filters or hooks. Names come from the
/// verified tree, never from a path supplied in a receipt or RPC.
pub(super) fn materialize(
    git: &Git,
    snapshot: &Snapshot,
    root: &Dir,
    pointer: &str,
    known: &Inventory,
) -> Checked<Inventory> {
    let mut tree = git.tree(&snapshot.base)?;
    let mut made = Inventory::new();
    let mode = |path: &str| known.get(path).map(|p| p.1).ok_or(CHANGED);
    made.insert(String::new(), root.plain_dir().map_err(|_| SPECIAL)?);
    let mut dirs: Vec<_> = tree.dirs.iter().collect();
    dirs.sort_unstable();
    for path in dirs {
        let (directory, name) = parent(root, path, &made)?;
        let child = directory
            .new_dir(name, mode(path)?)
            .map_err(|_| UNAVAILABLE)?;
        made.insert(path.clone(), child.plain_dir().map_err(|_| SPECIAL)?);
    }
    git.load_into(&mut tree, |path, _, data| {
        let (directory, name) = parent(root, path, &made)?;
        directory
            .new_file(name, data, mode(path)?)
            .map_err(|_| UNAVAILABLE)?;
        made.insert(
            path.to_owned(),
            directory.plain_file(name).map_err(|_| SPECIAL)?,
        );
        Ok(())
    })?;
    if tree.digest != snapshot.image {
        return Err(CHANGED);
    }
    root.new_file(".git", pointer.as_bytes(), mode(".git")?)
        .map_err(|_| UNAVAILABLE)?;
    made.insert(
        ".git".to_owned(),
        root.plain_file(".git").map_err(|_| SPECIAL)?,
    );
    if made.len() != known.len() || made.iter().any(|(p, v)| mode(p) != Ok(v.1)) {
        return Err(CHANGED);
    }
    Ok(made)
}
