//! Reads worktree files for the harness, which is not sandboxed: never through
//! a symlink, even one swapped in by the kernel after the listing (one `openat`
//! with `O_NOFOLLOW_ANY` on macOS, `O_NOFOLLOW` on every component elsewhere),
//! never a file with other hard links, and
//! never a FIFO or device. Binary and oversized files are left out, the same
//! way for the scan and for the index.
#[cfg(unix)]
use std::ffi::CString;
use std::io::Read;
#[cfg(unix)]
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
#[cfg(unix)]
use std::os::unix::ffi::OsStrExt;
use std::path::Path;

/// Larger files are skipped (generated data, not code).
pub const MAX_FILE_BYTES: u64 = 8 * 1024 * 1024;
/// A NUL byte in the first bytes marks a binary file, as in ripgrep.
const BINARY_PROBE: usize = 8192;

/// Treats a file as binary if a NUL byte appears in its initial probe window.
pub fn is_binary(content: &[u8]) -> bool {
    content[..content.len().min(BINARY_PROBE)].contains(&0)
}

/// Reason a worktree file was omitted from the search.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Skip {
    /// The entry disappeared or is absent from the worktree.
    Missing,
    /// The entry is a symlink or another unsupported file type.
    NotRegular,
    /// The regular file has multiple hard links.
    Linked,
    /// The file exceeds the per-file search size limit.
    TooLarge,
    /// The content contains a NUL byte in the binary probe window.
    Binary,
    /// The path is invalid or could not be read safely.
    Unreadable,
}

/// The worktree root, opened once and shared by the reading threads.
#[cfg(unix)]
pub struct Root(OwnedFd);
#[cfg(windows)]
/// The worktree root handle used for reads beneath it without following reparse points.
pub struct Root(orcharness_kernel_platform::beneath::Dir);

