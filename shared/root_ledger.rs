//! What a session did in its additional folders (`rootAttributionProtocol`), told from the
//! host's own record of its writes. Compiled into the Kernel (`harness/roots.rs`), whose record
//! is the journal, and into Orcharness Bash (`daemon/roots.rs`), whose record is a file of the
//! session: both say the same thing of a write cut short, and take back the same files.
//!
//! A record is a list of events, each with its number, its kind and its fields. An intent comes
//! before anything is touched, with the digests of the file as it was and as it will be; its end
//! names it (`intentSeq`). A stop in between is settled by looking at the file, never by writing.

use crate::folder_file::{self as files, Look};
use crate::folder_watch::{self as watch, Observed};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::path::Path;

/// The largest file written or taken back in such a folder: both versions of it are kept.
pub const FILE_LIMIT: usize = 16 * 1024 * 1024;

pub const INTENT: &str = "root.write_intent";
pub const WROTE: &str = "root.wrote";
pub const WRITE_FAILED: &str = "root.write_failed";
pub const RESTORE_INTENT: &str = "root.restore_intent";
pub const RESTORED: &str = "root.restored";
pub const RESTORE_FAILED: &str = "root.restore_failed";

pub fn digest(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

/// The id of an additional folder, stable for the life of the session: its path and its own
/// identity.
pub fn root_id(path: &Path, device: u64, inode: u64) -> String {
    let mut digest = Sha256::new();
    digest.update(path.as_os_str().as_encoded_bytes());
    digest.update([0]);
    digest.update(device.to_le_bytes());
    digest.update(inode.to_le_bytes());
    let digest = digest.finalize();
    let hex: String = digest[..8].iter().map(|b| format!("{b:02x}")).collect();
    format!("x-{hex}")
}

/// The digest of the regular file at `path`, `None` when nothing is there.
pub fn now(root: &Path, path: &str) -> Result<Option<String>, String> {
    Ok(content(root, path)?.map(|bytes| digest(&bytes)))
}

/// Its bytes. Refused: a link, a folder, a second name of a file, one too large.
pub fn content(root: &Path, path: &str) -> Result<Option<Vec<u8>>, String> {
    match files::look(root, path).map_err(|e| format!("reading {path}: {e}"))? {
        Look::Absent => Ok(None),
        Look::File(found) if found.bytes.len() > FILE_LIMIT => {
            Err(format!("{path}: too large to be written there"))
        }
        Look::File(found) => Ok(Some(found.bytes)),
        Look::Beneath(above) => Err(format!("{path}: {above} is a file")),
        Look::Folder => Err(format!("{path} is a folder")),
        Look::Link => Err(format!("{path} is a link, or has another name: refused")),
        Look::Other => Err(format!("{path} is not a regular file")),
    }
}

/// Puts `bytes` at `path`; `there`: a file is there, whose rights and attributes stay.
pub fn put(root: &Path, path: &str, bytes: &[u8], there: bool) -> Result<(), String> {
    let temporary = format!(".orcharness-{}", &digest(path.as_bytes())[..18]);
    let perm = match files::look(root, path) {
        Ok(Look::File(found)) => Some(found.perm),
        _ => None,
    };
    let exec = perm.is_some_and(|perm| perm & 0o100 != 0);
    files::put(root, path, &temporary, bytes, perm, exec, there).map_err(|e| e.to_string())
}

/// A text field of a record.
fn text(said: &serde_json::Value, name: &str) -> Option<String> {
    said[name].as_str().map(str::to_owned)
}

/// One that may be `null`: the outer `None` when it is neither.
fn maybe(said: &serde_json::Value, name: &str) -> Option<Option<String>> {
    match &said[name] {
        serde_json::Value::Null => Some(None),
        serde_json::Value::String(text) => Some(Some(text.clone())),
        _ => None,
    }
}

/// A write about to be made.
#[derive(Debug, Clone)]
pub struct Intent {
    pub root_id: String,
    pub path: String,
    /// Digest of the file before, `None` when there was none.
    pub before: Option<String>,
    pub after: String,
    pub tool_id: String,
}

impl Intent {
    pub fn record(&self) -> serde_json::Value {
        json!({
            "rootId": self.root_id, "path": self.path, "before": self.before,
            "after": self.after, "toolId": self.tool_id,
        })
    }

    fn told(said: &serde_json::Value) -> Option<Self> {
        Some(Self {
            root_id: text(said, "rootId")?,
            path: text(said, "path")?,
            before: maybe(said, "before")?,
            after: text(said, "after")?,
            tool_id: text(said, "toolId").unwrap_or_default(),
        })
    }
}

/// One file of a restore: from what the task last wrote to what was there before it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Step {
    pub path: String,
    pub from: String,
    pub to: Option<String>,
}

