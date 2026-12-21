//! Reads and writes beneath the worktree with `openat` + `O_NOFOLLOW` on every component
//! (the macOS equivalent of `RESOLVE_BENEATH`), or on Windows with
//! `OBJ_DONT_REPARSE` on every component.
use crate::permissions;
use std::io::{Read, Write};
use std::path::{Component, Path};

const MAX_WRITE_BYTES: usize = 4 * 1024 * 1024;

/// Writes `relative` under `root` without ever following a symlink, even one
/// the kernel swaps in during the walk (openat + O_NOFOLLOW per component).
/// Hard links are refused so a write cannot land on a file outside the worktree.
pub fn write_beneath(root: &Path, relative: &str, data: &[u8]) -> std::io::Result<()> {
    permissions::validate_relative_path(relative).map_err(std::io::Error::other)?;
    if data.len() > MAX_WRITE_BYTES {
        return Err(std::io::Error::other(format!(
            "file larger than {MAX_WRITE_BYTES} bytes"
        )));
    }
    write_checked(root, relative, data, false)
}

/// Same guarantees for a file the user joined to a message, whatever its size:
/// the limit above is for what the kernel asks to write.
pub fn write_attachment(root: &Path, relative: &str, data: &[u8]) -> std::io::Result<()> {
    permissions::validate_relative_path(relative).map_err(std::io::Error::other)?;
    write_checked(root, relative, data, false)
}

/// Creates an attachment only if no file or filesystem alias already exists.
pub fn write_attachment_new(root: &Path, relative: &str, data: &[u8]) -> std::io::Result<()> {
    permissions::validate_relative_path(relative).map_err(std::io::Error::other)?;
    write_checked(root, relative, data, true)
}

/// At most `limit` bytes of `relative` under `root`, and whether more follow.
/// The same walk as a write: a link, even one swapped in meanwhile, is never followed.
pub fn read_beneath(root: &Path, relative: &str, limit: u64) -> std::io::Result<(Vec<u8>, bool)> {
    read_file_beneath(root, relative, limit, false)
}

/// A package cannot bring in bytes through hard links to another directory.
pub(super) fn read_package_file(
    root: &Path,
    relative: &str,
    limit: u64,
) -> std::io::Result<(Vec<u8>, bool)> {
    read_file_beneath(root, relative, limit, true)
}

fn read_file_beneath(
    root: &Path,
    relative: &str,
    limit: u64,
    reject_hard_links: bool,
) -> std::io::Result<(Vec<u8>, bool)> {
    permissions::validate_relative_path(relative).map_err(std::io::Error::other)?;
    let mut data = Vec::new();
    open_checked(root, relative, reject_hard_links)?
        .take(limit + 1)
        .read_to_end(&mut data)?;
    let cut = data.len() as u64 > limit;
    data.truncate(limit as usize);
    Ok((data, cut))
}

/// What a directory holds, as the listing finds it: a link is never opened.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum EntryKind {
    /// Directory entry that can be listed separately.
    Dir,
    /// Entry representing a regular file.
    File,
    /// A symbolic link, or under Windows any reparse point (junction included).
    Link,
}

/// One name and type returned from a bounded task directory listing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    /// Name of the entry relative to the directory listed.
    pub name: String,
    /// Type reported by the filesystem without following links.
    pub kind: EntryKind,
}

/// At most `limit` entries of the directory `relative` under `root` (`""` for
/// `root` itself), and whether more follow, in the order the system gives them.
/// The same walk as a read: no link is followed on the way, and a link inside
/// is listed as one, never opened.
pub fn list_beneath(
    root: &Path,
    relative: &str,
    limit: usize,
) -> std::io::Result<(Vec<Entry>, bool)> {
    if !relative.is_empty() {
        permissions::validate_relative_path(relative).map_err(std::io::Error::other)?;
    }
    list_checked(root, relative, limit)
}

#[cfg(windows)]
fn dir_beneath(
    root: &Path,
    dirs: &[&str],
) -> std::io::Result<orcharness_kernel_platform::beneath::Dir> {
    let mut dir = orcharness_kernel_platform::beneath::Dir::open(root)?;
    for name in dirs {
        dir = dir.child(name, false)?;
    }
    Ok(dir)
}

