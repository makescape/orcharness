//! What differs between operating systems, one place per concern. The other
//! modules call these functions instead of `std::os::unix` or `/proc`, so a new
//! platform (Windows) fills this file and one sandbox backend (`sandbox.rs`,
//! `Backend::native`), without re-cutting the modules that use them:
//!
//! - process control: `user_id`, `process_group`, `kill_group`, `new_session`,
//!   `terminate`, `watch_parent` (a child dies with its parent), `detach` (an engine CLI in a
//!   session of its own that dies with its parent, on Linux and macOS),
//!   `follow_parent` (the runner stops its turn when the daemon is gone, where
//!   the kernel cannot kill it), `exec`, `self_exe`, `child_groups` (macOS);
//!   `random_hex`;
//! - private files and locks: `private`, `private_dir`, `set_private_dir`,
//!   `create_in`, `sync_dir`, `nofollow`, `lock`, `owned`, `identity`, `is_executable`, `is_socket`,
//!   `abandoned_socket`, `link`;
//! - local IPC: `Listener` and `Stream` (Unix sockets: the daemon socket, the
//!   proxy socket, the per-turn approval sockets), `accepted`, `at_socket_path`
//!   and `SOCKET_PATH_MAX`;
//! - identity and randomness: `uuid`, `account_home`;
//! - standard streams: `take_stdout` (the `--stdio` transport), `one_output`.
//!
//! Linux and macOS share the Unix calls; the few constants and calls that differ
//! between them are selected here with `cfg`.

#[path = "../../shared/process_watch.rs"]
mod process_watch;

