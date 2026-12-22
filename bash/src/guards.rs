//! What a project keeps from the task: the `.env` files (neither read nor written) and the Git
//! metadata (not written) that are there when a run starts.
//!
//! Each turn is a new run, which used to lock what the turn before had made: its `.env`, the
//! `.git` of its new folder. The daemon gives every run of a session the same file
//! (`--created`), where the run finds what the turns before left and leaves the same for the
//! next one: what is protected stays so, what appeared while a turn ran is the task's own. A
//! `.env` of the task whose content changed between two turns is protected from then on: the
//! user may have put real keys in it. A run stopped before it wrote the file (a crash) leaves
//! its new files protected. A Plan turn writes nothing: what appears or changes meanwhile is
//! someone else's, and it keeps only what the task owned, unchanged.

use crate::os;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};

/// A larger `.env` is never taken for the task's own.
const MAX_ENV: u64 = 1 << 20;

#[derive(Default)]
pub struct Guards {
    /// `(path, true)`: a `.env` file; `(path, false)`: a `.git`.
    pub list: Vec<(PathBuf, bool)>,
    root: PathBuf,
    /// The session's file, none for a run that no daemon started.
    kept: Option<PathBuf>,
    /// What the task owned when the run started, as it was then.
    owned: BTreeMap<String, String>,
}

impl Guards {
    /// The guards of the project `root` (canonical) for a run that starts now.
    pub fn open(root: &Path, kept: Option<&Path>) -> Self {
        let before: Value = kept
            .and_then(|file| std::fs::read(file).ok())
            .and_then(|text| serde_json::from_slice(&text).ok())
            .unwrap_or_default();
        // One scan: what the task owned is told from the rest by what it was then, and a file
        // made between two scans is no one's.
        let (mut list, mut owned) = (Vec::new(), BTreeMap::new());
        for (path, private) in found(root) {
            let name = path.to_str().map(str::to_owned);
            let left = name
                .as_deref()
                .and_then(|name| before["created"][name].as_str());
            // Looked at only where the task owned it: what no one claims is protected unread.
            let now = left.and_then(|_| state(&path));
            match (name, now) {
                (Some(name), Some(now)) if left == Some(now.as_str()) => {
                    owned.insert(name, now);
                }
                _ => list.push((path, private)),
            }
        }
        // One that the scan could not reach (a folder made unreadable) stays protected.
        for row in before["protected"].as_array().into_iter().flatten() {
            if let (Some(path), Some(private)) = (row[0].as_str(), row[1].as_bool()) {
                let row = (PathBuf::from(path), private);
                // A `.env` that is now a folder (a virtualenv) has no file left to hide; one
                // whose kind cannot be read stays protected.
                let folder = private && std::fs::metadata(&row.0).is_ok_and(|info| info.is_dir());
                if exists(&row.0) && !folder && !list.contains(&row) {
                    list.push(row);
                }
            }
        }
        Self {
            list,
            root: root.to_path_buf(),
            kept: kept.map(Path::to_path_buf),
            owned,
        }
    }

    /// Once the run's processes are gone: what the next turn finds. `read_only`: a Plan turn,
    /// whose task changed nothing.
    pub fn keep(&self, read_only: bool) -> std::io::Result<()> {
        let Some(file) = &self.kept else {
            return Ok(());
        };
        let created = match read_only {
            true => {
                let mut owned = self.owned.clone();
                owned.retain(|path, was| state(Path::new(path)).as_ref() == Some(was));
                owned
            }
            false => owned(&self.root, &self.list),
        };
        // A path that is not UTF-8 (Linux) has no JSON: an error, not a panic.
        let protected = serde_json::to_value(&self.list).map_err(std::io::Error::other)?;
        // A file of its own beside it, never one that was there: then the state at once.
        let name = file.file_name().unwrap_or_default().to_string_lossy();
        let stamp = std::time::UNIX_EPOCH
            .elapsed()
            .unwrap_or_default()
            .as_nanos();
        let next = file.with_file_name(format!(".{name}.{}-{stamp}", std::process::id()));
        let state = json!({"protected": protected, "created": created}).to_string();
        // Not made, it is someone else's: left as it is.
        let mut temp =
            os::private(std::fs::OpenOptions::new().write(true).create_new(true)).open(&next)?;
        let written = temp
            .write_all(state.as_bytes())
            .and_then(|()| std::fs::rename(&next, file));
        if written.is_err() {
            let _ = std::fs::remove_file(&next);
        }
        written
    }
}

/// What is in the project and not in `list`, by its state now.
fn owned(root: &Path, list: &[(PathBuf, bool)]) -> BTreeMap<String, String> {
    found(root)
        .into_iter()
        .filter(|guard| !list.contains(guard))
        .filter_map(|(path, _)| Some((path.to_str()?.to_owned(), state(&path)?)))
        .collect()
}

/// Unless the system says there is nothing: an unreadable folder may hold it.
pub fn exists(path: &Path) -> bool {
    let gone = [ErrorKind::NotFound, ErrorKind::NotADirectory];
    !matches!(path.symlink_metadata(), Err(error) if gone.contains(&error.kind()))
}

