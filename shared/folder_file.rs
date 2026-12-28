//! One file of the user's folder looked at, replaced or removed, by its path beneath the
//! folder and never through a link: `openat` with `O_NOFOLLOW` on every component, then
//! calls on the folder that was opened. A replacement is a new file renamed onto the old
//! one, so that a stop leaves the old bytes or the new ones. Compiled into the Kernel and
//! into Orcharness Bash, whose hosts write in the user's folders by this alone.

use std::ffi::{CStr, CString};
use std::io::{Error, ErrorKind, Read, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::{Component, Path};

/// A regular file with one name, as it is.
pub struct Found {
    pub bytes: Vec<u8>,
    /// Its permission bits.
    pub perm: u32,
}

/// What is at a path.
pub enum Look {
    Absent,
    File(Found),
    Folder,
    /// A folder of the path is a file: nothing can be there.
    Beneath(String),
    /// A link, there or on the way, or a second name of a file: what it leads to may be
    /// outside the folder.
    Link,
    /// A socket, a device.
    Other,
}

fn errno() -> Error {
    Error::last_os_error()
}

/// The components of a path beneath a folder: names only.
pub fn c_parts(relative: &str) -> std::io::Result<Vec<CString>> {
    Path::new(relative)
        .components()
        .map(|c| match c {
            Component::Normal(name) => CString::new(name.as_bytes()).map_err(Error::other),
            _ => Err(Error::other("path component refused")),
        })
        .collect()
}

/// The directory `dirs` under `root`, each component opened with `O_NOFOLLOW`.
pub fn dir_beneath(root: &Path, dirs: &[CString]) -> std::io::Result<OwnedFd> {
    let root = CString::new(root.as_os_str().as_bytes()).map_err(Error::other)?;
    let dir_flags = libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC;
    // SAFETY: every fd is wrapped in OwnedFd right after a successful call.
    unsafe {
        let fd = libc::open(
            root.as_ptr(),
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC,
        );
        if fd < 0 {
            return Err(errno());
        }
        let mut dir = OwnedFd::from_raw_fd(fd);
        for name in dirs {
            let fd = libc::openat(dir.as_raw_fd(), name.as_ptr(), dir_flags);
            if fd < 0 {
                return Err(errno());
            }
            dir = OwnedFd::from_raw_fd(fd);
        }
        Ok(dir)
    }
}

fn stat_at(dir: &OwnedFd, name: &CStr) -> std::io::Result<Option<libc::stat>> {
    // SAFETY: plain data filled by the call, on a folder and a name we hold.
    unsafe {
        let mut stat: libc::stat = std::mem::zeroed();
        if libc::fstatat(
            dir.as_raw_fd(),
            name.as_ptr(),
            &mut stat,
            libc::AT_SYMLINK_NOFOLLOW,
        ) < 0
        {
            let error = errno();
            return match error.kind() {
                ErrorKind::NotFound => Ok(None),
                _ => Err(error),
            };
        }
        Ok(Some(stat))
    }
}

fn split(path: &str) -> std::io::Result<(Vec<CString>, CString)> {
    let mut parts = c_parts(path)?;
    let name = parts
        .pop()
        .ok_or_else(|| Error::other("a path without a name"))?;
    Ok((parts, name))
}

/// What is at `path` beneath `root` now. Only the first component that is no folder counts.
pub fn look(root: &Path, path: &str) -> std::io::Result<Look> {
    let (dirs, name) = split(path)?;
    for depth in 0..dirs.len() {
        let dir = dir_beneath(root, &dirs[..depth])?;
        let Some(stat) = stat_at(&dir, &dirs[depth])? else {
            return Ok(Look::Absent);
        };
        match stat.st_mode & libc::S_IFMT {
            libc::S_IFDIR => {}
            libc::S_IFREG => {
                let above: Vec<&str> = path.split('/').take(depth + 1).collect();
                return Ok(Look::Beneath(above.join("/")));
            }
            libc::S_IFLNK => return Ok(Look::Link),
            _ => return Ok(Look::Other),
        }
    }
    // Opened again as a whole: a folder that became a link meanwhile fails here.
    let dir = dir_beneath(root, &dirs)?;
    let Some(stat) = stat_at(&dir, &name)? else {
        return Ok(Look::Absent);
    };
    match stat.st_mode & libc::S_IFMT {
        libc::S_IFREG if stat.st_nlink == 1 => {}
        libc::S_IFREG | libc::S_IFLNK => return Ok(Look::Link),
        libc::S_IFDIR => return Ok(Look::Folder),
        _ => return Ok(Look::Other),
    }
    // SAFETY: the descriptor is owned by the file right after a successful call.
    let mut file = unsafe {
        let fd = libc::openat(
            dir.as_raw_fd(),
            name.as_ptr(),
            libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC,
        );
        if fd < 0 {
            return Err(errno());
        }
        std::fs::File::from_raw_fd(fd)
    };
    // The file that was opened, whatever took its name since it was looked at.
    let meta = file.metadata()?;
    if !meta.is_file() || meta.nlink() != 1 {
        return Ok(Look::Link);
    }
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)?;
    Ok(Look::File(Found {
        bytes,
        perm: meta.mode() & 0o7777,
    }))
}

