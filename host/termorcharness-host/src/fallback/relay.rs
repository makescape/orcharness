//! The relay after a refused turn (`quota.fallback`): a turn the provider refused because
//! the account's window is used up (`turn.failed` with a `quota` refusal, phase 1) goes on,
//! in the same task and worktree, on an instance the policy lists for it, or waits until the
//! window reopens. The decision is [`super::decide`]'s, the instance that refused read as
//! exhausted whatever its usage says: the provider's word is the surest reading.
//!
//! - **Durable intent.** A refused turn the session reports ([`Signals`]) is written to
//!   `<data>/quota-relays.json` before anything is done, and removed once the task went on;
//!   a waiting task keeps its entry with its due time. A restart of the daemon replays the
//!   file: an entry whose task already took a turn since its refusal is dropped, so a relay
//!   that happened before the stop is never done twice.
//! - **Stopped first.** A native engine whose interruption was not confirmed
//!   (`engine.execution_unconfirmed` in the refused turn) may still be writing: the task
//!   is blocked for the user to check, never relayed.
//! - **Journal.** Every decision is an `engine.<engine>.quota_fallback` with a `cause`
//!   (`failedSeq`, `refusal`): `switch` (then `task.engine_changed`), `wait` (with `dueMs`),
//!   `resume` (the wait is over), `blocked`.
//! - **Waits.** Until the window's reset time and a short grace, or an hour when the provider
//!   gave none; then the turn is sent as a window sends it, so the dispatch's own fallback
//!   (home first) applies. A refusal again starts a new cycle.
use super::{decide, journaled_home, policy, Decision, Observed, Outcome, Standing, Usage, FACT};
use crate::accounts::UsageWindow;
use crate::attachments::Turn;
use crate::hub::TaskState;
use crate::providers::InstanceId;
use crate::HarnessHost;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::Mutex;
use termorcharness_core::refusal::Refusal;
use termorcharness_store::journal::Event;

pub const RELAYS_FILE: &str = "quota-relays.json";
/// When the provider gave no reset time, the turn is tried again after this.
pub const UNKNOWN_RESET_RETRY_MS: i64 = 3_600_000;
/// After a reset time, before the turn is tried again: clocks and providers differ.
pub const RESET_GRACE_MS: i64 = 30_000;
/// After a relay that failed for another reason than the quota, before it is tried again.
pub const FAILED_RELAY_RETRY_MS: i64 = 300_000;

/// The first prompt of the task on its relay: the engine there starts from the recap.
pub const CONTINUE_ON_RELAY: &str = "Your previous turn stopped because its account reached its usage limit. The task continues here, on another account, in the same worktree: every file already written is kept. Check the current state of the files first, then continue the task where it stopped.";
/// The prompt once the window reopened after a wait.
pub const CONTINUE_AFTER_RESET: &str = "Your previous turn stopped because its account reached its usage limit; the limit has now reset. Every file already written in the worktree is kept. Check the current state of the files first, then continue the task where it stopped.";

/// The tasks whose turn just failed, told by their sessions; the relay loop takes them.
#[derive(Default)]
pub(crate) struct Signals(Mutex<BTreeSet<String>>);

impl Signals {
    pub(crate) fn signal(&self, task: &str) {
        self.0
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .insert(task.to_owned());
    }

    pub(crate) fn take(&self) -> BTreeSet<String> {
        std::mem::take(&mut *self.0.lock().unwrap_or_else(|p| p.into_inner()))
    }
}

/// One task the relay answers for, as `quota-relays.json` keeps it.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Pending {
    /// `seq` of the `turn.failed` answered; 0 until the journal was read.
    #[serde(default)]
    pub failed_seq: i64,
    /// Not before this time (a wait, or a retry after a failed relay).
    #[serde(default)]
    pub due_ms: Option<i64>,
}

#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct RelaysFile {
    version: u32,
    relays: BTreeMap<String, Pending>,
}