use std::ffi::{CString, c_char, c_int};
use std::fs::{DirBuilder, File, FileType, Metadata, OpenOptions};
use std::io::Read;
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::unix::fs::{DirBuilderExt, FileTypeExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;

/// Local IPC between the daemon, its clients, the runner and its proxy.
pub use std::os::unix::net::{UnixListener as Listener, UnixStream as Stream};

unsafe extern "C" {
    fn geteuid() -> u32;
    fn getppid() -> i32;
    fn getpid() -> i32;
    fn getsid(pid: i32) -> i32;
    fn setsid() -> i32;
    fn kill(pid: i32, signal: c_int) -> c_int;
    fn flock(fd: c_int, operation: c_int) -> c_int;
    fn fcntl(fd: c_int, command: c_int, ...) -> c_int;
    fn dup2(from: c_int, to: c_int) -> c_int;
    fn openat(dir: c_int, path: *const c_char, flags: c_int, ...) -> c_int;
}

#[cfg(target_os = "linux")]
mod flags {
    use std::ffi::c_int;
    pub const O_WRONLY: c_int = 0o1;
    pub const O_CREAT: c_int = 0o100;
    pub const O_EXCL: c_int = 0o200;
    pub const O_CLOEXEC: c_int = 0o2000000;
    #[cfg(any(target_arch = "aarch64", target_arch = "arm"))]
    pub const O_NOFOLLOW: c_int = 0o100000;
    #[cfg(not(any(target_arch = "aarch64", target_arch = "arm")))]
    pub const O_NOFOLLOW: c_int = 0o400000;
    pub const F_DUPFD_CLOEXEC: c_int = 1030;
}

#[cfg(target_os = "macos")]
mod flags {
    use std::ffi::c_int;
    pub const O_WRONLY: c_int = 0x1;
    pub const O_CREAT: c_int = 0x200;
    pub const O_EXCL: c_int = 0x800;
    pub const O_CLOEXEC: c_int = 0x0100_0000;
    pub const O_NOFOLLOW: c_int = 0x100;
    pub const F_DUPFD_CLOEXEC: c_int = 67;
}

const SIGKILL: c_int = 9;
const SIGTERM: c_int = 15;

pub fn user_id() -> u32 {
    // SAFETY: geteuid takes no arguments and returns the effective user ID.
    unsafe { geteuid() }
}

/// The child leads a new process group: killing the group kills what it started.
pub fn process_group(command: &mut Command) -> &mut Command {
    command.process_group(0)
}

/// `SIGKILL` to the process group `group`.
pub fn kill_group(group: u32) {
    // SAFETY: kill takes plain integers; a negative pid names a process group.
    unsafe { kill(-(group as i32), SIGKILL) };
}

/// Asks the processes of the group `group` to end (`SIGTERM`).
pub fn terminate_group(group: u32) {
    // SAFETY: kill takes plain integers; a negative pid names a process group.
    unsafe { kill(-(group as i32), SIGTERM) };
}

/// Asks the process `pid`, a child of this one not waited for yet, to end (`SIGTERM`).
pub fn terminate(pid: u32) {
    // SAFETY: kill takes plain integers; an unwaited child keeps its pid.
    unsafe { kill(pid as i32, SIGTERM) };
}

/// Whether a process of the group `group` is still there.
pub fn group_alive(group: u32) -> bool {
    const EPERM: i32 = 1;
    // SAFETY: kill takes plain integers; signal 0 only checks.
    let checked = unsafe { kill(-(group as i32), 0) };
    checked == 0 || std::io::Error::last_os_error().raw_os_error() == Some(EPERM)
}

/// The child leads a new session (no controlling terminal), and so its own
/// process group: nothing it starts can join a group of the caller's session,
/// and neither the terminal (`SIGINT`, `SIGHUP`) nor a signal it sends to its
/// own group or session reaches the caller. Asked twice, the second is a no-op.
/// (bwrap does it itself with `--new-session`.)
pub fn new_session(command: &mut Command) -> &mut Command {
    // SAFETY: getsid, getpid and setsid are async-signal-safe and touch no
    // memory of the parent.
    unsafe {
        command.pre_exec(|| {
            if getsid(0) != getpid() && setsid() < 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    command
}

/// An engine CLI (Claude Code, Codex, Grok, OpenCode): a session of its own
/// (`new_session`), killed with its process group by `kill_group(pid)`, and
/// ended with that group when this process dies, even by `SIGKILL`: a sentinel
/// process forked into the child's group waits for this process or the child to
/// exit (kqueue on macOS, pidfd on Linux) and kills the group in the first case.
/// On Linux the child also gets the parent-death signal (`watch_parent`), which
/// ends the child alone.
pub fn detach(command: &mut Command) -> &mut Command {
    new_session(command);
    watch_parent(command);
    process_watch::watch_process_group(command);
    command
}

/// Linux: the child gets `SIGKILL` when this process dies. Elsewhere the kernel
/// has no such request: the runner follows its parent itself (`follow_parent`),
/// and the engine CLIs end when the runner closes their pipes.
#[cfg(target_os = "linux")]
pub fn watch_parent(command: &mut Command) {
    const PR_SET_PDEATHSIG: i32 = 1;
    let parent = std::process::id();
    unsafe extern "C" {
        fn prctl(option: i32, value: usize, arg3: usize, arg4: usize, arg5: usize) -> i32;
    }
    // SAFETY: this pre-exec hook makes only Linux process-control calls. The
    // parent is captured before spawn so an exit before the hook also aborts.
    unsafe {
        command.pre_exec(move || {
            if prctl(PR_SET_PDEATHSIG, SIGKILL as usize, 0, 0, 0) != 0 {
                return Err(std::io::Error::last_os_error());
            }
            if getppid() as u32 != parent {
                return Err(std::io::Error::from(std::io::ErrorKind::BrokenPipe));
            }
            Ok(())
        });
    }
}

#[cfg(not(target_os = "linux"))]
pub fn watch_parent(_: &mut Command) {}

/// Without a parent-death signal (macOS), a runner whose daemon is gone stops
/// its turn as the Stop does (`stop`: the turn's stop file), then exits if the
/// turn has not ended within the Stop's own delay.
pub fn follow_parent(stop: Option<&Path>) {
    if cfg!(target_os = "linux") {
        return;
    }
    // SAFETY: getppid takes no arguments.
    let parent = unsafe { getppid() };
    let stop = stop.map(Path::to_path_buf);
    std::thread::spawn(move || {
        // SAFETY: as above.
        while unsafe { getppid() } == parent {
            std::thread::sleep(std::time::Duration::from_millis(250));
        }
        if let Some(stop) = stop {
            let _ = File::create(stop);
        }
        std::thread::sleep(std::time::Duration::from_secs(40));
        std::process::exit(1);
    });
}

/// Replace this process with `command` (same pid), `arg0` as its name.
pub fn exec(command: &mut Command, arg0: std::ffi::OsString) -> std::io::Error {
    command.arg0(arg0).exec()
}

/// This binary, to start again (re-exec, relays, the sandbox's init). On Linux,
/// `/proc/self/exe` still names it when the file was replaced since.
pub fn self_exe() -> std::io::Result<PathBuf> {
    if cfg!(target_os = "linux") {
        Ok(PathBuf::from("/proc/self/exe"))
    } else {
        std::env::current_exe()
    }
}

/// The process groups led by the children of `parent`: every command the
/// sandbox's init runs leads its own group (`bash::run`).
#[cfg(target_os = "macos")]
pub fn child_groups(parent: u32) -> Vec<u32> {
    unsafe extern "C" {
        fn proc_listchildpids(ppid: i32, buffer: *mut i32, size: c_int) -> c_int;
    }
    let mut pids = [0i32; 256];
    let size = std::mem::size_of_val(&pids) as c_int;
    // SAFETY: the buffer is valid for `size` bytes; the call returns the number of pids.
    let count = unsafe { proc_listchildpids(parent as i32, pids.as_mut_ptr(), size) };
    let count = (count.max(0) as usize).min(pids.len());
    pids[..count]
        .iter()
        .filter(|&&pid| pid > 1)
        .map(|&pid| pid as u32)
        .collect()
}

/// Created owner-only (`0600`).
pub fn private(options: &mut OpenOptions) -> &mut OpenOptions {
    options.mode(0o600)
}

/// Created owner-only (`0700`).
pub fn private_dir(builder: &mut DirBuilder) -> &mut DirBuilder {
    builder.mode(0o700)
}

pub fn set_private_dir(path: &Path) -> std::io::Result<()> {
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700))
}

/// Owner-only (`0600`) from now on: the daemon socket.
pub fn set_private_file(path: &Path) -> std::io::Result<()> {
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))
}

