//! Secret broker (flag `secrets.broker`, experimental, off by default): code of a
//! cell calls an HTTPS service under an identity declared on this machine, and the
//! harness adds the identity's credential to the request. The value never reaches
//! the kernel process, its argv or environment, the journal, a card or an error.
//!
//! Path of a call, the same as `termorcharness.mcp`'s: `termorcharness.service(...)` in the kernel
//! sends the host call [`METHOD`]; [`super::host`] journals it (`host.call`), checks
//! it here before any card ([`Broker::prepare`]: flag, identities file, identity,
//! URL, host, headers, sizes, credential present), then asks the policy. The call is
//! an exit ([`crate::taint::EXITS`]): every call takes its own card that cannot be
//! grouped, in every permission mode (`PermissionMode::apply` never lifts it). Once
//! allowed, [`Broker::call`] reads the value from the machine's vault ([`SecretStore`],
//! the same as the instances' API keys), sends the request, refuses a redirect, masks
//! the value in every form in the answer, and journals `secret.call` (identity, host,
//! method, path, status, sizes), never the value.
//!
//! - [`identities`] reads `secret-identities.json`
//! - [`request`] holds the call and its checks, pure
//! - [`send`] is the network edge, bounded in time and size
mod identities;
mod request;
mod send;
#[cfg(test)]
mod tests;

use super::host::TurnHandler;
use crate::engine_env::SecretValue;
use crate::flags::Flag;
use crate::permissions::{PermissionRequest, RequestKind, SecretRequest};
use crate::secret_values::{Hit, SecretValues};
use crate::taint::TaintSource;
use serde_json::{json, Map, Value};
use std::path::Path;
use std::time::Duration;
use termorcharness_mcp::Tls;

pub use identities::{Identities, Identity, FILE};
pub use request::Call;

/// The host method of `termorcharness.service(...)`.
pub const METHOD: &str = "secret.call";
/// The journal event of each call that got past its checks.
pub const EVENT: &str = "secret.call";
const MAX_JOURNAL_PATH: usize = 512;

/// Where the identities' values live: the machine's vault (OS keychain, else private
/// files), given by the host. Implementations never put a value in an error or `Debug`.
pub trait SecretStore: Send + Sync + std::fmt::Debug {
    /// The value under `reference`; `None` when there is none.
    fn get(&self, reference: &str) -> Result<Option<SecretValue>, String>;
    /// Whether a value is under `reference`, without reading it.
    fn contains(&self, reference: &str) -> Result<bool, String>;
}

/// The vault reference of identity `name`'s value: `secret-identity-<name>`.
pub fn reference(name: &str) -> String {
    format!("secret-identity-{name}")
}

/// Bounds of one call.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    /// Connecting, TLS, sending and reading the whole answer.
    pub timeout: Duration,
    pub request_body: usize,
    pub response_body: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            timeout: Duration::from_secs(30),
            request_body: 1024 * 1024,
            response_body: 1024 * 1024,
        }
    }
}

/// What the broker needs of the harness.
pub struct Broker<'a> {
    pub data_dir: &'a Path,
    pub enabled: bool,
    pub store: Option<&'a dyn SecretStore>,
    pub tls: &'a Tls,
    pub limits: Limits,
}

/// An allowed call's answer: for the kernel, for the journal, and what was masked in it.
#[derive(Debug)]
pub struct Outcome {
    pub value: Value,
    pub journal: Value,
    pub masked: Vec<Hit>,
    /// The credential sent, masked for the rest of the task under [`Outcome::source`]
    /// once its answer reached the kernel: a later cell that rebuilds it from a form the
    /// answer's masking could not see prints it masked. Never journaled.
    pub credential: SecretValue,
    pub source: String,
}

/// A call that failed once checked: why, and what the journal keeps of it.
#[derive(Debug)]
pub struct Refusal {
    pub reason: String,
    pub journal: Value,
}

