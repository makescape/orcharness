//! Explicit retention of a measured report. The live ledger and the saved
//! copy are mutually exclusive. Only the daemon chooses the two file names.
use super::{Answer, Daemon, Root, Session, UNAVAILABLE, finished, history, observation};
use crate::daemon::{Output, State, Writer, now_millis};
use crate::os::preview::{Dir, RELEASE_SUPPORTED};
use orcharness_rpc::changes::{
    TurnChanges, TurnChangesCall, TurnRetentionCall, TurnRetentionReceipt, TurnRetentionState,
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::io::{self, Write};
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

const DAY: u64 = 24 * 60 * 60 * 1000;
const FILES: [&str; 2] = ["turn-report-0.json", "turn-report-1.json"];
const MAX_BYTES: usize = 16 << 20;
const FULL: &str = "The Bash turn retention limit was reached. Forget a retained turn first.";
const CHANGED: &str = "The Bash turn retention state changed. Reload changes.";
const UNVERIFIED: &str = "The private Bash turn report could not be verified.";

fn private(path: &Path) -> Option<Dir> {
    let dir = Dir::root(path).ok()?;
    (dir.local().ok()? && dir.plain_dir().ok()?.1 == 0o700).then_some(dir)
}

fn storage(runs: &Path) -> Option<Dir> {
    let dir = private(runs)?;
    (dir.plain_file("session.json").ok()?.1 == 0o600).then_some(dir)
}

// A crash or a downgrade may leave a file without a receipt. A recognizable
// name is not proof of ownership. Bind the prefix to this directory, slot and
// physical file before writing a single byte of the comparison. The prefix
// never authorizes reading a report into a conversation or returning it.
fn header(dir: &Dir, slot: usize, file: &str) -> io::Result<String> {
    let binding = serde_json::to_vec(&("bash-turn-owner-1", dir.identity()?, slot, file))?;
    Ok(format!(
        "{{\"owner\":\"{:x}\",\"report\":",
        Sha256::digest(binding)
    ))
}

/// Reopening a transcript must still identify the very same physical turn.
fn start(session: &Session, task: &str, turn: u32) -> Option<u64> {
    let first = session.original_start(turn)?;
    let seq = first["seq"].as_u64()?;
    (first["taskId"] == task && seq > session.created).then_some(seq)
}

#[derive(Clone, PartialEq, Eq)]
pub(super) struct Proof {
    turn: u32,
    start: u64,
    at: u64,
    slot: usize,
    bytes: usize,
    file: String,
    digest: String,
}

impl Proof {
    fn live(&self, now: u64) -> bool {
        now.checked_sub(self.at).is_some_and(|age| age < DAY)
    }

    fn digest(&self, root: &Root, dir: &Dir, data: &[u8]) -> Option<String> {
        let binding = (
            "bash-turn-1",
            dir.identity().ok()?,
            &root.id,
            self.turn,
            self.start,
            self.at,
            self.slot,
            &self.file,
        );
        let mut hash = Sha256::new();
        hash.update(serde_json::to_vec(&binding).ok()?);
        hash.update(data);
        Some(format!("{:x}", hash.finalize()))
    }

    pub(super) fn read(&self, root: &Root, call: &TurnChangesCall) -> Option<TurnChanges> {
        let dir = storage(&root.runs)?;
        let name = FILES[self.slot];
        let expected = (self.file.clone(), 0o600);
        if !self.live(now_millis()) || dir.plain_file(name).ok()? != expected {
            return None;
        }
        let (data, _) = dir.checked_file(name, self.bytes).ok()?;
        if data.len() != self.bytes
            || dir.plain_file(name).ok()? != expected
            || self.digest(root, &dir, &data)? != self.digest
        {
            return None;
        }
        let prefix = header(&dir, self.slot, &self.file).ok()?;
        let payload = data.strip_prefix(prefix.as_bytes())?.strip_suffix(b"}")?;
        let report: TurnChanges = serde_json::from_slice(payload).ok()?;
        (report.task_id == call.task_id
            && report.created == call.created
            && report.created_ms == call.created_ms
            && report.turn == call.turn
            && report.repo == root.folder.to_str()?)
        .then_some(report)
    }

    fn remove(&self, dir: &Dir) -> bool {
        let name = FILES[self.slot];
        dir.absent(name) || dir.remove_known(name, &self.file, false).is_ok()
    }
}

/// Only the receipts go into session.json. A lost acknowledgement can be
/// replayed at the previous revision, never after an intervening decision.
#[derive(Clone, Default)]
pub(in crate::daemon) struct Retention {
    revision: u32,
    last: Option<(u32, bool)>,
    reports: Vec<Proof>,
    // Unknown format: preserve it when saving the rest of the session but
    // never allow this host to expose, rewrite or remove those reports.
    unknown: Option<Value>,
}

impl Retention {
    pub(in crate::daemon) fn record(&self) -> Option<Value> {
        if self.unknown.is_some() {
            return self.unknown.clone();
        }
        if self.revision == 0 {
            return None;
        }
        let reports: Vec<_> = self
            .reports
            .iter()
            .map(|p| {
                json!({"turn":p.turn,"start":p.start,"at":p.at,"slot":p.slot,
                "bytes":p.bytes,"file":p.file,"digest":p.digest})
            })
            .collect();
        Some(json!({"version":1,"revision":self.revision,"last":self.last,"reports":reports}))
    }

    pub(in crate::daemon) fn open(value: &Value) -> Self {
        if value.is_null() {
            return Self::default();
        }
        Self::parse(value).unwrap_or_else(|| Self {
            revision: u32::MAX,
            unknown: Some(value.clone()),
            ..Self::default()
        })
    }

    fn parse(value: &Value) -> Option<Self> {
        let reports = value["reports"].as_array()?;
        let revision = u32::try_from(value["revision"].as_u64()?).ok()?;
        if value["version"] != 1
            || revision == 0
            || reports.len() > FILES.len()
            || reports.len() > revision as usize
        {
            return None;
        }
        let mut saved = Self {
            revision,
            last: serde_json::from_value(value["last"].clone()).ok()?,
            ..Self::default()
        };
        for r in reports {
            let p = Proof {
                turn: u32::try_from(r["turn"].as_u64()?).ok()?,
                start: r["start"].as_u64()?,
                at: r["at"].as_u64()?,
                slot: usize::try_from(r["slot"].as_u64()?).ok()?,
                bytes: usize::try_from(r["bytes"].as_u64()?).ok()?,
                file: r["file"].as_str()?.to_owned(),
                digest: r["digest"].as_str()?.to_owned(),
            };
            if p.slot >= FILES.len()
                || p.turn == 0
                || p.bytes > observation::MAX_RESPONSE
                || p.bytes == 0
                || p.file.is_empty()
                || p.digest.len() != 64
                || saved
                    .reports
                    .iter()
                    .any(|q| q.slot == p.slot || q.turn == p.turn)
            {
                return None;
            }
            saved.reports.push(p);
        }
        if let Some((turn, keep)) = saved.last
            && (turn == 0 || saved.reports.iter().any(|p| p.turn == turn) != keep)
        {
            return None;
        }
        Some(saved)
    }

    pub(super) fn index(
        &self,
        s: &Session,
        task: &str,
        turns: &[u32],
    ) -> Option<TurnRetentionState> {
        let now = now_millis();
        (self.revision != 0).then(|| TurnRetentionState {
            revision: self.revision,
            retained: turns
                .iter()
                .copied()
                .filter(|&t| {
                    self.reports
                        .iter()
                        .any(|p| p.turn == t && p.live(now) && start(s, task, t) == Some(p.start))
                })
                .collect(),
        })
    }

    pub(super) fn proof(&self, s: &Session, call: &TurnChangesCall) -> Option<Proof> {
        let p = self.reports.iter().find(|p| p.turn == call.turn)?;
        (p.live(now_millis()) && start(s, &call.task_id, call.turn)? == p.start).then(|| p.clone())
    }
}

/// At startup, also recover from an interruption between storing a report
/// and publishing its receipt. A different file at that name must survive.
pub(in crate::daemon) fn recover(state: &mut State) {
    if !RELEASE_SUPPORTED {
        return;
    }
    for s in state.sessions.values_mut() {
        if s.retention.unknown.is_some() {
            continue;
        }
        if s.retention.reports.is_empty()
            && FILES
                .iter()
                .all(|name| std::fs::symlink_metadata(s.runs.join(name)).is_err())
        {
            continue;
        }
        let Some(dir) = storage(&s.runs) else {
            continue;
        };
        for (slot, &name) in FILES.iter().enumerate() {
            if let Some(p) = s.retention.reports.iter_mut().find(|p| p.slot == slot) {
                if dir.absent(name)
                    || dir.plain_file(name).is_ok_and(|(file, mode)| {
                        file == p.file
                            && mode == 0o600
                            && dir
                                .read(name, p.bytes)
                                .is_ok_and(|(bytes, _)| bytes.len() < p.bytes)
                    })
                {
                    p.at = 0;
                }
            } else if let Ok((file, 0o600)) = dir.plain_file(name)
                && let Ok(marker) = header(&dir, slot, &file)
                && dir
                    .read(name, marker.len())
                    .is_ok_and(|(head, _)| head == marker.as_bytes())
                && dir.remove_known(name, &file, false).is_err()
            {
                eprintln!("An orphaned Bash turn measurement could not be removed");
            }
        }
    }
    purge_expired(state);
}

/// Never follow or remove a replacement. Expiry is enforced on every read
/// even if cleanup has to wait for the next opening of the private directory.
pub(in crate::daemon) fn purge_expired(state: &mut State) {
    if !RELEASE_SUPPORTED || state.release.busy() {
        return;
    }
    let now = now_millis();
    for (id, s) in &mut state.sessions {
        if s.retention.reports.iter().all(|p| p.live(now)) {
            continue;
        }
        if let Some(dir) = storage(&s.runs) {
            let count = s.retention.reports.len();
            s.retention
                .reports
                .retain(|p| p.live(now) || !p.remove(&dir));
            if count != s.retention.reports.len() {
                s.retention.last = None;
                s.retention.revision = s.retention.revision.saturating_add(1);
                if s.save(id).is_err() {
                    eprintln!("Expired Bash turn receipts could not be updated");
                }
            }
        }
    }
}

impl Daemon {
    /// There is at most one sweeper, only while this host owns saved reports.
    /// An idle client need not make a request for expired data to be unlinked.
    /// Reads independently enforce the deadline, including after sleep.
    pub(in crate::daemon) fn schedule_turn_expiry(self: &Arc<Self>, state: &mut State) {
        let empty = |s: &State| s.sessions.values().all(|s| s.retention.reports.is_empty());
        if !RELEASE_SUPPORTED || state.comparisons.expiry_scheduled || empty(state) {
            return;
        }
        let owner = Arc::downgrade(self);
        let started = std::thread::Builder::new().spawn(move || {
            loop {
                std::thread::sleep(Duration::from_secs(60));
                let Some(daemon) = owner.upgrade() else {
                    return;
                };
                let mut state = daemon.state.lock().unwrap();
                if state.shutdown {
                    return;
                }
                purge_expired(&mut state);
                if empty(&state) {
                    state.comparisons.expiry_scheduled = false;
                    return;
                }
            }
        });
        if started.is_err() {
            eprintln!("Private turn report cleanup deferred until the next refresh");
        }
        state.comparisons.expiry_scheduled = started.is_ok();
    }

    pub(in crate::daemon) fn retention_supported(&self, writer: &Writer) -> bool {
        RELEASE_SUPPORTED
            && matches!(*writer.lock().unwrap(), Output::Stdio(_))
            && private(&self.data).is_some()
    }

    pub(in crate::daemon) fn set_turn_retention(self: &Arc<Self>, params: &Value) -> Answer {
        let call: TurnRetentionCall =
            serde_json::from_value(params.clone()).map_err(|_| CHANGED)?;
        let id = call.task_id.as_str();
        let mut state = self.state.lock().unwrap();
        purge_expired(&mut state);
        let s = state.sessions.get(id).ok_or(UNAVAILABLE)?;
        if state.shutdown
            || !matches!(s.state, "idle" | "closed")
            || call.created != s.created
            || call.created_ms != s.created_ms
            || !finished(s, call.turn)
            || !history::visible_turns(&s.entries).contains(&call.turn)
        {
            return Err(CHANGED.into());
        }
        let root = Root::of(s, &self.data)?;
        if root.scratch || !root.open().is_ok_and(|dir| dir.local().unwrap_or(false)) {
            return Err(UNVERIFIED.into());
        }
        let dir = storage(&s.runs).ok_or(UNVERIFIED)?;
        let issue = start(s, id, call.turn).ok_or(UNVERIFIED)?;
        let saved = &s.retention;
        let revision = call.expected_revision.checked_add(1).ok_or(CHANGED)?;
        let decision = Some((call.turn, call.retain));
        let existing = saved.reports.iter().find(|p| p.turn == call.turn);
        let receipt = json!(TurnRetentionReceipt {
            task_id: id.into(),
            turn: call.turn,
            created: call.created,
            created_ms: call.created_ms,
            revision,
            retained: call.retain,
        });
        if saved.revision == revision && saved.last == decision {
            if call.retain {
                let proof = existing.filter(|p| p.start == issue).ok_or(UNVERIFIED)?;
                proof
                    .read(
                        &root,
                        &TurnChangesCall {
                            task_id: id.into(),
                            turn: call.turn,
                            created: call.created,
                            created_ms: call.created_ms,
                        },
                    )
                    .ok_or(UNVERIFIED)?;
            }
            return Ok(receipt);
        }
        if call.expected_revision != saved.revision || call.retain == existing.is_some() {
            return Err(CHANGED.into());
        }
        let mut next = saved.clone();
        next.last = decision;
        next.revision = revision;
        if let Some(old) = existing {
            if old.start != issue || !old.remove(&dir) {
                return Err(UNVERIFIED.into());
            }
            next.reports.retain(|p| p.turn != call.turn);
        } else {
            let report = state
                .comparisons
                .find(id, s, call.turn)
                .ok_or(UNAVAILABLE)?;
            let data = serde_json::to_vec(report.as_ref()).map_err(|_| UNAVAILABLE)?;
            let slot = (0..FILES.len())
                .find(|&n| !saved.reports.iter().any(|p| p.slot == n))
                .ok_or(FULL)?;
            // The SHA-256 text always occupies exactly 64 bytes.
            let bytes = data.len() + header(&dir, slot, "").map_err(|_| UNVERIFIED)?.len() + 1;
            let total = state
                .sessions
                .values()
                .flat_map(|s| &s.retention.reports)
                .fold(bytes, |sum, p| sum.saturating_add(p.bytes));
            if bytes > observation::MAX_RESPONSE || total > MAX_BYTES {
                return Err(FULL.into());
            }
            let name = FILES[slot];
            let proof = dir
                .private_record(name, |file, out| {
                    let mut payload = header(&dir, slot, file)?.into_bytes();
                    payload.extend_from_slice(&data);
                    payload.push(b'}');
                    let mut proof = Proof {
                        turn: call.turn,
                        start: issue,
                        at: now_millis(),
                        slot,
                        file: file.into(),
                        bytes,
                        digest: String::new(),
                    };
                    proof.digest = proof
                        .digest(&root, &dir, &payload)
                        .ok_or(io::ErrorKind::InvalidData)?;
                    out.write_all(&payload)?;
                    root.open()?;
                    Ok(proof)
                })
                .map_err(|_| UNVERIFIED)?;
            next.reports.push(proof);
        }
        let session = state.sessions.get_mut(id).ok_or(CHANGED)?;
        let previous = std::mem::replace(&mut session.retention, next);
        if session.save(id).is_err() {
            if call.retain
                && let Some(proof) = session.retention.reports.last()
            {
                proof.remove(&dir);
            }
            session.retention = previous;
            return Err(UNVERIFIED.into());
        }
        state
            .comparisons
            .records
            .retain(|(r, _)| r.task_id != id || r.turn != call.turn);
        self.schedule_turn_expiry(&mut state);
        Ok(receipt)
    }
}
