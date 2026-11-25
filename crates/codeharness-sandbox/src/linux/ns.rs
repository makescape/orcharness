//! The namespaces of a launch and what is mounted in them: the denied roots
//! hidden under an empty tmpfs (not even a name or a size leaks, which Landlock
//! alone would let `stat` see), the task's paths bound back in place, the
//! protected paths bound read-only over themselves, and a /proc of the
//! namespace's own processes. Nothing of it reaches the user's mount namespace.

use std::ffi::{CStr, CString};
use std::os::fd::{AsRawFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

/// What to enable when an unprivileged user namespace is refused, or comes
/// without the capabilities it should hold inside (Ubuntu's AppArmor).
const USERNS_HELP: &str = "il faut les espaces de noms utilisateur non privilégiés : sysctl \
    kernel.unprivileged_userns_clone=1 ; sous Ubuntu 23.10 et plus, \
    kernel.apparmor_restrict_unprivileged_userns=0 ou un profil AppArmor `userns,` pour \
    codeharness ; dans Docker, --security-opt seccomp=unconfined";

/// What to enable when the namespace's own /proc is refused.
pub(crate) const PROC_HELP: &str = "/proc du sandbox refusé : un /proc partiellement masqué \
    ne se remonte pas (dans Docker, --security-opt systempaths=unconfined)";

/// New user, mount and PID namespaces (the latter for the children), with the
/// same uid and gid inside. The mount namespace is private.
pub(crate) fn enter() -> Result<(), String> {
    let refused = |what: &str, e: std::io::Error| format!("{what} : {e} ; {USERNS_HELP}");
    // SAFETY: plain syscalls.
    let (uid, gid) = unsafe { (libc::geteuid(), libc::getegid()) };
    let flags = libc::CLONE_NEWUSER | libc::CLONE_NEWNS | libc::CLONE_NEWPID;
    // SAFETY: plain syscall; the launcher has a single thread.
    if unsafe { libc::unshare(flags) } != 0 {
        let error = std::io::Error::last_os_error();
        return Err(refused("espace de noms utilisateur refusé", error));
    }
    // Before gid_map, which an unprivileged process may only write after it.
    match std::fs::write("/proc/self/setgroups", "deny") {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
            return Err(refused("/proc/self/setgroups", e));
        }
        _ => {}
    }
    std::fs::write("/proc/self/uid_map", format!("{uid} {uid} 1"))
        .map_err(|e| refused("/proc/self/uid_map", e))?;
    std::fs::write("/proc/self/gid_map", format!("{gid} {gid} 1"))
        .map_err(|e| refused("/proc/self/gid_map", e))?;
    mount(None, c"/", None, libc::MS_REC | libc::MS_PRIVATE)
        .map_err(|e| refused("espace de noms de montage", e))
}

/// Covers each denied root with an empty read-only tmpfs, then binds back the
/// paths of `shown` beneath it, at the same place. A denied root inside a shown
/// path stays as it is: hiding it would hide the path too, and Landlock still
/// refuses its content.
pub(crate) fn hide(denied: &[PathBuf], shown: &[PathBuf]) -> Result<(), String> {
    let cwd = std::env::current_dir().ok();
    let mut roots: Vec<&PathBuf> = denied.iter().filter(|root| root.is_dir()).collect();
    roots.sort_by_key(|root| root.as_os_str().len());
    let mut covered: Vec<&PathBuf> = Vec::new();
    for root in roots {
        if covered.iter().any(|outer| root.starts_with(outer))
            || shown.iter().any(|path| root.starts_with(path))
        {
            continue;
        }
        let mut beneath: Vec<&PathBuf> = shown
            .iter()
            .filter(|path| path.starts_with(root))
            .filter(|path| {
                // A path inside another shown path comes back with it.
                !shown
                    .iter()
                    .any(|other| other != *path && path.starts_with(other))
            })
            .collect();
        // A path given twice (readable and writable) is bound once.
        beneath.sort();
        beneath.dedup();
        cover(root, &beneath).map_err(|e| format!("dossier masqué {} : {e}", root.display()))?;
        covered.push(root);
    }
    // The launcher's folder may have been covered: go back to it through the
    // bound path, so that the program sees it where it is.
    if let Some(cwd) = cwd {
        let _ = std::env::set_current_dir(cwd);
    }
    Ok(())
}

