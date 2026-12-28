//! Attested release of clean detached Bash worktrees only. The session
//! journal stays at home. No unchecked checkout, project substitution,
//! forced removal or automatic admission is part of this protocol.
use super::*;
use access::idle;
use disk::Lease;
use inventory::Problem;
use orcharness_rpc::session::ManagedResumeGuard;
use orcharness_rpc::worktree_release::{
    WorktreeCopyView, WorktreeKeptReason as Kept, WorktreeRecoveryPoint, WorktreeReleaseCall,
    WorktreeReleaseGuarantees, WorktreeReleaseReceipt, WorktreeReleaseReply as Reply,
};
use receipt::{ACTIVE, CANCEL, DONE, STAGED, START, current, field, publish, receipt};

mod access;
mod disk;
mod inventory;
mod receipt;
mod restore;

pub(in crate::daemon) use access::Registry;
pub(in crate::daemon) use receipt::available;
pub(in crate::daemon) use receipt::{read_folder, suspended};
pub(in crate::daemon) use restore::recover;

const LIFE: Duration = Duration::from_secs(300);
const MAX_PERMITS: usize = 16;

#[derive(Clone)]
struct Permit {
    snapshot: Snapshot,
    token: String,
    stamp: String,
    issued: Instant,
    expiry: u64,
}

impl Permit {
    fn valid(&self) -> bool {
        now_millis() < self.expiry && self.issued.elapsed() < LIFE
    }
}

fn stamp(evidence: &Value) -> String {
    digest(evidence.to_string().as_bytes())
}

fn view(id: &str, task: &Session) -> WorktreeCopyView {
    WorktreeCopyView {
        task_id: id.to_owned(),
        path: task.folder.to_string_lossy().to_string(),
        managed: marked(task),
        task_closed: task.state == "closed",
        branch: None,
        head: None,
        tracked: vec![],
        untracked: vec![],
        ignored: vec![],
        ignored_groups: vec![],
        ignored_files: 0,
        ignored_bytes: 0,
        ignored_private: vec![],
        submodules: vec![],
        links: vec![],
        unrecoverable: vec![],
        recovery: vec![],
        published: None,
        activities: vec![],
        shared_with: vec![],
        kept: vec![],
        released: None,
        preview_token: None,
        expires_at_ms: None,
        guarantees: None,
    }
}

fn blocked(mut view: WorktreeCopyView, error: Problem) -> Value {
    match (error.reason, error.path) {
        (UNTRACKED, Some(path)) => view.untracked.push(path),
        (MODIFIED, Some(path)) => view.tracked.push(path),
        (code, _) => view.unrecoverable.push(code.to_owned()),
    }
    json!(view)
}

fn kept(error: Problem) -> Value {
    let reason = match error.reason {
        BUSY => Kept::Busy,
        "notClosed" => Kept::NotClosed,
        "shared" => Kept::Shared,
        "notManaged" => Kept::NotManaged,
        "expired" => Kept::Expired,
        CHANGED | INDEX | MODIFIED | UNTRACKED => Kept::Changed,
        _ => Kept::Unrecoverable,
    };
    json!(Reply::Kept {
        reason,
        detail: error.path.unwrap_or_else(|| error.reason.to_owned())
    })
}

fn tangible(state: &State, id: &str, data: &Path) -> Checked<(Snapshot, Option<Value>)> {
    let task = state.sessions.get(id).ok_or(CHANGED)?;
    let record = task.managed.as_ref().ok_or("notManaged")?;
    let snapshot = Snapshot::read(id, task, data, record)?;
    let cycle = current(task, &snapshot)?.cloned();
    Ok((snapshot, cycle))
}

impl Daemon {
    pub(in crate::daemon) fn release_preview(&self, params: &Value) -> Answer {
        let request: ManagedWorktreeCheck =
            serde_json::from_value(params.clone()).map_err(|_| refusal(UNVERIFIED))?;
        let id = task_id(params)?;
        let _access = self.exclusive(id)?;
        let (mut preview, snapshot) = {
            let state = self.state.lock().unwrap();
            let task = session(&state, params)?;
            if (task.created, task.created_ms)
                != (request.expected_created, request.expected_created_ms)
                || request.task_id != id
                || task.created == 0
                || task.created_ms == 0
            {
                return Err(refusal(CHANGED));
            }
            let mut view = view(id, task);
            if !view.managed {
                if suspended(task) {
                    return Err(refusal(UNVERIFIED));
                }
                return Ok(json!(view));
            }
            let (snapshot, cycle) = tangible(&state, id, &self.data).map_err(refusal)?;
            if let Some(cycle) = cycle {
                if cycle["phase"] == START {
                    return Err(refusal("transition"));
                }
                view.released = Some(receipt(&snapshot, &cycle).map_err(refusal)?);
                return Ok(json!(view));
            }
            if let Err(why) = idle(&state, id, task) {
                return Ok(blocked(view, why.into()));
            }
            (view, snapshot)
        };
        let inspect = || -> Result<Value, Problem> {
            let lease = Lease::open(&snapshot, &self.data)?;
            lease.checks()?.original(None)
        };
        let evidence = match inspect() {
            Ok(view) => view,
            Err(error) => return Ok(blocked(preview, error)),
        };
        let mut state = self.state.lock().unwrap();
        let task = session(&state, params)?;
        idle(&state, id, task).map_err(refusal)?;
        if Snapshot::of(&state, id, task, &self.data).map_err(refusal)? != snapshot {
            return Err(refusal(CHANGED));
        }
        let token = os::random_hex(16).map_err(|_| refusal(UNAVAILABLE))?;
        let expiry = now_millis() + LIFE.as_millis() as u64;
        preview.head = Some(snapshot.base.clone());
        preview.recovery.push(WorktreeRecoveryPoint {
            name: snapshot.base.clone(),
            saved: true,
        });
        preview.guarantees = Some(WorktreeReleaseGuarantees {
            exclusive: true,
            revalidated: true,
            keeps_on_drift: true,
        });
        preview.preview_token = Some(token.clone());
        preview.expires_at_ms = Some(expiry as i64);
        let permits = &mut state.release.permits;
        permits.retain(Permit::valid);
        if permits.len() >= MAX_PERMITS {
            permits.remove(0);
        }
        permits.push(Permit {
            snapshot,
            token: digest(token.as_bytes()),
            stamp: stamp(&evidence),
            issued: Instant::now(),
            expiry,
        });
        Ok(json!(preview))
    }

