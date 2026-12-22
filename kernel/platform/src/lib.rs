//! What differs between Unix and Windows, kept in one place: private files and
//! directories (modes 0600/0700, or a protected DACL), resolved paths, the home
//! directory, the local time, the machine's memory and, on Windows, opening beneath a directory
//! without following a link ([`beneath`]), the PATH of the user's login
//! shell, which an app started from the desktop lacks ([`shell_path`]), a
//! terminal window for a script that needs a TTY ([`terminal`]) and, on macOS, the TCP
//! ports in use ([`ports`]).
#![deny(missing_docs)]

use std::fs::OpenOptions;
use std::io;
use std::path::{Path, PathBuf};

#[cfg(windows)]
pub mod beneath;
pub mod ports;
pub mod shell_path;
pub mod stdio;
pub mod terminal;
#[cfg(windows)]
mod windows;
#[cfg(windows)]
pub use windows::{change_number, user_sid};

/// Unblocks every signal of the calling thread: call it first in `main`, before any thread
/// or child starts. A process inherits the signal mask of the thread that started it, and
/// Rust's `Command` passes it on in turn: a daemon started from a thread that blocks its
/// signals (measured on macOS 26 from the desktop app: SIGHUP, SIGINT, SIGQUIT, SIGTERM,
/// SIGCHLD and others, as on a system work-queue thread) gave them, blocked, to the kernel
/// and the engines it started. The kernel's interrupt is a SIGINT sent to its own main
/// thread: blocked, it stayed pending and a cell ran to its 60 s limit. Nothing on Windows.
pub fn start_with_no_signal_blocked() {
    #[cfg(unix)]
    // SAFETY: `set` is initialised by `sigemptyset` before `pthread_sigmask` reads it, and
    // both only touch that local and the calling thread's mask.
    unsafe {
        let mut set = std::mem::MaybeUninit::<libc::sigset_t>::uninit();
        if libc::sigemptyset(set.as_mut_ptr()) == 0 {
            libc::pthread_sigmask(libc::SIG_SETMASK, set.as_ptr(), std::ptr::null_mut());
        }
    }
}

/// `path.canonicalize()`, without the `\\?\` prefix on Windows: git, Python and
/// `CreateProcess` do not all accept it.
pub fn canonicalize(path: impl AsRef<Path>) -> io::Result<PathBuf> {
    dunce::canonicalize(path)
}

/// The form [`canonicalize`] gives a resolved path: on Windows without `\\?\` where it
/// can do without (a short local path), kept otherwise (a share, a long path).
/// Unchanged elsewhere.
pub fn simplified(path: &Path) -> &Path {
    dunce::simplified(path)
}

/// A local directory's identity survives ordinary edits and distinguishes a replacement at the same path.
pub fn directory_identity(path: &Path) -> io::Result<String> {
    let metadata = std::fs::metadata(path)?;
    if !metadata.is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "expected a directory",
        ));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        Ok(format!("{}:{}", metadata.dev(), metadata.ino()))
    }
    #[cfg(windows)]
    {
        use std::os::windows::{fs::OpenOptionsExt, io::AsRawHandle};
        use windows_sys::Win32::Storage::FileSystem::{
            GetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION, FILE_FLAG_BACKUP_SEMANTICS,
            FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
        };
        let directory = OpenOptions::new()
            .read(true)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
            .open(path)?;
        let mut information = BY_HANDLE_FILE_INFORMATION::default();
        // SAFETY: the directory handle and output buffer are valid for the synchronous call.
        if unsafe { GetFileInformationByHandle(directory.as_raw_handle(), &mut information) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(format!(
            "{}:{}:{}",
            information.dwVolumeSerialNumber, information.nFileIndexHigh, information.nFileIndexLow
        ))
    }
}

/// Hands an https link to the system browser. The link comes from an engine:
/// anything else could start a program of its choice.
pub fn open_https(url: &str) -> Result<(), String> {
    if !url.starts_with("https://") {
        return Err(format!("login link refused: {url}"));
    }
    let mut command = if cfg!(windows) {
        let mut command = std::process::Command::new("rundll32");
        command.arg("url.dll,FileProtocolHandler");
        command
    } else {
        std::process::Command::new("open")
    };
    command
        .arg(url)
        .status()
        .map(|_| ())
        .map_err(|e| e.to_string())
}

/// The user's home directory: `HOME`, then `USERPROFILE` on Windows.
pub fn home_dir() -> Option<PathBuf> {
    let home = std::env::var_os("HOME").filter(|h| !h.is_empty());
    #[cfg(windows)]
    let home = home.or_else(|| std::env::var_os("USERPROFILE").filter(|h| !h.is_empty()));
    home.map(PathBuf::from)
}