impl Broker<'_> {
    /// What is checked before a card. A refusal here asks nobody, with one exception:
    /// a call that lacks nothing but its identity's stored value goes to its card, which
    /// asks the human for it (`Some`); allowed without one, [`Self::call`] refuses it.
    pub fn precheck(&self, params: &Value) -> Result<Option<SecretRequest>, String> {
        let (_, identity, stored) = self.checked(params)?;
        Ok((!stored).then(|| SecretRequest {
            identity: identity.name.clone(),
            hosts: identity.hosts.iter().map(ToString::to_string).collect(),
        }))
    }

    /// Everything a call needs before it is sent, its stored value included.
    pub fn prepare(&self, params: &Value) -> Result<(Call, Identity), String> {
        let (call, identity, stored) = self.checked(params)?;
        match stored {
            true => Ok((call, identity)),
            false => Err(missing(&identity.name)),
        }
    }

    /// The call and its identity, checked, and whether the vault holds its value.
    fn checked(&self, params: &Value) -> Result<(Call, Identity, bool), String> {
        if !self.enabled {
            return Err(format!(
                "termorcharness.service is off on this machine: it needs the flag {}",
                Flag::SecretsBroker.name()
            ));
        }
        let identities = Identities::read(self.data_dir)?;
        let call = request::parse(params, &self.limits)?;
        let identity = identities.get(&call.identity).cloned().ok_or_else(|| {
            let names = identities.names();
            if names.is_empty() {
                format!(
                    "identity `{}` is not declared: this machine declares none",
                    call.identity
                )
            } else {
                format!(
                    "identity `{}` is not declared: declared identities are {}",
                    call.identity,
                    names.join(", ")
                )
            }
        })?;
        request::check(&call, &identity)?;
        let stored = self
            .store()?
            .contains(&reference(&identity.name))
            .map_err(|e| unreadable(&identity.name, &e))?;
        Ok((call, identity, stored))
    }

    fn store(&self) -> Result<&dyn SecretStore, String> {
        self.store
            .ok_or_else(|| "this harness has no vault for identities' credentials".to_owned())
    }

    /// The call itself, once its card was allowed: checked again (the file may have
    /// changed meanwhile), sent, and its answer masked.
    pub fn call(&self, params: &Value) -> Result<Outcome, Refusal> {
        let early = |reason: String| Refusal {
            reason,
            journal: Value::Null,
        };
        let (call, identity) = self.prepare(params).map_err(early)?;
        let mut journal = summary(&call);
        let refused = |reason: String, mut journal: Value| {
            journal["ok"] = json!(false);
            journal["error"] = json!(reason);
            Refusal { reason, journal }
        };
        let secret = match self.store().and_then(|store| {
            store
                .get(&reference(&identity.name))
                .map_err(|e| unreadable(&identity.name, &e))
        }) {
            // A value the masking cannot see would come back in the clear: never sent.
            Ok(Some(secret))
                if secret.expose().chars().count()
                    < crate::secret_values::forms::MIN_FORM_CHARS =>
            {
                let reason = format!(
                    "the credential of identity `{}` is too short to be masked in answers: the user stores a longer one",
                    identity.name
                );
                return Err(refused(reason, journal));
            }
            Ok(Some(secret)) => secret,
            Ok(None) => return Err(refused(missing(&identity.name), journal)),
            Err(reason) => return Err(refused(reason, journal)),
        };
        let line = match identity.header.render(&identity.name, secret.expose()) {
            Ok(line) => line,
            Err(reason) => return Err(refused(reason, journal)),
        };
        let mut head = request::head(&call, &line).into_bytes();
        drop(line);
        let sent = send::send(
            &call.host.name,
            call.host.port,
            call.method,
            &head,
            call.body.as_deref().map(str::as_bytes),
            self.tls,
            &self.limits,
        );
        // Best effort: the credential's copy in the head goes before the answer is read.
        head.fill(0);
        let source = format!("identity {}", identity.name);
        let masker = SecretValues::new(&[(source.clone(), vec![secret.expose().to_owned()])]);
        let reply = match sent {
            Ok(reply) => reply,
            Err(send::Failure::Timeout) => {
                let reason = format!(
                    "no complete answer from {} within {} s",
                    call.host,
                    self.limits.timeout.as_secs_f32()
                );
                return Err(refused(reason, journal));
            }
            Err(send::Failure::TooLarge) => {
                let reason = format!(
                    "the answer of {} is over {} bytes: ask for less (pagination, fewer fields)",
                    call.host, self.limits.response_body
                );
                return Err(refused(reason, journal));
            }
            Err(send::Failure::Other(why)) => {
                let reason = format!("{} {}: {why}", call.method, call.host);
                let reason = masker.mask(&reason).map_or(reason, |(masked, _)| masked);
                return Err(refused(reason, journal));
            }
        };
        journal["status"] = json!(reply.status);
        journal["responseBytes"] = json!(reply.body.len());
        if (300..400).contains(&reply.status) && reply.status != 304 {
            let reason = format!(
                "{} answered with a redirect ({}): redirects are not followed; call the final https:// URL if its host is declared for `{}`",
                call.host, reply.status, identity.name
            );
            return Err(refused(reason, journal));
        }
        let mut headers = Map::new();
        for (name, value) in &reply.headers {
            headers.insert(name.to_ascii_lowercase(), json!(value));
        }
        let mut value = json!({
            "identity": identity.name,
            "status": reply.status,
            "headers": headers,
            "text": String::from_utf8_lossy(&reply.body),
            "bytes": reply.body.len(),
        });
        let masked = masker.mask_value(&mut value);
        journal["ok"] = json!(true);
        if !masked.is_empty() {
            journal["masked"] = json!(true);
        }
        Ok(Outcome {
            value,
            journal,
            masked,
            credential: secret,
            source,
        })
    }
}

