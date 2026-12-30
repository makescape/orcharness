//! The rules of this machine's organization as the host serves them (`harness_policy`,
//! `harness_audit`, `harness_audit_note`), and as it asks them before it keeps a message. The rules, their check and the
//! audit log are the core's (`harness::org`): a turn is checked again there, on its own engine.
use crate::engines::{EngineChoice, EngineIdentity};
use crate::providers::{AuthMethod, Bound, Endpoint};
use crate::HarnessHost;
use orcharness_kernel_core::org_policy::Connection;
use orcharness_kernel_core::permissions::PermissionMode;
use orcharness_kernel_core::Harness;
use orcharness_rpc::policy::{
    AuditActor, AuditNote, AuditQuery, PolicyCapabilities, AUDIT_PROTOCOL, POLICY_PROTOCOL,
};
use serde::Deserialize;
use serde_json::Value;

/// What `harness_status` says: rules that cannot be used leave the host available, for the threads
/// to be read and the cause to be shown.
pub(crate) fn capabilities(harness: &Harness) -> PolicyCapabilities {
    let policy = harness.org_policy();
    PolicyCapabilities {
        policy_protocol: Some(POLICY_PROTOCOL),
        policy_state: Some(policy.state()),
        policy_digest: policy.digest().map(str::to_owned),
        audit_protocol: cfg!(unix).then_some(AUDIT_PROTOCOL),
    }
}

/// How an instance billed to an API is paid, by where its requests go.
fn keyed(endpoint: Option<Endpoint>) -> Connection {
    match endpoint {
        Some(Endpoint::Openrouter) => Connection::Openrouter,
        _ => Connection::Api,
    }
}

impl Bound {
    /// How its engine would be paid, before it is connected: the engine says it again then.
    pub(crate) fn connection(&self) -> Connection {
        match self.entry.auth {
            // OpenCode's own providers are its login.
            AuthMethod::Subscription | AuthMethod::AgentProviders => Connection::Account,
            AuthMethod::ApiKey => keyed(self.entry.endpoint),
        }
    }
}

impl EngineIdentity {
    /// [`Bound::connection`], of an identity already read.
    pub(crate) fn connection(&self) -> Connection {
        match self.secret_env.is_empty() && self.endpoint.is_none() {
            true => Connection::Account,
            false => keyed(self.endpoint),
        }
    }
}

impl HarnessHost {
    /// Whether a message of `task_id` may be kept: its next turn would run on `engine` as `bound`
    /// pays it, in `mode`, or in the task's own when the message names none.
    pub(crate) fn admit_org(
        &self,
        task_id: &str,
        engine: EngineChoice,
        bound: &Bound,
        mode: Option<PermissionMode>,
    ) -> Result<(), String> {
        let harness = &self.ready_ref()?.harness;
        let said = |error: orcharness_kernel_core::HarnessError| error.to_string();
        // Without rules nothing below is read: neither the journal nor the provider's settings.
        if harness.org_policy().rules().is_none() {
            return harness.org_policy().ready().map_err(String::from);
        }
        let mode = match mode {
            Some(mode) => mode,
            None => harness.task_permission_mode(task_id).map_err(said)?,
        };
        harness
            .admit_org_start(task_id, engine.id(), bound.connection(), mode)
            .map_err(said)
    }

    /// [`Self::admit_org`] for a session that is open, on the engine it runs now.
    pub(crate) fn admit_org_open(
        &self,
        view: &crate::session::TaskView,
        mode: Option<PermissionMode>,
    ) -> Result<(), String> {
        let ready = self.ready_ref()?;
        let policy = ready.harness.org_policy();
        if policy.rules().is_none() {
            return policy.ready().map_err(String::from);
        }
        let engine = EngineChoice::parse_on(view.engine, &ready.data_dir)?;
        let instance = crate::providers::InstanceId::parse(&view.instance)?;
        let account = crate::engines::AccountId::default();
        let bound = self.bind_instance_read_only(engine, Some(&instance), &account)?;
        self.admit_org(&view.task_id, engine, &bound, mode)
    }
}

/// Who the client says asks, for the audit log, before anything else of the request is read.
pub(crate) fn note_actor(host: &HarnessHost, method: &str, params: &Value) -> Result<(), String> {
    let subject = match method {
        "harness_start" | "harness_resume" | "harness_send" | "harness_send_fresh" => "taskId",
        "harness_answer" => "cardId",
        _ => return Ok(()),
    };
    let actor = AuditActor::of(params)?;
    if let (Ok(ready), Some(subject)) = (host.ready_ref(), params[subject].as_str()) {
        match method {
            "harness_answer" => ready.harness.answered_by(subject, actor),
            _ => ready.harness.asked_by(subject, actor),
        }
    }
    Ok(())
}

pub(crate) fn rpc(host: &HarnessHost, method: &str, params: &Value) -> Result<Value, String> {
    let harness = &host.ready_ref()?.harness;
    let answer = match method {
        "harness_policy" => serde_json::to_value(harness.org_view()),
        "harness_audit" => {
            let query = AuditQuery::deserialize(params).map_err(crate::rpc::invalid_params)?;
            let page = harness
                .audit_page(&query)
                .map_err(|error| error.to_string())?;
            serde_json::to_value(page)
        }
        "harness_audit_note" => {
            let note = AuditNote::deserialize(params).map_err(crate::rpc::invalid_params)?;
            harness
                .audit_note(&note)
                .map_err(|error| error.to_string())?;
            Ok(Value::Null)
        }
        _ => return Err("unknown method".into()),
    };
    answer.map_err(|error| error.to_string())
}

#[cfg(all(test, unix))]
mod tests;
