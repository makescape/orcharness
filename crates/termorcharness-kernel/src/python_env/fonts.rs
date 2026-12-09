//! matplotlib's font cache, made once per environment (DEV-ESC-96). A kernel in
//! the sandbox has a HOME of its own, so matplotlib used to list and read every
//! font of the machine at the first figure of each task (about 1 s, and
//! "Matplotlib is building the font cache" in the cell's output on a slow disk).
//! The cache is now made when the environment is prepared, kept in it
//! (`termorcharness-fonts/`), and copied into the task's `MPLCONFIGDIR` when its kernel
//! starts, by the kernel itself: nothing new is writable for it, and the host
//! writes nothing in a folder a cell controls.
//!
//! The cache names the machine's fonts. Each directory it was made from is kept
//! with its modification time (a font added or removed changes it): a cache
//! older than one of them is not copied (matplotlib makes its own, as before),
//! and the next preparation makes it again ([`keep_fresh`]).

use super::install::Staging;
use super::integrity;
use super::process::{check_stop, clean_command, run};
use super::{interpreter, ManagedEnv, Recipe};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, UNIX_EPOCH};

/// In an environment: the cache and what it was made from ([`STATE`]).
pub(super) const DIR: &str = "termorcharness-fonts";
const STATE: &str = "fonts.json";

/// What happened to the font cache in a preparation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Fonts {
    /// Nothing to do: no matplotlib in the environment, or its cache still holds.
    Unchanged,
    /// Made with the environment.
    Made,
    /// Made again: a font directory changed since.
    Refreshed,
    /// Not made: kernels build their own at their first figure, as before.
    Failed(String),
}

impl Fonts {
    /// For the journal (`python.env`), `None` when there is nothing to say.
    pub fn journal(&self) -> Option<String> {
        match self {
            Self::Unchanged => None,
            Self::Made => Some("made".into()),
            Self::Refreshed => Some("refreshed".into()),
            Self::Failed(error) => Some(format!("failed: {error}")),
        }
    }
}

#[derive(Debug, Serialize, Deserialize)]
struct State {
    /// `fontlist-v3.11.0.json`: matplotlib's own name, which follows its version.
    cache: String,
    /// Each directory searched or holding a font, and its modification time
    /// (`None`: absent then).
    dirs: BTreeMap<PathBuf, Option<u128>>,
}

/// Run by the environment's interpreter with `MPLCONFIGDIR` in a work directory:
/// loading the font manager makes the cache there. Fonts under the user's home
/// (argv[1]) are left out: a kernel in the sandbox never reads them. Says the
/// cache's path, the directories matplotlib searches, and those holding a font
/// outside the environment (matplotlib's own fonts move with it: the cache names
/// them relative to its data).
const BUILD: &str = r#"import json, os, sys
import matplotlib as mpl
from matplotlib import font_manager as fm
home = os.path.normcase(os.path.abspath(sys.argv[1])) if sys.argv[1] else None
manager = fm.fontManager
def readable(entry):
    path = os.path.normcase(entry.fname)
    return not (home and os.path.isabs(path) and path.startswith(home + os.sep))
kept = [f for f in manager.ttflist if readable(f)], [f for f in manager.afmlist if readable(f)]
cache = os.path.join(mpl.get_cachedir(), f"fontlist-v{fm.FontManager.__version__}.json")
if len(kept[0]) + len(kept[1]) != len(manager.ttflist) + len(manager.afmlist):
    manager.ttflist, manager.afmlist = kept
    fm.json_dump(manager, cache)
if sys.platform == "darwin":
    roots = [*fm.X11FontDirectories, *fm.OSXFontDirectories]
elif sys.platform == "win32":
    roots = [fm.win32FontDirectory(), *fm.MSUserFontDirectories]
else:
    roots = list(fm.X11FontDirectories)
