//! A delegated cgroup v2 is a durable process domain. Only the trusted host
//! controls this directory. The kernel, engine and jobs must enter it atomically
//! at clone, before any untrusted program or effect.
use std::ffi::CString;
use std::fs::{File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::fd::{AsRawFd, FromRawFd, RawFd};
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
        let checked = (|| {
            let dir = open_at(&parent, &name, libc::O_DIRECTORY | libc::O_RDONLY)?;
            let kill = CString::new("cgroup.kill").expect("fixed control name");
            open_at(&dir, &kill, libc::O_WRONLY)?;
            if scope_populated(&dir)? {
                return Err(io::Error::other(
                    "new mission cgroup was unexpectedly populated",
                ));
            }
            Ok(dir)
        })();
        match checked {
            Ok(dir) => Ok(Self { parent, dir, name }),
            Err(error) => {
                remove_empty(&parent, &name)?;
                Err(error)
            }
        }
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

    /// Verify that this empty domain can start a trusted child atomically.
    /// The child waits on a private pipe, runs no program and exits when the
    /// host closes the pipe. This tests the kernel primitive for a launcher,
    /// independently of any engine, interpreter or sandbox profile.
    pub fn probe_atomic_launch(&self) -> io::Result<()> {
        if scope_populated(&self.dir)? {
            return Err(io::Error::other(
                "atomic launch probe requires an empty mission cgroup",
            ));
        }
        let (reader, writer) = io::pipe()?;
        // SAFETY: the child calls only async-signal-safe functions and exits
        // through _exit without unwinding.
        let pid = unsafe { clone_into_cgroup(&self.dir)? };
        if pid == 0 {
            wait_for_pipe_close(reader.as_raw_fd(), writer.as_raw_fd());
        }
        let appeared = scope_populated(&self.dir);
        drop(writer);
        drop(reader);
        let status = wait_for_child(pid)?;
        if !appeared?
            || !libc::WIFEXITED(status)
            || libc::WEXITSTATUS(status) != 0
            || scope_populated(&self.dir)?
        {
            return Err(io::Error::other(
                "atomic launch probe did not observe the exact domain lifecycle",
            ));
        }
        Ok(())
    }

    /// Seal an already drained domain after admission has been closed. A live
    /// but empty directory can still accept processes. Only successful removal
    /// returns an identity suitable for a durable stop receipt.
    pub fn seal_when_empty(&self) -> io::Result<Option<MissionScopeId>> {
        if scope_populated(&self.dir)? {
            return Ok(None);
        }
        let identity = self.current_identity()?;
        // If a task arrived between the observation and removal, the kernel
        // rejects removal and the caller has no stop receipt.
        remove_empty(&self.parent, &self.name)?;
        Ok(Some(identity))
    }

    /// Force termination over the exact cgroup, then prove it is sealed and
    /// empty. A missing, changed or inaccessible domain does not prove a stop.
    pub fn seal_and_stop(self, timeout: Duration) -> io::Result<MissionScopeId> {
        self.current_identity()?;
        let kill = CString::new("cgroup.kill").expect("fixed control name");
        open_at(&self.dir, &kill, libc::O_WRONLY)?.write_all(b"1")?;
        let started = Instant::now();
        loop {
            if let Some(identity) = self.seal_when_empty()? {
                return Ok(identity);
            }
            if started.elapsed() >= timeout {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "mission cgroup still populated",
                ));
            }
            std::thread::sleep(
                Duration::from_millis(10).min(timeout.saturating_sub(started.elapsed())),
            );
        }
    }

    fn current_identity(&self) -> io::Result<MissionScopeId> {
        let identity = self.id()?;
        let current = open_at(&self.parent, &self.name, libc::O_DIRECTORY | libc::O_RDONLY)?;
        let meta = current.metadata()?;
        if meta.dev() != identity.device || meta.ino() != identity.inode {
            return Err(io::Error::other("mission cgroup replaced during stop"));
        }
        Ok(identity)
    }
}

/// The caller must take the result 0 branch in the child immediately and use
/// only async-signal-safe calls before exiting. There is no shared memory.
unsafe fn clone_into_cgroup(dir: &File) -> io::Result<libc::pid_t> {
    // Include through the cgroup field in Linux's clone_args ABI.
    const CLONE_INTO_CGROUP: u64 = 1 << 33;
    let mut args = [0_u64; 11];
    args[0] = CLONE_INTO_CGROUP;
    args[4] = libc::SIGCHLD as u64;
    args[10] = dir.as_raw_fd() as u64;
    // SAFETY: args holds the clone_args fields, aligned and initialized.
    let pid = unsafe {
        libc::syscall(
            libc::SYS_clone3,
            args.as_ptr(),
            std::mem::size_of_val(&args),
        )
    };
    if pid < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(pid as libc::pid_t)
}

fn wait_for_pipe_close(reader: RawFd, writer: RawFd) -> ! {
    // SAFETY: these descriptors belong to the probe pipe in this child.
    unsafe {
        libc::close(writer);
        let mut byte = 0_u8;
        let result = libc::read(reader, (&mut byte as *mut u8).cast(), 1);
        libc::_exit(if result == 0 { 0 } else { 1 });
    }
}