#[cfg(windows)]
fn list_checked(root: &Path, relative: &str, limit: usize) -> std::io::Result<(Vec<Entry>, bool)> {
    let dirs: Vec<&str> = relative
        .split('/')
        .filter(|name| !name.is_empty())
        .collect();
    let (found, more) = dir_beneath(root, &dirs)?.entries(limit)?;
    let entries = found
        .into_iter()
        .map(|entry| Entry {
            kind: if entry.reparse {
                EntryKind::Link
            } else if entry.directory {
                EntryKind::Dir
            } else {
                EntryKind::File
            },
            name: entry.name,
        })
        .collect();
    Ok((entries, more))
}

#[cfg(windows)]
fn open_checked(
    root: &Path,
    relative: &str,
    reject_hard_links: bool,
) -> std::io::Result<std::fs::File> {
    use orcharness_kernel_platform::beneath::link_state;
    let parts: Vec<&str> = relative.split('/').collect();
    let (file_name, dirs) = parts.split_last().expect("validated path is not empty");
    let file = dir_beneath(root, dirs)?.open_read(file_name)?;
    let (links, reparse) = link_state(&file)?;
    if reparse || (reject_hard_links && links != 1) {
        return Err(std::io::Error::other("target is a link: refused"));
    }
    Ok(file)
}

#[cfg(unix)]
fn c_parts(relative: &str) -> std::io::Result<Vec<std::ffi::CString>> {
    use std::os::unix::ffi::OsStrExt;
    Path::new(relative)
        .components()
        .map(|c| match c {
            Component::Normal(name) => {
                std::ffi::CString::new(name.as_bytes()).map_err(std::io::Error::other)
            }
            _ => Err(std::io::Error::other("path component refused")),
        })
        .collect()
}

