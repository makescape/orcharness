//! Waiting out a used-up quota in the open session (`quota.wait`, experimental, off by
//! default). A turn the provider refused because the subscription's window is used up,
//! with the reset time the engine read from a structured field, is parked in its session
//! until that time plus [`RESET_GRACE`], then the same request is sent again on the same
//! session, through the host's ordinary send path.
//!
//! - **Only a structured reset time.** `resetsAtMs` of a `quota` refusal is set only from
//!   Claude Code's `rate_limit_event` and Codex's `account/rateLimits/updated`; an error's
//!   words never give one (`termorcharness_core::refusal::classify_text`).
//! - **In memory only.** The wait lives in the session's admission state: a closed session
//!   or a stopped daemon abandons it, journaled (`abandoned`), never resumed later.
//! - **One critical section.** Parking, cancelling, invalidating and claiming the wake all
//!   happen under the session's admission lock, the one every send takes.
//! - **Never a replay after actions.** A refused turn that journaled anything beyond the
//!   allowed bookkeeping (a tool call, a cell, a card) is never sent again: only its reset
//!   time is said (`no_wake`).
//! - **Monotonic.** The wall clock converts the reset time to a delay once, at parking; the
//!   due time and the deadline are [`Instant`]s.
//! - **Bounded.** At most [`MAX_WAKES`] wakes per original request, and every wait of that
//!   request ends within [`MAX_WAIT`] of its first parking, grace included.
//! - **No other account.** Nothing here reads a provider instance, an account or a secret.
//!
//! Every decision is a `task.quota_wait` event (`decision`, `reason`, `failedSeq`,
//! `originSeq`, …), shown in the thread as a notice.
use serde_json::{json, Value};
use std::sync::Arc;
use std::time::{Duration, Instant};
use termorcharness_core::harness::Harness;
use termorcharness_core::refusal::Refusal;
use termorcharness_store::journal::Event;

/// The journal kind of every decision.
pub const KIND: &str = "task.quota_wait";
/// After the reset time, before the request is sent again: provider and machine clocks differ.
pub const RESET_GRACE: Duration = Duration::from_secs(10);
/// Wakes of one original request.
pub const MAX_WAKES: u32 = 3;
/// Longest wait of one original request, from its first parking, grace included.
pub const MAX_WAIT: Duration = Duration::from_secs(7 * 24 * 3600);

/// What the session keeps while a refused request waits.
pub(crate) struct Parked {
    pub harness: Arc<Harness>,
    pub task_id: String,
    /// The `turn.failed` it answers.
    pub failed_seq: i64,
    /// The `turn.failed` of the request's first refusal: the request it belongs to.
    pub origin_seq: i64,
    pub wakes: u32,
    pub due: Instant,
    pub deadline: Instant,
    pub resets_at_ms: i64,
    /// The request, as the user wrote it: text only.
    pub consigne: String,
}

impl Parked {
    pub fn record(&self, decision: &str, reason: &str) {
        record(
            &self.harness,
            &self.task_id,
            json!({
                "decision": decision,
                "reason": reason,
                "failedSeq": self.failed_seq,
                "originSeq": self.origin_seq,
                "resetsAtMs": self.resets_at_ms,
                "wake": self.wakes,
                "maxWakes": MAX_WAKES,
            }),
        );
    }
}

/// A woken request whose turn is running: its refusal again continues the same chain.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Woken {
    pub origin_seq: i64,
    pub wakes: u32,
    pub deadline: Instant,
}

/// A failed journal write is said on stderr: the wait itself is in memory and goes on.
pub(crate) fn record(harness: &Harness, task_id: &str, payload: Value) {
    if let Err(error) = harness.journal().append(task_id, None, KIND, payload) {
        eprintln!("[termorcharness] attente du quota de {task_id} non journalisée : {error}");
    }
}

/// The `turn.failed` of turn `turn`, when it is the task's last turn event, with its
/// refusal. A turn ended by a stop or an interruption (`reason: interrupted`, the user's
/// Stop included) is never one: it may carry an earlier turn's refusal, and nothing waits
/// for it, as the relay does not answer it.
pub fn refused(events: &[Event], turn: u32) -> Option<(i64, Refusal)> {
    let last = events
        .iter()
        .rposition(|e| e.kind == "turn.started" || e.kind == "turn.failed")?;
    let event = &events[last];
    if event.kind != "turn.failed" || event.turn != Some(turn) {
        return None;
    }
    if event.payload["reason"] == "interrupted" {
        return None;
    }
    Some((event.seq, Refusal::from_payload(&event.payload["refusal"])?))
}