prefix = os.path.normcase(os.path.realpath(sys.prefix)) + os.sep
held = {os.path.dirname(f.fname) for f in manager.ttflist + manager.afmlist
        if os.path.isabs(f.fname) and not os.path.normcase(os.path.realpath(f.fname)).startswith(prefix)}
print(json.dumps({"cache": cache, "dirs": sorted(set(roots) | held)}))"#;

/// Whether `recipe` installs matplotlib.
fn wanted(recipe: &Recipe) -> bool {
    recipe.packages.iter().any(|p| p.module == "matplotlib")
}

/// Makes the cache with `python` in `work`, and leaves it ready to move in
/// `work/termorcharness-fonts`, which it returns.
fn make(python: &Path, work: &Path, timeout: Duration) -> Result<PathBuf, String> {
    let home = termorcharness_platform::home_dir().unwrap_or_default();
    let mut command = clean_command(python, Some(work));
    // With the system PATH only, as a kernel in the sandbox: neither Homebrew's
    // `fc-list` nor `system_profiler` (`/usr/sbin`) adds fonts it would not see.
    command.args(["-I", "-B", "-c", BUILD]).arg(&home);
    let said = run(command, timeout)?;
    #[derive(Deserialize)]
    struct Said {
        cache: PathBuf,
        dirs: Vec<PathBuf>,
    }
    let said: Said = serde_json::from_str(said.trim()).map_err(|e| e.to_string())?;
    let name = said
        .cache
        .file_name()
        .ok_or("cache without a name")?
        .to_string_lossy()
        .into_owned();
    let dirs = said
        .dirs
        .into_iter()
        // Home of the work command (the user's fonts, a kernel's own HOME): not
        // the machine's fonts.
        .filter(|dir| {
            !dir.starts_with(work) && (home.as_os_str().is_empty() || !dir.starts_with(&home))
        })
        .map(|dir| {
            let time = modified(&dir);
            (dir, time)
        })
        .collect();
    let staged = work.join(DIR);
    std::fs::create_dir_all(&staged).map_err(|e| e.to_string())?;
    std::fs::copy(&said.cache, staged.join(&name)).map_err(|e| e.to_string())?;
    let state =
        serde_json::to_string_pretty(&State { cache: name, dirs }).map_err(|e| e.to_string())?;
    std::fs::write(staged.join(STATE), state).map_err(|e| e.to_string())?;
    Ok(staged)
}

fn modified(dir: &Path) -> Option<u128> {
    let time = std::fs::metadata(dir).ok()?.modified().ok()?;
    Some(time.duration_since(UNIX_EPOCH).ok()?.as_nanos())
}

/// At installation, in the environment being made (`part`, still writable).
pub(super) fn add(part: &Path, work: &Path, recipe: &Recipe, timeout: Duration) -> Fonts {
    if !wanted(recipe) {
        return Fonts::Unchanged;
    }
    let made = make(&interpreter(part), work, timeout)
        .and_then(|staged| std::fs::rename(staged, part.join(DIR)).map_err(|e| e.to_string()));
    match made {
        Ok(()) => Fonts::Made,
        Err(error) => Fonts::Failed(error),
    }
}

/// A complete environment whose cache is missing or older than a font directory:
/// made again, under the installation lock, in place of the old one. `work` is
/// removed on the way out.
pub(super) fn keep_fresh(env: &ManagedEnv, recipe: &Recipe, root: &Path) -> Fonts {
    if !wanted(recipe) || fresh_cache(&env.dir).is_some() {
        return Fonts::Unchanged;
    }
    let refreshed = (|| {
        let work = Staging::new(root, "work").map_err(|e| e.to_string())?;
        let staged = make(
            &env.python,
            &work.dir,
            recipe.timeout.min(Duration::from_secs(120)),
        )?;
        check_stop()
            .and_then(|()| replace(&env.dir, &staged))
            .map_err(|e| e.to_string())
    })();
    match refreshed {
        Ok(()) => Fonts::Refreshed,
        Err(error) => Fonts::Failed(error),
    }
}