/// A file by its content, a folder (`.git`) by which one it is.
/// A regular file only is read: a `.git` that is a pipe would block the runner.
fn state(path: &Path) -> Option<String> {
    let info = path.metadata().ok()?;
    if info.is_dir() {
        return Some(os::identity(&info));
    }
    let regular = info.is_file() && info.len() <= MAX_ENV;
    let bytes = regular.then(|| std::fs::read(path).ok())??;
    Some(format!("{} {}", bytes.len(), crate::agent::fnv1a64(&bytes)))
}

fn found(root: &Path) -> Vec<(PathBuf, bool)> {
    let mut out = Vec::new();
    project_guards(root, root, &mut out);
    out
}

/// Links are resolved: one that leaves the project is not ours to hide.
fn project_guards(root: &Path, dir: &Path, out: &mut Vec<(PathBuf, bool)>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        let path = entry.path();
        let private = name == ".env"
            || name.starts_with(".env.")
                && !matches!(
                    name.as_ref(),
                    ".env.example" | ".env.sample" | ".env.template"
                );
        if private || name == ".git" {
            if let Ok(real) = path.canonicalize()
                && real.starts_with(root)
                && real != root
                && (!private || real.is_file())
            {
                out.push((real, private));
            }
        } else if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
            project_guards(root, &path, out);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn what_the_task_made_is_its_own_until_someone_else_changes_it() {
        let base = std::env::temp_dir().canonicalize().unwrap();
        let base = base.join(format!("ob-guards-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let (root, kept) = (base.join("project"), base.join("created.json"));
        fs::create_dir_all(root.join(".git")).unwrap();
        fs::write(root.join(".env"), "KEY=user").unwrap();
        let guarded = |guards: &Guards| {
            let mut names: Vec<String> = guards
                .list
                .iter()
                .map(|(path, _)| path.strip_prefix(&root).unwrap().display().to_string())
                .collect();
            names.sort();
            names
        };

        // First turn: what was there is protected; the task makes its own beside it.
        let first = Guards::open(&root, Some(&kept));
        assert_eq!(guarded(&first), [".env", ".git"]);
        fs::create_dir_all(root.join("api/.git")).unwrap();
        fs::write(root.join("api/.env"), "PORT=3000").unwrap();
        // A run that ends without its list, and one without a daemon, protect everything.
        assert_eq!(guarded(&Guards::open(&root, Some(&kept))).len(), 4);
        assert_eq!(guarded(&Guards::open(&root, None)).len(), 4);
        first.keep(false).unwrap();

        // Next turns: still its own, changed or not by the task.
        let second = Guards::open(&root, Some(&kept));
        assert_eq!(guarded(&second), [".env", ".git"]);
        fs::write(root.join("api/.env"), "PORT=4000").unwrap();
        fs::write(root.join("api/.git/index"), "x").unwrap();
        second.keep(false).unwrap();
        assert_eq!(guarded(&Guards::open(&root, Some(&kept))), [".env", ".git"]);

        // Between two turns, the user puts a real key in it and makes a repository again.
        fs::write(root.join("api/.env"), "PORT=4000\nKEY=real").unwrap();
        fs::rename(root.join("api/.git"), root.join("api/old")).unwrap();
        fs::create_dir(root.join("api/.git")).unwrap();
        let third = Guards::open(&root, Some(&kept));
        let all = [".env", ".git", "api/.env", "api/.git"];
        assert_eq!(guarded(&third), all);
        third.keep(false).unwrap();
        // For good, even back to what the task had left.
        fs::write(root.join("api/.env"), "PORT=4000").unwrap();
        assert_eq!(guarded(&Guards::open(&root, Some(&kept))), all);

        // One the user removed is no longer in the way.
        fs::remove_file(root.join(".env")).unwrap();
        let fourth = Guards::open(&root, Some(&kept));
        assert_eq!(guarded(&fourth), all[1..]);
        // A list nobody can read protects everything.
        fs::write(&kept, "{").unwrap();
        assert_eq!(guarded(&Guards::open(&root, Some(&kept))).len(), 3);
        fs::remove_dir_all(&base).unwrap();
    }

    /// Plan changes nothing: a file that appears meanwhile, or one of the task's that changes,
    /// is someone else's (another session, the user).
    #[test]
    fn a_plan_turn_takes_nothing_and_keeps_only_what_is_unchanged() {
        let base = std::env::temp_dir().canonicalize().unwrap();
        let base = base.join(format!("ob-guards-plan-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let (root, kept) = (base.join("project"), base.join("created.json"));
        fs::create_dir_all(root.join("a")).unwrap();
        fs::create_dir_all(root.join("b")).unwrap();
        let first = Guards::open(&root, Some(&kept));
        fs::write(root.join("a/.env"), "PORT=1").unwrap();
        fs::write(root.join("b/.env"), "PORT=2").unwrap();
        // A file beside the state, of the same stem, is not the state's to replace.
        fs::write(base.join("created.next"), "someone's").unwrap();
        first.keep(false).unwrap();
        assert_eq!(
            fs::read_to_string(base.join("created.next")).unwrap(),
            "someone's"
        );
        let plan = Guards::open(&root, Some(&kept));
        assert!(plan.list.is_empty());
        fs::write(root.join(".env"), "KEY=other-session").unwrap();
        fs::write(root.join("b/.env"), "PORT=2\nKEY=real").unwrap();
        plan.keep(true).unwrap();
        let next = Guards::open(&root, Some(&kept));
        let names: Vec<_> = next
            .list
            .iter()
            .map(|(path, _)| path.strip_prefix(&root).unwrap())
            .collect();
        assert_eq!(names.len(), 2, "{names:?}");
        assert!(names.contains(&Path::new(".env")) && names.contains(&Path::new("b/.env")));
        fs::remove_dir_all(&base).unwrap();
    }

    /// A `.git` that is a pipe, claimed or not, is protected and never read: reading would
    /// block the runner before its sandbox starts.
    /// A folder that became a file takes its guards with it: nothing is left under it.
    #[test]
    fn a_guard_under_what_is_now_a_file_is_gone() {
        let base = std::env::temp_dir().canonicalize().unwrap();
        let base = base.join(format!("ob-guards-file-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(&base).unwrap();
        fs::write(base.join("api"), "now a file").unwrap();
        assert!(!exists(&base.join("api/.env")));
        assert!(exists(&base.join("api")));
        fs::remove_dir_all(&base).unwrap();
    }

    /// A `.env` made a folder between two turns (a virtualenv) is no longer a file to hide.
    #[test]
    fn a_env_that_became_a_folder_is_dropped() {
        let base = std::env::temp_dir().canonicalize().unwrap();
        let base = base.join(format!("ob-guards-venv-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let (root, kept) = (base.join("project"), base.join("created.json"));
        fs::create_dir_all(&root).unwrap();
        fs::write(root.join(".env"), "KEY=user").unwrap();
        Guards::open(&root, Some(&kept)).keep(false).unwrap();
        fs::remove_file(root.join(".env")).unwrap();
        fs::create_dir(root.join(".env")).unwrap();
        assert!(Guards::open(&root, Some(&kept)).list.is_empty());
        fs::remove_dir_all(&base).unwrap();
    }

    /// A guard under a folder whose name is not UTF-8: its state is not kept, and the run goes on.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_guard_whose_path_is_not_utf8_fails_to_be_kept_without_a_panic() {
        use std::os::unix::ffi::OsStrExt;
        let base = std::env::temp_dir().canonicalize().unwrap();
        let base = base.join(format!("ob-guards-bytes-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let (root, kept) = (base.join("project"), base.join("created.json"));
        let odd = root.join(std::ffi::OsStr::from_bytes(b"caf\xe9"));
        fs::create_dir_all(&odd).unwrap();
        fs::write(odd.join(".env"), "KEY=user").unwrap();
        let guards = Guards::open(&root, Some(&kept));
        assert!(
            guards
                .list
                .iter()
                .any(|(path, _)| path == &odd.join(".env"))
        );
        assert!(guards.keep(false).is_err());
        fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn a_git_pipe_is_protected_unread() {
        let base = std::env::temp_dir().canonicalize().unwrap();
        let base = base.join(format!("ob-guards-pipe-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let (root, kept) = (base.join("project"), base.join("created.json"));
        fs::create_dir_all(root.join("a")).unwrap();
        for pipe in [root.join(".git"), root.join("a/.git")] {
            let mut mkfifo = std::process::Command::new("mkfifo");
            assert!(mkfifo.arg(&pipe).status().unwrap().success());
        }
        let claimed = root.join("a/.git").to_str().unwrap().to_owned();
        fs::write(&kept, json!({"created": {claimed: "0 x"}}).to_string()).unwrap();
        let (sent, opened) = std::sync::mpsc::channel();
        let (at, file) = (root.clone(), kept.clone());
        std::thread::spawn(move || {
            let guards = Guards::open(&at, Some(&file));
            let _ = sent.send(guards.list.len());
            guards.keep(false).unwrap();
            let _ = sent.send(usize::MAX);
        });
        let timeout = std::time::Duration::from_secs(5);
        assert_eq!(opened.recv_timeout(timeout), Ok(2));
        assert_eq!(opened.recv_timeout(timeout), Ok(usize::MAX));
        fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn a_protected_file_behind_an_unreadable_folder_stays_protected() {
        let base = std::env::temp_dir().canonicalize().unwrap();
        let base = base.join(format!("ob-guards-hidden-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let (root, kept) = (base.join("project"), base.join("created.json"));
        let folder = root.join("app");
        fs::create_dir_all(&folder).unwrap();
        fs::write(folder.join(".env"), "KEY=user").unwrap();
        Guards::open(&root, Some(&kept)).keep(false).unwrap();
        let mode = |mode: &str| {
            let mut chmod = std::process::Command::new("chmod");
            assert!(chmod.arg(mode).arg(&folder).status().unwrap().success());
        };
        mode("000");
        let guards = Guards::open(&root, Some(&kept));
        mode("700");
        assert_eq!(guards.list, [(folder.join(".env"), true)]);
        fs::remove_dir_all(&base).unwrap();
    }
}
