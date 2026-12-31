//! The active session folder, read only by a client. No tool or process
//! participates. A session without a creation-time identity cannot opt in
//! later by presenting whatever happens to be at the same path.

pub(super) mod turn_changes;

use super::{Answer, Daemon, SCRATCH, Session, session};
use crate::os::preview::Dir;
use ignore::gitignore::{Gitignore, GitignoreBuilder};
use orcharness_rpc::files::{DirEntry, Kind, TaskDir, TaskFile};
use orcharness_rpc::turn_history::TurnAttachmentsCall;
use serde_json::{Value, json};
use std::io;
use std::path::{Path, PathBuf};

const UNVERIFIED: &str =
    "The original Bash session folder could not be verified. Start a new session to browse files.";
const CHANGED: &str = "The Bash session folder changed. Reload the session.";
const INVALID: &str = "Invalid Bash task path";
const UNAVAILABLE: &str = "This path is not available in the Bash session folder.";
const MISSING: &str = "The original attachments could not be verified. Attach them again.";
const MAX_PATH: usize = 4096;
const MAX_ENTRIES: usize = 2000;
const MAX_BYTES: usize = 1 << 20;
const MAX_IGNORE: usize = 256 << 10;

/// An unavailable identity disables the client preview, never the session.
pub(super) fn fingerprint(folder: &Path) -> Option<String> {
    Dir::root(folder).and_then(|dir| dir.identity()).ok()
}

/// Check the same creation-time identity and scratch ownership as a file
/// preview, without creating a missing folder or reading any project content.
pub(super) fn verified_root(session: &Session, data: &Path) -> bool {
    Root::of(session, data).is_ok_and(|root| root.open().is_ok())
}

#[derive(PartialEq)]
struct Root {
    folder: PathBuf,
    id: String,
    runs: PathBuf,
    created: u64,
    scratch: bool,
}

impl Root {
    fn of(session: &Session, data: &Path) -> Result<Self, String> {
        let folder = &session.folder;
        let scratch = session.origin.as_os_str().is_empty();
        let name = session.runs.file_name().ok_or(UNVERIFIED)?;
        let expected = if scratch {
            session.base.is_none() && *folder == data.join(SCRATCH).join(name)
        } else {
            !folder.starts_with(data)
                && !data.starts_with(folder)
                && (folder == &session.origin) == session.base.is_none()
        };
        if !expected || session.runs.parent() != Some(data) {
            return Err(UNVERIFIED.into());
        }
        Ok(Self {
            id: session.folder_identity.clone().ok_or(UNVERIFIED)?,
            folder: folder.clone(),
            runs: session.runs.clone(),
            created: session.created,
            scratch,
        })
    }

    fn open(&self) -> io::Result<Dir> {
        let dir = Dir::root(&self.folder)?;
        if dir.identity()? != self.id {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        if self.scratch {
            let parent = self.folder.parent().ok_or(io::ErrorKind::InvalidInput)?;
            if !dir.owned()? || !Dir::root(parent)?.owned()? {
                return Err(io::ErrorKind::PermissionDenied.into());
            }
        }
        Ok(dir)
    }

    // No session lock across filesystem operations. A deletion or a new
    // session under the same task ID invalidates the old answer.
    fn current(&self, daemon: &Daemon, params: &Value) -> bool {
        self.open().is_ok()
            && session(&daemon.state.lock().unwrap(), params)
                .and_then(|s| Self::of(s, &daemon.data))
                .as_ref()
                == Ok(self)
    }
}

impl Daemon {
    /// Proof for the local desktop's manual terminal, never a tool of the model.
    /// The ordinary folder lookup deliberately keeps returning a string.
    pub(super) fn verified_session_folder(&self, params: &Value) -> Answer {
        if !crate::os::preview::SUPPORTED || params["verified"] != true {
            return Err(INVALID.into());
        }
        let task = super::task_id(params)?;
        let (root, origin, created_ms) = {
            let state = self.state.lock().unwrap();
            let s = session(&state, params)?;
            let root = Root::of(s, &self.data)?;
            if task.is_empty()
                || state.making.contains_key(task)
                || root.scratch
                || !s.origin.is_absolute()
                || s.created == 0
                || s.created_ms == 0
            {
                return Err(UNVERIFIED.into());
            }
            (root, s.origin.clone(), s.created_ms)
        };
        if !root.current(self, params) {
            return Err(CHANGED.into());
        }
        Ok(json!({
            "taskId": task, "created": root.created, "createdMs": created_ms,
            "origin": origin, "folder": root.folder, "identity": root.id,
        }))
    }

    pub(super) fn task_files(&self, params: &Value, list: bool) -> Answer {
        let root = Root::of(session(&self.state.lock().unwrap(), params)?, &self.data)?;
        let path = relative(&root.folder, params, list)?;
        let dir = root.open().map_err(|_| UNVERIFIED)?;
        let answer = if list {
            let indexing = match params.get("forIndex") {
                None => false,
                Some(flag) => flag.as_bool().ok_or(INVALID)?,
            };
            json!(listing(dir, path, indexing).map_err(|_| UNAVAILABLE)?)
        } else {
            json!(preview(dir, path).map_err(|_| UNAVAILABLE)?)
        };
        if !root.current(self, params) {
            return Err(CHANGED.into());
        }
        Ok(answer)
    }

