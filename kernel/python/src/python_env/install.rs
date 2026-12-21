//! Making an environment: `python -m venv` in a private `.part` directory, pip with
//! `--require-hashes --only-binary=:all: --no-deps` on the lock, an import of
//! every package, matplotlib's font cache, the sealed manifest, then one rename.
//! Failed installations clean up on return. A direct exit can leave staging
//! directories behind; a later installation uses new ones. One installation at a
//! time per data directory. An environment found altered is made again the same
//! way, then set aside and removed once the new one is in its place.

use super::fonts::{self, Fonts};
use super::process::{check_stop, clean_command, lock, run_installer};
use super::{
    check_base, find, fingerprint, integrity, interpreter, lock_sha256, probe, read_manifest, root,
    seal, EnvError, Index, Lookup, ManagedEnv, Manifest, Package, Recipe,
};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// What [`prepare`] did.
#[derive(Debug, Clone)]
pub struct Prepared {
    /// Ready environment returned by the installer or reused from disk.
    pub env: ManagedEnv,
    /// False when the environment was already there.
    pub installed: bool,
    /// Why the environment that was there was made again ([`Lookup::Altered`]).
    pub replaced: Option<String>,
    /// What became of matplotlib's font cache.
    pub fonts: Fonts,
    /// Elapsed time spent preparing or locating the environment.
    pub duration: Duration,
}

/// Imports every package of the recipe and says the version of each.
const VERIFY: &str = r"import importlib, importlib.metadata as m, json, sys
out = []
for dist, module in json.loads(sys.argv[1]):
    importlib.import_module(module)
    out.append({'name': dist, 'version': m.version(dist)})
print(json.dumps(out))";

/// The environment of `recipe` on `base`, made if needed. Blocks while another
/// process of the same data directory makes one.
pub fn prepare(data_dir: &Path, base: &Path, recipe: &Recipe) -> Result<Prepared, EnvError> {
    let started = Instant::now();
    let probe = probe(base)?;
    check_base(&probe)?;
    let root = root(data_dir);
    std::fs::create_dir_all(&root)?;
    orcharness_kernel_platform::restrict_dir(&root)?;
    let install_lock = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .open(root.join(".install.lock"))?;
    lock(&install_lock)?;
    let fingerprint = fingerprint(&probe, recipe.lock);
    let replaced = match find(data_dir, &probe, recipe.lock) {
        Lookup::Ready(env) => {
            let fonts = fonts::keep_fresh(&env, recipe, &root);
            check_stop()?;
            return Ok(Prepared {
                env: *env,
                installed: false,
                replaced: None,
                fonts,
                duration: started.elapsed(),
            });
        }
        Lookup::Absent => None,
        Lookup::Altered { reason, .. } => Some(reason),
    };
    let work = Staging::new(&root, "work")?;
    let part = Staging::new(&root, "part")?;
    let (manifest, fonts) = build(
        &part.dir,
        &work.dir,
        &probe,
        &fingerprint,
        recipe,
        &install_lock,
    )?;
    check_stop()?;
    let dir = root.join(&fingerprint);
    // The altered one goes aside only now: until here, the tasks running on it
    // kept it. `prune` removes it.
    if std::fs::symlink_metadata(&dir).is_ok() {
        let aside = root.join(format!("{fingerprint}.altered"));
        integrity::remove(&aside)?;
        std::fs::rename(&dir, &aside)?;
    }
    std::fs::rename(&part.dir, &dir)?;
    drop(part);
    drop(work);
    prune(&root, &manifest.lock_sha256);
    drop(install_lock);
    let python = interpreter(&dir);
    Ok(Prepared {
        env: ManagedEnv {
            dir,
            python,
            manifest,
        },
        installed: true,
        replaced,
        fonts,
        duration: started.elapsed(),
    })
}

/// A temporary directory. An installer that survives an abrupt exit only
/// knows its old paths, even when the next process takes the installation lock.
pub(super) struct Staging {
    pub(super) dir: PathBuf,
}

impl Staging {
    pub(super) fn new(root: &Path, extension: &str) -> std::io::Result<Self> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let pid = std::process::id();
        loop {
            let attempt = NEXT.fetch_add(1, Ordering::Relaxed);
            let dir = root.join(format!("{pid:x}-{stamp:x}-{attempt:x}.{extension}"));
            match std::fs::create_dir(&dir) {
                Ok(()) => return Ok(Self { dir }),
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(error) => return Err(error),
            }
        }
    }
}

