//! macOS: `/usr/bin/git`, `clang`, `make` and the other developer-tool shims run their tool
//! through `xcrun`, which caches what it found in `$TMPDIR/xcrun_db`. Engines and kernels run
//! under a sandbox with a `TMPDIR` of their own, often new (each kernel job, each task of the
//! bench): they started with an empty cache and looked their tools up again, over a second under
//! Seatbelt. Claude Code asks git about the worktree at start (1.4 s against 0.25 s with a
//! cache), a kernel job's `git diff` took 0.9 s (26/11/2026).

use std::path::{Path, PathBuf};

/// The user's own `xcrun` cache, in their temporary folder (`confstr`, which `TMPDIR`
/// cannot redirect), when it exists.
fn user_cache() -> Option<PathBuf> {
    #[cfg(target_os = "macos")]
    {
        let mut buffer = [0u8; 1024];
        let length = unsafe {
            libc::confstr(
                libc::_CS_DARWIN_USER_TEMP_DIR,
                buffer.as_mut_ptr().cast(),
                buffer.len(),
            )
        };
        if length == 0 || length > buffer.len() {
            return None;
        }
        let folder = std::ffi::CStr::from_bytes_until_nul(&buffer)
            .ok()?
            .to_str()
            .ok()?;
        Some(Path::new(folder).join("xcrun_db")).filter(|cache| cache.is_file())
    }
    #[cfg(not(target_os = "macos"))]
    None
}

/// Copies the user's `xcrun` cache into `tmp`, the `TMPDIR` a sandboxed process gets, unless an
/// entry of that name is there already. Best effort: without it the first lookups are slow
/// again, nothing else changes. Does nothing outside macOS.
///
/// `tmp` is writable by sandboxed processes, while this runs outside the sandbox: nothing in it
/// is trusted. The folder is opened without following a link and held by its descriptor; the copy
/// is written to a new file of its own (`O_CREAT | O_EXCL | O_NOFOLLOW`), then published by a hard
/// link that fails if `xcrun_db` exists, link or not: a planted link is never followed, an entry is
/// never replaced, and a half-written cache is never visible. A copy, never a link to the user's:
/// a sandboxed process may rewrite the cache of its `TMPDIR`, never the user's.
pub fn seed_cache(tmp: &Path) {
    #[cfg(target_os = "macos")]
    if let Some(source) = user_cache() {
        let _ = seed_from(&source, tmp);
    }
    #[cfg(not(target_os = "macos"))]
    let _ = tmp;
}

#[cfg(target_os = "macos")]
fn seed_from(source: &Path, tmp: &Path) -> std::io::Result<()> {
    use std::ffi::CString;
    use std::io::{Error, Write};
    use std::os::fd::FromRawFd;
    use std::os::unix::ffi::OsStrExt;

    let bytes = std::fs::read(source)?;
    let path = CString::new(tmp.as_os_str().as_bytes()).map_err(Error::other)?;
    let folder = unsafe {
        libc::open(
            path.as_ptr(),
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
        )
    };
    if folder < 0 {
        return Err(Error::last_os_error());
    }
    let folder = unsafe { std::fs::File::from_raw_fd(folder) };
    use std::os::fd::AsRawFd;
    let dir = folder.as_raw_fd();
    let name = CString::new("xcrun_db").expect("no NUL");
    let staging = CString::new(format!(".xcrun_db.{}", std::process::id())).expect("no NUL");
    let fd = unsafe {
        libc::openat(
            dir,
            staging.as_ptr(),
            libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            0o600,
        )
    };
    if fd < 0 {
        return Err(Error::last_os_error());
    }
    let written = unsafe { std::fs::File::from_raw_fd(fd) }.write_all(&bytes);
    let published = written.and_then(|()| {
        // Fails with EEXIST when any `xcrun_db` is there, a link included: nothing replaced.
        match unsafe { libc::linkat(dir, staging.as_ptr(), dir, name.as_ptr(), 0) } {
            0 => Ok(()),
            _ => Err(Error::last_os_error()),
        }
    });
    unsafe { libc::unlinkat(dir, staging.as_ptr(), 0) };
    published
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use super::*;

    fn source() -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("user-xcrun_db");
        std::fs::write(&path, b"cache").unwrap();
        (dir, path)
    }

    #[test]
    fn the_cache_is_copied_once_and_never_over_an_entry_already_there() {
        let (_keep, source) = source();
        let dir = tempfile::tempdir().unwrap();
        seed_from(&source, dir.path()).unwrap();
        let target = dir.path().join("xcrun_db");
        assert_eq!(std::fs::read(&target).unwrap(), b"cache");
        assert!(!std::fs::symlink_metadata(&target)
            .unwrap()
            .file_type()
            .is_symlink());
        // No staging file left behind.
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
        std::fs::write(&target, b"the process's own").unwrap();
        assert!(seed_from(&source, dir.path()).is_err());
        assert_eq!(std::fs::read(&target).unwrap(), b"the process's own");
        // A folder that does not exist is left alone.
        assert!(seed_from(&source, &dir.path().join("missing")).is_err());
        assert!(!dir.path().join("missing").exists());
    }

    /// What a sandboxed process can plant in its own TMPDIR must never make the host write elsewhere.
    #[test]
    fn a_planted_link_is_never_followed() {
        let (_keep, source) = source();
        let dir = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let tmp = dir.path().join("tmp");
        std::fs::create_dir(&tmp).unwrap();
        // A dangling link where the cache goes.
        std::os::unix::fs::symlink(outside.path().join("written"), tmp.join("xcrun_db")).unwrap();
        assert!(seed_from(&source, &tmp).is_err());
        assert!(!outside.path().join("written").exists());
        // The staging name planted too.
        std::fs::remove_file(tmp.join("xcrun_db")).unwrap();
        std::os::unix::fs::symlink(
            outside.path().join("staged"),
            tmp.join(format!(".xcrun_db.{}", std::process::id())),
        )
        .unwrap();
        assert!(seed_from(&source, &tmp).is_err());
        assert!(!outside.path().join("staged").exists());
        // The folder itself replaced by a link to elsewhere.
        let swapped = dir.path().join("swapped");
        std::os::unix::fs::symlink(outside.path(), &swapped).unwrap();
        assert!(seed_from(&source, &swapped).is_err());
        assert!(!outside.path().join("xcrun_db").exists());
    }
}