    pub(super) fn turn_attachments(&self, params: &Value) -> Answer {
        let call: TurnAttachmentsCall =
            serde_json::from_value(params.clone()).map_err(|error| error.to_string())?;
        if call.turn == 0 {
            return Err("A positive turn number is required.".into());
        }
        let (root, manifest) = {
            let state = self.state.lock().unwrap();
            let session = session(&state, params)?;
            let root = Root::of(session, &self.data).map_err(|_| MISSING)?;
            let start = session.original_start(call.turn).ok_or(MISSING)?;
            let payload = &start["payload"];
            if start["taskId"] != call.task_id || payload["repo"].as_str() != root.folder.to_str() {
                return Err(MISSING.into());
            }
            (
                root,
                crate::attachments::Manifest::parse(payload).ok_or(MISSING)?,
            )
        };
        let dir = root.open().map_err(|_| MISSING)?;
        let files = manifest.read(&dir).ok_or(MISSING)?;
        if !root.current(self, params) {
            return Err(MISSING.into());
        }
        Ok(files)
    }
}

pub(super) fn shown(name: &str) -> bool {
    !matches!(name, "" | "." | "..")
        && !name.chars().any(char::is_control)
        && !name.eq_ignore_ascii_case(".git")
        && !name.eq_ignore_ascii_case(".orcharness-attachments")
        && !crate::guards::private(name)
        && !crate::guards::private(&name.to_ascii_lowercase())
}

fn relative<'a>(folder: &Path, params: &'a Value, list: bool) -> Result<&'a str, String> {
    let path = params["path"]
        .as_str()
        .filter(|s| s.len() <= MAX_PATH)
        .ok_or(INVALID)?;
    // An absolute path may name only the active copy. Never substitute the
    // checkout it was made from if a different folder disappeared.
    if path.as_bytes().get(1) == Some(&b':') && path.as_bytes()[0].is_ascii_alphabetic() {
        return Err(INVALID.into());
    }
    let path = if path.starts_with('/') {
        let tail = path
            .strip_prefix(folder.to_str().ok_or(UNVERIFIED)?)
            .ok_or(INVALID)?;
        if tail.is_empty() {
            tail
        } else {
            tail.strip_prefix('/').ok_or(INVALID)?
        }
    } else {
        path.trim_start_matches("./")
    };
    let path = if list {
        path.trim_end_matches('/')
    } else {
        path
    };
    if (list && path.is_empty()) || path.split('/').all(shown) {
        Ok(path)
    } else {
        Err(INVALID.into())
    }
}

fn preview(mut dir: Dir, path: &str) -> io::Result<TaskFile> {
    let mut parts = path.split('/');
    let name = parts.next_back().ok_or(io::ErrorKind::InvalidInput)?;
    for part in parts {
        dir = dir.child(part)?;
    }
    let (mut bytes, truncated) = dir.read(name, MAX_BYTES)?;
    let binary = bytes.iter().take(8000).any(|b| *b == 0);
    if truncated && let Some(end) = bytes.iter().rposition(|b| *b == b'\n') {
        bytes.truncate(end);
    }
    Ok(TaskFile {
        path: path.into(),
        binary,
        truncated,
        content: if binary {
            String::new()
        } else {
            String::from_utf8_lossy(&bytes).into_owned()
        },
    })
}

/// Only local rules, opened through the same descriptors as previews. Do
/// not ask Git for a config path or consult an account's global excludes.
#[derive(Default)]
struct Rules {
    levels: Vec<(String, Gitignore)>,
    bytes: usize,
    ignored_parent: bool,
}

impl Rules {
    fn load(&mut self, dir: &Dir, prefix: &str) {
        if self.ignored_parent || self.bytes >= MAX_BYTES {
            return;
        }
        let max = MAX_IGNORE.min(MAX_BYTES - self.bytes);
        let Ok((bytes, truncated)) = dir.read(".gitignore", max) else {
            return;
        };
        self.bytes += bytes.len();
        if truncated {
            return;
        }
        let mut builder = GitignoreBuilder::new("");
        for line in String::from_utf8_lossy(&bytes).lines() {
            let _ = builder.add_line(None, line);
        }
        if let Ok(ignore) = builder.build() {
            self.levels.push((prefix.into(), ignore));
        }
    }

    fn ignored(&self, path: &str, directory: bool) -> bool {
        self.ignored_parent
            || self
                .levels
                .iter()
                .rev()
                .find_map(|(prefix, rules)| {
                    let found = rules.matched(path.strip_prefix(prefix)?, directory);
                    (!found.is_none()).then(|| found.is_ignore())
                })
                .unwrap_or(false)
    }
}