/// A script of this process, run by it and what it starts.
pub fn set_executable(path: &Path) -> std::io::Result<()> {
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700))
}

/// Opening never follows a symbolic link in the last component.
pub fn nofollow(options: &mut OpenOptions) -> &mut OpenOptions {
    options.custom_flags(flags::O_NOFOLLOW)
}

/// A new owner-only file `name` in the directory `dir` already open, whatever
/// its path names since: never through a link, never over an entry.
pub fn create_in(dir: &File, name: &str) -> std::io::Result<File> {
    let name = CString::new(name).map_err(|_| std::io::ErrorKind::InvalidInput)?;
    let flags = flags::O_WRONLY | flags::O_CREAT | flags::O_EXCL | flags::O_NOFOLLOW;
    // SAFETY: the name is a valid C string; the mode is the variadic argument.
    let fd = unsafe {
        openat(
            dir.as_raw_fd(),
            name.as_ptr(),
            flags | flags::O_CLOEXEC,
            0o600 as std::ffi::c_uint,
        )
    };
    if fd < 0 {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: the descriptor was just opened and is owned by nobody else.
    Ok(unsafe { File::from_raw_fd(fd) })
}

/// An exclusive lock held as long as the file stays open, or an error at once.
pub fn lock(file: &File) -> std::io::Result<()> {
    // File::try_lock requires Rust 1.89. The Kernel takes the same flock.
    const LOCK_EX: c_int = 2;
    const LOCK_NB: c_int = 4;
    // SAFETY: flock takes a descriptor this file owns.
    if unsafe { flock(file.as_raw_fd(), LOCK_EX | LOCK_NB) } == 0 {
        Ok(())
    } else {
        Err(std::io::Error::last_os_error())
    }
}

/// Owned by the user running this process.
pub fn owned(info: &Metadata) -> bool {
    info.uid() == user_id()
}

/// The same file (device and inode).
pub fn same_file(a: &Metadata, b: &Metadata) -> bool {
    a.dev() == b.dev() && a.ino() == b.ino()
}

/// Its device and inode, as the Kernel records the identity of a folder it was given.
pub fn place(info: &Metadata) -> (u64, u64) {
    (info.dev(), info.ino())
}

/// Tells a file or folder from another made later at the same path.
pub fn identity(info: &Metadata) -> String {
    let born = info.created().ok();
    let born = born.and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok());
    let born = born.map_or(0, |time| time.as_nanos());
    format!("{}:{}:{born}", info.dev(), info.ino())
}