fn wait_for_child(pid: libc::pid_t) -> io::Result<libc::c_int> {
    let mut status = 0;
    loop {
        // SAFETY: clone3 returned this direct child and waitpid writes the
        // status into the live integer on success.
        if unsafe { libc::waitpid(pid, &mut status, 0) } == pid {
            return Ok(status);
        }
        let error = io::Error::last_os_error();
        if error.kind() != io::ErrorKind::Interrupted {
            return Err(error);
        }
    }
}

fn scope_populated(dir: &File) -> io::Result<bool> {
    let events = CString::new("cgroup.events").expect("fixed control name");
    let mut state = String::new();
    open_at(dir, &events, libc::O_RDONLY)?
        .take(4096)
        .read_to_string(&mut state)?;
    populated(&state)
}

fn remove_empty(parent: &File, name: &CString) -> io::Result<()> {
    // SAFETY: the live directory fd and validated NUL-terminated basename
    // are held during the syscall. The kernel refuses populated cgroups.
    if unsafe { libc::unlinkat(parent.as_raw_fd(), name.as_ptr(), libc::AT_REMOVEDIR) } == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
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
    use std::path::PathBuf;
    use std::sync::Mutex;

    // A native child must not inherit another running probe's lease pipe.
    static NATIVE_PROBE: Mutex<()> = Mutex::new(());

    #[test]
    fn a_regular_filesystem_cannot_supply_a_process_domain() {
        let directory = tempfile::tempdir().unwrap();
        let name = format!("mission-{}", "a".repeat(48));
        let result = MissionScope::create(directory.path(), &name);
        assert!(matches!(result, Err(error) if error.kind() == io::ErrorKind::Unsupported));
        assert!(!directory.path().join(name).exists());
    }

    #[test]
    fn a_restart_cannot_reopen_a_regular_directory_as_a_scope() {
        let directory = tempfile::tempdir().unwrap();
        let name = format!("mission-{}", "b".repeat(48));
        let path = directory.path().join(&name);
        std::fs::create_dir(&path).unwrap();
        let meta = path.metadata().unwrap();
        let id = MissionScopeId {
            device: meta.dev(),
            inode: meta.ino(),
        };
        let result = MissionScope::reopen(directory.path(), &name, id);
        assert!(matches!(result, Err(error) if error.kind() == io::ErrorKind::Unsupported));
        assert!(path.is_dir());
    }

    #[test]
    fn force_stop_refuses_a_replaced_or_missing_domain_before_signalling() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path();
        let name = format!("mission-{}", "c".repeat(48));
        let original = root.join(&name);
        let moved = root.join("moved");
        std::fs::create_dir(&original).unwrap();
        std::fs::write(original.join("cgroup.events"), b"populated 0\n").unwrap();
        std::fs::write(original.join("cgroup.kill"), b"untouched").unwrap();
        let scope = || MissionScope {
            parent: File::open(root).unwrap(),
            dir: File::open(&original).unwrap(),
            name: domain_name(&name).unwrap(),
        };
        let missing = scope();
        let replaced = scope();
        std::fs::rename(&original, &moved).unwrap();
        assert!(missing.seal_and_stop(Duration::ZERO).is_err());
        std::fs::create_dir(&original).unwrap();
        std::fs::write(original.join("cgroup.kill"), b"untouched").unwrap();
        assert!(replaced.seal_and_stop(Duration::ZERO).is_err());
        for path in [moved, original] {
            assert_eq!(
                std::fs::read(path.join("cgroup.kill")).unwrap(),
                b"untouched"
            );
        }
    }

    #[test]
    fn a_live_or_unremovable_domain_cannot_supply_a_stop_receipt() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path();
        let name = format!("mission-{}", "d".repeat(48));
        let path = root.join(&name);
        std::fs::create_dir(&path).unwrap();
        let events = path.join("cgroup.events");
        std::fs::write(&events, b"populated 1\n").unwrap();
        let scope = MissionScope {
            parent: File::open(root).unwrap(),
            dir: File::open(&path).unwrap(),
            name: domain_name(&name).unwrap(),
        };
        assert_eq!(scope.seal_when_empty().unwrap(), None);
        std::fs::write(&events, b"populated 0\n").unwrap();
        // In the fixture this is an ordinary file and prevents rmdir.
        assert_eq!(
            scope.seal_when_empty().unwrap_err().raw_os_error(),
            Some(libc::ENOTEMPTY)
        );
        assert!(path.is_dir());
    }

    // Only an explicitly provided, already delegated Linux cgroup may be
    // written. The ordinary suite exercises refusal without changing the host.
    #[test]
    #[ignore = "requires an explicitly delegated cgroup v2 directory"]
    fn native_atomic_probe_reopens_and_seals_the_domain() {
        let _probe = NATIVE_PROBE
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let (root, name) = native_domain();
        let root = root.as_path();
        let scope = MissionScope::create(root, &name).unwrap();
        let id = scope.id().unwrap();
        let result = scope.probe_atomic_launch();
        drop(scope);
        let reopened = MissionScope::reopen(root, &name, id).unwrap();
        assert_eq!(reopened.seal_when_empty().unwrap(), Some(id));
        assert!(MissionScope::reopen(root, &name, id).is_err());
        result.unwrap();
    }

    #[test]
    #[ignore = "requires an explicitly delegated cgroup v2 directory"]
    fn native_force_stop_kills_detached_session_after_reopen() {
        let _probe = NATIVE_PROBE
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let (root, name) = native_domain();
        let scope = MissionScope::create(&root, &name).unwrap();
        let id = scope.id().unwrap();
        let result = detached_stop(&root, &name, scope, id);
        // On an error the child's pipe has been closed and the child reaped.
        // Remove only the domain created above, still by its original identity.
        match MissionScope::reopen(&root, &name, id) {
            Ok(scope) => assert_eq!(scope.seal_when_empty().unwrap(), Some(id)),
            Err(error) => assert_eq!(error.kind(), io::ErrorKind::NotFound),
        }
        assert_eq!(
            root.join(&name).symlink_metadata().unwrap_err().kind(),
            io::ErrorKind::NotFound
        );
        result.unwrap();
    }

    fn native_domain() -> (PathBuf, String) {
        let root = std::env::var_os("ORCHARNESS_TEST_MISSION_CGROUP")
            .expect("supply a dedicated delegated cgroup v2 directory");
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let name = format!("mission-{nonce:032x}{:016x}", std::process::id());
        (PathBuf::from(root), name)
    }

    fn detached_stop(
        root: &Path,
        name: &str,
        scope: MissionScope,
        id: MissionScopeId,
    ) -> io::Result<()> {
        let (lease_reader, lease_writer) = io::pipe()?;
        let (mut ready_reader, ready_writer) = io::pipe()?;
        // SAFETY: the child performs the async-signal-safe operations below
        // and exits via _exit on every branch.
        let pid = unsafe { clone_into_cgroup(&scope.dir)? };
        if pid == 0 {
            // SAFETY: the pipe fds are inherited by the child. One byte records
            // successful setsid before it waits only on its own lease.
            unsafe {
                libc::close(ready_reader.as_raw_fd());
                if libc::setsid() < 0
                    || libc::write(ready_writer.as_raw_fd(), b"1".as_ptr().cast(), 1) != 1
                {
                    libc::_exit(2);
                }
                libc::close(ready_writer.as_raw_fd());
            }
            wait_for_pipe_close(lease_reader.as_raw_fd(), lease_writer.as_raw_fd());
        }
        let mut child = ProbeChild {
            pid,
            lease: Some(lease_writer),
        };
        drop(ready_writer);
        drop(lease_reader);
        let mut ready = libc::pollfd {
            fd: ready_reader.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: ready is one valid pollfd; it borrows the open pipe reader.
        let status = unsafe { libc::poll(&mut ready, 1, 3_000) };
        if status < 0 {
            return Err(io::Error::last_os_error());
        }
        if status == 0 {
            return Err(io::Error::new(io::ErrorKind::TimedOut, "setsid probe"));
        }
        let mut ack = [0];
        ready_reader.read_exact(&mut ack)?;
        // SAFETY: the child stays ours until explicitly reaped.
        if ack != *b"1" || unsafe { libc::getsid(pid) } != pid {
            return Err(io::Error::other(
                "probe child did not create its own session",
            ));
        }
        if scope.seal_when_empty()?.is_some() {
            return Err(io::Error::other("sealed a populated probe domain"));
        }
        drop(scope);
        let wrong_id = MissionScopeId {
            inode: id.inode ^ 1,
            ..id
        };
        if MissionScope::reopen(root, name, wrong_id).is_ok() {
            return Err(io::Error::other(
                "reopened probe domain under a different identity",
            ));
        }
        let reopened = MissionScope::reopen(root, name, id)?;
        if reopened.seal_and_stop(Duration::from_secs(3))? != id {
            return Err(io::Error::other("stop receipt used the wrong identity"));
        }
        let status = child.reap()?;
        if !libc::WIFSIGNALED(status) || libc::WTERMSIG(status) != libc::SIGKILL {
            return Err(io::Error::other(
                "detached probe child did not die from forced stop",
            ));
        }
        Ok(())
    }

    struct ProbeChild {
        pid: libc::pid_t,
        lease: Option<io::PipeWriter>,
    }

    impl ProbeChild {
        fn reap(&mut self) -> io::Result<libc::c_int> {
            let result = wait_for_child(self.pid);
            self.lease = None;
            result
        }
    }

    impl Drop for ProbeChild {
        fn drop(&mut self) {
            if self.lease.take().is_some() {
                // The child has no workload. EOF lets this exact child exit
                // and be reaped even if a probe check or cgroup stop failed.
                let _ = wait_for_child(self.pid);
            }
        }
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