    pub(in crate::daemon) fn release_copy(&self, params: &Value) -> Answer {
        if params.as_object().is_none_or(|fields| {
            fields
                .keys()
                .any(|key| !matches!(key.as_str(), "taskId" | "previewToken" | "discardIgnored"))
        }) || params
            .get("discardIgnored")
            .is_some_and(|value| value != false)
        {
            return Err(refusal(UNVERIFIED));
        }
        let call: WorktreeReleaseCall =
            serde_json::from_value(params.clone()).map_err(|_| refusal(UNVERIFIED))?;
        let token = call
            .preview_token
            .as_deref()
            .filter(|s| s.len() == 32 && s.bytes().all(|b| b.is_ascii_hexdigit()))
            .ok_or_else(|| refusal(UNVERIFIED))?;
        let token = digest(token.as_bytes());
        let id = task_id(params)?;
        let _access = self.exclusive(id)?;
        let permit = {
            let state = self.state.lock().unwrap();
            let task = session(&state, params)?;
            if !marked(task) {
                return Ok(kept("notManaged".into()));
            }
            let (snapshot, cycle) = tangible(&state, id, &self.data).map_err(refusal)?;
            if let Some(cycle) = cycle {
                return if cycle["phase"] != START && cycle["token"] == token {
                    Ok(json!(Reply::Released(
                        receipt(&snapshot, &cycle).map_err(refusal)?
                    )))
                } else {
                    Err(refusal("transition"))
                };
            }
            if task.state != "closed" {
                return Ok(kept("notClosed".into()));
            }
            if let Err(why) = idle(&state, id, task) {
                return Ok(kept(why.into()));
            }
            let Some(permit) = state
                .release
                .permits
                .iter()
                .find(|p| p.token == token && p.valid())
            else {
                return Ok(kept("expired".into()));
            };
            if snapshot != permit.snapshot {
                return Ok(kept(CHANGED.into()));
            }
            permit.clone()
        };
        let lease = match Lease::open(&permit.snapshot, &self.data) {
            Ok(lease) => lease,
            Err(why) => return Ok(kept(why.into())),
        };
        let evidence = match lease
            .checks()
            .map_err(Problem::from)
            .and_then(|checks| checks.original(None))
        {
            Ok(evidence) if stamp(&evidence) == permit.stamp => evidence,
            Ok(_) => return Ok(kept(CHANGED.into())),
            Err(error) => return Ok(kept(error)),
        };
        let cycle = {
            let mut state = self.state.lock().unwrap();
            let task = session(&state, params)?;
            if !permit.valid() {
                return Ok(kept("expired".into()));
            }
            if let Err(why) = idle(&state, id, task) {
                return Ok(kept(why.into()));
            }
            let nonce = os::random_hex(16).map_err(|_| refusal(UNAVAILABLE))?;
            let cycle = json!({"path":permit.snapshot.folder,"evidence":evidence,"nonce":nonce,"token":token});
            state.release.permits.retain(|p| p.snapshot.id != id);
            publish(&mut state, &permit.snapshot, START, cycle).map_err(refusal)?
        };
        interruption("start")?;
        let hold = || -> Result<(), Problem> {
            lease.protect(&cycle)?;
            let checks = lease.checks()?;
            if checks.original(Some(&cycle))? != cycle["evidence"] {
                return Err(CHANGED.into());
            }
            if !permit.valid() {
                return Err("expired".into());
            }
            lease.hold(&cycle)?;
            Ok(())
        };
        let outcome = match hold() {
            Ok(()) => {
                interruption("move")?;
                lease.checks().map_err(Problem::from).and_then(|checks| {
                    if checks.held(&cycle)? != cycle["evidence"] {
                        return Err(CHANGED.into());
                    }
                    Ok(())
                })
            }
            Err(error) => Err(error),
        };
        if let Err(problem) = outcome {
            lease.cancel(&cycle).map_err(refusal)?;
            publish(
                &mut self.state.lock().unwrap(),
                &permit.snapshot,
                CANCEL,
                cycle,
            )
            .map_err(refusal)?;
            return Ok(kept(problem));
        }
        let released = publish(
            &mut self.state.lock().unwrap(),
            &permit.snapshot,
            DONE,
            cycle,
        )
        .map_err(refusal)?;
        interruption("released")?;
        lease
            .checks()
            .and_then(|checks| checks.clear(&released))
            .map_err(refusal)?;
        Ok(json!(Reply::Released(
            receipt(&permit.snapshot, &released).map_err(refusal)?
        )))
    }
}

#[inline]
fn interruption(_point: &str) -> Result<(), String> {
    #[cfg(test)]
    if CUT.get() == Some(_point) {
        CUT.set(None);
        return Err("Stopped after a durable step".into());
    }
    Ok(())
}

#[cfg(test)]
thread_local! {
    pub(in crate::daemon) static CUT: std::cell::Cell<Option<&'static str>> = const { std::cell::Cell::new(None) };
}