impl Drop for Staging {
    fn drop(&mut self) {
        let _ = integrity::remove(&self.dir);
    }
}

fn build(
    part: &Path,
    work: &Path,
    probe: &super::Probe,
    fingerprint: &str,
    recipe: &Recipe,
    install_lock: &std::fs::File,
) -> Result<(Manifest, Fonts), EnvError> {
    let deadline = Instant::now() + recipe.timeout;
    let left = || deadline.saturating_duration_since(Instant::now());
    let mut venv = clean_command(&probe.base, Some(work));
    venv.args(["-I", "-m", "venv"]).arg(part);
    run_installer(venv, left().min(Duration::from_secs(120)), install_lock).map_err(|error| {
        // Debian and Ubuntu ship venv's pip apart (python3-venv).
        let hint = match error.contains("ensurepip") {
            true => " (install the distribution's python3-venv package)",
            false => "",
        };
        EnvError::Venv(format!("{error}{hint}"))
    })?;
    let python = interpreter(part);
    let requirements = work.join("requirements.lock");
    std::fs::write(&requirements, recipe.lock)?;
    let mut pip = clean_command(&python, Some(work));
    pip.args(["-I", "-m", "pip", "install", "--isolated"])
        .args(["--require-hashes", "--only-binary=:all:", "--no-deps"])
        .args([
            "--no-cache-dir",
            "--disable-pip-version-check",
            "--no-input",
        ])
        .args(["--progress-bar", "off", "--no-warn-script-location"]);
    match &recipe.index {
        Index::PyPi => pip.args(["--index-url", "https://pypi.org/simple"]),
        Index::Wheels(dir) => pip.args(["--no-index", "--find-links"]).arg(dir),
    };
    pip.arg("-r").arg(&requirements);
    run_installer(pip, left(), install_lock).map_err(EnvError::Install)?;
    let wanted: Vec<[&str; 2]> = recipe.packages.iter().map(|r| [r.dist, r.module]).collect();
    let mut verify = clean_command(&python, Some(work));
    verify
        .args(["-I", "-c", VERIFY])
        .arg(serde_json::to_string(&wanted).unwrap_or_default());
    let said = run_installer(verify, left(), install_lock).map_err(EnvError::Verify)?;
    let packages: Vec<Package> =
        serde_json::from_str(said.trim()).map_err(|e| EnvError::Verify(e.to_string()))?;
    keep_only_interpreters(part)?;
    // Not fatal: without it, a kernel makes its own at its first figure.
    let fonts = fonts::add(part, work, recipe, left());
    check_stop()?;
    let manifest = Manifest {
        fingerprint: fingerprint.to_owned(),
        lock_sha256: lock_sha256(recipe.lock),
        base: probe.clone(),
        packages,
        prepared_at: SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_secs()),
        contents: None,
    };
    Ok((seal(part, manifest)?, fonts))
}

/// The scripts of `bin` (`pip`, `activate`, the packages' commands) name the
/// `.part` directory they were made in, which the rename takes away: only the
/// interpreters stay, and a package runs as `python -m`.
pub(super) fn keep_only_interpreters(dir: &Path) -> std::io::Result<()> {
    let bin = interpreter(dir)
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| dir.to_path_buf());
    for entry in std::fs::read_dir(&bin)? {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().to_lowercase();
        if name.starts_with("python") {
            continue;
        }
        let path = entry.path();
        match entry.file_type()?.is_dir() {
            true => std::fs::remove_dir_all(path)?,
            false => std::fs::remove_file(path)?,
        }
    }
    Ok(())
}

/// Environments of another lock are of an older orcharness: removed, as are the
/// leftovers of an installation killed midway and an environment set aside
/// (its name is not its fingerprint). Those of another base Python stay.
fn prune(root: &Path, lock_sha256: &str) {
    let Ok(entries) = std::fs::read_dir(root) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }
        let stale = match read_manifest(&path) {
            Some(manifest) => {
                manifest.lock_sha256 != lock_sha256
                    || entry.file_name().to_string_lossy() != manifest.fingerprint
            }
            None => true,
        };
        if stale {
            // A kernel of another task may still hold a file of it (Windows):
            // the next installation tries again.
            let _ = integrity::remove(&path);
        }
    }
}
