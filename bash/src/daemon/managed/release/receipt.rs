//! Public journal transitions and their private evidence are one atomic
//! session record. Only a start sequence number goes into a public receipt.
use super::*;

pub(super) const START: &str = "task.worktree_release_started";
pub(super) const DONE: &str = "task.worktree_released";
pub(super) const CANCEL: &str = "task.worktree_release_cancelled";
pub(super) const ACTIVE: &str = "task.worktree_recreated";
pub(super) const STAGED: &str = "staged";

pub(in crate::daemon) fn suspended(task: &Session) -> bool {
    task.managed
        .as_ref()
        .is_some_and(|m| m.get("release").is_some())
}

pub(in crate::daemon) fn read_folder<'a>(
    record: &'a Value,
    runs: &Path,
) -> Result<(&'a str, Option<Value>), String> {
    let path = record["folder"]
        .as_str()
        .ok_or("Missing Bash session folder")?;
    let managed = record.get("managedWorktree").cloned();
    if Path::new(path) == runs.join("session.json") {
        if let Some(real) = record["managedWorktree"]["release"]["path"]
            .as_str()
            .filter(|p| Path::new(p).is_absolute())
        {
            return Ok((real, managed));
        }
        // Even a downgraded record missing its private evidence stays
        // isolated. The sentinel itself is never an address to operate on.
        return Ok((path, Some(json!({"release":null}))));
    }
    Ok((path, managed))
}

pub(in crate::daemon) fn available(task: &Session) -> Checked<()> {
    if !suspended(task) {
        return Ok(());
    }
    if task
        .managed
        .as_ref()
        .is_some_and(|m| m["release"]["phase"] == DONE)
    {
        return Err("released");
    }
    Err("transition")
}

pub(super) fn field<'a>(value: &'a Value, key: &str) -> Checked<&'a str> {
    value[key]
        .as_str()
        .filter(|x| !x.is_empty())
        .ok_or(UNVERIFIED)
}

fn signature(snapshot: &Snapshot, release: &Value) -> String {
    digest(
        json!([
            "bash-release-v1",
            snapshot.proof,
            snapshot.identity,
            snapshot.created_ms,
            snapshot.turns,
            release
        ])
        .to_string()
        .as_bytes(),
    )
}

fn payload(snapshot: &Snapshot) -> Value {
    json!({"path":snapshot.folder,"checkpoint":snapshot.base})
}

pub(super) fn current<'a>(task: &'a Session, snapshot: &Snapshot) -> Checked<Option<&'a Value>> {
    let managed = task.managed.as_ref().ok_or("notManaged")?;
    let Some(cycle) = managed.get("release") else {
        return Ok(None);
    };
    let phase = field(cycle, "phase")?;
    let nonce = field(cycle, "nonce")?;
    let started = cycle["started"].as_u64().ok_or(UNVERIFIED)?;
    if nonce.len() != 32
        || !nonce.bytes().all(|b| b.is_ascii_hexdigit())
        || !matches!(phase, START | DONE | STAGED)
        || task.state != "closed"
        || started <= snapshot.created
        || cycle["path"] != json!(snapshot.folder)
        || managed["releaseProof"] != signature(snapshot, cycle)
    {
        return Err(UNVERIFIED);
    }
    let mut steps = task
        .turn_events
        .iter()
        .rev()
        .filter(|event| matches!(event["kind"].as_str(), Some(START | DONE | CANCEL | ACTIVE)));
    let check = |event: &Value, kind: &str| {
        event["taskId"] == snapshot.id
            && event["payload"] == payload(snapshot)
            && event["kind"] == kind
    };
    if phase != START
        && !steps
            .next()
            .is_some_and(|e| check(e, DONE) && e["seq"].as_u64().is_some_and(|n| n > started))
    {
        return Err(UNVERIFIED);
    }
    if !steps
        .next()
        .is_some_and(|e| check(e, START) && e["seq"] == started)
    {
        return Err(UNVERIFIED);
    }
    Ok(Some(cycle))
}

pub(super) fn receipt(snapshot: &Snapshot, cycle: &Value) -> Checked<WorktreeReleaseReceipt> {
    Ok(WorktreeReleaseReceipt {
        receipt: format!("release-{}", cycle["started"].as_u64().ok_or(UNVERIFIED)?),
        path: snapshot.folder.to_str().ok_or(UNVERIFIED)?.to_owned(),
        checkpoint: snapshot.base.clone(),
    })
}

/// The session reservation excludes other writers. The sequence still
/// belongs to all tasks and is allocated only while holding the state lock.
pub(super) fn publish(
    state: &mut State,
    snapshot: &Snapshot,
    kind: &str,
    mut cycle: Value,
) -> Checked<Value> {
    let seq = state.sequence.checked_add(1).ok_or(UNVERIFIED)?;
    let task = state.sessions.get_mut(&snapshot.id).ok_or(CHANGED)?;
    let old = task.managed.as_ref().ok_or(UNVERIFIED)?;
    if task.state != "closed"
        || task.created != snapshot.created
        || task.created_ms != snapshot.created_ms
        || task.turns != snapshot.turns
        || task.folder != snapshot.folder
        || old["proof"] != snapshot.proof
        || task.folder_identity.as_ref() != Some(&snapshot.identity)
    {
        return Err(CHANGED);
    }
    let previous = current(task, snapshot)?;
    let staging =
        kind == STAGED || (kind == DONE && previous.is_some_and(|m| m["phase"] == STAGED));
    match (previous.and_then(|m| m["phase"].as_str()), kind) {
        (None, START) => cycle["started"] = json!(seq),
        (Some(START), DONE | CANCEL) | (Some(DONE), STAGED) | (Some(STAGED), ACTIVE | DONE)
            if previous.is_some_and(|m| {
                m["started"] == cycle["started"] && m["nonce"] == cycle["nonce"]
            }) => {}
        _ => return Err(CHANGED),
    }
    let mut managed = old.clone();
    let identity = task.folder_identity.clone();
    match kind {
        ACTIVE | CANCEL => {
            let fields = managed.as_object_mut().ok_or(UNVERIFIED)?;
            fields.remove("release");
            fields.remove("releaseProof");
            if kind == ACTIVE {
                managed["proof"] = json!(field(&cycle, "newProof")?);
                managed["resumed"] = json!({"receipt":receipt(snapshot,&cycle)?.receipt,
                    "turns":snapshot.turns,"key":field(&cycle,"key")?,"request":field(&cycle,"request")?});
                task.folder_identity = Some(field(&cycle, "newIdentity")?.to_owned());
            }
        }
        _ => {
            cycle["phase"] = json!(kind);
            managed["releaseProof"] = json!(signature(snapshot, &cycle));
            managed["release"] = cycle.clone();
        }
    }
    let old_managed = task.managed.replace(managed);
    let count = task.turn_events.len();
    if !staging {
        task.turn_events
            .push(json!({"taskId":snapshot.id,"kind":kind,
            "seq":seq,"tsMs":now_millis(),"payload":payload(snapshot)}));
    }
    if task.save(&snapshot.id).is_err() {
        task.turn_events.truncate(count);
        task.managed = old_managed;
        task.folder_identity = identity;
        return Err(UNAVAILABLE);
    }
    if !staging {
        state.sequence = seq;
    }
    // A rename has happened. A failed barrier cannot roll it back, and must
    // prevent the next filesystem step until a later barrier succeeds.
    os::sync_dir(&task.runs).map_err(|_| UNAVAILABLE)?;
    Ok(cycle)
}