/// `termorcharness-fonts` of a protected environment, replaced whole, then protected again.
fn replace(env: &Path, staged: &Path) -> std::io::Result<()> {
    let mut root = integrity::WritableRoot::open(env)?;
    let target = env.join(DIR);
    let replaced = integrity::remove(&target)
        .and_then(|()| std::fs::rename(staged, &target))
        .and_then(|()| integrity::lock_down(&target));
    replaced.and(root.restore())
}

/// The cache of `env` when it still holds: no font directory changed since. A
/// sandboxed kernel is given its path and copies it into its own `MPLCONFIGDIR`.
/// The host never does: that folder is the kernel's, a cell can put a link in it,
/// and a copy made outside the sandbox would follow it anywhere the user can write.
pub fn fresh_cache(env: &Path) -> Option<PathBuf> {
    let dir = env.join(DIR);
    let state: State = serde_json::from_slice(&std::fs::read(dir.join(STATE)).ok()?).ok()?;
    let unchanged = state
        .dirs
        .iter()
        .all(|(path, time)| modified(path) == *time);
    let cache = dir.join(&state.cache);
    (unchanged && cache.is_file()).then_some(cache)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn an_interrupted_replacement_restores_the_root_permissions() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let env = dir.path().join("env");
        std::fs::create_dir(&env).unwrap();
        std::fs::set_permissions(&env, std::fs::Permissions::from_mode(0o550)).unwrap();
        let unwound = std::panic::catch_unwind(|| {
            let _root = integrity::WritableRoot::open(&env).unwrap();
            assert!(!integrity::root_is_sealed(&env).unwrap());
            panic!("interrupted cache replacement");
        });
        assert!(unwound.is_err());
        let staged = dir.path().join("staged");
        std::fs::create_dir(&staged).unwrap();
        std::fs::write(staged.join("fontlist-v1.json"), "{}").unwrap();
        replace(&env, &staged).unwrap();
        assert_eq!(
            std::fs::metadata(&env).unwrap().permissions().mode() & 0o777,
            0o550
        );
        assert!(integrity::root_is_sealed(&env.join(DIR)).unwrap());
        integrity::remove(&env).unwrap();
    }

    fn write_state(env: &Path, fonts: &Path, time: Option<u128>) {
        let dir = env.join(DIR);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("fontlist-v1.json"), "{}").unwrap();
        let state = State {
            cache: "fontlist-v1.json".into(),
            dirs: [(fonts.to_path_buf(), time), (env.join("absente"), None)].into(),
        };
        std::fs::write(dir.join(STATE), serde_json::to_string(&state).unwrap()).unwrap();
    }

    /// Given to a kernel only while no font directory changed; none once one did
    /// (matplotlib makes its own), nor without a cache at all.
    #[test]
    fn the_cache_is_offered_only_while_the_font_directories_are_unchanged() {
        let dir = tempfile::tempdir().unwrap();
        let (env, fonts) = (dir.path().join("env"), dir.path().join("fonts"));
        std::fs::create_dir_all(&fonts).unwrap();
        write_state(&env, &fonts, modified(&fonts));
        assert_eq!(
            fresh_cache(&env),
            Some(env.join(DIR).join("fontlist-v1.json"))
        );
        // A font directory changed since: nothing to copy.
        write_state(&env, &fonts, Some(1));
        assert_eq!(fresh_cache(&env), None);
        // None at all (an environment without matplotlib).
        assert_eq!(fresh_cache(&dir.path().join("vide")), None);
    }

    #[test]
    fn the_journal_says_only_what_happened() {
        assert_eq!(Fonts::Unchanged.journal(), None);
        assert_eq!(Fonts::Made.journal().as_deref(), Some("made"));
        assert_eq!(
            Fonts::Failed("x".into()).journal().as_deref(),
            Some("failed: x")
        );
    }
}