/// A restore about to be made.
#[derive(Debug, Clone)]
pub struct RestoreIntent {
    pub root_id: String,
    pub key: String,
    pub files: Vec<Step>,
}

impl RestoreIntent {
    pub fn record(&self) -> serde_json::Value {
        let step = |step: &Step| json!({"path": step.path, "from": step.from, "to": step.to});
        let files: Vec<serde_json::Value> = self.files.iter().map(step).collect();
        json!({"rootId": self.root_id, "key": self.key, "files": files})
    }

    fn told(said: &serde_json::Value) -> Option<Self> {
        let step = |step: &serde_json::Value| {
            Some(Step {
                path: text(step, "path")?,
                from: text(step, "from")?,
                to: maybe(step, "to")?,
            })
        };
        let files = said["files"].as_array()?.iter().map(step);
        Some(Self {
            root_id: text(said, "rootId")?,
            key: text(said, "key")?,
            files: files.collect::<Option<_>>()?,
        })
    }
}

/// What the task has in one file of a folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Held {
    pub before: Option<String>,
    pub after: String,
    /// The task wrote again over a change that was not its own: the first version is not
    /// what the user would get back.
    pub mixed: bool,
}

/// What the record says of one additional folder.
#[derive(Debug, Default)]
pub struct Ledger {
    pub files: BTreeMap<String, Held>,
    /// An intent whose end was never written.
    open: Vec<Intent>,
    pub restoring: Option<RestoreIntent>,
    /// The restores that ended, by key.
    restored: Vec<(String, i64, Vec<String>)>,
    /// What moved there during MCP calls, oldest first: nobody's, and never taken back.
    pub observed: Vec<Observed>,
    /// The last event about this folder.
    pub seq: i64,
}