/// The pending relays; a file that does not read is an error, never an empty list: its
/// tasks would be forgotten.
pub(crate) fn read(dir: &Path) -> Result<BTreeMap<String, Pending>, String> {
    let file = dir.join(RELAYS_FILE);
    let bytes = match std::fs::read(&file) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(BTreeMap::new()),
        Err(e) => return Err(format!("{} illisible : {e}", file.display())),
    };
    let read: RelaysFile = serde_json::from_slice(&bytes).map_err(|e| {
        format!(
            "{} illisible ({e}) : aucun relais n'est repris",
            file.display()
        )
    })?;
    if read.version != 1 {
        return Err(format!(
            "{} : version {} inconnue, aucun relais n'est repris",
            file.display(),
            read.version
        ));
    }
    Ok(read.relays)
}

pub(crate) fn write(dir: &Path, relays: &BTreeMap<String, Pending>) -> Result<(), String> {
    let body = serde_json::to_vec_pretty(&RelaysFile {
        version: 1,
        relays: relays.clone(),
    })
    .map_err(|e| e.to_string())?;
    crate::modules::write_whole(&dir.join(RELAYS_FILE), &body)
}

/// The turn a relay answers: the task's last `turn.failed`, with no turn started since, not
/// ended by a stop (`reason: interrupted`), and why its provider refused it.
#[derive(Debug, Clone, PartialEq)]
pub struct Refused {
    pub seq: i64,
    pub turn: Option<u32>,
    pub refusal: Refusal,
    /// The native engine's interruption was not confirmed during that turn.
    pub unconfirmed: bool,
}

pub fn refused_turn(events: &[Event]) -> Option<Refused> {
    let failed = events.iter().rposition(|e| e.kind == "turn.failed")?;
    if events[failed + 1..]
        .iter()
        .any(|e| e.kind == "turn.started")
    {
        return None;
    }
    let event = &events[failed];
    // Ended by a stop or an interruption (the user's Stop included): whatever refused an
    // earlier attempt, no automatic recovery starts another inference.
    if event.payload["reason"] == "interrupted" {
        return None;
    }
    let refusal = Refusal::from_payload(&event.payload["refusal"])?;
    let unconfirmed = event.turn.is_some()
        && events
            .iter()
            .any(|e| e.kind == "engine.execution_unconfirmed" && e.turn == event.turn);
    Some(Refused {
        seq: event.seq,
        turn: event.turn,
        refusal,
        unconfirmed,
    })
}

/// Whether a relay decision for the refused turn `seq` is already journaled.
fn decided(events: &[Event], seq: i64, decision: &str) -> bool {
    events.iter().any(|e| {
        super::is_decision(e)
            && e.payload["cause"]["failedSeq"] == seq
            && e.payload["decision"] == decision
    })
}

/// What the relay loop does with a task's entry after a step.
#[derive(Debug, Clone, PartialEq)]
pub enum Step {
    /// Nothing more to do: the task went on, needs the user, or was never refused.
    Done,
    /// Not before this time.
    Wait { failed_seq: i64, due_ms: i64 },
    /// Its session is busy: the next tick looks again.
    Later,
}

/// The used-up window as the decision reads it: the instance's own reading, its usage
/// replaced by the window the provider refused the turn for.
fn exhausted(observed: Observed, limit: Option<&str>, resets_at_ms: Option<i64>) -> Observed {
    match observed {
        Observed::Ready {
            driver,
            subscription,
            ..
        } => {
            let limit = limit.unwrap_or("quota").to_owned();
            Observed::Ready {
                driver,
                usage: Usage::Windows {
                    windows: vec![UsageWindow {
                        id: limit.clone(),
                        limit,
                        minutes: None,
                        used: Some(super::decide::EXHAUSTED_AT),
                        resets_at_ms,
                    }],
                    live: true,
                },
                subscription,
            }
        }
        other => other,
    }
}

/// When to try a waiting task's turn again.
pub fn due_after(resets_at_ms: Option<i64>, now_ms: i64) -> i64 {
    match resets_at_ms {
        Some(reset) if reset > now_ms => reset + RESET_GRACE_MS,
        _ => now_ms + UNKNOWN_RESET_RETRY_MS,
    }
}

