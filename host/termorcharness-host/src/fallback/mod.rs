//! Quota fallback (`quota.fallback`, experimental, off by default): before a turn is
//! dispatched, a task whose provider instance has an exhausted quota window switches to
//! an instance the machine's `engine-fallbacks.json` lists for it, through the engine
//! switch the window uses (`close`, then `resume` on the other instance: the journal says
//! `task.engine_changed` and the new engine starts from the recap).
//!
//! Usage is read again before every dispatch, never remembered: unknown usage is unknown,
//! never zero, and decides nothing; a task on a fallback goes back to the instance it
//! left as soon as that window reads open. Nothing switches during a turn, nothing goes
//! to an instance the policy does not list, and a signed-out instance or a missing program
//! is passed over with its reason. Every decision is journaled as
//! `engine.<engine>.quota_fallback` (`docs/quota-fallback.md`).
//!
//! [`decide`] is pure; this file is the edge: flag, policy file, instance reads, journal.
mod decide;
pub(crate) mod policy;
pub(crate) mod relay;
#[cfg(test)]
mod relay_tests;
#[cfg(test)]
mod tests;

pub use decide::{decide, Decision, Observed, Outcome, Skipped, Standing, Usage, Window};
pub use policy::{Policy, PolicyRead, MAX_FALLBACKS, POLICY_FILE};

use crate::accounts::AccountView;
use crate::attachments::Turn;
use crate::engines::{AccountId, EngineChoice};
use crate::hub::TaskState;
use crate::providers::{AuthMethod, Availability, InstanceId, InstanceView};
use crate::session::TaskView;
use crate::HarnessHost;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use termorcharness_core::flags::Flag;
use termorcharness_store::journal::Event;

/// `engine.<engine>.quota_fallback`: signed by the engine the journal last names, so
/// the engine a task ran on last reads the same before and after it.
pub const FACT: &str = "quota_fallback";
/// Longest wait for an idle session to close before it is reopened on its fallback.
const CLOSE_TIMEOUT: Duration = Duration::from_secs(20);

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
}

fn is_decision(event: &Event) -> bool {
    event
        .kind
        .strip_prefix("engine.")
        .and_then(|rest| rest.split_once('.'))
        .is_some_and(|(_, what)| what == FACT)
}

/// The instance a task fell back from, when it runs on that fallback now: its last
/// `task.engine_changed` came right after a `switch` decision, to `current`. A switch
/// whose reopening failed, a later change by the window, or a return, end the chain.
pub fn journaled_home(events: &[Event], current: &InstanceId) -> Option<InstanceId> {
    let changed = events
        .iter()
        .rposition(|e| e.kind == "task.engine_changed")?;
    let decision = events.get(changed.checked_sub(1)?)?;
    if !is_decision(decision) || decision.payload["decision"] != "switch" {
        return None;
    }
    let to = decision.payload["to"].as_str()?;
    if events[changed].payload["toInstance"].as_str() != Some(to) || to != current.as_str() {
        return None;
    }
    InstanceId::parse(decision.payload["home"].as_str()?).ok()
}

/// What an account read says of an instance, as the decision needs it.
pub fn observed_from(view: &InstanceView, account: &AccountView) -> Observed {
    if account.runtime.state == "missing" {
        return Observed::ProgramMissing;
    }
    if !account.connected {
        return match account.error.as_deref().filter(|e| !e.is_empty()) {
            Some(error) => Observed::Unavailable(error.to_owned()),
            None => Observed::SignedOut,
        };
    }
    let usage = if view.auth == AuthMethod::ApiKey {
        Usage::NoQuota
    } else if account.windows.is_empty() {
        Usage::Unknown(
            account
                .error
                .clone()
                .filter(|e| !e.is_empty())
                .unwrap_or_else(|| "aucune fenêtre de quota lue".into()),
        )
    } else {
        Usage::Windows {
            windows: account.windows.clone(),
            live: account.live,
        }
    };
    let subscription = account
        .email
        .as_deref()
        .filter(|email| !email.is_empty())
        .map(|email| {
            format!(
                "{}:{}:{}",
                account.provider,
                email.to_ascii_lowercase(),
                account.organization.as_deref().unwrap_or("")
            )
        });
    Observed::Ready {
        driver: view.driver.clone(),
        usage,
        subscription,
    }
}