/// Whether turn `turn` journaled anything but the bookkeeping of a request that did
/// nothing: any other kind, known or not, counts as an action.
pub fn acted(events: &[Event], turn: u32) -> bool {
    events
        .iter()
        .filter(|e| e.turn == Some(turn))
        .any(|e| !bookkeeping(&e.kind))
}

fn bookkeeping(kind: &str) -> bool {
    if matches!(
        kind,
        "turn.started"
            | "turn.prompt_accepted"
            | "turn.failed"
            | "turn.queued"
            | "turn.placed"
            | "engine.message"
            | "session.engine_ready"
            | "task.engine_exited"
    ) || kind.starts_with("budget.")
    {
        return true;
    }
    kind.strip_prefix("engine.")
        .and_then(|rest| rest.split_once('.'))
        .is_some_and(|(_, what)| {
            matches!(
                what,
                "init" | "usage" | "context" | "isolation" | "rate_limits" | "rate_limit"
            )
        })
}

/// The delay until `resets_at_ms` plus the grace, read against the wall clock `now_ms`:
/// `None` for a time already past or further than [`MAX_WAIT`].
pub fn delay(resets_at_ms: i64, now_ms: i64) -> Option<Duration> {
    let ahead = resets_at_ms.checked_sub(now_ms).filter(|ms| *ms > 0)?;
    let delay = Duration::from_millis(u64::try_from(ahead).ok()?).checked_add(RESET_GRACE)?;
    (delay <= MAX_WAIT).then_some(delay)
}

/// `14:05` today, else `29/11 à 14:05`, in the machine's time zone.
pub fn local_time(at_ms: i64, now_ms: i64) -> String {
    use chrono::{Local, TimeZone};
    let (Some(at), Some(now)) = (
        Local.timestamp_millis_opt(at_ms).single(),
        Local.timestamp_millis_opt(now_ms).single(),
    ) else {
        return "l'heure annoncée".into();
    };
    if at.date_naive() == now.date_naive() {
        format!("jusqu'à {}", at.format("%H:%M"))
    } else {
        format!("jusqu'au {}", at.format("%d/%m à %H:%M"))
    }
}

pub(crate) fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
}

/// What a refused turn's end decides, under the admission lock.
pub(crate) enum Outcome {
    Park(Parked),
    /// Said once, the task stays failed: `(decision, reason)`.
    Said(&'static str, String),
    /// Not a wait's business: the turn stays failed as before, nothing journaled.
    Nothing,
}

/// Everything a refused turn's end knows, read before the decision.
pub(crate) struct Ended<'a> {
    pub harness: &'a Arc<Harness>,
    pub task_id: &'a str,
    pub turn: u32,
    /// The request's text, `None` for a turn that cannot be sent again as it was
    /// (attachments, a review, a command, a goal's or mail's turn).
    pub consigne: Option<String>,
    pub woken: Option<Woken>,
    pub interrupted: bool,
    /// Another turn was admitted meanwhile.
    pub queued: bool,
    pub now: Instant,
    pub now_ms: i64,
}

pub(crate) fn decide(ended: Ended) -> Outcome {
    let Ok(events) = ended.harness.journal().task_events(ended.task_id) else {
        return Outcome::Nothing;
    };
    let Some((
        failed_seq,
        Refusal::Quota {
            resets_at_ms: Some(reset),
            ..
        },
    )) = refused(&events, ended.turn)
    else {
        return Outcome::Nothing;
    };
    let time = local_time(reset, ended.now_ms);
    if ended.interrupted {
        return Outcome::Said(
            "cancelled",
            "tour interrompu par l'utilisateur : aucune attente".into(),
        );
    }
    if ended.queued {
        return Outcome::Said(
            "replaced",
            "un autre message est déjà admis : il passe en premier, aucune attente".into(),
        );
    }
    if acted(&events, ended.turn) {
        return Outcome::Said(
            "no_wake",
            format!("quota épuisé {time} ; le tour refusé avait déjà agi : pas de relance automatique, relance-le à la main"),
        );
    }
    let Some(consigne) = ended.consigne else {
        return Outcome::Said(
            "no_wake",
            format!("quota épuisé {time} ; ce tour ne se renvoie pas tel quel (pièce jointe, revue ou commande) : relance-le à la main"),
        );
    };
    let (origin_seq, wakes, deadline) = match ended.woken {
        Some(woken) => (woken.origin_seq, woken.wakes, Some(woken.deadline)),
        None => (failed_seq, 0, ended.now.checked_add(MAX_WAIT)),
    };
    let give_up = |why: String| {
        Outcome::Said(
            "gave_up",
            format!("{why} : la tâche reste en échec, relance-la à la main"),
        )
    };
    if wakes >= MAX_WAKES {
        return give_up(format!(
            "plafond de {MAX_WAKES} réveils atteint, quota encore épuisé"
        ));
    }
    let due = delay(reset, ended.now_ms).and_then(|d| ended.now.checked_add(d));
    let (Some(due), Some(deadline)) = (due, deadline) else {
        if reset <= ended.now_ms {
            return Outcome::Nothing;
        }
        return give_up("retour du quota au-delà de 7 jours".into());
    };
    if due > deadline {
        return give_up("retour du quota au-delà de 7 jours d'attente pour cette demande".into());
    }
    let parked = Parked {
        harness: Arc::clone(ended.harness),
        task_id: ended.task_id.to_owned(),
        failed_seq,
        origin_seq,
        wakes,
        due,
        deadline,
        resets_at_ms: reset,
        consigne,
    };
    Outcome::Park(parked)
}