/// Read-only RPC files. The daemon keeps the rules for the names and bounds;
/// this module opens each component relative to an already open directory.
pub mod preview {
    mod managed;
    mod release;

    pub const RELEASE_SUPPORTED: bool = cfg!(target_os = "macos");

    use super::*;
    use orcharness_rpc::files::Kind;
    use std::ffi::CStr;
    use std::io::{Error, ErrorKind, Result};
    use std::os::unix::ffi::OsStrExt;
    use std::path::Component;

    pub const SUPPORTED: bool = cfg!(any(target_os = "linux", target_os = "macos"));

    pub struct Dir(File);
    type Entries = Vec<(String, Kind)>;

    fn component(name: &[u8]) -> Result<CString> {
        if matches!(name, b"" | b"." | b"..") || name.contains(&b'/') {
            return Err(ErrorKind::InvalidInput.into());
        }
        CString::new(name).map_err(Error::other)
    }

    impl Dir {
        /// Only absolute paths recorded by the daemon reach here. Do not follow
        /// even a replaced ancestor of the session folder after a restart.
        pub fn root(path: &Path) -> Result<Self> {
            let mut parts = path.components();
            if parts.next() != Some(Component::RootDir) || path.file_name().is_none() {
                return Err(ErrorKind::InvalidInput.into());
            }
            let mut dir = Dir(File::open("/")?);
            for part in parts {
                let Component::Normal(name) = part else {
                    return Err(ErrorKind::InvalidInput.into());
                };
                dir = Dir(dir.open(&component(name.as_bytes())?, libc::O_DIRECTORY)?);
            }
            Ok(dir)
        }

        pub fn identity(&self) -> Result<String> {
            let info = self.0.metadata()?;
            // Without a creation time an inode may belong to a replacement
            // by the time the daemon starts again. No preview in that case.
            if info.created()? <= std::time::UNIX_EPOCH {
                return Err(ErrorKind::Unsupported.into());
            }
            Ok(super::identity(&info))
        }

        pub fn owned(&self) -> Result<bool> {
            self.0.metadata().map(|info| super::owned(&info))
        }

        fn open(&self, name: &CStr, flags: c_int) -> Result<File> {
            let flags = libc::O_RDONLY | libc::O_CLOEXEC | libc::O_NOFOLLOW | flags;
            // SAFETY: name is a single NUL-terminated component. No create
            // flags, and the new fd belongs to the returned file alone.
            let fd = unsafe { libc::openat(self.0.as_raw_fd(), name.as_ptr(), flags) };
            if fd < 0 {
                return Err(Error::last_os_error());
            }
            // SAFETY: the successful open above gave us ownership.
            Ok(unsafe { File::from_raw_fd(fd) })
        }

        pub fn child(&self, name: &str) -> Result<Self> {
            self.open(&component(name.as_bytes())?, libc::O_DIRECTORY)
                .map(Dir)
        }

        fn stat(&self, name: &CStr) -> Result<libc::stat> {
            let mut info = std::mem::MaybeUninit::uninit();
            // SAFETY: the descriptor and name live through the call, which
            // initializes info on success. A symlink is identified as such.
            let result = unsafe {
                libc::fstatat(
                    self.0.as_raw_fd(),
                    name.as_ptr(),
                    info.as_mut_ptr(),
                    libc::AT_SYMLINK_NOFOLLOW,
                )
            };
            if result < 0 {
                return Err(Error::last_os_error());
            }
            // SAFETY: fstatat succeeded.
            Ok(unsafe { info.assume_init() })
        }

        /// A missing inventory entry might instead have become ignored.
        /// Do not open it or resolve a link to tell the two cases apart.
        pub fn absent(&self, name: &str) -> bool {
            component(name.as_bytes()).is_ok_and(|component| {
                self.stat(&component)
                    .is_err_and(|error| error.kind() == ErrorKind::NotFound)
            })
        }

