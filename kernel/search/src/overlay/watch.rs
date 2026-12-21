//! Changed files from FSEvents (through `notify`): git once when the task
//! starts (in the background, after the stream is up, so the first search does
//! not pay for it), then every path an event names. Events arrive late, so each search
//! first syncs, as Watchman does: it writes a cookie file in a private
//! directory watched by the same stream and waits for its event; FSEvents
//! delivers a stream in order, so every earlier change has arrived by then.
//! No cookie in time, an overflow (`need_rescan`) or a watcher error: git.
use super::{git, Changes};
use notify::{Event, RecommendedWatcher, RecursiveMode, Watcher};
use orcharness_kernel_git::GitError;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

/// Longest wait for the cookie before asking git instead.
pub const BARRIER: Duration = Duration::from_millis(500);
/// More changed paths than this: git is cheaper than checking each one.
const MAX_TRACKED: usize = 50_000;

#[derive(Default)]
struct Shared {
    /// Worktree-relative paths named by events since the last search.
    fresh: BTreeSet<String>,
    cookies: HashSet<OsString>,
    rescan: bool,
    /// A `.gitignore` changed: cached ignore answers are stale.
    rules_changed: bool,
}

#[derive(Default)]
struct Known {
    /// From git; `None` until [`Watch::prime`] or the first search sets it.
    baseline: Option<BTreeSet<String>>,
    /// Every path named by an event since the baseline.
    seen: BTreeSet<String>,
    ignored: HashMap<String, bool>,
}

/// Filesystem watcher that reconciles observed changes with the Git baseline.
pub struct Watch {
    _watcher: RecommendedWatcher,
    shared: Arc<(Mutex<Shared>, Condvar)>,
    cookies: PathBuf,
    next: AtomicU64,
    known: Arc<Mutex<Known>>,
}

fn relative(root: &Path, path: &Path) -> Option<String> {
    let rest = path.strip_prefix(root).ok()?.to_str()?;
    let rest = if cfg!(windows) {
        rest.replace('\\', "/")
    } else {
        rest.to_owned()
    };
    (!rest.is_empty() && rest != ".git" && !rest.starts_with(".git/")).then_some(rest)
}

impl Watch {
    /// Watches the root and a cookie directory used to synchronize event delivery.
    pub fn start(root: &Path, cookies: &Path) -> notify::Result<Self> {
        std::fs::create_dir_all(cookies)?;
        let root = orcharness_kernel_platform::canonicalize(root)?;
        let cookies = orcharness_kernel_platform::canonicalize(cookies)?;
        let shared: Arc<(Mutex<Shared>, Condvar)> = Arc::default();
        let (events, cookie_dir, watched) = (shared.clone(), cookies.clone(), root.clone());
        let mut watcher = notify::recommended_watcher(move |event: notify::Result<Event>| {
            let (lock, ready) = &*events;
            let Ok(mut state) = lock.lock() else { return };
            match event {
                Err(_) => state.rescan = true,
                Ok(event) => {
                    if event.need_rescan() {
                        state.rescan = true;
                    }
                    for path in &event.paths {
                        if path.parent() == Some(cookie_dir.as_path()) {
                            if let Some(name) = path.file_name() {
                                state.cookies.insert(name.to_owned());
                            }
                        } else if let Some(rel) = relative(&watched, path) {
                            if rel.ends_with(".gitignore") {
                                state.rules_changed = true;
                            }
                            state.fresh.insert(rel);
                        }
                    }
                }
            }
            ready.notify_all();
        })?;
        watcher.watch(&root, RecursiveMode::Recursive)?;
        watcher.watch(&cookies, RecursiveMode::NonRecursive)?;
        Ok(Self {
            _watcher: watcher,
            shared,
            cookies,
            next: AtomicU64::new(0),
            known: Arc::default(),
        })
    }