/// Default data directory of the harness. On Windows it sits at the root of the
/// system drive: git refuses to run in an AppContainer unless it can `stat`
/// every parent of its directory, and the user's profile stays out of reach.
pub fn default_data_dir() -> PathBuf {
    #[cfg(windows)]
    {
        let drive = std::env::var_os("SystemDrive").unwrap_or_else(|| "C:".into());
        let mut root = drive;
        root.push(r"\orcharness");
        PathBuf::from(root)
    }
    #[cfg(target_os = "linux")]
    {
        std::env::var_os("XDG_DATA_HOME")
            .map(PathBuf::from)
            .filter(|root| root.is_absolute())
            .unwrap_or_else(|| {
                home_dir()
                    .unwrap_or_else(std::env::temp_dir)
                    .join(".local/share")
            })
            .join("orcharness")
    }
    #[cfg(not(any(windows, target_os = "linux")))]
    home_dir()
        .unwrap_or_else(std::env::temp_dir)
        .join("Library/Application Support/orcharness")
}

/// Creates `dir` and its parents, then makes `dir` private to the user.
pub fn private_dir(dir: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(dir)?;
    }
    #[cfg(not(unix))]
    std::fs::create_dir_all(dir)?;
    restrict_dir(dir)
}

/// Makes an existing directory private to the user. On Windows a directory
/// already protected keeps its DACL, and with it the sandbox grants set on it.
pub fn restrict_dir(dir: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))
    }
    #[cfg(windows)]
    windows::protect(dir, true)
}

/// Makes an existing file private to the user.
pub fn restrict_file(file: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(file, std::fs::Permissions::from_mode(0o600))
    }
    #[cfg(windows)]
    windows::protect(file, false)
}

/// Flushes a file already written to its disk. Windows flushes through a handle
/// opened for writing only (`FlushFileBuffers` refuses a read-only one); Unix opens
/// it for reading, so a file the user may no longer write is still flushed.
pub fn sync_file(file: &Path) -> io::Result<()> {
    OpenOptions::new()
        .read(cfg!(unix))
        .write(cfg!(not(unix)))
        .open(file)?
        .sync_all()
}

/// Options that create a private file: mode 0600 on Unix. On Windows the file
/// inherits the DACL of its directory, made private by [`private_dir`].
pub fn private_file(options: &mut OpenOptions) -> &mut OpenOptions {
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600)
    }
    #[cfg(not(unix))]
    options
}

/// Bytes of physical memory of the machine, `None` when the system does not say.
pub fn physical_memory() -> Option<u64> {
    #[cfg(unix)]
    {
        // SAFETY: plain queries without arguments to own.
        let (pages, size) = unsafe {
            (
                libc::sysconf(libc::_SC_PHYS_PAGES),
                libc::sysconf(libc::_SC_PAGESIZE),
            )
        };
        (pages > 0 && size > 0).then(|| pages as u64 * size as u64)
    }
    #[cfg(windows)]
    windows::physical_memory()
}

/// Broken-down local time, with its offset from UTC in seconds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LocalTime {
    /// Full calendar year in the local time zone.
    pub year: i32,
    /// Calendar month numbered from January as 1.
    pub month: u32,
    /// Day of the month, starting at 1.
    pub day: u32,
    /// Hour on the local 24-hour clock.
    pub hour: u32,
    /// Minute within the local hour.
    pub minute: u32,
    /// Second within the local minute.
    pub second: u32,
    /// Offset added to UTC to obtain this local time, including daylight saving.
    pub offset_seconds: i32,
}