/// Puts `bytes` at `path`, its folders made when they are gone. `perm`: its permission bits,
/// else those a new file gets. `like`: a file is there, whose attributes the new one takes.
/// `temporary`: the name of the new file until it takes its place, in the same folder.
pub fn put(
    root: &Path,
    path: &str,
    temporary: &str,
    bytes: &[u8],
    perm: Option<u32>,
    exec: bool,
    like: bool,
) -> std::io::Result<()> {
    let (dirs, name) = split(path)?;
    let temporary = CString::new(temporary).map_err(Error::other)?;
    for depth in 0..dirs.len() {
        let dir = dir_beneath(root, &dirs[..depth])?;
        // SAFETY: a folder and a name we hold.
        if unsafe { libc::mkdirat(dir.as_raw_fd(), dirs[depth].as_ptr(), 0o777) } < 0 {
            let error = errno();
            if error.kind() != ErrorKind::AlreadyExists {
                return Err(error);
            }
        }
    }
    let dir = dir_beneath(root, &dirs)?;
    drop_temporary(&dir, &temporary)?;
    // SAFETY: the descriptor is owned by the file right after a successful call; every other
    // call is given a folder and names we hold.
    unsafe {
        let fd = libc::openat(
            dir.as_raw_fd(),
            temporary.as_ptr(),
            libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            if exec { 0o777 } else { 0o666 } as libc::c_uint,
        );
        if fd < 0 {
            return Err(errno());
        }
        let mut file = std::fs::File::from_raw_fd(fd);
        let written = (|| {
            file.write_all(bytes)?;
            if like {
                take_attributes(&dir, &name, &file)?;
            }
            if let Some(perm) = perm {
                let perm = match (exec, perm & 0o100 != 0) {
                    // Whoever reads it runs it, as git does.
                    (true, false) => perm | ((perm & 0o444) >> 2),
                    (false, true) => perm & !0o111,
                    _ => perm,
                };
                if libc::fchmod(file.as_raw_fd(), perm as libc::mode_t) < 0 {
                    return Err(errno());
                }
            }
            // `sync_data` empties the cache of the disk itself on macOS, for each file.
            if libc::fsync(file.as_raw_fd()) < 0 {
                return Err(errno());
            }
            if libc::renameat(
                dir.as_raw_fd(),
                temporary.as_ptr(),
                dir.as_raw_fd(),
                name.as_ptr(),
            ) < 0
            {
                return Err(errno());
            }
            Ok(())
        })();
        if written.is_err() {
            let _ = drop_temporary(&dir, &temporary);
        }
        written
    }
}

/// The access list and the extended attributes of the file `name` (a Finder tag), which a
/// new file in its place would lose.
#[cfg(target_os = "macos")]
fn take_attributes(dir: &OwnedFd, name: &CStr, file: &std::fs::File) -> std::io::Result<()> {
    // SAFETY: both descriptors are open for the time of the call.
    unsafe {
        let fd = libc::openat(
            dir.as_raw_fd(),
            name.as_ptr(),
            libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC,
        );
        if fd < 0 {
            return Err(errno());
        }
        let old = OwnedFd::from_raw_fd(fd);
        let what = libc::COPYFILE_ACL | libc::COPYFILE_XATTR;
        if libc::fcopyfile(
            old.as_raw_fd(),
            file.as_raw_fd(),
            std::ptr::null_mut(),
            what,
        ) < 0
        {
            return Err(errno());
        }
        Ok(())
    }
}

#[cfg(not(target_os = "macos"))]
fn take_attributes(_: &OwnedFd, _: &CStr, _: &std::fs::File) -> std::io::Result<()> {
    Ok(())
}

/// Removes the file at `path`, then the folders it leaves empty, `root` aside.
pub fn remove(root: &Path, path: &str) -> std::io::Result<()> {
    let (mut dirs, name) = split(path)?;
    let dir = dir_beneath(root, &dirs)?;
    // SAFETY: a folder and a name we hold.
    if unsafe { libc::unlinkat(dir.as_raw_fd(), name.as_ptr(), 0) } < 0 {
        return Err(errno());
    }
    while let Some(last) = dirs.pop() {
        let dir = dir_beneath(root, &dirs)?;
        // SAFETY: as above. One that holds anything stays, as the system refuses it.
        if unsafe { libc::unlinkat(dir.as_raw_fd(), last.as_ptr(), libc::AT_REMOVEDIR) } < 0 {
            break;
        }
    }
    Ok(())
}

/// Removes what a stop left of a replacement at `path`.
pub fn sweep(root: &Path, path: &str, temporary: &str) -> std::io::Result<()> {
    let (dirs, _) = split(path)?;
    let temporary = CString::new(temporary).map_err(Error::other)?;
    match dir_beneath(root, &dirs) {
        Ok(dir) => drop_temporary(&dir, &temporary),
        // Its folder is gone, or is one no more: so is the file.
        Err(_) => Ok(()),
    }
}

fn drop_temporary(dir: &OwnedFd, temporary: &CStr) -> std::io::Result<()> {
    // SAFETY: a folder and a name we hold.
    if unsafe { libc::unlinkat(dir.as_raw_fd(), temporary.as_ptr(), 0) } < 0 {
        let error = errno();
        if error.kind() != ErrorKind::NotFound {
            return Err(error);
        }
    }
    Ok(())
}

/// Removes the empty folder at `path`.
pub fn remove_folder(root: &Path, path: &str) -> std::io::Result<()> {
    let (dirs, name) = split(path)?;
    let dir = dir_beneath(root, &dirs)?;
    // SAFETY: a folder and a name we hold.
    if unsafe { libc::unlinkat(dir.as_raw_fd(), name.as_ptr(), libc::AT_REMOVEDIR) } < 0 {
        return Err(errno());
    }
    Ok(())
}