impl HarnessHost {
    /// One step of the relay for `task_id`, whose entry is `pending`, at `now_ms`, usage
    /// read by `observe`.
    pub(crate) fn relay_step(
        &self,
        task_id: &str,
        pending: &Pending,
        now_ms: i64,
        observe: &mut dyn FnMut(&InstanceId) -> Observed,
    ) -> Result<Step, String> {
        if !self.quota_fallback_on() {
            return Ok(Step::Done);
        }
        let ready = self.ready_ref()?;
        let harness = &ready.harness;
        let events = harness
            .journal()
            .task_events(task_id)
            .map_err(|e| e.to_string())?;
        let Some(refused) = refused_turn(&events) else {
            return Ok(Step::Done);
        };
        let Refusal::Quota {
            limit,
            resets_at_ms,
        } = &refused.refusal
        else {
            return Ok(Step::Done);
        };
        let view = self.sessions()?.get(task_id).map(|s| s.view());
        if view.as_ref().is_some_and(|v| {
            !matches!(
                v.state,
                TaskState::Idle | TaskState::Closed | TaskState::Failed
            )
        }) {
            return Ok(Step::Later);
        }
        let engine_id = harness
            .task_engine(task_id)
            .map_err(|e| e.to_string())?
            .ok_or("tâche sans moteur journalisé")?;
        let cause = json!({ "failedSeq": refused.seq, "refusal": refused.refusal.payload() });
        let record = |payload: Value| {
            harness
                .record_engine_fact(task_id, &engine_id, FACT, payload)
                .map_err(|e| format!("décision de relais non journalisée : {e}"))
        };
        let waiting = pending.failed_seq == refused.seq && pending.due_ms.is_some();
        if waiting {
            if pending.due_ms.is_some_and(|due| now_ms < due) {
                return Ok(Step::Wait {
                    failed_seq: refused.seq,
                    due_ms: pending.due_ms.unwrap_or(now_ms),
                });
            }
            return self.resume_after_wait(task_id, &engine_id, &refused, view.as_ref(), record);
        }
        if refused.unconfirmed {
            if !decided(&events, refused.seq, "blocked") {
                record(json!({
                    "decision": "blocked",
                    "reason": "l'arrêt de la tentative refusée n'est pas confirmé : vérifie le worktree, puis relance la tâche",
                    "from": view.as_ref().map(|v| v.instance.clone()),
                    "to": null, "home": null, "window": null, "skipped": [],
                    "cause": cause,
                }))?;
            }
            return Ok(Step::Done);
        }
        let engine = self.engine_named(&engine_id)?;
        let current = match view.as_ref().filter(|v| v.state == TaskState::Idle) {
            Some(view) => InstanceId::parse(&view.instance)?,
            None => crate::sessions::resume_target(harness, task_id, engine, &None, &None)?,
        };
        let policy = policy::read(&ready.data_dir);
        let home = journaled_home(&events, &current);
        // A worker goes on only on the relays approved with its route (journaled in its
        // `task.created`); a coordinator keeps its workers' tools across the relay.
        let worker = events
            .iter()
            .find(|e| e.kind == "task.created")
            .map(|e| &e.payload["worker"])
            .filter(|w| !w.is_null());
        let approved: Option<Vec<&str>> = worker.map(|w| {
            w["relays"]
                .as_array()
                .map(|list| list.iter().filter_map(Value::as_str).collect())
                .unwrap_or_default()
        });
        let coordinates = coordinates_workers(&events);
        let mut observe_refused = |id: &InstanceId| {
            if id == &current {
                return exhausted(observe(id), limit.as_deref(), *resets_at_ms);
            }
            if let Some(approved) = &approved {
                if home.as_ref() != Some(id) && !approved.contains(&id.as_str()) {
                    return Observed::Unavailable("relais non approuvé pour ce travailleur".into());
                }
            }
            observe(id)
        };
        let mut decision = decide(
            true,
            &policy,
            Standing {
                current: &current,
                home: home.as_ref(),
                busy: false,
                now_ms,
            },
            &mut observe_refused,
        );
        decision.cause = Some(cause);
        if let Outcome::Switch { to, driver, .. } = decision.outcome.clone() {
            let turn = Turn::goal(CONTINUE_ON_RELAY.into());
            let relay = |turn| {
                self.relay_closed(
                    task_id,
                    &engine_id,
                    &to,
                    &driver,
                    &decision,
                    turn,
                    coordinates,
                )
            };
            let switched = match view.as_ref().filter(|v| v.state == TaskState::Idle) {
                // A worker or a coordinator: its session is closed, then resumed as a
                // closed task is (a send would lose the coordinator's workers tools).
                Some(_) if worker.is_some() || coordinates => self
                    .close_idle_session(task_id, &current)
                    .and_then(|closed| if closed { relay(turn) } else { Ok(false) }),
                Some(view) => self
                    .apply_to_open_session(task_id, view, &current, decision.clone(), turn, None)
                    .map(|left| left.is_none()),
                None => relay(turn),
            };
            match switched {
                Ok(true) => return Ok(Step::Done),
                // No longer idle (a turn sent meanwhile), or the reopening was refused and
                // journaled as a stay: looked at again on the next tick.
                Ok(false) if worker.is_some() || coordinates => return Ok(Step::Later),
                Ok(false) => {}
                Err(error) => {
                    eprintln!("[termorcharness] relais de {task_id} vers {to} : {error}");
                    return Ok(Step::Wait {
                        failed_seq: refused.seq,
                        due_ms: now_ms + FAILED_RELAY_RETRY_MS,
                    });
                }
            }
        }
        let due_ms = due_after(*resets_at_ms, now_ms);
        record(wait_payload(&decision, *resets_at_ms, due_ms))?;
        Ok(Step::Wait {
            failed_seq: refused.seq,
            due_ms,
        })
    }

