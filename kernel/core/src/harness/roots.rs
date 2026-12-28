//! The folders of a session that works in several, each with rights of its own
//! (`rootAttributionProtocol`). The project is the primary root, written as in any session.
//! An additional folder granted with [`DirectoryGrant::asked`] is read-only to every process
//! of the task: only the host writes there, one file per approved card, and the card names
//! the folder. So everything the task changed in it is known, to the byte, from the journal:
//!
//! - `root.write_intent`, before anything is touched, with the digests of the file as it was
//!   and as it will be; then `root.wrote` or `root.write_failed`;
//! - `root.restore_intent`, then `root.restored` or `root.restore_failed`, when the user
//!   takes back what the task did in one folder. The others are not looked at.
//!
//! The bytes themselves are in `root-blobs/<task>`, private and removed with the task: a
//! folder of the user's never holds anything of the harness.
//!
//! A stop between an intent and its end is settled by looking at the file, never by writing:
//! it holds the bytes after, those before, or something else, which nobody overwrites.

use super::fs::write_attachment_new;
use super::{Harness, HarnessError};
pub use crate::folder_watch::Observed as RootObserved;
use crate::folder_watch::{self, OBSERVED};
pub use crate::root_ledger::Refusal as RootRefusal;
use crate::root_ledger::{
    self as ledger, content, digest, now, Intent, Ledger, Refused, RestoreIntent, FILE_LIMIT,
    INTENT, RESTORED, RESTORE_FAILED, RESTORE_INTENT, WRITE_FAILED, WROTE,
};
use orcharness_kernel_python::DirectoryGrant;
use orcharness_kernel_store::journal::Event;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

/// The id of the project's own folder, in every session.
pub const PRIMARY_ROOT: &str = "primary";
/// Beneath the data directory, one folder per task.
pub(super) const BLOBS: &str = "root-blobs";

/// One host writes in one folder at a time: the state a card showed is read again, then
/// replaced, with no other write of the harness in between.
static WRITES: Mutex<()> = Mutex::new(());

/// What the journal keeps of the additional folders, oldest first.
const KINDS: &[&str] = &[
    "task.created",
    INTENT,
    WROTE,
    WRITE_FAILED,
    RESTORE_INTENT,
    RESTORED,
    RESTORE_FAILED,
    OBSERVED,
];

/// A folder of a session, as a card, a change or a publication names it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RootName {
    /// Stable for the life of the session: [`PRIMARY_ROOT`], or the digest of the path and
    /// of the folder's own identity.
    pub id: String,
    /// Canonical path when the session started.
    pub path: String,
    /// The project of the session.
    pub primary: bool,
}

/// Whether the folder at the path is still the one the user chose.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RootState {
    /// The folder the user chose.
    Present,
    /// Nothing there any more.
    Missing,
    /// Another folder has its path.
    Replaced,
}

/// The id of an additional folder.
pub fn root_id(grant: &DirectoryGrant) -> String {
    let (device, inode) = grant.identity();
    ledger::root_id(grant.path(), device, inode)
}

/// An additional folder as a card names it.
pub fn root_name(grant: &DirectoryGrant) -> RootName {
    RootName {
        id: root_id(grant),
        path: grant.path().display().to_string(),
        primary: false,
    }
}

/// The project of a session, `project`, as a card names it.
pub fn primary_root(project: &str) -> RootName {
    RootName {
        id: PRIMARY_ROOT.into(),
        path: project.into(),
        primary: true,
    }
}

fn state_of(grant: &DirectoryGrant) -> RootState {
    match grant.verify() {
        Ok(()) => RootState::Present,
        Err(_) if grant.path().symlink_metadata().is_err() => RootState::Missing,
        Err(_) => RootState::Replaced,
    }
}

