//! macOS: `/usr/bin/git`, `clang`, `make` and the other developer-tool shims run their tool
//! through `xcrun`, which caches what it found in `$TMPDIR/xcrun_db`. Engines and kernels run
//! under a sandbox with a `TMPDIR` of their own, new for every task (and every kernel job): each
//! started with an empty cache and looked its tools up again. Under Seatbelt that took over a
//! second the first time: Claude Code asks git about the worktree at start (1.4 s against
//! 0.25 s with a cache), a kernel job's `git diff` took 0.9 s (26/11/2026).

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

/// Copies the user's `xcrun` cache into `tmp`, the `TMPDIR` a sandboxed process is about to
/// get, unless one is there already. A copy, never a link: the process may rewrite its cache,
/// and only its own lookups would follow. Best effort: without it, the first lookups are slow
/// again, nothing else changes. Does nothing outside macOS.
pub fn seed_cache(tmp: &Path) {
    let Some(source) = user_cache() else {
        return;
    };
    let target = tmp.join("xcrun_db");
    if tmp.is_dir() && !target.exists() {
        let _ = std::fs::copy(source, target);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_cache_is_copied_once_and_never_over_one_already_there() {
        let dir = tempfile::tempdir().unwrap();
        seed_cache(dir.path());
        let target = dir.path().join("xcrun_db");
        match user_cache() {
            // A Mac whose user has run developer tools: the same bytes, a copy and not a link.
            Some(source) => {
                assert_eq!(
                    std::fs::read(&target).unwrap(),
                    std::fs::read(source).unwrap()
                );
                assert!(!std::fs::symlink_metadata(&target)
                    .unwrap()
                    .file_type()
                    .is_symlink());
            }
            None => assert!(!target.exists()),
        }
        std::fs::write(&target, b"the process's own").unwrap();
        seed_cache(dir.path());
        assert_eq!(std::fs::read(&target).unwrap(), b"the process's own");
        // A folder that does not exist is left alone.
        seed_cache(&dir.path().join("missing"));
        assert!(!dir.path().join("missing").exists());
    }
}