    /// A closed task reopened on the relay's instance with `turn` first, the decision
    /// journaled right before, as a resume would; `workers`: with the coordinator's tools.
    #[allow(clippy::too_many_arguments)]
    fn relay_closed(
        &self,
        task_id: &str,
        engine_id: &str,
        to: &InstanceId,
        driver: &str,
        decision: &Decision,
        turn: Turn,
        workers: bool,
    ) -> Result<bool, String> {
        let target = self.engine_named(driver)?;
        self.refuse_during_update(target.id())?;
        self.bind_instance(target, Some(to), &crate::engines::AccountId::default())?;
        self.journal_decision(task_id, engine_id, decision)?;
        let turn = super::turn_for(turn, engine_id, target);
        self.resume(
            task_id.to_owned(),
            target,
            None,
            Some(to.clone()),
            turn,
            workers,
        )
        .inspect_err(|error| self.switch_failed(task_id, engine_id, error))?;
        Ok(true)
    }

    /// The wait is over: the turn goes as a window sends it, its dispatch's own fallback
    /// applying (home first). A refusal again is a new cycle.
    fn resume_after_wait(
        &self,
        task_id: &str,
        engine_id: &str,
        refused: &Refused,
        view: Option<&crate::session::TaskView>,
        record: impl Fn(Value) -> Result<(), String>,
    ) -> Result<Step, String> {
        record(json!({
            "decision": "resume",
            "reason": "fin de l'attente : la tâche reprend",
            "from": view.map(|v| v.instance.clone()),
            "to": null, "home": null, "window": null, "skipped": [],
            "cause": { "failedSeq": refused.seq, "refusal": refused.refusal.payload() },
        }))?;
        let turn = Turn::goal(CONTINUE_AFTER_RESET.into());
        match view.filter(|v| v.state == TaskState::Idle) {
            Some(_) => self.send_with_quota_fallback(task_id, turn)?,
            None => {
                let engine = self.engine_named(engine_id)?;
                let events = self
                    .ready_ref()?
                    .harness
                    .journal()
                    .task_events(task_id)
                    .map_err(|e| e.to_string())?;
                self.resume_with_quota_fallback(
                    task_id.to_owned(),
                    engine,
                    None,
                    None,
                    turn,
                    coordinates_workers(&events),
                )
                .map(drop)?;
            }
        }
        Ok(Step::Done)
    }

