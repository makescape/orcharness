//! A Bash turn has no Git checkpoint. An opted-in local client can compare
//! two bounded observations. They are volatile unless the user explicitly
//! keeps one report. A missing measurement is never the diff against HEAD.
use super::{Answer, Daemon, Root, Session, session};
use crate::changes::observation::Observation;
use crate::daemon::history;
use orcharness_rpc::changes::{TurnChanges, TurnChangesCall, TurnChangesIndex};
use serde_json::{Value, json};
use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

mod observation;
mod retention;
use observation::Snapshot;
pub(in crate::daemon) use retention::{Retention, purge_expired, recover};

const UNAVAILABLE: &str = "The Bash turn comparison is not available.";
const RECENT: usize = 20;
const MAX_RECORDS: usize = 96;
const CACHE_BYTES: usize = 16 << 20;
const MAX_ACTIVE: usize = 4;

/// The owner is the daemon. A turn is immutable even if it is hidden for
/// a while by undo. Only the visible entries can authorize a read.
#[derive(Default)]
pub(in crate::daemon) struct Ledger {
    records: VecDeque<(Arc<TurnChanges>, usize)>,
    expiry_scheduled: bool,
    // One permanent owner and one reservation per active measurement.
    active: Arc<()>,
}

impl Ledger {
    pub(in crate::daemon) fn forget(&mut self, task: &str) {
        self.records.retain(|(report, _)| report.task_id != task);
    }

    fn keep(&mut self, report: TurnChanges, cost: usize) {
        let mut count = 0;
        let mut bytes = cost;
        self.records.retain(|(old, size)| {
            if old.task_id == report.task_id {
                count += 1;
                if count >= RECENT || old.turn == report.turn {
                    return false;
                }
            }
            bytes = bytes.saturating_add(*size);
            bytes <= CACHE_BYTES
        });
        self.records.push_front((Arc::new(report), cost));
        self.records.truncate(MAX_RECORDS);
    }

    fn find(&self, task: &str, s: &Session, turn: u32) -> Option<&Arc<TurnChanges>> {
        self.records.iter().map(|(r, _)| r).find(|r| {
            r.task_id == task
                && r.created == s.created
                && r.created_ms == s.created_ms
                && r.turn == turn
                && Some(r.repo.as_str()) == s.folder.to_str()
        })
    }

    pub(in crate::daemon) fn index(
        &self,
        task: &str,
        s: &Session,
        local: bool,
    ) -> Option<TurnChangesIndex> {
        if !crate::os::preview::SUPPORTED
            || s.folder_identity.is_none()
            || s.origin.as_os_str().is_empty()
            || s.created == 0
            || s.created_ms == 0
        {
            return None;
        }
        let mut available = history::visible_turns(&s.entries);
        available.retain(|&t| finished(s, t));
        let latest = available.last().copied();
        let retention = local
            .then(|| s.retention.index(s, task, &available))
            .flatten();
        let kept = |t| retention.as_ref().is_some_and(|r| r.retained.contains(&t));
        available.retain(|&t| kept(t) || self.find(task, s, t).is_some());
        // The wire limit includes retained measurements. Give them priority
        // over the oldest volatile ones without losing the physical turn order.
        let mut excess = available.len().saturating_sub(RECENT);
        available.retain(|&t| {
            if excess > 0 && !kept(t) {
                excess -= 1;
                return false;
            }
            true
        });
        Some(TurnChangesIndex {
            created: s.created,
            created_ms: s.created_ms,
            available,
            latest,
            retention,
        })
    }
}

fn finished(s: &Session, turn: u32) -> bool {
    turn > 0 && (turn as usize <= s.turns) && (s.state != "running" || (turn as usize) < s.turns)
}

pub(in crate::daemon) struct Before {
    _reservation: Arc<()>,
    root: Root,
    snapshot: Snapshot,
    created_ms: u64,
    turn: u32,
}

impl Daemon {
    /// Neither the admission lock nor engine startup holds up another
    /// session's reads. A missed measurement has no effect on a turn.
    pub(in crate::daemon) fn before_turn(
        &self,
        id: &str,
        turn: usize,
        stop: &AtomicBool,
    ) -> Option<Before> {
        if !crate::os::preview::SUPPORTED || stop.load(Ordering::Acquire) {
            return None;
        }
        let (root, created_ms, reservation) = {
            let state = self.state.lock().unwrap();
            if Arc::strong_count(&state.comparisons.active) > MAX_ACTIVE {
                return None;
            }
            let s = state.sessions.get(id)?;
            if s.turns != turn || s.created == 0 || s.created_ms == 0 {
                return None;
            }
            (
                Root::of(s, &self.data).ok()?,
                s.created_ms,
                state.comparisons.active.clone(),
            )
        };
        if root.scratch {
            return None;
        }
        Observation::read(stop, move |reading| {
            let snapshot = Snapshot::read(&root, reading, None)?;
            Some(Before {
                _reservation: reservation,
                root,
                snapshot,
                created_ms,
                turn: u32::try_from(turn).ok()?,
            })
        })
    }

