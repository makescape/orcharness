//! What a deleted session leaves on the disk: the copies of its sub-agents whose work its folder
//! does not hold, and its own worktree with unfinished work (`keptCopiesProtocol`). The session's
//! record is gone, so each deletion that leaves some writes one here, `<data>/kept/<session>.json`,
//! before that record goes: `harness_delete` tells them, `harness_kept_copies` finds them again
//! later, and `harness_delete` with an option of its own removes them, then or with the session.
//!
//! Paths and reasons alone: nothing of the conversation.

use super::*;
use crate::changes::Held;
use orcharness_rpc::kept_copies::{DeleteSession, SessionCopy, SessionCopyKind};

const KEPT: &str = "kept";
/// A copy of a sub-agent, or the session's own worktree.
const AGENT: &str = "agent";
const SESSION: &str = "session";

/// What the user agreed to lose (`discardCopies`, `discardWorktree`): each by its own word, since
/// the worktree holds what the user did in the session.
#[derive(Clone, Copy)]
pub(super) struct Discard {
    pub(super) copies: bool,
    pub(super) worktree: bool,
}

impl Discard {
    pub(super) fn asked(params: &Value) -> Result<Self, String> {
        let call = serde_json::from_value(params.clone());
        let call: DeleteSession = call.map_err(|error| error.to_string())?;
        Ok(Self {
            copies: call.discard_copies,
            worktree: call.discard_worktree,
        })
    }

    fn takes(self, copy: &Value) -> bool {
        match copy["kind"].as_str() {
            Some(AGENT) => self.copies,
            Some(SESSION) => self.worktree,
            _ => false,
        }
    }
}

/// The worktree at `root` and why it stays, as the contract tells it.
pub(super) fn copy(kind: SessionCopyKind, root: &Path, held: &Held) -> SessionCopy {
    let copy = held.at(root);
    SessionCopy { kind, copy }
}

fn write(record: &Path, row: &Value) -> Result<(), String> {
    let next = record.with_extension("next");
    os::private(OpenOptions::new().write(true).create(true).truncate(true))
        .open(&next)
        .and_then(|mut file| file.write_all(row.to_string().as_bytes()))
        .and_then(|()| fs::rename(&next, record))
        .map_err(|error| format!("{}: {error}", record.display()))
}

/// Notes what the session `name` of `task` leaves, in worktrees of the repository of `project`.
pub(super) fn note(
    data: &Path,
    name: &str,
    task: &str,
    project: &Path,
    copies: &[SessionCopy],
) -> Result<(), String> {
    let dir = data.join(KEPT);
    os::private_dir(DirBuilder::new().recursive(true))
        .create(&dir)
        .map_err(|error| format!("{}: {error}", dir.display()))?;
    let row = json!({"taskId": task, "project": project, "deletedAtMs": now_millis(),
        "copies": copies});
    write(&dir.join(format!("{name}.json")), &row)
}

const UNREADABLE: &str =
    "Could not read the Bash kept-copy inventory. Check the Bash data folder and try again.";

/// A listing must be complete. A deletion can only act on records positively
/// identified as its own, regardless of damage to another task's receipts.
fn records(data: &Path, task: Option<&str>) -> Result<Vec<(PathBuf, Value)>, String> {
    let root = os::preview::Dir::root(data).map_err(|_| UNREADABLE)?;
    let dir = match root.child(KEPT) {
        Ok(dir) => dir,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(_) => return Err(UNREADABLE.into()),
    };
    let mut records = Vec::new();
    for entry in fs::read_dir(data.join(KEPT)).map_err(|_| UNREADABLE)? {
        let path = entry.map_err(|_| UNREADABLE)?.path();
        if path.extension().is_none_or(|kind| kind != "json") {
            continue;
        }
        let row: Option<Value> = path
            .file_name()
            .and_then(|name| name.to_str())
            .and_then(|name| {
                // Paths, reasons and at most 100 file names per copy. Reject a
                // truncated receipt rather than authorize a partial group.
                let (bytes, false) = dir.read(name, 16 << 20).ok()? else {
                    return None;
                };
                serde_json::from_slice(&bytes).ok()
            });
        if let Some(task) = task
            && row.as_ref().and_then(|r| r["taskId"].as_str()) != Some(task)
        {
            continue;
        }
        let row = row.ok_or(UNREADABLE)?;
        if task_id(&row).is_err()
            || !row["project"].is_string()
            || !row["deletedAtMs"].is_u64()
            || !row["copies"]
                .as_array()
                .is_some_and(|copies| !copies.is_empty() && copies.iter().all(valid_copy))
        {
            return Err(UNREADABLE.into());
        }
        records.push((path, row));
    }
    records.sort_by_key(|(_, row)| row["deletedAtMs"].as_u64());
    Ok(records)
}

fn valid_copy(copy: &Value) -> bool {
    matches!(copy["kind"].as_str(), Some(AGENT | SESSION))
        && copy["path"]
            .as_str()
            .is_some_and(|p| Path::new(p).is_absolute())
        && copy["reason"].is_string()
        && copy["code"].is_string()
        && copy.get("files").is_none_or(|files| {
            files
                .as_array()
                .is_some_and(|names| names.iter().all(Value::is_string))
        })
}