impl crate::HarnessHost {
    /// The sessions whose wait is due at `now` get their wake, each through the checks a
    /// window's send passes. Reads no provider instance, account or secret.
    pub fn quota_wait_tick(&self, now: Instant) {
        let due: Vec<String> = match self.sessions() {
            Ok(sessions) => sessions
                .iter()
                .filter(|(_, s)| s.quota_due(now))
                .map(|(id, _)| id.clone())
                .collect(),
            Err(_) => return,
        };
        for task in due {
            if let Err(error) = self.wake_quota(&task, now) {
                // Held (a deletion, an apply, a publication) or an engine update: the next
                // tick tries again, within the request's deadline.
                eprintln!("[termorcharness] réveil du quota de {task} différé : {error}");
            }
        }
    }

    /// The wake of `task_id`'s wait, as `send` admits a turn: same gate, holds and update
    /// check, then claimed and queued under the session's admission lock.
    pub(crate) fn wake_quota(&self, task_id: &str, now: Instant) -> Result<bool, String> {
        let _work = self.ready_ref()?.reset.enter()?;
        let sessions = self.sessions()?;
        self.refuse_held(task_id)?;
        let session = sessions
            .get(task_id)
            .ok_or_else(|| format!("tâche {task_id} inconnue dans cette fenêtre de l'app"))?;
        self.refuse_during_update(session.view().engine)?;
        session.claim_quota_wake(now)
    }

    /// At the daemon's start: a wait journaled by a process that stopped is abandoned,
    /// said once. Only a task with no session waiting here is answered.
    pub fn abandon_stale_quota_waits(&self) {
        let Ok(ready) = self.ready_ref() else { return };
        let since =
            now_ms().saturating_sub(i64::try_from(MAX_WAIT.as_millis()).unwrap_or(i64::MAX) * 2);
        let Ok(events) = ready.harness.journal().kinds_since(since, &[KIND]) else {
            return;
        };
        let mut last = std::collections::BTreeMap::new();
        for event in events {
            last.insert(event.task_id.clone(), event);
        }
        let waiting_here: Vec<String> = self
            .sessions()
            .map(|s| {
                s.iter()
                    .filter(|(_, s)| s.quota_waits())
                    .map(|(id, _)| id.clone())
                    .collect()
            })
            .unwrap_or_default();
        for (task, event) in last {
            if event.payload["decision"] != "wait" || waiting_here.contains(&task) {
                continue;
            }
            let mut payload = event.payload.clone();
            payload["decision"] = "abandoned".into();
            payload["reason"] =
                "le démon s'est arrêté pendant l'attente : la tâche reste en échec, relance-la à la main".into();
            record(&ready.harness, &task, payload);
        }
    }
}

/// How often the due waits are looked at.
const TICK: Duration = Duration::from_secs(1);

/// Starts the wake loop of `place` when `quota.wait` is on, after abandoning the waits a
/// stopped process left. Off: no thread, nothing read. Returns whether it started.
pub fn spawn<P: crate::schedules::Place>(place: Arc<P>) -> bool {
    let Ok(ready) = place.host().ready_ref() else {
        return false;
    };
    if !ready.flags.on(termorcharness_core::flags::Flag::QuotaWait) {
        return false;
    }
    place.host().abandon_stale_quota_waits();
    let machine = Arc::clone(&ready.reset);
    let spawned = machine.spawn("quota-wait", move |machine| loop {
        if machine.wait(TICK) {
            break;
        }
        if place.host().ready_ref().is_err() {
            break;
        }
        place.tick(&mut || place.host().quota_wait_tick(Instant::now()));
    });
    match spawned {
        Ok(()) => true,
        Err(error) => {
            eprintln!("[termorcharness] attente du quota non démarrée : {error}");
            false
        }
    }
}

#[cfg(test)]
mod tests;