fn listing(mut dir: Dir, path: &str, indexing: bool) -> io::Result<TaskDir> {
    let empty = |truncated| TaskDir {
        path: path.into(),
        entries: Vec::new(),
        truncated,
    };
    let mut rules = Rules::default();
    let mut prefix = String::new();
    for part in path.split('/').filter(|_| !path.is_empty()) {
        rules.load(&dir, &prefix);
        dir = dir.child(part)?;
        if indexing {
            // Check every ancestor before reading even its ignore rules.
            // A linked checkout's marker is a file, not a directory.
            match dir.has_git() {
                Ok(true) => return Ok(empty(false)),
                Err(_) => return Ok(empty(true)),
                Ok(false) => {}
            }
        }
        prefix.push_str(part);
        rules.ignored_parent = rules.ignored(&prefix, true);
        prefix.push('/');
    }
    let (names, more) = dir.entries(MAX_ENTRIES + 1)?;
    if indexing && !path.is_empty() {
        let nested = names
            .iter()
            .any(|(name, _)| name.eq_ignore_ascii_case(".git"));
        if nested || more {
            return Ok(empty(!nested));
        }
    }
    rules.load(&dir, &prefix);
    let mut result = empty(more);
    for (name, kind) in names {
        if !shown(&name) {
            continue;
        }
        if result.entries.len() >= MAX_ENTRIES || prefix.len() + name.len() > MAX_PATH {
            result.truncated = true;
            continue;
        }
        let path = format!("{prefix}{name}");
        let ignored = rules.ignored(&path, kind == Kind::Dir);
        result.entries.push(DirEntry {
            name,
            path,
            kind,
            ignored,
        });
    }
    result.entries.sort_by_cached_key(|entry| {
        (
            entry.kind != Kind::Dir,
            entry.name.to_lowercase(),
            entry.name.clone(),
        )
    });
    Ok(result)
}

#[test]
fn verified_session_folder_binds_the_original_directory_and_creation() {
    use super::{Output, State, Writer, fixture_session};
    use std::fs;
    use std::sync::{Arc, Condvar, Mutex, atomic::AtomicBool};

    let (mut original, _guard) = fixture_session("verified-session-folder");
    let data = original.runs.canonicalize().unwrap().join("data");
    original.runs = data.join("run");
    fs::create_dir_all(&original.runs).unwrap();
    let folder = original.folder.canonicalize().unwrap();
    original.folder.clone_from(&folder);
    original.origin.clone_from(&folder);
    original.folder_identity = fingerprint(&folder);
    original.created = 42;
    original.created_ms = 876;
    let output = Arc::new(Writer::new(Output::Stdio(
        fs::File::create(data.join("rpc")).unwrap(),
    )));
    let daemon = Arc::new(Daemon {
        org: Default::default(),
        data,
        state: Mutex::new(State::default()),
        settled: Condvar::new(),
        ending: AtomicBool::new(false),
    });
    daemon
        .state
        .lock()
        .unwrap()
        .sessions
        .insert("t".into(), original);
    let request = |params| daemon.request("harness_session_folder", &params, &output);
    let verified = || request(json!({"taskId":"t","verified":true}));
    assert_eq!(request(json!({"taskId":"t"})).unwrap(), json!(folder));
    assert_eq!(
        verified().unwrap(),
        json!({"taskId":"t","created":42,"createdMs":876,"origin":folder,"folder":folder,
               "identity":fingerprint(&folder).unwrap()})
    );
    assert!(request(json!({"taskId":"t","verified":1})).is_err());
    assert!(request(json!({"taskId":"other","verified":true})).is_err());
    let moved = folder.with_file_name("moved");
    fs::rename(&folder, &moved).unwrap();
    assert!(verified().is_err());
    fs::create_dir(&folder).unwrap();
    assert!(verified().is_err());
    fs::remove_dir(&folder).unwrap();
    fs::rename(&moved, &folder).unwrap();
    let edit = |change: fn(&mut Session)| {
        change(daemon.state.lock().unwrap().sessions.get_mut("t").unwrap());
        assert!(verified().is_err());
    };
    edit(|s| s.created = 0);
    edit(|s| {
        s.created = 42;
        s.created_ms = 0
    });
    edit(|s| {
        s.created_ms = 876;
        s.folder_identity = None
    });
}

#[test]
fn task_files_identity_survives_saves_but_is_never_backfilled() {
    use super::{fixture_session, read_sessions};
    let (mut original, _guard) = fixture_session("saved-folder-identity");
    let data = original.runs.join("data");
    original.runs = data.join("run");
    std::fs::create_dir_all(&original.runs).unwrap();
    original.folder = original.folder.canonicalize().unwrap();
    original.origin.clone_from(&original.folder);
    original.folder_identity = fingerprint(&original.folder);
    let saved = Root::of(&original, &data).unwrap();
    original.save("t").unwrap();
    let mut loaded = read_sessions(&data).unwrap().sessions.remove("t").unwrap();
    assert!(saved == Root::of(&loaded, &data).unwrap());
    assert!(saved.open().is_ok());
    loaded.created += 1;
    assert!(saved != Root::of(&loaded, &data).unwrap());
    loaded.folder_identity = None;
    loaded.save("t").unwrap();
    let legacy = read_sessions(&data).unwrap().sessions.remove("t").unwrap();
    assert!(matches!(Root::of(&legacy, &data), Err(reason) if reason == UNVERIFIED));
}