        pub fn has_git(&self) -> Result<bool> {
            match self.stat(c".git") {
                Ok(_) => Ok(true),
                Err(error) if error.kind() == ErrorKind::NotFound => Ok(false),
                Err(error) => Err(error),
            }
        }

        /// Read only a settings file controlled by this login. Keep using the directory
        /// descriptor after validation, including for the final open.
        pub fn private_settings(&self, name: &str, max: usize) -> Result<Vec<u8>> {
            let folder = self.0.metadata()?;
            if !owned(&folder) || folder.mode() & 0o022 != 0 {
                return Err(ErrorKind::PermissionDenied.into());
            }
            let file = self.regular(&component(name.as_bytes())?)?;
            let info = file.metadata()?;
            if info.mode() & 0o177 != 0 || info.len() > max as u64 {
                return Err(ErrorKind::PermissionDenied.into());
            }
            let mut bytes = Vec::new();
            file.take(max as u64 + 1).read_to_end(&mut bytes)?;
            if bytes.len() as u64 != info.len() {
                return Err(ErrorKind::InvalidData.into());
            }
            Ok(bytes)
        }

        /// Check before opening special files, and again on the returned
        /// descriptor. O_NONBLOCK also handles a FIFO put there in between.
        pub fn read(&self, name: &str, max: usize) -> Result<(Vec<u8>, bool)> {
            let name = component(name.as_bytes())?;
            let before = self.stat(&name)?;
            if before.st_mode & libc::S_IFMT != libc::S_IFREG || before.st_nlink != 1 {
                return Err(ErrorKind::InvalidInput.into());
            }
            let file = self.open(&name, libc::O_NONBLOCK | libc::O_NOCTTY)?;
            let info = file.metadata()?;
            if !info.is_file() || info.nlink() != 1 {
                return Err(ErrorKind::InvalidInput.into());
            }
            let mut bytes = Vec::with_capacity(info.len().min(max as u64) as usize + 1);
            file.take(max as u64 + 1).read_to_end(&mut bytes)?;
            let truncated = bytes.len() > max;
            bytes.truncate(max);
            Ok((bytes, truncated))
        }

        /// A single pass. Count even inaccessible names and non-UTF-8 names
        /// against the bound. Never present a different, lossy path to open.
        pub fn entries(&self, limit: usize) -> Result<(Entries, bool)> {
            self.scan(limit, false)
        }

        /// A preview can skip unreadable names. A checkout inventory cannot
        /// certify a tree if even a single entry was skipped.
        pub fn inventory(&self, limit: usize) -> Result<(Entries, bool)> {
            self.scan(limit, true)
        }

        fn scan(&self, limit: usize, strict: bool) -> Result<(Entries, bool)> {
            struct Stream(*mut libc::DIR);
            impl Drop for Stream {
                fn drop(&mut self) {
                    // SAFETY: the stream owns its descriptor, closed once here.
                    unsafe { libc::closedir(self.0) };
                }
            }
            let duplicate = if strict {
                self.open(c".", libc::O_DIRECTORY)?
            } else {
                self.0.try_clone()?
            };
            // SAFETY: fdopendir takes ownership of the duplicate on success only.
            let raw = unsafe { libc::fdopendir(duplicate.as_raw_fd()) };
            if raw.is_null() {
                return Err(Error::last_os_error());
            }
            std::mem::forget(duplicate);
            let stream = Stream(raw);
            let mut entries = Vec::new();
            let mut scanned = 0;
            loop {
                // SAFETY: errno belongs to this thread. The stream is still
                // open and the name is consumed before advancing it.
                let entry = unsafe {
                    #[cfg(target_os = "macos")]
                    {
                        *libc::__error() = 0;
                    }
                    #[cfg(target_os = "linux")]
                    {
                        *libc::__errno_location() = 0;
                    }
                    libc::readdir(stream.0)
                };
                if entry.is_null() {
                    let error = Error::last_os_error();
                    return match error.raw_os_error() {
                        Some(0) | None => Ok((entries, false)),
                        _ => Err(error),
                    };
                }
                // SAFETY: readdir returned a live entry with a terminated name.
                let name = unsafe { CStr::from_ptr((*entry).d_name.as_ptr()) };
                if matches!(name.to_bytes(), b"." | b"..") {
                    continue;
                }
                if scanned == limit {
                    return Ok((entries, true));
                }
                scanned += 1;
                let text = match name.to_str() {
                    Ok(text) => text,
                    Err(_) if !strict => continue,
                    Err(_) => return Err(ErrorKind::InvalidData.into()),
                };
                let info = match self.stat(name) {
                    Ok(info) => info,
                    Err(error) if !strict && error.kind() == ErrorKind::NotFound => continue,
                    Err(error) => return Err(error),
                };
                let kind = match info.st_mode & libc::S_IFMT {
                    libc::S_IFDIR => Kind::Dir,
                    libc::S_IFLNK if !strict => Kind::Symlink,
                    libc::S_IFREG if info.st_nlink == 1 => Kind::File,
                    _ if strict => return Err(ErrorKind::InvalidData.into()),
                    _ => continue,
                };
                entries.push((text.to_owned(), kind));
            }
        }
    }
}