fn gone(grant: &DirectoryGrant) -> String {
    let path = grant.path().display();
    match state_of(grant) {
        RootState::Missing => {
            format!("{path} is gone: nothing can be written there in this session")
        }
        _ => format!(
            "another folder is at {path} since this session started: nothing can be written there"
        ),
    }
}

/// `asked` folders `task.created` names, and the project. `None` for any other session.
fn recorded(created: &Value) -> Option<(String, Vec<DirectoryGrant>)> {
    let grants: Vec<DirectoryGrant> =
        serde_json::from_value(created["extraDirectoryGrants"].clone()).ok()?;
    let asked: Vec<_> = grants
        .into_iter()
        .filter(DirectoryGrant::is_asked)
        .collect();
    let project = created["repo"].as_str()?.to_owned();
    (!asked.is_empty()).then_some((project, asked))
}

/// A write asked for in an additional folder: its place, and the file as the card shows it.
#[derive(Debug, Clone)]
pub(super) struct RootSite {
    pub grant: DirectoryGrant,
    pub name: RootName,
    /// Beneath the folder, with `/`.
    pub path: String,
    before: Option<String>,
}

impl RootSite {
    /// The place of `path` among `grants`, for an absolute path beneath one the user decides
    /// on. `None`: not in one, and refused as any path outside the project.
    pub fn find(grants: &[DirectoryGrant], path: &str) -> Option<Result<Self, String>> {
        let asked = Path::new(path);
        if !asked.is_absolute() {
            return None;
        }
        let (grant, beneath) = grants
            .iter()
            .filter(|grant| grant.is_asked())
            .find_map(|grant| Some((grant, asked.strip_prefix(grant.path()).ok()?)))?;
        Some(Self::at(grant, beneath))
    }

    fn at(grant: &DirectoryGrant, beneath: &Path) -> Result<Self, String> {
        let parts: Option<Vec<&str>> = beneath
            .components()
            .map(|part| match part {
                std::path::Component::Normal(name) => name.to_str(),
                _ => None,
            })
            .collect();
        let path = parts
            .filter(|parts| !parts.is_empty())
            .ok_or("write_file needs the path of a file beneath the folder, without `..`")?
            .join("/");
        crate::permissions::validate_relative_path(&path)?;
        // A repository's own files, whatever its place beneath the folder.
        if path.split('/').any(|part| {
            crate::permissions::starts_with_any(
                part,
                &[orcharness_kernel_sandbox::GIT_ENTRY.into()],
            )
        }) {
            return Err(format!("forbidden path: {path}"));
        }
        // Both versions of a file written there are kept until the session is deleted.
        if crate::taint::secret_location(&path).is_some() {
            return Err(format!("{path} may hold a secret: the user writes it"));
        }
        if state_of(grant) != RootState::Present {
            return Err(gone(grant));
        }
        let before = now(grant.path(), &path)?;
        Ok(Self {
            grant: grant.clone(),
            name: root_name(grant),
            path,
            before,
        })
    }

    pub fn present(&self) -> bool {
        self.grant.verify().is_ok()
    }

    /// What a grant of the turn or the task covers: this folder, never another.
    pub fn grouping(&self, key: &str) -> String {
        format!("{key}@{}", self.name.id)
    }
}

/// What the task changed in one file of an additional folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RootFile {
    /// Beneath the folder, with `/`.
    pub path: String,
    /// The task made it: there was nothing before.
    pub created: bool,
    /// A private copy of it before the task's first write; `None` for a new file, or when it
    /// can no longer be read.
    pub before: Option<PathBuf>,
    /// A private copy of it as the task last wrote it.
    pub after: Option<PathBuf>,
    /// The file is no longer what the task wrote: the user's, or another program's.
    pub drifted: bool,
}