/// The current local time.
pub fn local_time() -> LocalTime {
    #[cfg(unix)]
    {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs()) as libc::time_t;
        // SAFETY: localtime_r only writes into the zeroed `tm` we own.
        let mut tm: libc::tm = unsafe { std::mem::zeroed() };
        unsafe { libc::localtime_r(&now, &mut tm) };
        LocalTime {
            year: tm.tm_year + 1900,
            month: (tm.tm_mon + 1) as u32,
            day: tm.tm_mday as u32,
            hour: tm.tm_hour as u32,
            minute: tm.tm_min as u32,
            second: tm.tm_sec as u32,
            offset_seconds: tm.tm_gmtoff as i32,
        }
    }
    #[cfg(windows)]
    windows::local_time()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "linux")]
    #[test]
    fn linux_default_uses_only_an_absolute_xdg_data_home() {
        const CHILD: &str = "ORCHARNESS_TEST_XDG_EXPECTED";
        if let Some(expected) = std::env::var_os(CHILD) {
            assert_eq!(default_data_dir(), PathBuf::from(expected));
            return;
        }
        let home = tempfile::tempdir().unwrap();
        let share = home.path().join("custom");
        let fallback = home.path().join(".local/share/orcharness");
        for (xdg, expected) in [
            (share.as_path(), share.join("orcharness")),
            (Path::new("relative"), fallback.clone()),
            (Path::new(""), fallback),
        ] {
            let result = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "tests::linux_default_uses_only_an_absolute_xdg_data_home",
                ])
                .env(CHILD, expected)
                .env("HOME", home.path())
                .env("XDG_DATA_HOME", xdg)
                .status()
                .unwrap();
            assert!(result.success());
        }
    }

    /// A child keeps the mask of the thread that started it; after the reset, it takes its
    /// signals again. Each half runs in a thread of its own: the mask is per thread.
    #[cfg(unix)]
    #[test]
    fn a_child_takes_its_signals_once_the_inherited_mask_is_cleared() {
        use std::os::unix::process::{CommandExt, ExitStatusExt};
        use std::process::Command;
        // The child sends itself SIGTERM: blocked, it goes on and exits 7; delivered, it dies.
        // Its disposition is set to the default first: a test runner that ignores SIGTERM
        // would otherwise give the same exit 7 with nothing blocked.
        let child = || {
            let mut command = Command::new("/bin/sh");
            command.args(["-c", "kill -TERM $$; exit 7"]);
            // SAFETY: `signal` is async-signal-safe and touches the child only.
            unsafe {
                command.pre_exec(|| {
                    libc::signal(libc::SIGTERM, libc::SIG_DFL);
                    Ok(())
                });
            }
            command.status().unwrap()
        };
        let block = || unsafe {
            let mut set = std::mem::MaybeUninit::<libc::sigset_t>::uninit();
            libc::sigemptyset(set.as_mut_ptr());
            libc::sigaddset(set.as_mut_ptr(), libc::SIGTERM);
            libc::pthread_sigmask(libc::SIG_BLOCK, set.as_ptr(), std::ptr::null_mut());
        };
        let inherited = std::thread::spawn(move || {
            block();
            child()
        })
        .join()
        .unwrap();
        // The reason for the reset: without it this would not need fixing.
        assert_eq!(inherited.code(), Some(7), "{inherited:?}");
        let cleared = std::thread::spawn(move || {
            block();
            start_with_no_signal_blocked();
            child()
        })
        .join()
        .unwrap();
        assert_eq!(cleared.signal(), Some(libc::SIGTERM), "{cleared:?}");
    }

    #[test]
    fn the_machine_says_how_much_memory_it_has() {
        let bytes = physical_memory().unwrap();
        assert!(bytes >= 256 * 1024 * 1024, "{bytes}");
    }

    #[test]
    fn only_an_https_link_reaches_the_browser() {
        for url in ["http://exemple.test", "file:///etc/passwd", "calc.exe", ""] {
            assert!(open_https(url).is_err(), "{url}");
        }
    }

    #[test]
    fn a_private_directory_is_created_with_its_parents_and_keeps_being_usable() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("a/b");
        private_dir(&dir).unwrap();
        private_dir(&dir).unwrap();
        let file = dir.join("secret");
        private_file(std::fs::OpenOptions::new().write(true).create(true))
            .open(&file)
            .unwrap();
        restrict_file(&file).unwrap();
        std::fs::write(&file, b"ok").unwrap();
        assert_eq!(std::fs::read(&file).unwrap(), b"ok");
    }

    #[cfg(windows)]
    #[test]
    fn a_private_directory_drops_inherited_access_and_keeps_its_own_grants() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("d");
        std::fs::create_dir(&dir).unwrap();
        let granted = std::process::Command::new("icacls")
            .arg(&dir)
            .arg("/grant")
            .arg("*S-1-15-3-1024-1-2-3-4-5-6-7-8:(RX)")
            .output()
            .unwrap();
        assert!(granted.status.success());
        restrict_dir(&dir).unwrap();
        let listing = std::process::Command::new("icacls")
            .arg(&dir)
            .output()
            .unwrap();
        let text = String::from_utf8_lossy(&listing.stdout);
        assert!(text.contains("S-1-15-3-1024-1-2-3-4-5-6-7-8"), "{text}");
        assert!(!text.contains("(I)"), "{text}");
        assert_eq!(text.matches("(F)").count(), 2, "{text}");
    }

    #[test]
    fn a_resolved_path_has_no_verbatim_prefix() {
        let root = tempfile::tempdir().unwrap();
        let resolved = canonicalize(root.path()).unwrap();
        assert!(!resolved.to_string_lossy().starts_with(r"\\?\"));
    }

    #[test]
    fn the_local_time_is_plausible() {
        let now = local_time();
        assert!(now.year >= 2026 && (1..=12).contains(&now.month));
        assert!(now.offset_seconds.abs() <= 14 * 3600);
    }
}
