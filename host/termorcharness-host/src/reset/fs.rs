//! Only the recorded quarantine may be purged. Links are unlinked, never traversed.
use std::path::{Path, PathBuf};

pub(super) fn sibling(data: &Path, suffix: &str) -> PathBuf {
    let mut name = data.as_os_str().to_owned();
    name.push(suffix);
    name.into()
}

/// Resolve the parent even after quarantine has moved the original directory away.
pub(super) fn original(data: &Path) -> Result<PathBuf, String> {
    let name = data.file_name().ok_or("dossier de données invalide")?;
    let parent = data
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let parent = termorcharness_platform::canonicalize(parent).map_err(|e| e.to_string())?;
    Ok(parent.join(name))
}

pub(super) fn plain_dir(path: &Path) -> Result<(), String> {
    let meta = std::fs::symlink_metadata(path).map_err(|e| format!("{} : {e}", path.display()))?;
    if !meta.is_dir() || meta.file_type().is_symlink() {
        return Err(format!(
            "{} n’est pas un dossier géré sans lien",
            path.display()
        ));
    }
    Ok(())
}

pub(super) fn protect(data: &Path) -> Result<(), String> {
    if data.parent().is_none() {
        return Err("réinitialisation refusée : racine du système de fichiers".into());
    }
    let mut protected = Vec::new();
    if let Some(home) = termorcharness_platform::home_dir() {
        let resolved = termorcharness_platform::canonicalize(&home).unwrap_or(home.clone());
        if data == resolved {
            return Err("réinitialisation refusée : dossier personnel".into());
        }
        for name in [".claude", ".codex", ".config/termorcharness"] {
            protected.push(home.join(name));
        }
    }
    if let Some(config) =
        termorcharness_core::harness::user_rules_path().and_then(|p| p.parent().map(Path::to_owned))
    {
        protected.push(config);
    }
    for path in protected {
        let resolved = termorcharness_platform::canonicalize(&path).unwrap_or(path);
        protect_path(data, &resolved)?;
    }
    Ok(())
}

pub(super) fn protect_path(data: &Path, protected: &Path) -> Result<(), String> {
    if data.starts_with(protected) || protected.starts_with(data) {
        return Err(format!(
            "réinitialisation refusée : {} recouvre un dossier personnel protégé",
            data.display()
        ));
    }
    Ok(())
}

pub(super) fn exists(path: &Path) -> Result<bool, String> {
    match std::fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(format!("{} : {e}", path.display())),
    }
}

pub(super) fn quarantine(data: &Path, destination: &Path) -> Result<(), String> {
    let source = exists(data)?;
    let target = exists(destination)?;
    if !source && target {
        return super::ownership::verify(destination);
    }
    if !source || target {
        return Err(
            "quarantaine ambiguë : aucun contenu supprimé ; vérifie les chemins du manifeste"
                .into(),
        );
    }
    super::ownership::verify(data)?;
    std::fs::rename(data, destination).map_err(|e| {
        format!(
            "renommage impossible : {e} ; aucune donnée du dossier n’a été supprimée ; réessaie"
        )
    })?;
    sync_parent(data)
}

pub(super) fn sync_parent(path: &Path) -> Result<(), String> {
    #[cfg(not(unix))]
    let _ = path;
    #[cfg(unix)]
    std::fs::File::open(path.parent().ok_or("chemin sans parent")?)
        .and_then(|f| f.sync_all())
        .map_err(|e| e.to_string())?;
    Ok(())
}

pub(super) fn purge(root: &Path) -> Result<(), String> {
    if !exists(root)? {
        return Ok(());
    }
    // The only marker-free recovery is an empty root after the final unlink.
    if !exists(&root.join(super::ownership::MARKER))? {
        plain_dir(root)?;
        return std::fs::remove_dir(root)
            .map_err(|e| format!("quarantaine sans marqueur non vide : {e}"))
            .and_then(|()| sync_parent(root));
    }
    super::ownership::verify(root)?;
    remove(root).map_err(|e| {
        format!(
            "quarantaine {} non purgée : {e} ; relance la reprise",
            root.display()
        )
    })?;
    sync_parent(root)
}