/// A composer's model is one engine's: another engine starts on its own default.
fn turn_for(mut turn: Turn, from: &str, to: EngineChoice) -> Turn {
    if from != to.id() {
        turn.model = None;
    }
    turn
}

impl HarnessHost {
    /// The policy of this machine, for a window (`harness_quota_fallbacks`).
    pub fn quota_fallbacks(&self) -> Result<termorcharness_rpc::modules::QuotaFallbacks, String> {
        let ready = self.ready_ref()?;
        crate::modules::require(&ready.flags, Flag::QuotaFallback, "relais de quota")?;
        Ok(policy::view(&ready.data_dir))
    }

    /// Replaces the policy, checked whole first; read again before the next dispatch.
    pub fn save_quota_fallbacks(
        &self,
        save: termorcharness_rpc::modules::QuotaFallbacksSave,
    ) -> Result<termorcharness_rpc::modules::QuotaFallbacks, String> {
        let ready = self.ready_ref()?;
        crate::modules::require(&ready.flags, Flag::QuotaFallback, "relais de quota")?;
        policy::save(&ready.data_dir, &save.fallbacks)?;
        Ok(policy::view(&ready.data_dir))
    }

    fn quota_fallback_on(&self) -> bool {
        self.ready_ref()
            .is_ok_and(|ready| ready.flags.on(Flag::QuotaFallback))
    }

    /// Reads the instances of this machine once, then each one asked: its availability,
    /// then its account (signed in, program, quota windows) read now.
    fn observe_instance(
        &self,
        views: &Result<Vec<InstanceView>, String>,
        id: &InstanceId,
    ) -> Observed {
        let views = match views {
            Ok(views) => views,
            Err(error) => return Observed::Unavailable(format!("instances illisibles : {error}")),
        };
        let Some(view) = views.iter().find(|view| &view.id == id) else {
            return Observed::Unknown;
        };
        match &view.availability {
            Availability::Ready => {}
            Availability::Disabled => return Observed::Disabled,
            Availability::Unavailable(reason) => return Observed::Unavailable(reason.clone()),
        }
        let engine = match self.engine_named(&view.driver) {
            Ok(engine) => engine,
            Err(error) => return Observed::Unavailable(error),
        };
        match self.instance_account(engine.provider(), id) {
            Ok(account) => observed_from(view, &account),
            Err(error) => Observed::Unavailable(error),
        }
    }

    /// The decision for `task_id` on `current`, the policy read now.
    fn quota_decision(
        &self,
        task_id: &str,
        current: &InstanceId,
        busy: bool,
        observe: &mut dyn FnMut(&InstanceId) -> Observed,
    ) -> Result<Decision, String> {
        let ready = self.ready_ref()?;
        let events = ready
            .harness
            .journal()
            .task_events(task_id)
            .map_err(|e| e.to_string())?;
        let home = journaled_home(&events, current);
        let policy = policy::read(&ready.data_dir);
        if let PolicyRead::Unreadable(reason) = &policy {
            eprintln!("[termorcharness] {reason}");
        }
        Ok(decide(
            true,
            &policy,
            Standing {
                current,
                home: home.as_ref(),
                busy,
                now_ms: now_ms(),
            },
            observe,
        ))
    }

    /// Journals a decision worth saying. A switch that cannot be journaled does not happen.
    fn journal_decision(
        &self,
        task_id: &str,
        engine: &str,
        decision: &Decision,
    ) -> Result<(), String> {
        if !decision.journaled() {
            return Ok(());
        }
        let harness = &self.ready_ref()?.harness;
        let signer = harness
            .task_engine(task_id)
            .ok()
            .flatten()
            .unwrap_or_else(|| engine.to_owned());
        harness
            .record_engine_fact(task_id, &signer, FACT, decision.payload())
            .map_err(|e| format!("décision de bascule de quota non journalisée : {e}"))
    }

