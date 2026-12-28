//! Only the guarded resume may publish a rebuilt tree. Recovery can put
//! back the original or finish an already published transition. It can
//! never send a message or reconstruct an absent tree on its own.
use super::*;

const STALE: &str = "staleReceipt";

fn resume_refusal(why: &str) -> String {
    format!("Managed resume refused: {why}")
}

fn require(cycle: &Value, asked: &admission::Asked) -> Checked<()> {
    if cycle["key"] != asked.key || cycle["request"] != asked.request {
        return Err(STALE);
    }
    Ok(())
}

impl Daemon {
    /// Called only under the task reservation and after looking up the
    /// exact admission, so these refusals cannot hide an admitted turn.
    pub(in crate::daemon) fn restore_managed(
        &self,
        id: &str,
        message: &Message<'_>,
    ) -> Result<(), String> {
        let params = message.params;
        let asked = message
            .asked
            .as_ref()
            .ok_or_else(|| resume_refusal(UNVERIFIED))?;
        let guard: ManagedResumeGuard = serde_json::from_value(params["expectedRelease"].clone())
            .map_err(|_| resume_refusal(STALE))?;
        if params["attended"] != true
            || params["idempotencyKey"]
                .as_str()
                .is_none_or(|key| key.trim().is_empty())
            || params.get("unattended").is_some()
            || params.get("origin").is_some()
            || params.get("repo").is_some()
            || params.get("placement").is_some()
        {
            return Err(resume_refusal(UNVERIFIED));
        }
        let (snapshot, mut cycle) = {
            let state = self.state.lock().unwrap();
            let task = state
                .sessions
                .get(id)
                .ok_or_else(|| resume_refusal(STALE))?;
            if task.created != guard.expected_created
                || task.created_ms != guard.expected_created_ms
                || task.base.as_ref() != Some(&guard.checkpoint)
                || !marked(task)
                || task.state != "closed"
            {
                return Err(resume_refusal(STALE));
            }
            idle(&state, id, task).map_err(resume_refusal)?;
            if message
                .engine
                .as_ref()
                .is_some_and(|engine| engine != &task.engine)
                || (!params["account"].is_null() && params["account"] != task.login.id())
                || (!params["accountHome"].is_null()
                    && params["accountHome"] != json!(task.login.home))
            {
                return Err(resume_refusal("account"));
            }
            task.login
                .check_home()
                .map_err(|_| resume_refusal("account"))?;
            task.history_on_send(params, false, false, !message.files.is_empty())
                .map_err(|_| resume_refusal("history"))?;
            let (snapshot, cycle) = tangible(&state, id, &self.data).map_err(resume_refusal)?;
            let Some(cycle) = cycle else {
                // Publication committed before begin could save turn.started.
                let saved = &task.managed.as_ref().ok_or_else(|| resume_refusal(STALE))?["resumed"];
                if saved["receipt"] != guard.receipt || saved["turns"] != snapshot.turns {
                    return Err(resume_refusal(STALE));
                }
                require(saved, asked).map_err(resume_refusal)?;
                os::sync_dir(&task.runs).map_err(|_| resume_refusal(UNAVAILABLE))?;
                return managed::check_identity(id, task, &self.data)
                    .map_err(|_| resume_refusal(CHANGED));
            };
            if receipt(&snapshot, &cycle).map_err(resume_refusal)?.receipt != guard.receipt
                || cycle["phase"] == START
            {
                return Err(resume_refusal(STALE));
            }
            (snapshot, cycle)
        };
        let lease = Lease::open(&snapshot, &self.data).map_err(resume_refusal)?;
        lease.resume_cycle(&cycle).map_err(resume_refusal)?;
        if cycle["phase"] == DONE {
            lease.vacant().map_err(resume_refusal)?;
            let checks = lease.checks().map_err(resume_refusal)?;
            checks.clear(&cycle).map_err(resume_refusal)?;
            cycle["key"] = json!(asked.key);
            cycle["request"] = json!(asked.request);
            checks.build(&mut cycle).map_err(resume_refusal)?;
            cycle = publish(&mut self.state.lock().unwrap(), &snapshot, STAGED, cycle)
                .map_err(resume_refusal)?;
            interruption("staged")?;
        }
        require(&cycle, asked).map_err(resume_refusal)?;
        let name = disk::stage(&cycle).map_err(resume_refusal)?;
        if !lease.runs.absent(name) {
            lease.vacant().map_err(resume_refusal)?;
            lease
                .checks()
                .and_then(|checks| checks.rebuilt(&cycle, false, true))
                .map_err(resume_refusal)?;
            lease
                .runs
                .move_new(name, &lease.slot.siblings, &lease.slot.name)
                .map_err(|_| resume_refusal("occupied"))?;
            interruption("published")?;
        }
        finalize(&lease, &cycle).map_err(resume_refusal)?;
        interruption("unlock")?;
        publish(&mut self.state.lock().unwrap(), &snapshot, ACTIVE, cycle)
            .map_err(resume_refusal)?;
        interruption("active")?;
        Ok(())
    }
}

fn finalize(lease: &Lease<'_>, cycle: &Value) -> Checked<()> {
    let checks = lease.checks()?;
    checks.rebuilt(cycle, true, !lease.slot.admin.absent("locked"))?;
    lease.unprotect(cycle)?;
    checks.rebuilt(cycle, true, false)
}

pub(in crate::daemon) fn recover(state: &mut State, data: &Path) {
    if !os::preview::RELEASE_SUPPORTED {
        return;
    }
    let held: Vec<_> = state
        .sessions
        .iter()
        .filter(|(_, task)| suspended(task))
        .map(|(id, _)| id.clone())
        .collect();
    for id in held {
        if let Err(why) = settle(state, &id, data) {
            // No path, token, project name or content in the diagnostic.
            eprintln!("Managed worktree recovery deferred: {why}");
        }
    }
}

fn settle(state: &mut State, id: &str, data: &Path) -> Checked<()> {
    let (snapshot, cycle) = tangible(state, id, data)?;
    let cycle = cycle.ok_or(UNVERIFIED)?;
    let task = state.sessions.get(id).ok_or(CHANGED)?;
    idle(state, id, task)?;
    let runs = Dir::root(&task.runs).map_err(|_| UNVERIFIED)?;
    // A settled release is inert, even if the project has since moved.
    if cycle["phase"] == DONE
        && runs.absent(&disk::aside(&cycle)?)
        && (cycle.get("stage").is_none() || runs.absent(disk::stage(&cycle)?))
    {
        return Ok(());
    }
    let lease = Lease::open(&snapshot, data)?;
    lease.resume_cycle(&cycle)?;
    match field(&cycle, "phase")? {
        START => {
            lease.cancel(&cycle)?;
            publish(state, &snapshot, CANCEL, cycle)?;
        }
        DONE => lease.checks()?.clear(&cycle)?,
        STAGED if !runs.absent(disk::stage(&cycle)?) => {
            // No public checkout and no admitted turn. An interrupted client
            // need not know its old key to make a *new*, explicit request.
            let checks = lease.checks()?;
            checks.rebuilt(&cycle, false, true)?;
            let abandoned = publish(state, &snapshot, DONE, cycle)?;
            checks.clear(&abandoned)?;
        }
        STAGED => {
            finalize(&lease, &cycle)?;
            publish(state, &snapshot, ACTIVE, cycle)?;
        }
        _ => return Err(UNVERIFIED),
    }
    Ok(())
}