// Never built for Unix, where clearing read-only would open the file to everyone.
#[cfg(not(unix))]
#[allow(clippy::permissions_set_readonly_false)]
fn remove(path: &Path) -> std::io::Result<()> {
    let meta = std::fs::symlink_metadata(path)?;
    if meta.file_type().is_symlink() {
        return std::fs::remove_file(path);
    }
    let mut permissions = meta.permissions();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        permissions.set_mode(permissions.mode() | 0o200);
    }
    #[cfg(not(unix))]
    permissions.set_readonly(false);
    std::fs::set_permissions(path, permissions)?;
    if meta.is_dir() {
        for entry in std::fs::read_dir(path)? {
            let entry = entry?;
            if entry.file_name() != super::ownership::MARKER {
                remove(&entry.path())?;
            }
        }
        let marker = path.join(super::ownership::MARKER);
        if marker.exists() {
            std::fs::remove_file(marker)?;
        }
        std::fs::remove_dir(path)
    } else {
        std::fs::remove_file(path)
    }
}

#[cfg(unix)]
fn remove(path: &Path) -> std::io::Result<()> {
    use std::ffi::{CStr, CString};
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::OpenOptionsExt;

    fn failed(value: libc::c_int) -> std::io::Result<()> {
        if value == -1 {
            Err(std::io::Error::last_os_error())
        } else {
            Ok(())
        }
    }

    fn child(parent: libc::c_int, name: &CStr, root: bool) -> std::io::Result<()> {
        let mut stat = std::mem::MaybeUninit::<libc::stat>::uninit();
        // Every lookup is relative to an already opened directory. Neither a
        // replaced entry nor a symlink can redirect chmod or traversal outside it.
        unsafe {
            failed(libc::fstatat(
                parent,
                name.as_ptr(),
                stat.as_mut_ptr(),
                libc::AT_SYMLINK_NOFOLLOW,
            ))?;
        }
        let stat = unsafe { stat.assume_init() };
        let kind = stat.st_mode & libc::S_IFMT;
        if kind != libc::S_IFDIR {
            // Unlink needs write access to the parent. Changing a file's mode
            // here would also change it through hard links outside quarantine.
            return unsafe { failed(libc::unlinkat(parent, name.as_ptr(), 0)) };
        }
        let flags = libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_DIRECTORY;
        let fd = unsafe { libc::openat(parent, name.as_ptr(), flags) };
        if fd == -1 {
            return Err(std::io::Error::last_os_error());
        }
        let fd = unsafe { OwnedFd::from_raw_fd(fd) };
        unsafe {
            failed(libc::fchmod(fd.as_raw_fd(), stat.st_mode | libc::S_IWUSR))?;
        }
        {
            // fdopendir owns a duplicate; the original remains open for openat.
            let duplicate = unsafe { libc::dup(fd.as_raw_fd()) };
            if duplicate == -1 {
                return Err(std::io::Error::last_os_error());
            }
            let directory = unsafe { libc::fdopendir(duplicate) };
            if directory.is_null() {
                let error = std::io::Error::last_os_error();
                unsafe {
                    libc::close(duplicate);
                }
                return Err(error);
            }
            let result: std::io::Result<()> = (|| {
                loop {
                    // readdir's end is verified by the final rmdir: an incomplete
                    // traversal cannot silently report a successful purge.
                    let entry = unsafe { libc::readdir(directory) };
                    if entry.is_null() {
                        break;
                    }
                    let name = unsafe { CStr::from_ptr((*entry).d_name.as_ptr()) };
                    if name.to_bytes() != b"."
                        && name.to_bytes() != b".."
                        && !(root && name.to_bytes() == super::ownership::MARKER.as_bytes())
                    {
                        child(fd.as_raw_fd(), name, false)?;
                    }
                }
                Ok(())
            })();
            unsafe {
                libc::closedir(directory);
            }
            result?;
            if root {
                let marker = CString::new(super::ownership::MARKER)?;
                unsafe {
                    failed(libc::unlinkat(fd.as_raw_fd(), marker.as_ptr(), 0))?;
                }
            }
        }
        unsafe { failed(libc::unlinkat(parent, name.as_ptr(), libc::AT_REMOVEDIR)) }
    }

    let parent = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(
            path.parent()
                .ok_or_else(|| std::io::Error::other("quarantine without parent"))?,
        )?;
    let name = CString::new(
        path.file_name()
            .ok_or_else(|| std::io::Error::other("quarantine without name"))?
            .as_bytes(),
    )?;
    child(parent.as_raw_fd(), &name, true)
}