/// The directory `dirs` under `root`, each component opened with `O_NOFOLLOW`.
#[cfg(unix)]
fn dir_beneath(root: &Path, dirs: &[std::ffi::CString]) -> std::io::Result<std::os::fd::OwnedFd> {
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
    use std::os::unix::ffi::OsStrExt;
    let root =
        std::ffi::CString::new(root.as_os_str().as_bytes()).map_err(std::io::Error::other)?;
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

/// `readdir` says an error only through errno: clear it before each call.
#[cfg(unix)]
pub(super) fn clear_errno() {
    // SAFETY: the calling thread's own errno.
    unsafe {
        #[cfg(any(target_os = "macos", target_os = "ios"))]
        {
            *libc::__error() = 0;
        }
        #[cfg(not(any(target_os = "macos", target_os = "ios")))]
        {
            *libc::__errno_location() = 0;
        }
    }
}

#[cfg(unix)]
fn list_checked(root: &Path, relative: &str, limit: usize) -> std::io::Result<(Vec<Entry>, bool)> {
    use std::os::fd::AsRawFd;
    struct Stream(*mut libc::DIR);
    impl Drop for Stream {
        fn drop(&mut self) {
            // SAFETY: the stream is open, and closed only here.
            unsafe { libc::closedir(self.0) };
        }
    }
    let dir = dir_beneath(root, &c_parts(relative)?)?;
    // SAFETY: on success the stream owns the fd, so `dir` must not close it;
    // on failure `dir` still does.
    let stream = unsafe {
        let raw = libc::fdopendir(dir.as_raw_fd());
        if raw.is_null() {
            return Err(errno());
        }
        std::mem::forget(dir);
        Stream(raw)
    };
    let mut entries = Vec::new();
    loop {
        clear_errno();
        // SAFETY: the stream is open; the entry is read before the next call.
        let entry = unsafe { libc::readdir(stream.0) };
        if entry.is_null() {
            let error = errno();
            return match error.raw_os_error() {
                Some(0) | None => Ok((entries, false)),
                Some(_) => Err(error),
            };
        }
        // SAFETY: `readdir` returned a valid entry with a NUL-terminated name.
        let (name, d_type) = unsafe {
            (
                std::ffi::CStr::from_ptr((*entry).d_name.as_ptr()),
                (*entry).d_type,
            )
        };
        let bytes = name.to_bytes();
        if bytes == b"." || bytes == b".." {
            continue;
        }
        if entries.len() == limit {
            return Ok((entries, true));
        }
        let kind = match d_type {
            libc::DT_DIR => EntryKind::Dir,
            libc::DT_LNK => EntryKind::Link,
            libc::DT_UNKNOWN => {
                // Some file systems do not say: ask, still without following.
                // SAFETY: plain data filled by the call on a stream we hold.
                let mode = unsafe {
                    let mut stat: libc::stat = std::mem::zeroed();
                    if libc::fstatat(
                        libc::dirfd(stream.0),
                        name.as_ptr(),
                        &mut stat,
                        libc::AT_SYMLINK_NOFOLLOW,
                    ) < 0
                    {
                        return Err(errno());
                    }
                    stat.st_mode & libc::S_IFMT
                };
                match mode {
                    libc::S_IFDIR => EntryKind::Dir,
                    libc::S_IFLNK => EntryKind::Link,
                    _ => EntryKind::File,
                }
            }
            _ => EntryKind::File,
        };
        entries.push(Entry {
            name: String::from_utf8_lossy(bytes).into_owned(),
            kind,
        });
    }
}

#[cfg(unix)]
fn open_checked(
    root: &Path,
    relative: &str,
    reject_hard_links: bool,
) -> std::io::Result<std::fs::File> {
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
    let parts = c_parts(relative)?;
    let (file_name, dirs) = parts.split_last().expect("validated path is not empty");
    let dir = dir_beneath(root, dirs)?;
    // SAFETY: every fd is wrapped in OwnedFd right after a successful call.
    unsafe {
        // O_NONBLOCK: a FIFO left in the folder must not hang the read.
        let fd = libc::openat(
            dir.as_raw_fd(),
            file_name.as_ptr(),
            libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC,
        );
        if fd < 0 {
            return Err(errno());
        }
        let file = OwnedFd::from_raw_fd(fd);
        let mut stat: libc::stat = std::mem::zeroed();
        if libc::fstat(file.as_raw_fd(), &mut stat) < 0 {
            return Err(errno());
        }
        if (stat.st_mode & libc::S_IFMT) != libc::S_IFREG {
            return Err(std::io::Error::other("target is not a regular file"));
        }
        if reject_hard_links && stat.st_nlink != 1 {
            return Err(std::io::Error::other("target is a hard link: refused"));
        }
        Ok(std::fs::File::from(file))
    }
}

#[cfg(windows)]
fn write_checked(root: &Path, relative: &str, data: &[u8], exclusive: bool) -> std::io::Result<()> {
    use orcharness_kernel_platform::beneath::{link_state, Dir};
    let parts: Vec<&str> = Path::new(relative)
        .components()
        .map(|c| match c {
            Component::Normal(name) => name
                .to_str()
                .ok_or_else(|| std::io::Error::other("path component refused")),
            _ => Err(std::io::Error::other("path component refused")),
        })
        .collect::<Result<_, _>>()?;
    let (file_name, dirs) = parts.split_last().expect("validated path is not empty");
    let mut dir = Dir::open(root)?;
    for name in dirs {
        dir = dir.child(name, true)?;
    }
    let mut file = if exclusive {
        dir.create_new(file_name)?
    } else {
        dir.open_write(file_name)?
    };
    let (links, reparse) = link_state(&file)?;
    if links > 1 || reparse {
        return Err(std::io::Error::other(
            "target is not a regular file, or is a hard link: refused",
        ));
    }
    // Truncate only after the checks: a refused target is left intact.
    file.set_len(0)?;
    file.write_all(data)
}

#[cfg(unix)]
fn errno() -> std::io::Error {
    std::io::Error::last_os_error()
}

#[cfg(unix)]
fn write_checked(root: &Path, relative: &str, data: &[u8], exclusive: bool) -> std::io::Result<()> {
    use std::ffi::CString;
    use std::os::fd::{FromRawFd, OwnedFd};
    use std::os::unix::ffi::OsStrExt;
    let parts: Vec<CString> = Path::new(relative)
        .components()
        .map(|c| match c {
            Component::Normal(name) => CString::new(name.as_bytes()).map_err(std::io::Error::other),
            _ => Err(std::io::Error::other("path component refused")),
        })
        .collect::<Result<_, _>>()?;
    let root = CString::new(root.as_os_str().as_bytes()).map_err(std::io::Error::other)?;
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
        let (file_name, dirs) = parts.split_last().expect("validated path is not empty");
        for name in dirs {
            let raw = std::os::fd::AsRawFd::as_raw_fd(&dir);
            let mut fd = libc::openat(raw, name.as_ptr(), dir_flags);
            if fd < 0 && std::io::Error::last_os_error().raw_os_error() == Some(libc::ENOENT) {
                if libc::mkdirat(raw, name.as_ptr(), 0o755) < 0
                    && errno().raw_os_error() != Some(libc::EEXIST)
                {
                    return Err(errno());
                }
                fd = libc::openat(raw, name.as_ptr(), dir_flags);
            }
            if fd < 0 {
                return Err(errno());
            }
            dir = OwnedFd::from_raw_fd(fd);
        }
        let raw = std::os::fd::AsRawFd::as_raw_fd(&dir);
        // O_NONBLOCK: opening a FIFO for writing would otherwise wait for a reader,
        // holding the session before the type check below can refuse it.
        let fd = libc::openat(
            raw,
            file_name.as_ptr(),
            libc::O_WRONLY
                | libc::O_CREAT
                | libc::O_NOFOLLOW
                | libc::O_CLOEXEC
                | libc::O_NONBLOCK
                | if exclusive { libc::O_EXCL } else { 0 },
            0o644 as libc::c_uint,
        );
        if fd < 0 {
            if errno().raw_os_error() == Some(libc::ENXIO) {
                return Err(std::io::Error::other(
                    "target is not a regular file, or is a hard link: refused",
                ));
            }
            return Err(errno());
        }
        let file = OwnedFd::from_raw_fd(fd);
        let mut stat: libc::stat = std::mem::zeroed();
        if libc::fstat(std::os::fd::AsRawFd::as_raw_fd(&file), &mut stat) < 0 {
            return Err(errno());
        }
        if (stat.st_mode & libc::S_IFMT) != libc::S_IFREG || stat.st_nlink > 1 {
            return Err(std::io::Error::other(
                "target is not a regular file, or is a hard link: refused",
            ));
        }
        let flags = libc::fcntl(std::os::fd::AsRawFd::as_raw_fd(&file), libc::F_GETFL);
        if flags < 0
            || libc::fcntl(
                std::os::fd::AsRawFd::as_raw_fd(&file),
                libc::F_SETFL,
                flags & !libc::O_NONBLOCK,
            ) < 0
        {
            return Err(errno());
        }
        // Truncate only after the checks: a refused target is left intact.
        if libc::ftruncate(std::os::fd::AsRawFd::as_raw_fd(&file), 0) < 0 {
            return Err(errno());
        }
        std::fs::File::from(file).write_all(data)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exclusive_attachment_creation_preserves_existing_files() {
        let dir = tempfile::tempdir().unwrap();
        write_attachment_new(dir.path(), "batch/file", b"first").unwrap();
        let error = write_attachment_new(dir.path(), "batch/file", b"second").unwrap_err();
        assert_eq!(error.kind(), std::io::ErrorKind::AlreadyExists);
        assert_eq!(
            std::fs::read(dir.path().join("batch/file")).unwrap(),
            b"first"
        );
    }

    #[test]
    fn concurrent_exclusive_attachment_creations_have_one_winner() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("batch")).unwrap();
        let barrier = std::sync::Barrier::new(2);
        let outcomes = std::thread::scope(|scope| {
            let first = scope.spawn(|| {
                barrier.wait();
                write_attachment_new(dir.path(), "batch/file", b"first")
            });
            let second = scope.spawn(|| {
                barrier.wait();
                write_attachment_new(dir.path(), "batch/file", b"second")
            });
            [first.join().unwrap(), second.join().unwrap()]
        });
        assert_eq!(outcomes.iter().filter(|result| result.is_ok()).count(), 1);
        assert_eq!(
            outcomes
                .iter()
                .filter_map(|result| result.as_ref().err())
                .next()
                .unwrap()
                .kind(),
            std::io::ErrorKind::AlreadyExists
        );
        let saved = std::fs::read(dir.path().join("batch/file")).unwrap();
        assert!(saved == b"first" || saved == b"second");
    }

    #[cfg(windows)]
    #[test]
    fn writes_create_parents_but_never_follow_junctions_or_hard_links() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("wt");
        let outside = dir.path().join("outside");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::create_dir_all(&outside).unwrap();

        write_beneath(&root, "a/b/c.txt", b"ok").unwrap();
        assert_eq!(std::fs::read(root.join("a/b/c.txt")).unwrap(), b"ok");
        write_beneath(&root, "a/b/c.txt", b"k").unwrap();
        assert_eq!(std::fs::read(root.join("a/b/c.txt")).unwrap(), b"k");

        let status = std::process::Command::new("cmd")
            .args(["/c", "mklink", "/J"])
            .arg(root.join("link"))
            .arg(&outside)
            .stdout(std::process::Stdio::null())
            .status()
            .unwrap();
        assert!(status.success());
        assert!(write_beneath(&root, "link/x.txt", b"no").is_err());
        std::fs::write(outside.join("target"), b"keep").unwrap();
        std::fs::hard_link(outside.join("target"), root.join("hard")).unwrap();
        assert!(write_beneath(&root, "hard", b"no").is_err());
        assert_eq!(std::fs::read(outside.join("target")).unwrap(), b"keep");
        assert!(!outside.join("x.txt").exists());
        assert!(write_beneath(&root, "../orcharness.txt", b"no").is_err());
        for name in [
            "a.txt:stream",
            "CON",
            "nul.txt",
            "name.",
            "GIT~1/config",
            r"a\..\..\b",
        ] {
            assert!(write_beneath(&root, name, b"no").is_err(), "{name}");
        }
    }

    fn listed(root: &Path, relative: &str) -> Vec<(String, EntryKind)> {
        let (entries, more) = list_beneath(root, relative, 100).unwrap();
        assert!(!more);
        let mut found: Vec<_> = entries.into_iter().map(|e| (e.name, e.kind)).collect();
        found.sort();
        found
    }

    #[test]
    fn a_listing_says_what_each_entry_is_and_stops_at_its_limit() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("src/deep")).unwrap();
        std::fs::write(dir.path().join("a.txt"), b"a").unwrap();
        std::fs::write(dir.path().join("src/b.rs"), b"b").unwrap();
        assert_eq!(
            listed(dir.path(), ""),
            [
                ("a.txt".to_string(), EntryKind::File),
                ("src".to_string(), EntryKind::Dir)
            ]
        );
        assert_eq!(
            listed(dir.path(), "src"),
            [
                ("b.rs".to_string(), EntryKind::File),
                ("deep".to_string(), EntryKind::Dir)
            ]
        );
        let (cut, more) = list_beneath(dir.path(), "", 1).unwrap();
        assert!(more && cut.len() == 1);
        for refused in ["../", "..", "a.txt", "none", "/etc", "src/"] {
            assert!(list_beneath(dir.path(), refused, 10).is_err(), "{refused}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_listing_shows_a_link_without_following_it() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("wt");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(dir.path().join("secret"), b"no").unwrap();
        std::os::unix::fs::symlink(dir.path(), root.join("up")).unwrap();
        assert_eq!(listed(&root, ""), [("up".to_string(), EntryKind::Link)]);
        assert!(list_beneath(&root, "up", 10).is_err());
    }

    #[cfg(windows)]
    #[test]
    fn a_listing_shows_a_junction_without_following_it() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("wt");
        std::fs::create_dir_all(&root).unwrap();
        let status = std::process::Command::new("cmd")
            .args(["/c", "mklink", "/J"])
            .arg(root.join("up"))
            .arg(dir.path())
            .stdout(std::process::Stdio::null())
            .status()
            .unwrap();
        assert!(status.success());
        assert_eq!(listed(&root, ""), [("up".to_string(), EntryKind::Link)]);
        assert!(list_beneath(&root, "up", 10).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn writes_create_parents_but_never_follow_symlinks_or_hard_links() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("wt");
        let outside = dir.path().join("outside");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::create_dir_all(&outside).unwrap();

        write_beneath(&root, "a/b/c.txt", b"ok").unwrap();
        assert_eq!(std::fs::read(root.join("a/b/c.txt")).unwrap(), b"ok");

        std::os::unix::fs::symlink(&outside, root.join("link")).unwrap();
        assert!(write_beneath(&root, "link/x.txt", b"no").is_err());
        std::fs::write(outside.join("target"), b"keep").unwrap();
        std::os::unix::fs::symlink(outside.join("target"), root.join("file-link")).unwrap();
        assert!(write_beneath(&root, "file-link", b"no").is_err());
        std::fs::hard_link(outside.join("target"), root.join("hard")).unwrap();
        assert!(write_beneath(&root, "hard", b"no").is_err());
        assert_eq!(std::fs::read(outside.join("target")).unwrap(), b"keep");
        assert!(!outside.join("x.txt").exists());
        assert!(write_beneath(&root, "../orcharness.txt", b"no").is_err());
    }

    #[cfg(unix)]
    #[test]
    fn a_write_to_a_fifo_is_refused_without_waiting_for_a_reader() {
        let dir = tempfile::tempdir().unwrap();
        let fifo = dir.path().join("pipe");
        let name = std::ffi::CString::new(fifo.as_os_str().as_encoded_bytes()).unwrap();
        // SAFETY: a valid NUL-terminated path.
        assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o644) }, 0);
        let (done, wait) = std::sync::mpsc::channel();
        let root = dir.path().to_path_buf();
        std::thread::spawn(move || {
            let _ = done.send(write_beneath(&root, "pipe", b"no").is_err());
        });
        let refused = wait
            .recv_timeout(std::time::Duration::from_secs(5))
            .expect("a write to a FIFO must not block");
        assert!(refused);
    }
}