/// One folder of a session and what the task did there.
#[derive(Debug, Clone)]
pub struct RootView {
    /// Its id and its path.
    pub name: RootName,
    /// Whether it is still there.
    pub state: RootState,
    /// What the task changed there; empty for the project, whose changes are the session's.
    pub files: Vec<RootFile>,
    /// The last thing the journal says of it: what a restore must name.
    pub seq: i64,
    /// A restore a stop cut short: asked again with this key, it ends.
    pub restoring: Option<String>,
    /// What moved there while an MCP server ran a call, oldest first.
    pub observed: Vec<RootObserved>,
}

/// The additional folders as an MCP call finds them.
pub(super) struct Watch(Vec<(DirectoryGrant, folder_watch::Look)>);

impl Watch {
    /// Those with rights of their own: for the others, nothing is promised of what is written.
    pub fn open(grants: &[DirectoryGrant]) -> Self {
        let asked = grants.iter().filter(|grant| grant.is_asked());
        let present = asked.filter(|grant| grant.verify().is_ok());
        Self(
            present
                .map(|grant| (grant.clone(), folder_watch::look(grant.path())))
                .collect(),
        )
    }

    /// The events of what moved since.
    pub fn close(self, server: &str, tool: &str) -> impl Iterator<Item = (&'static str, Value)> {
        let (server, tool) = (server.to_owned(), tool.to_owned());
        self.0.into_iter().filter_map(move |(grant, before)| {
            let id = root_id(&grant);
            let said = folder_watch::observed(&id, grant.path(), &before, &server, &tool)?;
            Some((OBSERVED, said))
        })
    }
}

/// What the task did in one folder, taken back.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RootRestored {
    /// The folder.
    pub root_id: String,
    /// The files taken back.
    pub files: Vec<String>,
    /// The event of the journal that says so.
    pub seq: i64,
}

/// The answer to a restore of one folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RootOutcome {
    /// Done now, or before under the same key.
    Restored(RootRestored),
    /// Nothing was written.
    Refused {
        /// What refused.
        code: RootRefusal,
        /// In a sentence.
        reason: String,
        /// The files it is about, if any.
        paths: Vec<String>,
    },
}

fn refuse(code: RootRefusal, reason: String) -> RootOutcome {
    refused(Refused::new(code, reason))
}

fn refused(said: Refused) -> RootOutcome {
    RootOutcome::Refused {
        code: said.code,
        reason: said.reason,
        paths: said.paths,
    }
}

/// The journal's events as the ledger reads them.
fn ledger_of(events: &[Event], id: &str) -> Ledger {
    let told = events
        .iter()
        .map(|event| (event.seq, event.kind.as_str(), &event.payload));
    Ledger::read(told, id)
}

impl Harness {
    fn blobs(&self, task_id: &str) -> PathBuf {
        self.config.data_dir.join(BLOBS).join(task_id)
    }

