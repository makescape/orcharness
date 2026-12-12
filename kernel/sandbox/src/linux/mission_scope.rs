//! A delegated cgroup v2 is a durable process domain. Only the trusted host
//! controls this directory. The kernel, engine and jobs must enter it atomically
//! at clone, before any untrusted program or effect.
use std::ffi::CString;
use std::fs::{File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::Path;
use std::time::{Duration, Instant};

/// Kept in the durable attempt intent. A reused path is a different domain.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MissionScopeId {
    /// Device of the cgroup filesystem that owns the directory.
    pub device: u64,
    /// Directory inode captured before any attempt is launched.
    pub inode: u64,
}

/// Open descriptors to one delegated cgroup and its parent, held by the host.
pub struct MissionScope {
    parent: File,
    dir: File,
    name: CString,
}

impl MissionScope {
    /// Open an existing domain by its original identity, including after daemon restart.
    pub fn reopen(root: &Path, name: &str, expected: MissionScopeId) -> io::Result<Self> {
        let parent = open_root(root)?;
        let name = domain_name(name)?;
        let dir = open_at(&parent, &name, libc::O_DIRECTORY | libc::O_RDONLY)?;
        let scope = Self { parent, dir, name };
        if scope.id()? != expected {
            return Err(io::Error::other("mission cgroup identity changed"));
        }
        Ok(scope)
    }

    /// Create a fresh domain in a directory explicitly delegated by the host.
    pub fn create(root: &Path, name: &str) -> io::Result<Self> {
        let parent = open_root(root)?;
        let name = domain_name(name)?;
        // SAFETY: the live directory fd and the validated, NUL-terminated basename
        // are held for the duration of the call.
        if unsafe { libc::mkdirat(parent.as_raw_fd(), name.as_ptr(), 0o700) } != 0 {
            return Err(io::Error::last_os_error());
        }
        let dir = open_at(&parent, &name, libc::O_DIRECTORY | libc::O_RDONLY)?;
        Ok(Self { parent, dir, name })
    }

    /// Read the identity from the open directory, independent of path replacement.
    pub fn id(&self) -> io::Result<MissionScopeId> {
        let meta = self.dir.metadata()?;
        Ok(MissionScopeId {
            device: meta.dev(),
            inode: meta.ino(),
        })
    }

    /// The kernel consumes this directory fd in `clone3(CLONE_INTO_CGROUP)`.
    /// Never pass it through to the worker or any program it can control.
    pub fn launch_directory(&self) -> io::Result<File> {
        self.dir.try_clone()
    }

    /// A receipt exists only after the cgroup is empty and removed. An empty
    /// but still live cgroup can accept new processes, so observation alone
    /// is insufficient. Missing, changed or inaccessible state proves nothing.
    pub fn seal_and_stop(self, timeout: Duration) -> io::Result<MissionScopeId> {
        let identity = self.id()?;
        let kill = CString::new("cgroup.kill").expect("fixed control name");
        let events = CString::new("cgroup.events").expect("fixed control name");
        open_at(&self.dir, &kill, libc::O_WRONLY)?.write_all(b"1")?;
        let started = Instant::now();
        loop {
            let mut state = String::new();
            open_at(&self.dir, &events, libc::O_RDONLY)?
                .take(4096)
                .read_to_string(&mut state)?;
            if !populated(&state)? {
                let current =
                    open_at(&self.parent, &self.name, libc::O_DIRECTORY | libc::O_RDONLY)?;
                let meta = current.metadata()?;
                if meta.dev() != identity.device || meta.ino() != identity.inode {
                    return Err(io::Error::other("mission cgroup replaced during stop"));
                }
                // SAFETY: the directory fd and basename refer to the host-owned cgroup
                // checked above. A cgroup that is populated cannot be removed.
                if unsafe {
                    libc::unlinkat(
                        self.parent.as_raw_fd(),
                        self.name.as_ptr(),
                        libc::AT_REMOVEDIR,
                    )
                } == 0
                {
                    return Ok(identity);
                }
                return Err(io::Error::last_os_error());
            }
            if started.elapsed() >= timeout {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "mission cgroup still populated",
                ));
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}

fn domain_name(name: &str) -> io::Result<CString> {
    match name.strip_prefix("mission-") {
        Some(id) if id.len() == 48 && id.bytes().all(|c| c.is_ascii_hexdigit()) => {
            CString::new(name).map_err(|error| io::Error::new(io::ErrorKind::InvalidInput, error))
        }
        _ => Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid mission cgroup name",
        )),
    }
}

fn open_root(root: &Path) -> io::Result<File> {
    let dir = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
        .open(root)?;
    let mut info = std::mem::MaybeUninit::<libc::statfs>::uninit();
    // SAFETY: fstatfs writes one statfs on success into the provided buffer.
    if unsafe { libc::fstatfs(dir.as_raw_fd(), info.as_mut_ptr()) } != 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: the preceding call initialized the structure on success.
    if unsafe { info.assume_init() }.f_type as u64 != 0x6367_7270 {
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "missions require a delegated cgroup v2 directory",
        ));
    }
    Ok(dir)
}

fn open_at(dir: &File, name: &CString, flags: i32) -> io::Result<File> {
    // SAFETY: the path is NUL-terminated and the directory fd is held by the caller.
    let fd = unsafe {
        libc::openat(
            dir.as_raw_fd(),
            name.as_ptr(),
            flags | libc::O_NOFOLLOW | libc::O_CLOEXEC,
        )
    };
    if fd < 0 {
        Err(io::Error::last_os_error())
    } else {
        // SAFETY: openat returned a new descriptor, moved to File for cleanup.
        Ok(unsafe { File::from_raw_fd(fd) })
    }
}

fn populated(text: &str) -> io::Result<bool> {
    let mut rows = text
        .lines()
        .filter_map(|line| line.strip_prefix("populated "));
    match (rows.next(), rows.next()) {
        (Some("0"), None) => Ok(false),
        (Some("1"), None) => Ok(true),
        _ => Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid cgroup.events populated value",
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_regular_filesystem_cannot_supply_a_process_domain() {
        let directory = tempfile::tempdir().unwrap();
        let name = format!("mission-{}", "a".repeat(48));
        let result = MissionScope::create(directory.path(), &name);
        assert!(matches!(result, Err(error) if error.kind() == io::ErrorKind::Unsupported));
        assert!(!directory.path().join(name).exists());
    }

    #[test]
    fn only_a_single_kernel_populated_result_is_evidence() {
        assert!(!populated("populated 0\nfrozen 0\n").unwrap());
        assert!(populated("populated 1\nfrozen 0\n").unwrap());
        for malformed in ["", "populated 2", "populated 0\npopulated 1"] {
            assert!(populated(malformed).is_err());
        }
        assert!(domain_name("../cgroup.procs").is_err());
    }
}