#[cfg(unix)]
fn open_at(dir: i32, name: &CString, flags: i32) -> std::io::Result<OwnedFd> {
    // macOS refuses O_NOFOLLOW together with O_NOFOLLOW_ANY (EINVAL).
    #[cfg(target_os = "macos")]
    let nofollow = if flags & libc::O_NOFOLLOW_ANY != 0 {
        0
    } else {
        libc::O_NOFOLLOW
    };
    #[cfg(not(target_os = "macos"))]
    let nofollow = libc::O_NOFOLLOW;
    // SAFETY: plain syscall on a valid fd and a NUL-terminated name.
    let fd = unsafe { libc::openat(dir, name.as_ptr(), flags | libc::O_CLOEXEC | nofollow) };
    if fd < 0 {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: `fd` was just returned by openat and is owned here.
    Ok(unsafe { OwnedFd::from_raw_fd(fd) })
}

#[cfg(windows)]
impl Root {
    /// Opens the directory once for subsequent reads relative to its handle.
    pub fn open(path: &Path) -> std::io::Result<Self> {
        orcharness_kernel_platform::beneath::Dir::open(path).map(Self)
    }

    fn open_file(&self, parts: &[&str]) -> Result<std::fs::File, Skip> {
        // A link where a directory or the file should be fails the open, with
        // a code that varies by kind of link: anything but "missing" is a skip.
        let skip = |e: std::io::Error| match e.kind() {
            std::io::ErrorKind::NotFound => Skip::Missing,
            std::io::ErrorKind::InvalidInput => Skip::Unreadable,
            _ => Skip::NotRegular,
        };
        let (file, dirs) = parts.split_last().ok_or(Skip::Unreadable)?;
        let Some((first, rest)) = dirs.split_first() else {
            return self.0.open_read(file).map_err(skip);
        };
        let mut dir = self.0.child(first, false).map_err(skip)?;
        for name in rest {
            dir = dir.child(name, false).map_err(skip)?;
        }
        dir.open_read(file).map_err(skip)
    }

    fn links(file: &std::fs::File) -> Result<u64, Skip> {
        let (links, reparse) =
            orcharness_kernel_platform::beneath::link_state(file).map_err(|_| Skip::Unreadable)?;
        if reparse {
            return Err(Skip::NotRegular);
        }
        Ok(links as u64)
    }
}

#[cfg(unix)]
impl Root {
    /// Opens the directory once for subsequent relative reads without following links.
    pub fn open(path: &Path) -> std::io::Result<Self> {
        let name = CString::new(path.as_os_str().as_bytes()).map_err(std::io::Error::other)?;
        open_at(libc::AT_FDCWD, &name, libc::O_RDONLY | libc::O_DIRECTORY).map(Self)
    }

    fn open_file(&self, parts: &[&str]) -> Result<std::fs::File, Skip> {
        let cstr = |p: &str| CString::new(p).map_err(|_| Skip::Unreadable);
        let skip = |e: std::io::Error| match e.raw_os_error() {
            Some(libc::ENOENT) => Skip::Missing,
            // A symlink where a directory or the file should be (macOS says
            // ENOTDIR for a directory component, ELOOP for the last one).
            Some(libc::ELOOP) | Some(libc::ENOTDIR) => Skip::NotRegular,
            _ => Skip::Unreadable,
        };
        // O_NONBLOCK: opening a FIFO must not hang; it is refused just below.
        let flags = libc::O_RDONLY | libc::O_NONBLOCK;
        // One lookup by the kernel, which refuses a symlink on any component:
        // a third of the system time of opening each directory in turn.
        #[cfg(target_os = "macos")]
        let fd = open_at(
            self.0.as_raw_fd(),
            &cstr(&parts.join("/"))?,
            flags | libc::O_NOFOLLOW_ANY,
        )
        .map_err(skip)?;
        #[cfg(not(target_os = "macos"))]
        let fd = {
            let (dirs, file) = parts.split_at(parts.len() - 1);
            let mut current: Option<OwnedFd> = None;
            for dir in dirs {
                let at = current
                    .as_ref()
                    .map_or(self.0.as_raw_fd(), |fd| fd.as_raw_fd());
                current = Some(
                    open_at(at, &cstr(dir)?, libc::O_RDONLY | libc::O_DIRECTORY).map_err(skip)?,
                );
            }
            let at = current
                .as_ref()
                .map_or(self.0.as_raw_fd(), |fd| fd.as_raw_fd());
            open_at(at, &cstr(file[0])?, flags).map_err(skip)?
        };
        Ok(std::fs::File::from(fd))
    }

    fn links(file: &std::fs::File) -> Result<u64, Skip> {
        let meta = file.metadata().map_err(|_| Skip::Unreadable)?;
        Ok(std::os::unix::fs::MetadataExt::nlink(&meta))
    }
}

impl Root {
    /// Text of `relative`, or why it is left out.
    pub fn read(&self, relative: &str) -> Result<Vec<u8>, Skip> {
        let parts: Vec<&str> = relative.split('/').collect();
        if parts
            .iter()
            .any(|p| p.is_empty() || *p == "." || *p == "..")
        {
            return Err(Skip::Unreadable);
        }
        let mut file = self.open_file(&parts)?;
        let meta = file.metadata().map_err(|_| Skip::Unreadable)?;
        if !meta.file_type().is_file() {
            return Err(Skip::NotRegular);
        }
        if Self::links(&file)? > 1 {
            return Err(Skip::Linked);
        }
        if meta.len() > MAX_FILE_BYTES {
            return Err(Skip::TooLarge);
        }
        let mut content = Vec::with_capacity(meta.len() as usize);
        file.by_ref()
            .take(MAX_FILE_BYTES + 1)
            .read_to_end(&mut content)
            .map_err(|_| Skip::Unreadable)?;
        if content.len() as u64 > MAX_FILE_BYTES {
            return Err(Skip::TooLarge);
        }
        if is_binary(&content) {
            return Err(Skip::Binary);
        }
        Ok(content)
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn links_fifos_binaries_and_escapes_are_refused() {
        let dir = tempfile::tempdir().unwrap();
        let root_path = dir.path().join("wt");
        let outside = dir.path().join("outside");
        std::fs::create_dir_all(root_path.join("src")).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(outside.join("secret"), "private key").unwrap();
        std::fs::write(root_path.join("src/a.rs"), "fn main() {}\n").unwrap();
        std::fs::write(root_path.join("bin"), b"\x00\x01").unwrap();
        std::os::unix::fs::symlink(outside.join("secret"), root_path.join("link")).unwrap();
        std::os::unix::fs::symlink(&outside, root_path.join("dirlink")).unwrap();
        std::fs::hard_link(outside.join("secret"), root_path.join("hard")).unwrap();
        let fifo = CString::new(root_path.join("fifo").as_os_str().as_bytes()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(fifo.as_ptr(), 0o600) }, 0);

        let root = Root::open(&root_path).unwrap();
        assert_eq!(root.read("src/a.rs").unwrap(), b"fn main() {}\n");
        assert_eq!(root.read("link"), Err(Skip::NotRegular));
        assert_eq!(root.read("dirlink/secret"), Err(Skip::NotRegular));
        assert_eq!(root.read("hard"), Err(Skip::Linked));
        assert_eq!(root.read("fifo"), Err(Skip::NotRegular));
        assert_eq!(root.read("bin"), Err(Skip::Binary));
        assert_eq!(root.read("absent"), Err(Skip::Missing));
        assert_eq!(root.read("../outside/secret"), Err(Skip::Unreadable));
        assert_eq!(root.read("src//a.rs"), Err(Skip::Unreadable));
    }
}
