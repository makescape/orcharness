//! What the detection of an owner reads of the machine, behind a trait so that the
//! tests give an imaginary one: files, the tools along the login PATH, and the short
//! answers of those tools (`brew --prefix`, `pnpm --version`).
use super::process;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

/// Longest answer of a tool asked by the detection, as T3 Code bounds it.
const PROBE_TIMEOUT: Duration = Duration::from_secs(10);
/// Largest answer kept: `brew info --json=v2` of one formula fits well within.
const PROBE_MAX_BYTES: usize = 256 * 1024;

pub(crate) trait Probe {
    fn exists(&self, path: &Path) -> bool;
    /// The text of a small file, `None` beyond `max` bytes or unreadable.
    fn read_small(&self, path: &Path, max: u64) -> Option<String>;
    fn real_path(&self, path: &Path) -> Option<PathBuf>;
    /// A tool along the login PATH.
    fn find(&self, name: &str) -> Option<PathBuf>;
    /// What `program args` prints when it ends well, whole; `None` otherwise.
    fn output(&self, program: &Path, args: &[&str]) -> Option<String>;
}

/// The machine itself, with the PATH of the user's login shell.
pub(crate) struct SystemProbe {
    path: OsString,
}

impl SystemProbe {
    pub(crate) fn new() -> Self {
        Self {
            path: orcharness_kernel_platform::shell_path::login_path(),
        }
    }
}

impl Probe for SystemProbe {
    fn exists(&self, path: &Path) -> bool {
        path.exists()
    }

    fn read_small(&self, path: &Path, max: u64) -> Option<String> {
        let metadata = std::fs::metadata(path).ok()?;
        (metadata.is_file() && metadata.len() <= max)
            .then(|| std::fs::read_to_string(path).ok())
            .flatten()
    }

    fn real_path(&self, path: &Path) -> Option<PathBuf> {
        std::fs::canonicalize(path).ok()
    }

    fn find(&self, name: &str) -> Option<PathBuf> {
        orcharness_kernel_platform::shell_path::find_all(name, &self.path)
            .into_iter()
            .next()
    }

    fn output(&self, program: &Path, args: &[&str]) -> Option<String> {
        let mut command = Command::new(program);
        command.args(args).env("PATH", &self.path);
        let ran = process::run(command, PROBE_TIMEOUT, PROBE_MAX_BYTES).ok()?;
        (ran.succeeded() && !ran.stdout.truncated).then(|| ran.stdout.text())
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn a_tool_answers_only_when_it_ends_well() {
        let probe = SystemProbe::new();
        let sh = Path::new("/bin/sh");
        assert_eq!(
            probe.output(sh, &["-c", "echo /opt/homebrew"]).as_deref(),
            Some("/opt/homebrew\n")
        );
        assert_eq!(probe.output(sh, &["-c", "echo no; exit 1"]), None);
        assert_eq!(probe.output(Path::new("/nowhere/brew"), &[]), None);
    }

    #[test]
    fn a_large_file_is_not_read() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("wrapper");
        std::fs::write(&file, "#!/bin/sh\nmise x -- claude\n").unwrap();
        let probe = SystemProbe::new();
        assert!(probe.read_small(&file, 1024).unwrap().contains("mise x"));
        assert_eq!(probe.read_small(&file, 4), None);
        assert_eq!(probe.read_small(dir.path(), 1024), None);
    }
}