pub fn is_executable(info: &Metadata) -> bool {
    info.is_file() && info.permissions().mode() & 0o111 != 0
}

pub fn is_socket(kind: &FileType) -> bool {
    kind.is_socket()
}

/// A socket file that no process holds any more. Asked with a datagram socket: a service that
/// listens on it sees no connection.
pub fn abandoned_socket(path: &Path) -> bool {
    std::os::unix::net::UnixDatagram::unbound()
        .and_then(|socket| socket.connect(path))
        .is_err_and(|error| error.kind() == std::io::ErrorKind::ConnectionRefused)
}

/// What was created, renamed or removed in the folder `path` is on the disk when it returns.
pub fn sync_dir(path: &Path) -> std::io::Result<()> {
    File::open(path)?.sync_all()
}

/// `link` names `target` (a symbolic link).
pub fn link(target: &Path, link: &Path) -> std::io::Result<()> {
    std::os::unix::fs::symlink(target, link)
}

/// The longest Unix socket path `bind` takes, in bytes (`sockaddr_un.sun_path`
/// less its final NUL).
pub const SOCKET_PATH_MAX: usize = if cfg!(target_os = "linux") { 107 } else { 103 };

/// A connection `accept` returned, made blocking: macOS (BSD) gives it the
/// listener's `O_NONBLOCK`, so its first read without pending data would fail
/// with `WouldBlock` and end it; Linux does not, and this is a no-op there.
pub fn accepted(stream: Stream) -> std::io::Result<Stream> {
    stream.set_nonblocking(false)?;
    Ok(stream)
}

/// Bind or connect `path`, whose length may exceed `sockaddr_un` (104 bytes on
/// macOS, 108 on Linux). Linux reaches it through the directory's descriptor
/// (`/proc/self/fd/<n>/<name>`); elsewhere the path is used as is, so callers
/// keep it short (`daemon::approval_socket`).
pub fn at_socket_path<T>(
    path: &Path,
    open: impl FnOnce(&Path) -> std::io::Result<T>,
) -> std::io::Result<T> {
    if !cfg!(target_os = "linux") {
        return open(path);
    }
    let dir = File::open(path.parent().unwrap_or_else(|| Path::new(".")))?;
    let name = path.file_name().ok_or(std::io::ErrorKind::InvalidInput)?;
    let short = PathBuf::from(format!("/proc/self/fd/{}", dir.as_raw_fd())).join(name);
    open(&short)
}

/// `bytes` random bytes as lowercase hexadecimal (a bearer token).
pub fn random_hex(bytes: usize) -> std::io::Result<String> {
    let mut random = vec![0u8; bytes];
    File::open("/dev/urandom")?.read_exact(&mut random)?;
    Ok(random.iter().map(|b| format!("{b:02x}")).collect())
}

/// A random (version 4) UUID.
pub fn uuid() -> std::io::Result<String> {
    let mut bytes = [0u8; 16];
    File::open("/dev/urandom")?.read_exact(&mut bytes)?;
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    let hex: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
    Ok(format!(
        "{}-{}-{}-{}-{}",
        &hex[..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..]
    ))
}