fn cover(root: &Path, beneath: &[&PathBuf]) -> std::io::Result<()> {
    // Opened before the tmpfs hides them; bound from the descriptor after.
    let held: Vec<(&PathBuf, OwnedFd, bool)> = beneath
        .iter()
        .map(|path| Ok((*path, path_fd(path)?, path.is_dir())))
        .collect::<std::io::Result<_>>()?;
    let target = c_path(root)?;
    let flags = libc::MS_NOSUID | libc::MS_NODEV;
    mount(Some(c"tmpfs"), &target, Some(c"tmpfs"), flags)?;
    for (path, fd, is_dir) in &held {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        if *is_dir {
            std::fs::create_dir(path)?;
        } else {
            std::fs::File::create(path)?;
        }
        let source = CString::new(format!("/proc/self/fd/{}", fd.as_raw_fd()))?;
        mount(
            Some(&source),
            &c_path(path)?,
            None,
            libc::MS_BIND | libc::MS_REC,
        )?;
    }
    mount(
        None,
        &target,
        None,
        libc::MS_REMOUNT | libc::MS_RDONLY | flags,
    )
}

fn path_fd(path: &Path) -> std::io::Result<OwnedFd> {
    use std::os::unix::fs::OpenOptionsExt;
    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_PATH | libc::O_NOFOLLOW)
        .open(path)?;
    Ok(file.into())
}

/// Binds `path` read-only over itself: neither written, removed nor renamed
/// (a mount point is busy), whatever the rights on the folder it is in.
pub(crate) fn protect(path: &Path) -> Result<(), String> {
    let error = |e: std::io::Error| format!("chemin protégé {} : {e}", path.display());
    let target = c_path(path).map_err(error)?;
    mount(Some(&target), &target, None, libc::MS_BIND | libc::MS_REC).map_err(error)?;
    // A remount inside a user namespace must keep the flags of the mount it
    // copies (nosuid, nodev…), or it is refused.
    let kept = kept_flags(&target).map_err(error)?;
    mount(
        None,
        &target,
        None,
        libc::MS_BIND | libc::MS_REMOUNT | libc::MS_RDONLY | kept,
    )
    .map_err(error)
}

/// A /proc of the PID namespace, mounted by its init: `/proc/<pid>` then
/// names the same process as the pid a program sees. A /proc partly masked
/// (a container) refuses it.
pub(crate) fn mount_proc() -> Result<(), String> {
    mount(
        Some(c"proc"),
        c"/proc",
        Some(c"proc"),
        libc::MS_NOSUID | libc::MS_NODEV | libc::MS_NOEXEC,
    )
    .map_err(|e| format!("{PROC_HELP} ({e})"))
}

fn kept_flags(path: &CStr) -> std::io::Result<libc::c_ulong> {
    // `ST_*` of statvfs(3) and the `MS_*` they stand for.
    const FLAGS: [(libc::c_ulong, libc::c_ulong); 6] = [
        (2, libc::MS_NOSUID),
        (4, libc::MS_NODEV),
        (8, libc::MS_NOEXEC),
        (1024, libc::MS_NOATIME),
        (2048, libc::MS_NODIRATIME),
        (4096, libc::MS_RELATIME),
    ];
    // SAFETY: statvfs fills the zeroed struct it is given.
    let mut stat: libc::statvfs = unsafe { std::mem::zeroed() };
    if unsafe { libc::statvfs(path.as_ptr(), &mut stat) } != 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(FLAGS
        .iter()
        .filter(|(st, _)| stat.f_flag & st != 0)
        .fold(0, |flags, (_, ms)| flags | ms))
}

fn c_path(path: &Path) -> std::io::Result<CString> {
    Ok(CString::new(path.as_os_str().as_bytes())?)
}

fn mount(
    source: Option<&CStr>,
    target: &CStr,
    kind: Option<&CStr>,
    flags: libc::c_ulong,
) -> std::io::Result<()> {
    let pointer = |text: Option<&CStr>| text.map_or(std::ptr::null(), CStr::as_ptr);
    // SAFETY: valid C strings or null, no data argument.
    let result = unsafe {
        libc::mount(
            pointer(source),
            target.as_ptr(),
            pointer(kind),
            flags,
            std::ptr::null(),
        )
    };
    match result {
        0 => Ok(()),
        _ => Err(std::io::Error::last_os_error()),
    }
}