    /// Takes the git baseline in the background. The stream is already up, so
    /// a change made while git runs is in the baseline, in the events, or in
    /// both: the union stays a superset. A failure leaves the first search to
    /// ask git itself; a baseline already set (by a search) is kept.
    pub fn prime(&self, root: PathBuf, base: String) {
        let known = Arc::clone(&self.known);
        std::thread::spawn(move || {
            if let Ok(changes) = git::changes(&root, &base) {
                let mut known = known.lock().unwrap_or_else(|p| p.into_inner());
                if known.baseline.is_none() {
                    known.baseline = Some(changes);
                }
            }
        });
    }

    /// The baseline is set (tests, measurements).
    pub fn primed(&self) -> bool {
        self.known
            .lock()
            .map(|k| k.baseline.is_some())
            .unwrap_or(false)
    }

    /// Waits until the stream has delivered everything written before now.
    fn sync(&self) -> bool {
        let name = format!(
            "cookie-{}-{}",
            std::process::id(),
            self.next.fetch_add(1, Ordering::Relaxed)
        );
        let path = self.cookies.join(&name);
        if std::fs::write(&path, b"").is_err() {
            return false;
        }
        let (lock, ready) = &*self.shared;
        let deadline = Instant::now() + BARRIER;
        let mut seen = false;
        if let Ok(mut state) = lock.lock() {
            loop {
                if state.cookies.remove(std::ffi::OsStr::new(&name)) {
                    seen = true;
                    break;
                }
                let left = deadline.saturating_duration_since(Instant::now());
                if left.is_zero() {
                    break;
                }
                match ready.wait_timeout(state, left) {
                    Ok((next, _)) => state = next,
                    Err(_) => return false,
                }
            }
        }
        let _ = std::fs::remove_file(&path);
        seen
    }

    /// Combines the synchronized watcher state with Git changes, falling back to Git after an event gap.
    pub fn changes(
        &self,
        root: &Path,
        base: &str,
        base_files: &[String],
    ) -> Result<Changes, GitError> {
        let synced = self.sync();
        let (fresh, rescan, rules_changed) = {
            let Ok(mut state) = self.shared.0.lock() else {
                return Ok(Changes {
                    paths: git::changes(root, base)?,
                    from: "git",
                });
            };
            (
                std::mem::take(&mut state.fresh),
                std::mem::take(&mut state.rescan),
                std::mem::take(&mut state.rules_changed),
            )
        };
        let mut known = self
            .known
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        known.seen.extend(fresh);
        if rules_changed {
            known.ignored.clear();
        }
        // Taken after the events were drained: anything changed since is
        // either seen by git now or delivered to the next search.
        if !synced || rescan || known.baseline.is_none() || known.seen.len() > MAX_TRACKED {
            known.baseline = Some(git::changes(root, base)?);
            known.seen.clear();
            if !synced || rescan {
                return Ok(Changes {
                    paths: known.baseline.clone().unwrap_or_default(),
                    from: "git",
                });
            }
        }
        let baseline = known.baseline.clone().unwrap_or_default();
        // A path that is neither in the commit nor already known to git may
        // be ignored (build output…): git decides, once per path.
        let unknown: Vec<String> = known
            .seen
            .iter()
            .filter(|p| base_files.binary_search(p).is_err() && !baseline.contains(*p))
            .filter(|p| !known.ignored.contains_key(*p))
            .cloned()
            .collect();
        if !unknown.is_empty() {
            let ignored = orcharness_kernel_git::files::ignored(root, &unknown)?;
            for path in unknown {
                let is_ignored = ignored.contains(&path);
                known.ignored.insert(path, is_ignored);
            }
        }
        let mut paths = baseline;
        paths.extend(
            known
                .seen
                .iter()
                .filter(|p| known.ignored.get(*p) != Some(&true))
                .cloned(),
        );
        Ok(Changes {
            paths,
            from: "watch",
        })
    }
}

impl Drop for Watch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.cookies);
    }
}