    /// `harness_resume` with the quota fallback: the instance the task would reopen on,
    /// resolved as [`Self::resume`] does, may give way to its fallback (or to the one it
    /// fell back from). The flag off, this is `resume` itself.
    pub fn resume_with_quota_fallback(
        &self,
        task_id: String,
        engine: EngineChoice,
        account: Option<AccountId>,
        instance: Option<InstanceId>,
        turn: Turn,
        workers: bool,
    ) -> Result<TaskView, String> {
        if !self.quota_fallback_on() {
            return self.resume(task_id, engine, account, instance, turn, workers);
        }
        let views = self.provider_instances();
        let mut observe = |id: &InstanceId| self.observe_instance(&views, id);
        self.resume_observed(
            task_id,
            engine,
            account,
            instance,
            turn,
            workers,
            &mut observe,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn resume_with_quota_fallback_keyed(
        &self,
        task_id: String,
        engine: EngineChoice,
        account: Option<AccountId>,
        instance: Option<InstanceId>,
        turn: Turn,
        workers: bool,
        identity: &crate::attachments::RequestIdentity,
    ) -> Result<TaskView, String> {
        if !self.quota_fallback_on() {
            return self.resume_keyed(
                task_id,
                engine,
                account,
                instance,
                turn,
                workers,
                Some(identity),
            );
        }
        let views = self.provider_instances();
        let mut observe = |id: &InstanceId| self.observe_instance(&views, id);
        let (engine, account, instance, turn) =
            self.plan_resume(&task_id, engine, account, instance, turn, &mut observe)?;
        let id = task_id.clone();
        self.resume_keyed(
            task_id,
            engine,
            account,
            instance,
            turn,
            workers,
            Some(identity),
        )
        .inspect_err(|error| self.switch_failed(&id, engine.id(), error))
    }

    /// [`Self::resume_with_quota_fallback`] with the flag on, usage read by `observe`.
    // One argument per thing `resume` takes, and the reading.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn resume_observed(
        &self,
        task_id: String,
        engine: EngineChoice,
        account: Option<AccountId>,
        instance: Option<InstanceId>,
        turn: Turn,
        workers: bool,
        observe: &mut dyn FnMut(&InstanceId) -> Observed,
    ) -> Result<TaskView, String> {
        let (engine, account, instance, turn) =
            self.plan_resume(&task_id, engine, account, instance, turn, observe)?;
        let id = task_id.clone();
        self.resume(task_id, engine, account, instance, turn, workers)
            .inspect_err(|error| self.switch_failed(&id, engine.id(), error))
    }

    /// A switch journaled whose reopening failed before `task.engine_changed`: says so,
    /// so that a later change chosen in the window is never read as this fallback.
    pub(crate) fn switch_failed(&self, task_id: &str, engine: &str, error: &str) {
        let Ok(ready) = self.ready_ref() else {
            return;
        };
        let Ok(events) = ready.harness.journal().task_events(task_id) else {
            return;
        };
        let changed = events.iter().rposition(|e| e.kind == "task.engine_changed");
        let Some(decided) = events.iter().rposition(|e| {
            is_decision(e)
                && matches!(
                    e.payload["decision"].as_str(),
                    Some("switch" | "return" | "failed")
                )
        }) else {
            return;
        };
        if events[decided].payload["decision"] == "failed" {
            return;
        }
        if changed.is_some_and(|changed| changed > decided) {
            return;
        }
        let failed = Decision {
            outcome: Outcome::Stay(format!(
                "la reprise sur l'instance choisie a échoué : {error}"
            )),
            from: match InstanceId::parse(events[decided].payload["from"].as_str().unwrap_or("")) {
                Ok(from) => from,
                Err(_) => return,
            },
            home: None,
            window: None,
            skipped: Vec::new(),
            cause: None,
        };
        let mut payload = failed.payload();
        payload["decision"] = "failed".into();
        payload["to"] = events[decided].payload["to"].clone();
        let signer = ready
            .harness
            .task_engine(task_id)
            .ok()
            .flatten()
            .unwrap_or_else(|| engine.to_owned());
        if let Err(e) = ready
            .harness
            .record_engine_fact(task_id, &signer, FACT, payload)
        {
            eprintln!("[termorcharness] échec de bascule de quota non journalisé : {e}");
        }
    }

    /// What `resume` gets: unchanged, or the fallback's engine and instance (no account:
    /// the instance names it), with the decision journaled first.
    pub(crate) fn plan_resume(
        &self,
        task_id: &str,
        engine: EngineChoice,
        account: Option<AccountId>,
        instance: Option<InstanceId>,
        turn: Turn,
        observe: &mut dyn FnMut(&InstanceId) -> Observed,
    ) -> Result<(EngineChoice, Option<AccountId>, Option<InstanceId>, Turn), String> {
        let harness = &self.ready_ref()?.harness;
        let current =
            crate::sessions::resume_target(harness, task_id, engine, &account, &instance)?;
        // `resume` takes a task closed or never opened here; any other is refused there.
        let busy = self
            .sessions()?
            .get(task_id)
            .is_some_and(|session| session.view().state != TaskState::Closed);
        let decision = self.quota_decision(task_id, &current, busy, observe)?;
        if let Outcome::Switch { to, driver, .. } = &decision.outcome {
            // The same driver is the engine already resolved.
            let target = match driver == engine.id() {
                true => engine,
                false => self.engine_named(driver)?,
            };
            if let Err(error) = self.journal_decision(task_id, engine.id(), &decision) {
                eprintln!("[termorcharness] {error}");
                return Ok((engine, account, instance, turn));
            }
            let turn = turn_for(turn, engine.id(), target);
            return Ok((target, None, Some(to.clone()), turn));
        }
        if let Err(error) = self.journal_decision(task_id, engine.id(), &decision) {
            eprintln!("[termorcharness] {error}");
        }
        Ok((engine, account, instance, turn))
    }

    /// `harness_send` with the quota fallback. An idle session whose instance's quota is
    /// exhausted is closed and reopened on its fallback, as the window switches an
    /// engine, with this turn as its first; otherwise the turn goes as `send` sends it.
    pub fn send_with_quota_fallback(&self, task_id: &str, turn: Turn) -> Result<(), String> {
        if !self.quota_fallback_on() {
            return self.send(task_id, turn);
        }
        let views = self.provider_instances();
        let mut observe = |id: &InstanceId| self.observe_instance(&views, id);
        match self.switch_before_send(task_id, turn, &mut observe)? {
            Some(turn) => self.send(task_id, turn),
            None => Ok(()),
        }
    }

    /// `Some(turn)`: send it as usual. `None`: the task was reopened on its fallback with it.
    pub(crate) fn switch_before_send(
        &self,
        task_id: &str,
        turn: Turn,
        observe: &mut dyn FnMut(&InstanceId) -> Observed,
    ) -> Result<Option<Turn>, String> {
        self.switch_before_send_keyed(task_id, turn, observe, None)
    }

    fn switch_before_send_keyed(
        &self,
        task_id: &str,
        turn: Turn,
        observe: &mut dyn FnMut(&InstanceId) -> Observed,
        identity: Option<&crate::attachments::RequestIdentity>,
    ) -> Result<Option<Turn>, String> {
        let Some(view) = self.sessions()?.get(task_id).map(|s| s.view()) else {
            return Ok(Some(turn));
        };
        let current = InstanceId::parse(&view.instance)?;
        let busy = view.state != TaskState::Idle;
        let decision = self.quota_decision(task_id, &current, busy, observe)?;
        self.apply_to_open_session(task_id, &view, &current, decision, turn, identity)
    }

    /// Applies `decision`, taken for the open session `view` on `current`: a switch closes
    /// it while idle and reopens it on the decided instance with `turn` as its first;
    /// anything else is journaled and gives `turn` back, to send as usual.
    pub(crate) fn apply_to_open_session(
        &self,
        task_id: &str,
        view: &TaskView,
        current: &InstanceId,
        mut decision: Decision,
        turn: Turn,
        identity: Option<&crate::attachments::RequestIdentity>,
    ) -> Result<Option<Turn>, String> {
        let Outcome::Switch { to, driver, .. } = decision.outcome.clone() else {
            if let Err(error) = self.journal_decision(task_id, view.engine, &decision) {
                eprintln!("[termorcharness] {error}");
            }
            return Ok(Some(turn));
        };
        // Checked before the session closes: a switch that cannot reopen does not start,
        // and the turn goes as usual. A session tied to workers first: the window's
        // `workers` choice is not in a send, so it would reopen without their tools.
        let target = self.coordinates_workers(task_id).and_then(|()| {
            let target = self.engine_named(&driver)?;
            self.refuse_during_update(target.id())?;
            self.bind_instance(target, Some(&to), &AccountId::default())?;
            Ok(target)
        });
        let target = match target {
            Ok(target) => target,
            Err(reason) => {
                decision.outcome =
                    Outcome::Stay(format!("{to} ne peut pas reprendre la session : {reason}"));
                if let Err(error) = self.journal_decision(task_id, view.engine, &decision) {
                    eprintln!("[termorcharness] {error}");
                }
                return Ok(Some(turn));
            }
        };
        if !self
            .close_idle_session(task_id, current)
            .map_err(|e| format!("bascule de quota vers {to} : {e}"))?
        {
            return Ok(Some(turn));
        }
        // Right before the reopening, so its `task.engine_changed` follows it.
        self.journal_decision(task_id, view.engine, &decision)
            .map_err(|e| format!("{e} ; la session est fermée, reprends-la"))?;
        let turn = turn_for(turn, view.engine, target);
        self.resume_keyed(task_id.to_owned(), target, None, Some(to.clone()), turn, false, identity)
            .map(drop)
            .inspect_err(|error| self.switch_failed(task_id, view.engine, error))
            .map_err(|error| {
                format!(
                    "bascule de quota vers {to} : la session est fermée et sa reprise a échoué ({error}) ; reprends-la"
                )
            })?;
        Ok(None)
    }

    /// Closes the session of `task_id` while it is idle on `current`, under the sessions
    /// lock (a turn sent meanwhile by another window keeps it), then waits for it to stop.
    /// `false`: it was not idle there, nothing was closed.
    pub(crate) fn close_idle_session(
        &self,
        task_id: &str,
        current: &InstanceId,
    ) -> Result<bool, String> {
        let closed = {
            let sessions = self.sessions()?;
            self.refuse_held(task_id)?;
            match sessions.get(task_id) {
                Some(session)
                    if session.view().state == TaskState::Idle
                        && session.view().instance == current.as_str() =>
                {
                    session.close();
                    true
                }
                _ => false,
            }
        };
        if !closed {
            return Ok(false);
        }
        let deadline = Instant::now() + CLOSE_TIMEOUT;
        while !self
            .sessions()?
            .get(task_id)
            .is_none_or(crate::session::Session::stopped)
        {
            if Instant::now() >= deadline {
                return Err(
                    "la session se ferme encore, renvoie le message dans un instant".into(),
                );
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        Ok(true)
    }

    pub(crate) fn send_with_quota_fallback_keyed(
        &self,
        task_id: &str,
        turn: Turn,
        identity: &crate::attachments::RequestIdentity,
    ) -> Result<(), String> {
        let ready = self.ready_ref()?;
        let queue = crate::session::queue::Queue {
            harness: std::sync::Arc::clone(&ready.harness),
            dir: ready.data_dir.clone(),
        };
        if queue.lookup(task_id, identity)?.is_some() {
            return Ok(());
        }
        if !self.quota_fallback_on() {
            return self.send_keyed(task_id, turn, identity);
        }
        let views = self.provider_instances();
        let mut observe = |id: &InstanceId| self.observe_instance(&views, id);
        match self.switch_before_send_keyed(task_id, turn, &mut observe, Some(identity))? {
            Some(turn) => self.send_keyed(task_id, turn, identity),
            None => Ok(()),
        }
    }

    /// A coordinator's workers are reached through the window's choice, which a send does
    /// not carry: such a session switches only when the window reopens it.
    fn coordinates_workers(&self, task_id: &str) -> Result<(), String> {
        let events = self
            .ready_ref()?
            .harness
            .journal()
            .task_events(task_id)
            .map_err(|e| e.to_string())?;
        let coordinates = events.iter().any(|e| e.kind == "worker.spawned");
        let worker = events
            .iter()
            .find(|e| e.kind == "task.created")
            .is_some_and(|e| !e.payload["worker"].is_null());
        if coordinates || worker {
            return Err("une session liée à des travailleurs ne bascule qu'à sa reprise".into());
        }
        Ok(())
    }
}
