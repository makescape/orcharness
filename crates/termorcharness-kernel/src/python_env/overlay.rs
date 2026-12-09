//! A task's own environment over the shared one (DEV-ESC-95). The shared
//! environment is read-only; a kernel in full access, outside the sandbox and on
//! the network, runs instead an empty venv of the same base Python whose
//! `site-packages` names the shared one in a `.pth` file. It sees the same
//! packages; `python -m pip install` (pip comes from the shared environment)
//! writes into the task's own, never into the one every task shares, and pip
//! leaves a shared package "outside environment" when asked to remove or upgrade
//! it. Made at the first start in full access, in the task's scratch directory,
//! kept for the task's life.

use super::process::{clean_command, run};
use super::{interpreter, read_manifest, EnvError};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

/// In the task's `site-packages`: the shared one's path, one line.
pub const PTH: &str = "termorcharness-shared.pth";

/// The environment a task's kernel takes from termorcharness's.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskEnv {
    /// The shared environment the kernel's interpreter belongs to.
    pub shared: PathBuf,
    /// The task's own, over it, made for a kernel outside the sandbox.
    pub own: PathBuf,
}

impl TaskEnv {
    /// The interpreter of the task's own environment, made the first time
    /// (about 50 ms: `python -m venv --without-pip`), or again when its base
    /// Python moved (the packages the task added are then gone).
    pub fn own_python(&self) -> Result<PathBuf, EnvError> {
        let python = interpreter(&self.own);
        let shared = site_packages(&self.shared).ok_or_else(|| {
            EnvError::Venv(format!("{} without site-packages", self.shared.display()))
        })?;
        if python.is_file() && points_to(&self.own, &shared) {
            return Ok(python);
        }
        let manifest = read_manifest(&self.shared).ok_or_else(|| {
            EnvError::Venv(format!("{} without a manifest", self.shared.display()))
        })?;
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let name = self
            .own
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let part = self.own.with_file_name(format!(
            ".{name}.{}.{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::SeqCst)
        ));
        let made = make(&manifest.base.base, &part, &shared);
        let placed = made.and_then(|()| {
            // A broken one (its base moved) gives way; one made meanwhile by
            // another start of the same task is as good as this one.
            if self.own.exists()
                && !(interpreter(&self.own).is_file() && points_to(&self.own, &shared))
            {
                std::fs::remove_dir_all(&self.own)?;
            }
            match std::fs::rename(&part, &self.own) {
                Err(_) if interpreter(&self.own).is_file() => Ok(()),
                other => other.map_err(EnvError::from),
            }
        });
        let _ = std::fs::remove_dir_all(&part);
        placed.map(|()| python)
    }
}

/// `python -m venv --without-pip` of the base the shared environment was made
/// from (same `home`, same layout), then the `.pth`.
fn make(base: &Path, part: &Path, shared: &Path) -> Result<(), EnvError> {
    if let Some(parent) = part.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let mut venv = clean_command(base, None);
    venv.args(["-I", "-m", "venv", "--without-pip"]).arg(part);
    run(venv, Duration::from_secs(60)).map_err(EnvError::Venv)?;
    super::install::keep_only_interpreters(part)?;
    let own = site_packages(part)
        .ok_or_else(|| EnvError::Venv(format!("{} without site-packages", part.display())))?;
    let line = shared
        .to_str()
        .filter(|path| !path.contains('\n'))
        .ok_or_else(|| EnvError::Venv(format!("unreadable path: {}", shared.display())))?;
    std::fs::write(own.join(PTH), format!("{line}\n"))?;
    Ok(())
}

/// Whether the task's environment still names `shared`.
fn points_to(own: &Path, shared: &Path) -> bool {
    site_packages(own)
        .and_then(|dir| std::fs::read_to_string(dir.join(PTH)).ok())
        .is_some_and(|text| Path::new(text.trim_end()) == shared)
}

/// `site-packages` of an environment: `Lib\site-packages` on Windows,
/// `lib/python3.N/site-packages` elsewhere.
pub(super) fn site_packages(env: &Path) -> Option<PathBuf> {
    if cfg!(windows) {
        let dir = env.join("Lib").join("site-packages");
        return dir.is_dir().then_some(dir);
    }
    std::fs::read_dir(env.join("lib"))
        .ok()?
        .flatten()
        .filter(|entry| entry.file_name().to_string_lossy().starts_with("python"))
        .map(|entry| entry.path().join("site-packages"))
        .find(|dir| dir.is_dir())
}