impl Ledger {
    /// `events`, oldest first: number, kind and fields.
    pub fn read<'a>(
        events: impl IntoIterator<Item = (i64, &'a str, &'a serde_json::Value)>,
        id: &str,
    ) -> Self {
        let mut ledger = Self::default();
        let mut waiting: BTreeMap<i64, Intent> = BTreeMap::new();
        let events = events.into_iter().filter(|(.., said)| said["rootId"] == id);
        for (seq, kind, said) in events {
            ledger.seq = seq;
            let intent = said["intentSeq"].as_i64();
            match kind {
                INTENT => {
                    if let Some(found) = Intent::told(said) {
                        waiting.insert(seq, found);
                    }
                }
                WROTE => {
                    if let Some(done) = intent.and_then(|seq| waiting.remove(&seq)) {
                        ledger.apply(done);
                    }
                }
                WRITE_FAILED => {
                    intent.and_then(|seq| waiting.remove(&seq));
                }
                RESTORE_INTENT => {
                    ledger.restoring = RestoreIntent::told(said);
                }
                RESTORED => {
                    if let Some(done) = ledger.restoring.take() {
                        for step in &done.files {
                            ledger.files.remove(&step.path);
                        }
                        let paths = done.files.into_iter().map(|step| step.path).collect();
                        ledger.restored.push((done.key, seq, paths));
                    }
                }
                RESTORE_FAILED => ledger.restoring = None,
                watch::OBSERVED => ledger.observed.extend(Observed::told(said)),
                _ => {}
            }
        }
        ledger.open = waiting.into_values().collect();
        ledger
    }

    fn apply(&mut self, done: Intent) {
        match self.files.get_mut(&done.path) {
            Some(held) => {
                held.mixed |= done.before.as_deref() != Some(held.after.as_str());
                held.after = done.after;
            }
            None => {
                self.files.insert(
                    done.path,
                    Held {
                        before: done.before,
                        after: done.after,
                        mixed: false,
                    },
                );
            }
        }
    }

    /// Writes cut by a stop, judged on the file: done, or never begun. Anything else is kept
    /// as written, so that it shows as changed since and nothing takes it back.
    pub fn settle(&mut self, root: &Path) {
        for cut in std::mem::take(&mut self.open) {
            let now = now(root, &cut.path).ok().flatten();
            if now != cut.before || now.as_deref() == Some(cut.after.as_str()) {
                self.apply(cut);
            }
        }
    }

    /// The files the task left other than it found them.
    pub fn changed(&self) -> impl Iterator<Item = (&String, &Held)> {
        self.files
            .iter()
            .filter(|(_, held)| held.before.as_deref() != Some(held.after.as_str()))
    }

    /// The end of the restore asked for with `key`, if it was made.
    pub fn restored(&self, key: &str) -> Option<(i64, &[String])> {
        let done = self.restored.iter().find(|(done, ..)| done == key);
        done.map(|(_, seq, files)| (*seq, files.as_slice()))
    }

    /// What taking back everything the task did in `root` would write, once per `key`: every
    /// file is what the task last wrote, or nothing is touched. Everything is read here, before
    /// anything is written. `expected`: the last event the client saw of that folder. `blob`:
    /// the kept bytes of a digest.
    pub fn restore(
        mut self,
        root: &Path,
        expected: i64,
        key: &str,
        blob: impl Fn(&str) -> Option<Vec<u8>>,
    ) -> Result<Restore, Refused> {
        // One a stop cut short goes on, whoever asks: its files are named in the record.
        let resumed = self.restoring.take();
        let going_on = resumed.is_some();
        let steps = match resumed {
            Some(intent) if intent.key == key => intent.files,
            Some(_) => {
                return Err(Refused::new(
                    Refusal::Changed,
                    "another restore of this folder was interrupted: finish it first",
                ));
            }
            None if self.seq != expected => {
                return Err(Refused::new(
                    Refusal::Changed,
                    "the task wrote in this folder since: look at its changes again",
                ));
            }
            None => {
                self.settle(root);
                let steps = self.files.iter().map(|(path, held)| Step {
                    path: path.clone(),
                    from: held.after.clone(),
                    to: held.before.clone(),
                });
                steps.collect()
            }
        };
        if steps.is_empty() {
            return Err(Refused::new(
                Refusal::Nothing,
                "the task has nothing to take back in this folder",
            ));
        }
        let mixed = self.files.iter().filter(|(_, held)| held.mixed);
        let mut drifted: Vec<String> = match going_on {
            true => Vec::new(),
            false => mixed.map(|(path, _)| path.clone()).collect(),
        };
        let mut lost = Vec::new();
        let mut writes = Vec::new();
        for step in &steps {
            let found = now(root, &step.path);
            let back = matches!(&found, Ok(now) if *now == step.to);
            match &found {
                // Its own work, already done before the stop.
                _ if going_on && back => continue,
                Ok(Some(now)) if *now == step.from => {}
                _ => {
                    if !drifted.contains(&step.path) {
                        drifted.push(step.path.clone());
                    }
                    continue;
                }
            }
            match &step.to {
                None => writes.push((step.path.clone(), None)),
                Some(name) => match blob(name) {
                    Some(bytes) => writes.push((step.path.clone(), Some(bytes))),
                    None => lost.push(step.path.clone()),
                },
            }
        }
        if !drifted.is_empty() {
            return Err(Refused {
                code: Refusal::Drifted,
                reason: "files changed since the task wrote them: nothing was taken back".into(),
                paths: drifted,
            });
        }
        if !lost.is_empty() {
            return Err(Refused {
                code: Refusal::Unreadable,
                reason:
                    "the earlier version of some files can no longer be read: nothing was taken back"
                        .into(),
                paths: lost,
            });
        }
        Ok(Restore {
            steps,
            going_on,
            writes,
        })
    }
}

/// A restore that may be made.
#[derive(Debug)]
pub struct Restore {
    /// Every file of it, those already back included.
    pub steps: Vec<Step>,
    /// Its intent is in the record already.
    pub going_on: bool,
    writes: Vec<(String, Option<Vec<u8>>)>,
}

impl Restore {
    /// Writes what is left of it. Failing, its intent stays open: the same request goes on.
    pub fn write(&self, root: &Path) -> Result<(), String> {
        for (path, bytes) in &self.writes {
            let done = match bytes {
                Some(bytes) => put(root, path, bytes, true),
                None => files::remove(root, path).map_err(|e| e.to_string()),
            };
            done.map_err(|reason| format!("taking back {path}: {reason}; ask again to go on"))?;
        }
        Ok(())
    }

    pub fn paths(&self) -> Vec<String> {
        self.steps.iter().map(|step| step.path.clone()).collect()
    }
}

/// Why nothing was taken back in a folder.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refusal {
    /// The session has no such folder, or it is the project (its turns are taken back).
    UnknownRoot,
    /// The folder is gone.
    Missing,
    /// Another folder has its path.
    Replaced,
    /// Something was written there since the client looked.
    Changed,
    /// Files changed since the task wrote them.
    Drifted,
    /// Nothing of the task is there.
    Nothing,
    /// The version to put back can no longer be read.
    Unreadable,
}

/// The same with a sentence, and the files it is about.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Refused {
    pub code: Refusal,
    pub reason: String,
    pub paths: Vec<String>,
}

impl Refused {
    pub fn new(code: Refusal, reason: impl Into<String>) -> Self {
        Self {
            code,
            reason: reason.into(),
            paths: Vec::new(),
        }
    }
}
