//! The named pipes of a bridge connection, opened under a folder termorcharness holds open:
//! the agent writes in that folder, so nothing it renames or links is followed.
use std::ffi::CString;
use std::fs::File;
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::path::Path;
use std::time::{Duration, Instant};

fn c_name(name: &str) -> io::Result<CString> {
    CString::new(name).map_err(|_| io::Error::other("nom invalide"))
}

fn open_at(dir: Option<&OwnedFd>, name: &CString, flags: libc::c_int) -> io::Result<OwnedFd> {
    let base = dir.map_or(libc::AT_FDCWD, AsRawFd::as_raw_fd);
    // SAFETY: a valid descriptor or AT_FDCWD, a NUL-terminated name; the result is owned.
    let fd = unsafe { libc::openat(base, name.as_ptr(), flags | libc::O_CLOEXEC) };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `fd` was just opened and is not owned elsewhere.
    Ok(unsafe { OwnedFd::from_raw_fd(fd) })
}

/// The folder at `path`, not a link to one.
pub(super) fn open_dir(path: &Path) -> io::Result<OwnedFd> {
    let path = CString::new(path.as_os_str().as_bytes())
        .map_err(|_| io::Error::other("chemin invalide"))?;
    open_at(
        None,
        &path,
        libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW,
    )
}

/// The folder `name` of `dir`, not a link to one.
pub(super) fn open_child_dir(dir: &OwnedFd, name: &str) -> io::Result<OwnedFd> {
    open_at(
        Some(dir),
        &c_name(name)?,
        libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW,
    )
}

fn require_fifo(fd: &OwnedFd) -> io::Result<()> {
    // SAFETY: an all-zero `stat` is valid, and `fd` is open.
    let mut stat: libc::stat = unsafe { std::mem::zeroed() };
    if unsafe { libc::fstat(fd.as_raw_fd(), &mut stat) } != 0 {
        return Err(io::Error::last_os_error());
    }
    if stat.st_mode & libc::S_IFMT != libc::S_IFIFO {
        return Err(io::Error::other("pas un tube nommé"));
    }
    Ok(())
}

/// `out` of `dir`, for writing, once the bridge reads it: within `wait`.
pub(super) fn open_writer(dir: &OwnedFd, wait: Duration) -> io::Result<File> {
    let name = c_name("out")?;
    let deadline = Instant::now() + wait;
    let fd = loop {
        match open_at(
            Some(dir),
            &name,
            libc::O_WRONLY | libc::O_NONBLOCK | libc::O_NOFOLLOW,
        ) {
            Ok(fd) => break fd,
            // No reader yet.
            Err(e) if e.raw_os_error() == Some(libc::ENXIO) && Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(e) => return Err(e),
        }
    };
    require_fifo(&fd)?;
    // SAFETY: `fd` is open; only O_NONBLOCK is cleared.
    unsafe {
        let flags = libc::fcntl(fd.as_raw_fd(), libc::F_GETFL);
        if flags < 0 || libc::fcntl(fd.as_raw_fd(), libc::F_SETFL, flags & !libc::O_NONBLOCK) < 0 {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(File::from(fd))
}

/// `in` of `dir`, for reading: waits for the bridge to open it for writing.
pub(super) fn open_reader(dir: &OwnedFd) -> io::Result<File> {
    let fd = open_at(Some(dir), &c_name("in")?, libc::O_RDONLY | libc::O_NOFOLLOW)?;
    require_fifo(&fd)?;
    Ok(File::from(fd))
}

/// Releases a reader still waiting on `in`: a writer that comes and goes ends it.
pub(super) fn release_reader(dir: &OwnedFd) {
    if let Ok(name) = c_name("in") {
        let _ = open_at(
            Some(dir),
            &name,
            libc::O_WRONLY | libc::O_NONBLOCK | libc::O_NOFOLLOW,
        );
    }
}

/// Removes the pipes and the folder `name` of `base`, without following anything.
pub(super) fn remove_connection(base: &OwnedFd, dir: &OwnedFd, name: &str) {
    for entry in ["in", "out"] {
        if let Ok(entry) = c_name(entry) {
            // SAFETY: open descriptor, NUL-terminated name.
            unsafe { libc::unlinkat(dir.as_raw_fd(), entry.as_ptr(), 0) };
        }
    }
    if let Ok(name) = c_name(name) {
        // SAFETY: open descriptor, NUL-terminated name.
        unsafe { libc::unlinkat(base.as_raw_fd(), name.as_ptr(), libc::AT_REMOVEDIR) };
    }
}