/// A missing directory is omitted from this answer only. Other failures
/// cannot safely be presented as an empty inventory.
fn present(copy: &Value) -> Result<bool, String> {
    match fs::symlink_metadata(copy["path"].as_str().ok_or(UNREADABLE)?) {
        Ok(info) if info.is_dir() => Ok(true),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        _ => Err(UNREADABLE.into()),
    }
}

/// Keeps the record as `row` says, or removes it once it names nothing.
fn keep(record: &Path, row: &Value) -> Result<(), String> {
    match row["copies"].as_array() {
        Some(copies) if !copies.is_empty() => write(record, row),
        _ => match fs::remove_file(record) {
            Err(error) if error.kind() != std::io::ErrorKind::NotFound => Err(error.to_string()),
            _ => Ok(()),
        },
    }
}

/// `harness_kept_copies`: all of them, the oldest deletion first.
pub(super) fn list(data: &Path) -> Answer {
    let mut list = Vec::new();
    for (_, row) in records(data, None)? {
        for copy in row["copies"].as_array().ok_or(UNREADABLE)? {
            if !present(copy)? {
                continue;
            }
            let mut copy = copy.clone();
            for key in ["taskId", "project", "deletedAtMs"] {
                copy[key] = row[key].clone();
            }
            list.push(copy);
        }
    }
    Ok(Value::Array(list))
}

/// Removes what `discard` takes of what the deleted `task` left, then the answer of
/// `harness_delete`: what stays, or null.
pub(super) fn settle(data: &Path, task: &str, discard: Discard) -> Answer {
    let mut left = Vec::new();
    for (record, mut row) in records(data, Some(task))? {
        let project = PathBuf::from(row["project"].as_str().ok_or(UNREADABLE)?);
        let session = record.file_stem().unwrap_or_default().to_string_lossy();
        let copies = row["copies"].as_array_mut().ok_or(UNREADABLE)?;
        let visible = copies.iter().map(present).collect::<Result<Vec<_>, _>>()?;
        let mut changed = false;
        let mut failed = None;
        for (copy, visible) in std::mem::take(copies).into_iter().zip(visible) {
            if visible && failed.is_none() {
                if discard.takes(&copy) {
                    let path = Path::new(copy["path"].as_str().ok_or(UNREADABLE)?);
                    failed = remove(&project, path, &session).err();
                    if failed.is_none() {
                        changed = true;
                        continue;
                    }
                } else {
                    left.push(copy.clone());
                }
            }
            copies.push(copy);
        }
        // Only a successful explicit removal retires its own receipt.
        if changed {
            keep(&record, &row)?;
        }
        if let Some(error) = failed {
            return Err(format!("Could not remove a copy of the session: {error}"));
        }
    }
    let Some(first) = left.first() else {
        return Ok(Value::Null);
    };
    // `keptCopy`: the contract's own answer, for the one copy of a variant.
    let mut first = first.clone();
    first.as_object_mut().map(|copy| copy.remove("kind"));
    Ok(json!({"keptCopy": first, "keptCopies": left}))
}