    pub(in crate::daemon) fn after_turn(&self, id: &str, before: Before, stop: &AtomicBool) {
        let task = id.to_owned();
        let Some((root, report, cost)) = Observation::read(stop, move |reading| {
            let Before {
                _reservation,
                root,
                snapshot,
                created_ms,
                turn,
            } = before;
            let after = Snapshot::read(&root, reading, Some(&snapshot))?;
            let dir = root.open().ok()?;
            let (files, omitted) = snapshot.compare(after, &dir, &reading.stopped)?;
            let report = TurnChanges {
                task_id: task,
                turn,
                created: root.created,
                created_ms,
                repo: root.folder.to_str()?.into(),
                files,
                omitted,
            };
            let encoded = serde_json::to_vec(&report).ok()?.len();
            if encoded > observation::MAX_RESPONSE || root.open().is_err() {
                return None;
            }
            let cost = encoded.max(allocated(&report));
            Some((root, report, cost))
        }) else {
            return;
        };
        // A late worker never sees the ledger. Only the original turn may
        // install a ready comparison, under the same session and folder.
        let mut state = self.state.lock().unwrap();
        let Some(s) = state.sessions.get(id) else {
            return;
        };
        if s.created_ms == report.created_ms
            && s.turns == report.turn as usize
            && Root::of(s, &self.data).as_ref() == Ok(&root)
            && !stop.load(Ordering::Acquire)
            && !s.stopping.load(Ordering::Acquire)
        {
            state.comparisons.keep(report, cost);
        }
    }

    pub(in crate::daemon) fn turn_changes(&self, params: &Value, local: bool) -> Answer {
        let call: TurnChangesCall =
            serde_json::from_value(params.clone()).map_err(|_| UNAVAILABLE)?;
        let read = |s: &Session, records: &Ledger| -> Result<_, String> {
            if call.created != s.created
                || call.created_ms != s.created_ms
                || !finished(s, call.turn)
                || !history::visible_turns(&s.entries).contains(&call.turn)
            {
                return Err(UNAVAILABLE.into());
            }
            let root = Root::of(s, &self.data)?;
            if root.scratch {
                return Err(UNAVAILABLE.into());
            }
            let source = if local && let Some(proof) = s.retention.proof(s, &call) {
                Source::Saved(proof)
            } else {
                let report = records
                    .find(&call.task_id, s, call.turn)
                    .ok_or(UNAVAILABLE)?;
                Source::Live(Arc::clone(report))
            };
            Ok((root, source))
        };
        let current = || {
            let state = self.state.lock().unwrap();
            read(session(&state, params)?, &state.comparisons)
        };
        let (root, report) = current()?;
        root.open().map_err(|_| UNAVAILABLE)?;
        let value = match &report {
            Source::Live(live) => json!(live.as_ref()),
            Source::Saved(saved) => json!(saved.read(&root, &call).ok_or(UNAVAILABLE)?),
        };
        let (now, latest) = current()?;
        let same = match (&report, latest) {
            (Source::Live(a), Source::Live(b)) => Arc::ptr_eq(a, &b),
            (Source::Saved(a), Source::Saved(b)) => a == &b,
            _ => false,
        };
        if root != now || !same || now.open().is_err() {
            return Err(UNAVAILABLE.into());
        }
        Ok(value)
    }
}

enum Source {
    Live(Arc<TurnChanges>),
    Saved(retention::Proof),
}

fn allocated(report: &TurnChanges) -> usize {
    use orcharness_rpc::changes::{DiffLine, FileChange};
    std::mem::size_of::<TurnChanges>()
        + report.task_id.capacity()
        + report.repo.capacity()
        + report.files.capacity() * std::mem::size_of::<FileChange>()
        + report
            .files
            .iter()
            .map(|file| {
                file.path.capacity()
                    + file.status.capacity()
                    + file.lines.capacity() * std::mem::size_of::<DiffLine>()
                    + file
                        .lines
                        .iter()
                        .map(|line| line.text.capacity() + line.kind.capacity())
                        .sum::<usize>()
            })
            .sum::<usize>()
}

#[cfg(all(test, any(target_os = "macos", target_os = "linux")))]
mod tests;
