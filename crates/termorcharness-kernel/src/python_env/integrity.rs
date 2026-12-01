//! Keeping an environment as it was made (DEV-ESC-95). Every task shares it, and
//! a kernel in full access runs outside the sandbox: once made, it is read-only
//! (files and directories on Unix, files on Windows), and the manifest keeps a
//! digest of what it holds, checked before a kernel takes it ([`super::find`]).
//! Only the installer lifts the protection, to replace or remove it.

use sha2::{Digest, Sha256};
use std::fs::{self, Metadata};
use std::path::Path;
use std::time::UNIX_EPOCH;

/// Left out of the digest, at any depth: compiled files Python may write again.
const CACHES: &str = "__pycache__";
/// Left out of the digest, at the top: written by the installer after the
/// digest (the manifest, and the font cache, refreshed in place).
const TOP_SKIPPED: &[&str] = &[super::MANIFEST, super::fonts::DIR];

/// sha256 of every file and link under `dir`, by relative path, size and
/// modification time (a link by its target): a package installed, removed or
/// edited changes it. A stat per file, no read: 20 to 40 ms for the real lock.
pub(super) fn digest(dir: &Path) -> std::io::Result<String> {
    let mut entries = Vec::new();
    walk(dir, "", &mut entries)?;
    entries.sort();
    let mut hasher = Sha256::new();
    for entry in entries {
        hasher.update(entry.as_bytes());
        hasher.update([0]);
    }
    Ok(super::hex(&hasher.finalize()))
}

fn walk(dir: &Path, prefix: &str, out: &mut Vec<String>) -> std::io::Result<()> {
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().into_owned();
        if name == CACHES || prefix.is_empty() && TOP_SKIPPED.contains(&name.as_str()) {
            continue;
        }
        let relative = format!("{prefix}{name}");
        let kind = entry.file_type()?;
        if kind.is_dir() {
            walk(&entry.path(), &format!("{relative}/"), out)?;
        } else if kind.is_symlink() {
            let target = fs::read_link(entry.path())?;
            out.push(format!("{relative}\0link\0{}", target.display()));
        } else {
            let meta = entry.metadata()?;
            out.push(format!("{relative}\0{}\0{}", meta.len(), modified(&meta)));
        }
    }
    Ok(())
}

fn modified(meta: &Metadata) -> u128 {
    meta.modified()
        .ok()
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |since| since.as_nanos())
}

/// Read-only from now on, for whoever runs as this user: on Unix no write bit on
/// any file or directory (nothing can be added, removed or changed); on Windows
/// the read-only attribute of every file (a directory has none that holds).
/// Links are left alone: changing one would change the interpreter it names.
pub(super) fn lock_down(dir: &Path) -> std::io::Result<()> {
    set_writable(dir, false)
}

/// Writable again, by the installer only: before the environment is replaced or
/// removed, or its font cache refreshed.
pub(super) fn unlock(dir: &Path) -> std::io::Result<()> {
    set_writable(dir, true)
}

/// Checks the root separately from the contents digest. Windows directory
/// attributes do not enforce write protection.
pub(super) fn root_is_sealed(dir: &Path) -> std::io::Result<bool> {
    let meta = fs::symlink_metadata(dir)?;
    Ok(meta.is_dir() && (!cfg!(unix) || meta.permissions().readonly()))
}

/// Temporarily opens just the root to replace the font cache.
pub(super) struct WritableRoot<'a> {
    dir: &'a Path,
    #[cfg(unix)]
    previous: Option<fs::Permissions>,
}

impl<'a> WritableRoot<'a> {
    pub(super) fn open(dir: &'a Path) -> std::io::Result<Self> {
        #[cfg(unix)]
        {
            let meta = fs::symlink_metadata(dir)?;
            set_mode(dir, &meta, true)?;
            Ok(Self {
                dir,
                previous: Some(meta.permissions()),
            })
        }
        #[cfg(not(unix))]
        Ok(Self { dir })
    }

    pub(super) fn restore(&mut self) -> std::io::Result<()> {
        #[cfg(not(unix))]
        let _ = self.dir;
        #[cfg(unix)]
        if let Some(previous) = &self.previous {
            fs::set_permissions(self.dir, previous.clone())?;
            self.previous = None;
        }
        Ok(())
    }
}

impl Drop for WritableRoot<'_> {
    fn drop(&mut self) {
        let _ = self.restore();
    }
}

/// Removes an environment, protected or not, or what is left of one.
pub(super) fn remove(dir: &Path) -> std::io::Result<()> {
    match fs::symlink_metadata(dir) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error),
        Ok(_) => {}
    }
    // What cannot be unlocked is reported by the removal itself.
    let _ = unlock(dir);
    fs::remove_dir_all(dir)
}

/// Directories are made writable before their entries (a locked one cannot be
/// listed into for removal on some systems) and locked after them.
fn set_writable(path: &Path, writable: bool) -> std::io::Result<()> {
    let meta = fs::symlink_metadata(path)?;
    if meta.file_type().is_symlink() {
        return Ok(());
    }
    if meta.is_dir() {
        if writable {
            set_mode(path, &meta, true)?;
        }
        for entry in fs::read_dir(path)? {
            set_writable(&entry?.path(), writable)?;
        }
        if !writable {
            set_mode(path, &meta, false)?;
        }
        return Ok(());
    }
    set_mode(path, &meta, writable)
}

#[cfg(unix)]
fn set_mode(path: &Path, meta: &Metadata, writable: bool) -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let mode = meta.permissions().mode();
    // Back to the owner only: the environment was made 0755/0644, never wider.
    let wanted = match writable {
        true => mode | 0o200,
        false => mode & !0o222,
    };
    if wanted == mode {
        return Ok(());
    }
    fs::set_permissions(path, fs::Permissions::from_mode(wanted))
}

#[cfg(windows)]
fn set_mode(path: &Path, meta: &Metadata, writable: bool) -> std::io::Result<()> {
    // A directory's read-only attribute does not keep anything out of it.
    if meta.is_dir() {
        return Ok(());
    }
    let mut permissions = meta.permissions();
    if permissions.readonly() != writable {
        return Ok(());
    }
    // On Windows this clears the read-only attribute: no Unix mode is widened.
    #[allow(clippy::permissions_set_readonly_false)]
    permissions.set_readonly(!writable);
    fs::set_permissions(path, permissions)
}
