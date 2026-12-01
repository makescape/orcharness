//! Making an environment: `python -m venv` in `<fingerprint>.part`, pip with
//! `--require-hashes --only-binary=:all: --no-deps` on the lock, an import of
//! every package, matplotlib's font cache, the sealed manifest, then one rename.
//! Whatever fails before the rename leaves nothing behind; one installation at a
//! time per data directory. An environment found altered is made again the same
//! way, then set aside and removed once the new one is in its place.

use super::fonts::{self, Fonts};
use super::process::{clean_command, run};
use super::{
    check_base, find, fingerprint, integrity, interpreter, lock_sha256, probe, read_manifest, root,
    seal, EnvError, Index, Lookup, ManagedEnv, Manifest, Package, Recipe,
};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// What [`prepare`] did.
#[derive(Debug, Clone)]
pub struct Prepared {
    pub env: ManagedEnv,
    /// False when the environment was already there.
    pub installed: bool,
    /// Why the environment that was there was made again ([`Lookup::Altered`]).
    pub replaced: Option<String>,
    /// What became of matplotlib's font cache.
    pub fonts: Fonts,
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
    termorcharness_platform::restrict_dir(&root)?;
    let lock = std::fs::File::create(root.join(".install.lock"))?;
    lock.lock()?;
    let fingerprint = fingerprint(&probe, recipe.lock);
    let replaced = match find(data_dir, &probe, recipe.lock) {
        Lookup::Ready(env) => {
            let work = root.join(format!("{fingerprint}.fonts"));
            let fonts = fonts::keep_fresh(&env, recipe, &work);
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
    let fresh = Fresh::new(&root, &fingerprint)?;
    let (manifest, fonts) = build(&fresh, &probe, &fingerprint, recipe)?;
    let dir = root.join(&fingerprint);
    // The altered one goes aside only now: until here, the tasks running on it
    // kept it. `prune` removes it.
    if std::fs::symlink_metadata(&dir).is_ok() {
        let aside = root.join(format!("{fingerprint}.altered"));
        integrity::remove(&aside)?;
        std::fs::rename(&dir, &aside)?;
    }
    std::fs::rename(&fresh.part, &dir)?;
    drop(fresh);
    prune(&root, &manifest.lock_sha256);
    drop(lock);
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

/// The directories of one installation, removed on the way out whatever happens:
/// `part` once renamed is no longer there.
struct Fresh {
    part: PathBuf,
    work: PathBuf,
}

impl Fresh {
    fn new(root: &Path, fingerprint: &str) -> std::io::Result<Self> {
        let fresh = Self {
            part: root.join(format!("{fingerprint}.part")),
            work: root.join(format!("{fingerprint}.work")),
        };
        // Left by an installation killed midway.
        fresh.clear();
        std::fs::create_dir_all(&fresh.work)?;
        Ok(fresh)
    }

    fn clear(&self) {
        for dir in [&self.part, &self.work] {
            // `part` may be sealed already when the rename fails.
            let _ = integrity::remove(dir);
        }
    }
}

impl Drop for Fresh {
    fn drop(&mut self) {
        self.clear();
    }
}

fn build(
    fresh: &Fresh,
    probe: &super::Probe,
    fingerprint: &str,
    recipe: &Recipe,
) -> Result<(Manifest, Fonts), EnvError> {
    let deadline = Instant::now() + recipe.timeout;
    let left = || deadline.saturating_duration_since(Instant::now());
    let mut venv = clean_command(&probe.base, Some(&fresh.work));
    venv.args(["-I", "-m", "venv"]).arg(&fresh.part);
    run(venv, left().min(Duration::from_secs(120))).map_err(|error| {
        // Debian and Ubuntu ship venv's pip apart (python3-venv).
        let hint = match error.contains("ensurepip") {
            true => " (installer le paquet python3-venv de la distribution)",
            false => "",
        };
        EnvError::Venv(format!("{error}{hint}"))
    })?;
    let python = interpreter(&fresh.part);
    let requirements = fresh.work.join("requirements.lock");
    std::fs::write(&requirements, recipe.lock)?;
    let mut pip = clean_command(&python, Some(&fresh.work));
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
    run(pip, left()).map_err(EnvError::Install)?;
    let wanted: Vec<[&str; 2]> = recipe.packages.iter().map(|r| [r.dist, r.module]).collect();
    let mut verify = clean_command(&python, Some(&fresh.work));
    verify
        .args(["-I", "-c", VERIFY])
        .arg(serde_json::to_string(&wanted).unwrap_or_default());
    let said = run(verify, left()).map_err(EnvError::Verify)?;
    let packages: Vec<Package> =
        serde_json::from_str(said.trim()).map_err(|e| EnvError::Verify(e.to_string()))?;
    keep_only_interpreters(&fresh.part)?;
    // Not fatal: without it, a kernel makes its own at its first figure.
    let fonts = fonts::add(&fresh.part, &fresh.work, recipe, left());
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
    Ok((seal(&fresh.part, manifest)?, fonts))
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

/// Environments of another lock are of an older termorcharness: removed, as are the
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