    /// One pass over the pending relays: the tasks `signaled` since the last one are
    /// added first, written before anything is done.
    pub(crate) fn relay_tick(
        &self,
        signaled: BTreeSet<String>,
        now_ms: i64,
        observe: &mut dyn FnMut(&InstanceId) -> Observed,
    ) -> Result<(), String> {
        let dir = self.ready_ref()?.data_dir.clone();
        let mut relays = read(&dir)?;
        let before = relays.clone();
        for task in &signaled {
            relays.entry(task.clone()).or_default();
        }
        if relays != before {
            write(&dir, &relays)?;
        }
        let mut changed = false;
        for (task, pending) in relays.clone() {
            // A signaled task is looked at even while it waits: its turn just failed, maybe
            // refused again (`relay_step` tells a new refusal from the one it waits for).
            if pending.due_ms.is_some_and(|due| now_ms < due) && !signaled.contains(&task) {
                continue;
            }
            let step = self
                .relay_step(&task, &pending, now_ms, observe)
                .unwrap_or_else(|error| {
                    eprintln!("[termorcharness] relais de {task} : {error}");
                    Step::Wait {
                        failed_seq: pending.failed_seq,
                        due_ms: now_ms + FAILED_RELAY_RETRY_MS,
                    }
                });
            match step {
                Step::Done => {
                    relays.remove(&task);
                    changed = true;
                }
                Step::Wait { failed_seq, due_ms } => {
                    let next = Pending {
                        failed_seq,
                        due_ms: Some(due_ms),
                    };
                    changed |= relays.insert(task, next.clone()) != Some(next);
                }
                Step::Later => {}
            }
        }
        if changed {
            write(&dir, &relays)?;
        }
        Ok(())
    }
}

/// A coordinator has spawned workers: its resume keeps their tools.
fn coordinates_workers(events: &[Event]) -> bool {
    events.iter().any(|e| e.kind == "worker.spawned")
}

fn wait_payload(decision: &Decision, resets_at_ms: Option<i64>, due_ms: i64) -> Value {
    let mut payload = decision.payload();
    let why = match &decision.outcome {
        Outcome::Stay(reason) => reason.clone(),
        Outcome::PolicyUnreadable(reason) => reason.clone(),
        _ => format!(
            "quota de {} épuisé, aucune instance de relais",
            decision.from
        ),
    };
    payload["decision"] = "wait".into();
    payload["reason"] = json!(format!("{why} : attente de la réouverture"));
    payload["to"] = Value::Null;
    payload["resetsAtMs"] = json!(resets_at_ms);
    payload["dueMs"] = json!(due_ms);
    payload
}

/// How often the pending relays are looked at when no session reported a refused turn.
const TICK: std::time::Duration = std::time::Duration::from_secs(5);
/// How often the reports of the sessions are taken.
const POLL: std::time::Duration = std::time::Duration::from_millis(250);

/// Starts the relay of `place` on a thread of its own, when `quota.fallback` is on. Off, or
/// a host that did not open: no thread, no file read. Returns whether it started.
pub fn spawn<P: crate::schedules::Place>(place: std::sync::Arc<P>) -> bool {
    let Ok(ready) = place.host().ready_ref() else {
        return false;
    };
    if !ready
        .flags
        .on(termorcharness_core::flags::Flag::QuotaFallback)
    {
        return false;
    }
    let machine = std::sync::Arc::clone(&ready.reset);
    let spawned = machine.spawn("quota-relay", move |machine| {
        let mut last = None::<std::time::Instant>;
        loop {
            if machine.wait(POLL) {
                break;
            }
            let Ok(ready) = place.host().ready_ref() else {
                break;
            };
            let signaled = ready.postman.relays().take();
            if signaled.is_empty() && last.is_some_and(|at| at.elapsed() < TICK) {
                continue;
            }
            last = Some(std::time::Instant::now());
            place.tick(&mut || {
                let host = place.host();
                let views = host.provider_instances();
                let mut observe = |id: &InstanceId| host.observe_instance(&views, id);
                if let Err(error) = host.relay_tick(signaled.clone(), super::now_ms(), &mut observe)
                {
                    eprintln!("[termorcharness] relais de quota : {error}");
                }
            });
        }
    });
    match spawned {
        Ok(()) => true,
        Err(error) => {
            eprintln!("[termorcharness] relais de quota non démarré : {error}");
            false
        }
    }
}