/// A worktree that Bash made for `session`, by its name: whatever the record says, no other folder.
fn remove(project: &Path, path: &Path, session: &str) -> Result<(), String> {
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    let own = name.strip_prefix(&format!("bash-{session}"));
    let known = own.is_some_and(|rest| {
        let number = rest.strip_prefix('-').unwrap_or("0");
        (rest.is_empty() || rest.starts_with('-')) && number.parse::<u64>().is_ok()
    });
    if !known {
        return Err(format!("{} is no worktree of this session", path.display()));
    }
    crate::changes::discard(project, path, name.as_ref().as_ref())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn receipt(dir: &Path) -> PathBuf {
        let project = dir.join("project");
        let beside = dir.join("project.worktrees");
        let mut copies = Vec::new();
        for n in 1..=2 {
            let path = beside.join(format!("bash-s1-{n}"));
            fs::create_dir_all(&path).unwrap();
            copies.push(copy(
                SessionCopyKind::Agent,
                &path,
                &Held::unknown("why".into()),
            ));
        }
        note(dir, "s1", "t", &project, &copies).unwrap();
        let file = dir.join(KEPT).join("s1.json");
        let mut bytes = fs::read(&file).unwrap();
        bytes.push(b'\n');
        fs::write(&file, bytes).unwrap();
        file
    }

    #[test]
    fn dev_ins_217_reading_never_forgets_a_temporarily_missing_copy() {
        let root = tempfile::tempdir().unwrap();
        let data = root.path().canonicalize().unwrap();
        let file = receipt(&data);
        let bytes = fs::read(&file).unwrap();
        let path = data.join("project.worktrees/bash-s1-1");
        let moved = data.join("moved");
        fs::rename(&path, &moved).unwrap();
        assert_eq!(list(&data).unwrap().as_array().unwrap().len(), 1);
        assert!(
            fs::read(&file).unwrap() == bytes,
            "receipt changed during a read"
        );
        let ask = Discard {
            copies: false,
            worktree: false,
        };
        assert_eq!(
            settle(&data, "t", ask).unwrap()["keptCopies"]
                .as_array()
                .unwrap()
                .len(),
            1
        );
        assert!(
            fs::read(&file).unwrap() == bytes,
            "receipt changed during a read"
        );
        fs::rename(&moved, &path).unwrap();
        assert_eq!(list(&data).unwrap().as_array().unwrap().len(), 2);
        let beside = data.join("project.worktrees");
        fs::rename(&beside, &moved).unwrap();
        assert_eq!(list(&data).unwrap(), json!([]));
        assert_eq!(settle(&data, "t", ask), Ok(Value::Null));
        assert!(
            fs::read(&file).unwrap() == bytes,
            "receipt changed during a read"
        );
        fs::rename(&moved, &beside).unwrap();
        assert_eq!(list(&data).unwrap().as_array().unwrap().len(), 2);
        assert!(
            fs::read(&file).unwrap() == bytes,
            "receipt changed during a read"
        );
    }

    #[test]
    fn dev_ins_217_an_unreadable_inventory_never_returns_a_partial_list() {
        let root = tempfile::tempdir().unwrap();
        let data = root.path().canonicalize().unwrap();
        assert_eq!(list(&data), Ok(json!([])));
        assert!(!data.join(KEPT).exists());
        let file = receipt(&data);
        let bytes = fs::read(&file).unwrap();
        let other = data.join(KEPT).join("other.json");
        let ask = Discard {
            copies: false,
            worktree: false,
        };
        for invalid in ["{", "null", r#"{"taskId":"other","copies":[{}]}"#] {
            fs::write(&other, invalid).unwrap();
            assert_eq!(list(&data), Err(UNREADABLE.into()));
            let answer = settle(&data, "t", ask).unwrap();
            assert_eq!(answer["keptCopies"].as_array().unwrap().len(), 2);
            assert_eq!(fs::read_to_string(&other).unwrap(), invalid);
        }
        fs::remove_file(&other).unwrap();
        fs::create_dir(&other).unwrap();
        assert_eq!(list(&data), Err(UNREADABLE.into()));
        fs::remove_dir(&other).unwrap();
        fs::write(other.with_extension("next"), "{").unwrap();
        assert_eq!(list(&data).unwrap().as_array().unwrap().len(), 2);
        let folder = data.join("project.worktrees/bash-s1-1");
        fs::remove_dir(&folder).unwrap();
        fs::write(&folder, "not a directory").unwrap();
        assert_eq!(list(&data), Err(UNREADABLE.into()));
        assert!(fs::read(&file).unwrap() == bytes);
    }

    #[test]
    fn dev_ins_217_preserves_order_and_checks_only_the_requested_task() {
        let root = tempfile::tempdir().unwrap();
        let data = root.path().canonicalize().unwrap();
        let file = receipt(&data);
        let mut row: Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
        row["taskId"] = json!("earlier");
        row["deletedAtMs"] = json!(1);
        row["copies"].as_array_mut().unwrap().truncate(1);
        row["copies"][0]["kind"] = json!("session");
        let folder = data.join("project.worktrees/bash-s2");
        fs::create_dir(&folder).unwrap();
        row["copies"][0]["path"] = json!(folder);
        let second = data.join(KEPT).join("s2.json");
        fs::write(&second, row.to_string()).unwrap();
        let listed = list(&data).unwrap();
        assert_eq!(listed.as_array().unwrap().len(), 3);
        assert_eq!(listed[0]["taskId"], "earlier");
        assert_eq!(listed[1]["taskId"], "t");
        let agents = Discard {
            copies: true,
            worktree: false,
        };
        let answer = settle(&data, "earlier", agents).unwrap();
        assert_eq!(answer["keptCopies"], row["copies"]);
        assert_eq!(answer["keptCopy"]["path"], json!(folder));
        assert!(answer["keptCopy"].get("kind").is_none());
        assert_eq!(list(&data).unwrap(), listed);
    }

    #[test]
    fn a_record_never_removes_a_folder_that_is_not_the_session_s() {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().canonicalize().unwrap().join("data");
        let project = dir.path().join("project");
        let beside = dir.path().join("project.worktrees");
        for path in [
            &data,
            &project,
            &beside.join("bash-other-1"),
            &beside.join("mine"),
        ] {
            fs::create_dir_all(path).unwrap();
        }
        let all = Discard {
            copies: true,
            worktree: true,
        };
        for path in [&beside.join("bash-other-1"), &beside.join("mine"), &project] {
            let left = copy(SessionCopyKind::Agent, path, &Held::unknown("why".into()));
            note(&data, "s1", "t", &project, &[left]).unwrap();
            let error = settle(&data, "t", all).unwrap_err();
            assert!(error.contains("no worktree of this session"), "{error}");
            assert!(path.is_dir());
            // Still known: nothing was removed.
            assert_eq!(list(&data).unwrap().as_array().unwrap().len(), 1);
        }
        // Another session's answer does not tell it.
        assert_eq!(settle(&data, "u", all), Ok(Value::Null));
    }
}
