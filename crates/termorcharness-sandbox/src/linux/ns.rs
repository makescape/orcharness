//! The namespaces of a launch and what is mounted in them: the denied roots
//! hidden under an empty tmpfs (not even a name or a size leaks, which Landlock
//! alone would let `stat` see), the task's paths bound back in place, the
//! protected paths bound read-only over themselves, and a /proc of the
//! namespace's own processes. Nothing of it reaches the user's mount namespace.

use super::diagnose::{mount_api_refusal, userns_refusal, Machine, Step};
use std::ffi::{CStr, CString};
use std::os::fd::{AsRawFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

/// What to enable when the namespace's own /proc is refused.
pub(crate) const PROC_HELP: &str = "/proc du sandbox refusé : un /proc partiellement masqué \
    ne se remonte pas (dans Docker, --security-opt systempaths=unconfined)";

/// New user, mount and PID namespaces (the latter for the children), with the
/// same uid and gid inside, and a network namespace when `network` is asked
/// (its loopback down until [`loopback_up`]). The mount namespace is private.
pub(crate) fn enter(network: bool) -> Result<(), String> {
    // Named from the machine's files, read only once a step has failed.
    let refused = |step: Step, e: std::io::Error| {
        let machine = Machine::read();
        userns_refusal(step, &e, &machine, machine.launcher())
    };
    // SAFETY: plain syscalls.
    let (uid, gid) = unsafe { (libc::geteuid(), libc::getegid()) };
    let mut flags = libc::CLONE_NEWUSER | libc::CLONE_NEWNS | libc::CLONE_NEWPID;
    if network {
        flags |= libc::CLONE_NEWNET;
    }
    // SAFETY: plain syscall; the launcher has a single thread.
    if unsafe { libc::unshare(flags) } != 0 {
        let error = std::io::Error::last_os_error();
        return Err(refused(Step::Unshare, error));
    }
    // Before gid_map, which an unprivileged process may only write after it.
    match std::fs::write("/proc/self/setgroups", "deny") {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
            return Err(refused(Step::Setgroups, e));
        }
        _ => {}
    }
    std::fs::write("/proc/self/uid_map", format!("{uid} {uid} 1"))
        .map_err(|e| refused(Step::UidMap, e))?;
    std::fs::write("/proc/self/gid_map", format!("{gid} {gid} 1"))
        .map_err(|e| refused(Step::GidMap, e))?;
    mount(None, c"/", None, libc::MS_REC | libc::MS_PRIVATE)
        .map_err(|e| refused(Step::PrivateMounts, e))
}

/// Brings up the loopback of the network namespace entered by [`enter`]: the
/// launcher holds `CAP_NET_ADMIN` in its user namespace, which owns it.
pub(crate) fn loopback_up() -> Result<(), String> {
    use std::os::fd::FromRawFd;
    let error = |e: std::io::Error| format!("boucle locale du sandbox : {e}");
    // SAFETY: plain syscall; the descriptor is owned below.
    let fd = unsafe { libc::socket(libc::AF_INET, libc::SOCK_DGRAM | libc::SOCK_CLOEXEC, 0) };
    if fd < 0 {
        return Err(error(std::io::Error::last_os_error()));
    }
    // SAFETY: a descriptor just opened and owned by nobody else.
    let socket = unsafe { OwnedFd::from_raw_fd(fd) };
    // SAFETY: a zeroed ifreq is valid; its name is "lo" and a NUL.
    let mut request: libc::ifreq = unsafe { std::mem::zeroed() };
    for (to, from) in request.ifr_name.iter_mut().zip(b"lo\0") {
        *to = *from as libc::c_char;
    }
    // SAFETY: SIOCGIFFLAGS then SIOCSIFFLAGS on a valid ifreq, its flags in the union.
    unsafe {
        if libc::ioctl(socket.as_raw_fd(), libc::SIOCGIFFLAGS as _, &mut request) != 0 {
            return Err(error(std::io::Error::last_os_error()));
        }
        request.ifr_ifru.ifru_flags |= libc::IFF_UP as libc::c_short;
        if libc::ioctl(socket.as_raw_fd(), libc::SIOCSIFFLAGS as _, &request) != 0 {
            return Err(error(std::io::Error::last_os_error()));
        }
    }
    Ok(())
}