/// What the journal keeps of a call: never a header value or the body.
fn summary(call: &Call) -> Value {
    let path: String = call.path.chars().take(MAX_JOURNAL_PATH).collect();
    json!({
        "identity": call.identity,
        "host": call.host.to_string(),
        "method": call.method,
        "path": path,
        "requestBytes": call.body.as_ref().map_or(0, String::len),
    })
}

fn missing(name: &str) -> String {
    format!(
        "identity `{name}` has no credential stored on this machine: the user stores it under {}",
        reference(name)
    )
}

fn unreadable(name: &str, why: &str) -> String {
    format!("the credential of identity `{name}` is unreadable: {why}")
}

impl super::Harness {
    /// The optional helpers of a task's kernel: `termorcharness.service` only while the flag is
    /// on, so that off, the `termorcharness` object is the one kernels always had.
    pub(super) fn kernel_helpers(&self) -> Vec<String> {
        if self.config.flags.on(Flag::SecretsBroker) {
            vec![termorcharness_kernel::HELPER_SERVICE.to_owned()]
        } else {
            Vec::new()
        }
    }

    /// For the card of `request`: the value it also asks the human for, when it is a
    /// service call whose identity has none stored. `None` for every other request, with
    /// the flag off, and for a call that would be refused anyway.
    pub(super) fn secret_request(&self, request: &PermissionRequest) -> Option<SecretRequest> {
        if request.kind != RequestKind::HostCall
            || request.name != METHOD
            || !self.config.flags.on(Flag::SecretsBroker)
        {
            return None;
        }
        self.secret_broker().precheck(&request.input).ok().flatten()
    }

    pub(super) fn secret_broker(&self) -> Broker<'_> {
        Broker {
            data_dir: &self.config.data_dir,
            enabled: self.config.flags.on(Flag::SecretsBroker),
            store: self.config.secret_store.as_deref(),
            tls: &self.config.mcp_tls,
            limits: Limits::default(),
        }
    }
}

impl TurnHandler<'_> {
    /// `termorcharness.service(...)` once its card was allowed: the answer for the kernel and
    /// its summary for `host.result`. `secret.call` is journaled for every call sent
    /// or refused after its checks; a value found in the answer taints the task.
    pub(super) fn secret_call(&mut self, params: &Value) -> Result<(Value, Value), String> {
        let harness = self.harness;
        match harness.secret_broker().call(params) {
            Ok(outcome) => {
                for hit in &outcome.masked {
                    self.taint(TaintSource::masked("host.result", Some(METHOD), hit));
                }
                // Its answer is in the kernel now: the value is masked from here on, in
                // this cell's output and, once the cell ends, for the rest of the task.
                let value = outcome.credential.expose().to_owned();
                if self.secrets.provide(&outcome.source, value) {
                    self.use_values();
                }
                self.record(EVENT, outcome.journal.clone());
                Ok((outcome.value, outcome.journal))
            }
            Err(refusal) => {
                if !refusal.journal.is_null() {
                    self.record(EVENT, refusal.journal);
                }
                Err(refusal.reason)
            }
        }
    }

    /// Before the card: a call that cannot go is refused without asking anybody.
    /// A missing value alone is not a refusal here: the card asks for it.
    pub(super) fn secret_precheck(&self, params: &Value) -> Result<(), String> {
        self.harness.secret_broker().precheck(params).map(drop)
    }
}