    fn keep_blob(&self, task_id: &str, bytes: &[u8]) -> Result<String, HarnessError> {
        let folder = self.blobs(task_id);
        std::fs::create_dir_all(&folder)?;
        orcharness_kernel_platform::restrict_dir(&folder)?;
        let name = digest(bytes);
        match write_attachment_new(&folder, &name, bytes) {
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                // One cut short by a stop holds fewer bytes than its name says.
                if std::fs::read(folder.join(&name)).is_ok_and(|kept| digest(&kept) == name) {
                    return Ok(name);
                }
                std::fs::remove_file(folder.join(&name))?;
                write_attachment_new(&folder, &name, bytes)?;
            }
            written => written?,
        }
        Ok(name)
    }

    fn kept(&self, task_id: &str, name: &str) -> Option<PathBuf> {
        let hex = name.len() == 64 && name.bytes().all(|b| b.is_ascii_hexdigit());
        let path = hex.then(|| self.blobs(task_id).join(name))?;
        path.is_file().then_some(path)
    }

    fn blob(&self, task_id: &str, name: &str) -> Option<Vec<u8>> {
        let bytes = std::fs::read(self.kept(task_id, name)?).ok()?;
        (digest(&bytes) == name).then_some(bytes)
    }

    /// Writes one file the user approved. `Err` inside: refused, or failed, the file as it
    /// was. The journal has the intent before the file changes.
    pub(super) fn write_in_root(
        &self,
        task_id: &str,
        turn: u32,
        tool_id: &str,
        site: &RootSite,
        text: &str,
    ) -> Result<Result<Value, String>, HarnessError> {
        let RootSite {
            grant, name, path, ..
        } = site;
        if text.len() > FILE_LIMIT {
            return Ok(Err(format!("{path}: too large to be written there")));
        }
        let _writing = WRITES.lock().unwrap_or_else(|p| p.into_inner());
        if !site.present() {
            return Ok(Err(gone(grant)));
        }
        let before = match content(grant.path(), path) {
            Ok(before) => before,
            Err(reason) => return Ok(Err(reason)),
        };
        if before.as_deref().map(digest) != site.before {
            return Ok(Err(format!(
                "{path} changed in {} while the approval was open: nothing was written. Read it again",
                name.path
            )));
        }
        if let Some(before) = &before {
            self.keep_blob(task_id, before)?;
        }
        let after = self.keep_blob(task_id, text.as_bytes())?;
        let intent = Intent {
            root_id: name.id.clone(),
            path: path.clone(),
            before: site.before.clone(),
            after: after.clone(),
            tool_id: tool_id.into(),
        };
        let intent = self.record(task_id, Some(turn), INTENT, intent.record())?;
        let done = ledger::put(grant.path(), path, text.as_bytes(), before.is_some());
        let mut payload = json!({
            "rootId": name.id, "path": path, "intentSeq": intent.seq, "toolId": tool_id,
        });
        if let Err(reason) = done {
            payload["error"] = json!(reason);
            self.record(task_id, Some(turn), WRITE_FAILED, payload)?;
            return Ok(Err(format!("writing {path}: {reason}")));
        }
        payload["after"] = json!(after);
        self.record(task_id, Some(turn), WROTE, payload)?;
        Ok(Ok(json!({
            "path": path, "bytes": text.len(), "rootId": name.id, "root": name.path,
        })))
    }

    fn root_events(&self, task_id: &str) -> Result<Vec<Event>, HarnessError> {
        Ok(self.journal.task_kinds(&[task_id], KINDS)?)
    }

    /// The folders of a session with rights by folder, the project first. `None` for any
    /// other session, additional folders written directly included: nothing is known of what
    /// they hold of the task.
    pub fn session_roots(&self, task_id: &str) -> Result<Option<Vec<RootView>>, HarnessError> {
        let events = self.root_events(task_id)?;
        let Some((project, grants)) = events
            .iter()
            .find(|e| e.kind == "task.created")
            .and_then(|e| recorded(&e.payload))
        else {
            return Ok(None);
        };
        let primary = RootView {
            name: primary_root(&project),
            state: match Path::new(&project).symlink_metadata() {
                Ok(_) => RootState::Present,
                Err(_) => RootState::Missing,
            },
            files: Vec::new(),
            seq: 0,
            restoring: None,
            observed: Vec::new(),
        };
        let mut views = vec![primary];
        for grant in &grants {
            let name = root_name(grant);
            let state = state_of(grant);
            let mut ledger = ledger_of(&events, &name.id);
            if state == RootState::Present {
                ledger.settle(grant.path());
            }
            let files = ledger
                .changed()
                .map(|(path, held)| RootFile {
                    path: path.clone(),
                    created: held.before.is_none(),
                    before: held.before.as_deref().and_then(|b| self.kept(task_id, b)),
                    after: self.kept(task_id, &held.after),
                    drifted: state != RootState::Present
                        || held.mixed
                        || !matches!(now(grant.path(), path), Ok(Some(now)) if now == held.after),
                })
                .collect();
            views.push(RootView {
                name,
                state,
                files,
                seq: ledger.seq,
                restoring: ledger.restoring.map(|intent| intent.key),
                observed: ledger.observed,
            });
        }
        Ok(Some(views))
    }

    /// Takes back everything the task did in one additional folder, `key` once: every file
    /// is what the task last wrote, or nothing is touched. The caller holds the session, no
    /// turn running. `expected`: the last event the client saw of that folder.
    pub fn restore_root(
        &self,
        task_id: &str,
        id: &str,
        expected: i64,
        key: &str,
    ) -> Result<RootOutcome, HarnessError> {
        let _writing = WRITES.lock().unwrap_or_else(|p| p.into_inner());
        let events = self.root_events(task_id)?;
        let grants = events
            .iter()
            .find(|e| e.kind == "task.created")
            .and_then(|e| recorded(&e.payload))
            .map(|(_, grants)| grants)
            .unwrap_or_default();
        let Some(grant) = grants.iter().find(|grant| root_id(grant) == id) else {
            return Ok(refuse(
                RootRefusal::UnknownRoot,
                "this session has no additional folder of that id".into(),
            ));
        };
        let ledger = ledger_of(&events, id);
        if let Some((seq, files)) = ledger.restored(key) {
            return Ok(RootOutcome::Restored(RootRestored {
                root_id: id.into(),
                files: files.to_vec(),
                seq,
            }));
        }
        match state_of(grant) {
            RootState::Present => {}
            RootState::Missing => return Ok(refuse(RootRefusal::Missing, gone(grant))),
            RootState::Replaced => return Ok(refuse(RootRefusal::Replaced, gone(grant))),
        }
        let root = grant.path();
        let restore = match ledger.restore(root, expected, key, |name| self.blob(task_id, name)) {
            Ok(restore) => restore,
            Err(said) => return Ok(refused(said)),
        };
        if !restore.going_on {
            let intent = RestoreIntent {
                root_id: id.into(),
                key: key.into(),
                files: restore.steps.clone(),
            };
            self.record(task_id, None, RESTORE_INTENT, intent.record())?;
        }
        restore
            .write(root)
            .map_err(|reason| HarnessError::Io(std::io::Error::other(reason)))?;
        let paths = restore.paths();
        let event = self.record(
            task_id,
            None,
            RESTORED,
            json!({ "rootId": id, "key": key, "files": paths }),
        )?;
        Ok(RootOutcome::Restored(RootRestored {
            root_id: id.into(),
            files: paths,
            seq: event.seq,
        }))
    }

    /// What the model must know of a folder taken back since its last turn: its memory of
    /// those files is wrong.
    pub(super) fn restored_roots_note(
        &self,
        task_id: &str,
    ) -> Result<Option<String>, HarnessError> {
        let mut kinds = KINDS.to_vec();
        kinds.push("turn.started");
        let events = self.journal.task_kinds(&[task_id], &kinds)?;
        let Some((_, grants)) = events
            .iter()
            .find(|e| e.kind == "task.created")
            .and_then(|e| recorded(&e.payload))
        else {
            return Ok(None);
        };
        // The turn about to run has its `turn.started`: those since the one before.
        let started: Vec<_> = events
            .iter()
            .enumerate()
            .filter(|(_, e)| e.kind == "turn.started")
            .map(|(index, _)| index)
            .collect();
        let since = started.len().checked_sub(2).map_or(0, |at| started[at]);
        let folders: Vec<&Path> = events[since..]
            .iter()
            .filter(|e| e.kind == RESTORED)
            .filter_map(|e| grants.iter().find(|g| e.payload["rootId"] == root_id(g)))
            .map(DirectoryGrant::path)
            .collect();
        Ok((!folders.is_empty()).then(|| {
            format!(
                "Since your last turn the user took back every change you made in these \
                 folders: {}. Read their files again before you rely on them.",
                json!(folders)
            )
        }))
    }
}

#[cfg(all(test, unix))]
mod tests;