/// Covers each denied root with an empty read-only tmpfs, then binds back the
/// paths of `shown` beneath it, at the same place. A denied folder inside a shown
/// path (a secret store of a readable home) is covered the same way once that path
/// is back, after the roots: Landlock refuses its content anyway (`rules::readable_around`),
/// the tmpfs hides its names too.
pub(crate) fn hide(denied: &[PathBuf], shown: &[PathBuf]) -> Result<(), String> {
    let cwd = std::env::current_dir().ok();
    let inside_shown = |root: &PathBuf| shown.iter().any(|path| root.starts_with(path));
    // A denied link is hidden where it leads, never mounted over by its name.
    let mut roots: Vec<&PathBuf> = denied
        .iter()
        .filter(|root| root.is_dir() && !root.is_symlink())
        .collect();
    // The roots first, by length, then the folders inside a shown path, by length.
    roots.sort_by_key(|root| (inside_shown(root), root.as_os_str().len()));
    let mut covered: Vec<&PathBuf> = Vec::new();
    for root in roots {
        // Inside a shown path, only a covered folder that is itself inside one hides it
        // already: a covered root holds the shown path, bound back whole.
        if covered
            .iter()
            .any(|outer| root.starts_with(outer) && inside_shown(outer) == inside_shown(root))
            || shown.iter().any(|path| path == root)
        {
            continue;
        }
        let mut beneath: Vec<&PathBuf> = shown
            .iter()
            .filter(|path| path.starts_with(root))
            .filter(|path| {
                // A path inside another shown path beneath this root comes back with it.
                !shown.iter().any(|other| {
                    other != *path && path.starts_with(other) && other.starts_with(root)
                })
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

/// Holds the `.git` of the worktree `root` (`git_protected`) as it is now, by
/// descriptors opened once without following links, so that what is bound is what
/// was checked: a `.git` regular file (a linked worktree's) is bound read-only over
/// itself; a `.git` directory gets each of [`crate::GIT_SETTINGS`] that exists, not
/// as a link, bound read-only, then is bound over itself writable, so that it
/// cannot be renamed or removed (a mount point is busy) while a commit still writes
/// in it. A `.git` link or none: nothing (a link would be bound, not what git reads).
pub(crate) fn protect_git(root: &Path) -> Result<(), String> {
    let error = |e: std::io::Error| format!("dossier git de {} : {e}", root.display());
    let absent = |e: &std::io::Error| e.raw_os_error() == Some(libc::ENOENT);
    let root_fd = open_at(None, root, libc::O_DIRECTORY).map_err(error)?;
    let git = match open_at(Some(&root_fd), Path::new(crate::GIT_ENTRY), 0) {
        Ok(git) => git,
        Err(e) if absent(&e) => return Ok(()),
        Err(e) => return Err(error(e)),
    };
    match kind(&git).map_err(error)? {
        libc::S_IFREG => bind(&git, true).map_err(error),
        libc::S_IFDIR => {
            for name in crate::GIT_SETTINGS {
                let setting = match open_at(Some(&git), Path::new(name), 0) {
                    Ok(setting) => setting,
                    Err(e) if absent(&e) => continue,
                    Err(e) => return Err(error(e)),
                };
                if kind(&setting).map_err(error)? != libc::S_IFLNK {
                    bind(&setting, true).map_err(error)?;
                }
            }
            // Last, and with what is bound beneath it: the settings come along.
            bind(&git, false).map_err(error)
        }
        _ => Ok(()),
    }
}

/// The probe's try of what [`protect_git`] needs, in its own namespace and on
/// nothing of the user's: a tmpfs over a folder of the system, a folder made in it,
/// bound read-only over itself by descriptor, then written to, which must fail. An
/// environment that refuses the mount API by descriptor (a seccomp profile that
/// allows `mount` but not `open_tree`) is refused here, at backend selection,
/// rather than at each launch in a worktree with a `.git`.
pub(crate) fn probe_bind() -> Result<(), String> {
    let mounts = |e: std::io::Error| {
        let machine = Machine::read();
        userns_refusal(Step::PrivateMounts, &e, &machine, machine.launcher())
    };
    let refused = |e: std::io::Error| mount_api_refusal(&e, &Machine::read());
    // Any folder of the system: the tmpfs hides it in this namespace only.
    let base = ["/tmp", "/mnt", "/media", "/srv", "/opt", "/var", "/usr"]
        .iter()
        .map(Path::new)
        .find(|path| path.is_dir())
        .ok_or("sonde du montage : aucun dossier système où monter un tmpfs")?;
    let target = c_path(base).map_err(mounts)?;
    let flags = libc::MS_NOSUID | libc::MS_NODEV;
    mount(Some(c"tmpfs"), &target, Some(c"tmpfs"), flags).map_err(mounts)?;
    let held = base.join("termorcharness-probe");
    std::fs::create_dir(&held).map_err(mounts)?;
    let fd = open_at(None, &held, libc::O_DIRECTORY).map_err(mounts)?;
    bind(&fd, true).map_err(refused)?;
    match std::fs::create_dir(held.join("written")) {
        Err(e) if e.raw_os_error() == Some(libc::EROFS) => Ok(()),
        Err(e) => Err(format!("sonde du montage par descripteur : {e}")),
        Ok(()) => Err(
            "sonde du montage par descripteur : le dossier lié en lecture seule reste \
             inscriptible"
                .into(),
        ),
    }
}

/// `name` opened as a path only, never through a link at its last component,
/// relative to `dir` when given.
pub(super) fn open_at(
    dir: Option<&OwnedFd>,
    name: &Path,
    flags: libc::c_int,
) -> std::io::Result<OwnedFd> {
    use std::os::fd::FromRawFd;
    let name = c_path(name)?;
    let dir = dir.map_or(libc::AT_FDCWD, |dir| dir.as_raw_fd());
    let flags = libc::O_PATH | libc::O_NOFOLLOW | libc::O_CLOEXEC | flags;
    // SAFETY: a valid C string and directory descriptor; the result is owned below.
    let fd = unsafe { libc::openat(dir, name.as_ptr(), flags) };
    if fd < 0 {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: a descriptor just opened and owned by nobody else.
    Ok(unsafe { OwnedFd::from_raw_fd(fd) })
}

/// The `S_IFMT` bits of what `fd` names.
fn kind(fd: &OwnedFd) -> std::io::Result<libc::mode_t> {
    Ok(stat(fd)?.st_mode & libc::S_IFMT)
}

/// `fstat` of what `fd` names (an `O_PATH` descriptor included).
pub(super) fn stat(fd: &OwnedFd) -> std::io::Result<libc::stat> {
    // SAFETY: fstat fills the zeroed struct it is given.
    let mut stat: libc::stat = unsafe { std::mem::zeroed() };
    if unsafe { libc::fstat(fd.as_raw_fd(), &mut stat) } != 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(stat)
}

/// Binds what `fd` names over itself, read-only or not, by descriptor at both
/// ends (the mount API of Linux 5.12, below the 6.7 the backend needs): a copy of
/// its tree, with what is mounted beneath it, made read-only while detached, then
/// moved onto the same node. Nothing is looked up by name again.
fn bind(fd: &OwnedFd, read_only: bool) -> std::io::Result<()> {
    use std::os::fd::FromRawFd;
    // linux/mount.h, not all of it exported by libc.
    const OPEN_TREE_CLONE: libc::c_uint = 1;
    const MOVE_MOUNT_F_EMPTY_PATH: libc::c_uint = 0x04;
    const MOVE_MOUNT_T_EMPTY_PATH: libc::c_uint = 0x40;
    const MOUNT_ATTR_RDONLY: u64 = 1;
    #[repr(C)]
    struct MountAttr {
        attr_set: u64,
        attr_clr: u64,
        propagation: u64,
        userns_fd: u64,
    }
    let check = |result: libc::c_long| match result {
        -1 => Err(std::io::Error::last_os_error()),
        n => Ok(n),
    };
    let empty = c"";
    let recursive = libc::AT_EMPTY_PATH | libc::AT_RECURSIVE;
    // SAFETY: plain syscalls on valid descriptors and C strings; the tree's
    // descriptor is owned below.
    let tree = check(unsafe {
        libc::syscall(
            libc::SYS_open_tree,
            fd.as_raw_fd(),
            empty.as_ptr(),
            (OPEN_TREE_CLONE | libc::O_CLOEXEC as libc::c_uint) as libc::c_uint
                | recursive as libc::c_uint,
        )
    })?;
    // SAFETY: a descriptor just returned and owned by nobody else.
    let tree = unsafe { OwnedFd::from_raw_fd(tree as libc::c_int) };
    if read_only {
        let attr = MountAttr {
            attr_set: MOUNT_ATTR_RDONLY,
            attr_clr: 0,
            propagation: 0,
            userns_fd: 0,
        };
        // SAFETY: as above; `attr` lives across the call and its size is given.
        check(unsafe {
            libc::syscall(
                libc::SYS_mount_setattr,
                tree.as_raw_fd(),
                empty.as_ptr(),
                recursive as libc::c_uint,
                &attr as *const MountAttr,
                std::mem::size_of::<MountAttr>(),
            )
        })?;
    }
    // SAFETY: as above.
    check(unsafe {
        libc::syscall(
            libc::SYS_move_mount,
            tree.as_raw_fd(),
            empty.as_ptr(),
            fd.as_raw_fd(),
            empty.as_ptr(),
            MOVE_MOUNT_F_EMPTY_PATH | MOVE_MOUNT_T_EMPTY_PATH,
        )
    })?;
    Ok(())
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
