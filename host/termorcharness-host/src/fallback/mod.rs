//! RETIRED(wp6): the quota fallback (`quota.fallback`) is deleted. No dispatch switches a
//! task to another instance and no relay answers a refused turn. What stays is what files
//! of other packages still name, until WP6 removes them and this module:
//!
//! - the handlers of `harness_quota_fallbacks` and `harness_quota_fallbacks_save`
//!   ([`policy`]), behind the flag;
//! - the send and resume entry points of `rpc.rs`, now plain [`HarnessHost::send`] and
//!   [`HarnessHost::resume`];
//! - [`journaled_home`], read by `sessions.rs` for journals that recorded a fallback;
//! - [`relay::Signals`], held by `mail.rs`.
pub(crate) mod policy;
pub(crate) mod relay;

pub use policy::{Policy, PolicyRead, MAX_FALLBACKS, POLICY_FILE};

use crate::attachments::Turn;
use crate::engines::{AccountId, EngineChoice};
use crate::providers::InstanceId;
use crate::session::TaskView;
use crate::HarnessHost;
use termorcharness_core::flags::Flag;
use termorcharness_store::journal::Event;

/// `engine.<engine>.quota_fallback`: the kind of a decision an older journal holds.
pub const FACT: &str = "quota_fallback";

fn is_decision(event: &Event) -> bool {
    event
        .kind
        .strip_prefix("engine.")
        .and_then(|rest| rest.split_once('.'))
        .is_some_and(|(_, what)| what == FACT)
}

/// RETIRED(wp6): the instance a task fell back from, when it runs on that fallback now:
/// its last `task.engine_changed` came right after a `switch` decision, to `current`. A
/// switch whose reopening failed, a later change by the window, or a return, end the chain.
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

impl HarnessHost {
    /// RETIRED(wp6): the policy file of this machine, for a window (`harness_quota_fallbacks`).
    pub fn quota_fallbacks(&self) -> Result<termorcharness_rpc::modules::QuotaFallbacks, String> {
        let ready = self.ready_ref()?;
        crate::modules::require(&ready.flags, Flag::QuotaFallback, "relais de quota")?;
        Ok(policy::view(&ready.data_dir))
    }

    /// RETIRED(wp6): replaces the policy file, checked whole first. Nothing applies it.
    pub fn save_quota_fallbacks(
        &self,
        save: termorcharness_rpc::modules::QuotaFallbacksSave,
    ) -> Result<termorcharness_rpc::modules::QuotaFallbacks, String> {
        let ready = self.ready_ref()?;
        crate::modules::require(&ready.flags, Flag::QuotaFallback, "relais de quota")?;
        policy::save(&ready.data_dir, &save.fallbacks)?;
        Ok(policy::view(&ready.data_dir))
    }

    /// RETIRED(wp6): `harness_resume`, now [`Self::resume`] itself.
    pub fn resume_with_quota_fallback(
        &self,
        task_id: String,
        engine: EngineChoice,
        account: Option<AccountId>,
        instance: Option<InstanceId>,
        turn: Turn,
        workers: bool,
    ) -> Result<TaskView, String> {
        self.resume(task_id, engine, account, instance, turn, workers)
    }

    /// RETIRED(wp6): keyed `harness_resume`, now [`Self::resume_keyed`] itself.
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
        self.resume_keyed(
            task_id,
            engine,
            account,
            instance,
            turn,
            workers,
            Some(identity),
        )
    }

    /// RETIRED(wp6): `harness_send`, now [`Self::send`] itself.
    pub fn send_with_quota_fallback(&self, task_id: &str, turn: Turn) -> Result<(), String> {
        self.send(task_id, turn)
    }

    /// RETIRED(wp6): keyed `harness_send`, now [`Self::send_keyed`] itself.
    pub(crate) fn send_with_quota_fallback_keyed(
        &self,
        task_id: &str,
        turn: Turn,
        identity: &crate::attachments::RequestIdentity,
    ) -> Result<(), String> {
        self.send_keyed(task_id, turn, identity)
    }
}