/// The account's home directory from the user database, whatever `$HOME` says
/// (Claude Code takes it when `$HOME` is unset).
pub fn account_home() -> Option<PathBuf> {
    let uid = user_id().to_string();
    // macOS: `id -P` prints the passwd line with its class, change and expire fields.
    let (program, args, field): (&str, &[&str], usize) = if cfg!(target_os = "macos") {
        ("/usr/bin/id", &["-P"], 8)
    } else {
        ("getent", &["passwd", &uid], 5)
    };
    let out = Command::new(program)
        .args(args)
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .stderr(std::process::Stdio::null())
        .output()
        .ok()?;
    let line = String::from_utf8(out.stdout).ok()?;
    let home = line.trim_end().split(':').nth(field)?;
    (!home.is_empty()).then(|| PathBuf::from(home))
}

/// The host's system as the model's first message names it: `macOS 26.6 (aarch64)`,
/// `Linux 7.0.0 (x86_64)`; the name alone when its version cannot be read.
pub fn system() -> String {
    let version = if cfg!(target_os = "macos") {
        // ProductVersion of the system's own version file (no process started).
        std::fs::read_to_string("/System/Library/CoreServices/SystemVersion.plist")
            .ok()
            .and_then(|plist| {
                let rest = plist.split("<key>ProductVersion</key>").nth(1)?;
                let value = rest.split("<string>").nth(1)?.split("</string>").next()?;
                Some(value.trim().to_owned())
            })
    } else {
        std::fs::read_to_string("/proc/sys/kernel/osrelease")
            .ok()
            .map(|text| text.trim().to_owned())
    };
    let name = if cfg!(target_os = "macos") {
        "macOS"
    } else {
        "Linux"
    };
    match version.filter(|v| !v.is_empty()) {
        Some(version) => format!("{name} {version} ({})", std::env::consts::ARCH),
        None => format!("{name} ({})", std::env::consts::ARCH),
    }
}

/// Whether standard output and error lead to the same place (`2>&1`).
pub fn one_output() -> bool {
    use std::os::fd::AsFd;
    let info = |fd: std::os::fd::BorrowedFd<'_>| File::from(fd.try_clone_to_owned()?).metadata();
    match (
        info(std::io::stdout().as_fd()),
        info(std::io::stderr().as_fd()),
    ) {
        (Ok(out), Ok(err)) => same_file(&out, &err),
        _ => false,
    }
}

/// The `--stdio` transport owns the real standard output: it gets a private
/// copy of it (not inherited by children), and descriptor 1 becomes standard
/// error, so that no child process can write into the RPC stream.
pub fn take_stdout() -> std::io::Result<File> {
    // SAFETY: plain descriptor calls on the process's own standard streams.
    let copy = unsafe { fcntl(1, flags::F_DUPFD_CLOEXEC, 3 as c_int) };
    if copy < 0 {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: as above; `copy` is ours.
    let output = unsafe { File::from_raw_fd(copy) };
    if unsafe { dup2(2, 1) } < 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(output)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_uuid_has_the_version_4_shape() {
        let id = uuid().unwrap();
        assert_eq!(id.len(), 36);
        assert_eq!(&id[14..15], "4");
        assert!(id.chars().all(|c| c.is_ascii_hexdigit() || c == '-'));
        assert_ne!(id, uuid().unwrap());
    }

    #[test]
    fn create_in_never_follows_a_link_nor_replaces_an_entry() {
        let dir = std::env::temp_dir().join(format!("lh-os-create-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir(&dir).unwrap();
        let open = File::open(&dir).unwrap();
        use std::io::Write;
        create_in(&open, "a").unwrap().write_all(b"x").unwrap();
        assert_eq!(std::fs::read(dir.join("a")).unwrap(), b"x");
        assert!(create_in(&open, "a").is_err());
        link(&dir.join("a"), &dir.join("b")).unwrap();
        assert!(create_in(&open, "b").is_err());
        // The directory renamed: the open one is still the one written to.
        let moved = dir.with_extension("moved");
        std::fs::rename(&dir, &moved).unwrap();
        create_in(&open, "c").unwrap();
        assert!(moved.join("c").is_file());
        std::fs::remove_dir_all(&moved).unwrap();
    }

    #[test]
    fn the_account_home_is_found() {
        assert!(account_home().is_some_and(|home| home.is_absolute()));
    }
}
