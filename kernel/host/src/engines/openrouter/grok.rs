//! Direct chat completions on the fixed Grok subscription proxy. The secret
//! authority and the task kernel never share a home or environment.
use super::{
    direct, transport, Connection, Driver, EngineIdentity, Entry, InstanceSpec, TokenReport,
};
use crate::accounts::grok as accounts;
use crate::engines::AccountId;
use crate::model_catalog::openrouter::Model;
use orcharness_kernel_core::engine::{CompactionControl, ContextOptions, Engine, ModelInfo};
use orcharness_kernel_core::engine_env::SecretValue;
use orcharness_kernel_core::permissions::PermissionMode;
use serde_json::Value;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

pub(super) const URL: &str = "https://cli-chat-proxy.grok.com/v1/chat/completions";
// Subscription catalog reported by Grok CLI 1.0.106. A developer API model
// listing includes other products that cannot serve a coding conversation.
const IDS: &[&str] = &["grok-4.7-build-fast", "grok-4.7", "grok-4.6", "grok-4.5"];

pub(in crate::engines) fn entry() -> Entry {
    Entry {
        id: "grok",
        name: "Grok",
        logo: "grok",
        provider: "grok",
        provider_name: "Grok",
        accounts: Some(accounts::book()),
        instances: InstanceSpec {
            home: "grok-home/default",
            borrowed_login: true,
            auth: &[crate::providers::AuthMethod::Subscription],
            env: &[],
            endpoints: &[],
        },
        mode_names: &[],
        usage: TokenReport::PerTurn {
            kind: "engine.grok.usage",
            tokens: "/usage/totalTokens",
        },
        native: false,
        trial: false,
        driver: Driver::Api { connect, models },
        program: None,
    }
}

/// Bind the account once. A named account cannot switch to the borrowed
/// login when it expires, and a damaged default must be reported.
#[derive(Clone)]
pub(super) struct Subscription {
    pub(super) data: PathBuf,
    pub(super) account: AccountId,
}

impl Subscription {
    fn select(identity: &EngineIdentity, data: &Path) -> Result<Self, String> {
        if identity.home.is_some() || !identity.secret_env.is_empty() || identity.endpoint.is_some()
        {
            return Err(
                "Grok requires a subscription account without an API key or endpoint".into(),
            );
        }
        let mut account = identity.account.clone();
        let mut view = accounts::account(data, &account);
        if identity.cli_fallback && account.is_default() && !view.connected && view.error.is_none()
        {
            account = AccountId::cli();
            view = accounts::account(data, &account);
        }
        if let Some(error) = view.error {
            return Err(error);
        }
        if !view.connected {
            return Err("Sign in to Grok with a device code or reconnect the official CLI".into());
        }
        Ok(Self {
            data: data.to_owned(),
            account,
        })
    }

    pub(super) fn access(&self, rejected: Option<&SecretValue>) -> Result<SecretValue, String> {
        accounts::access(&self.data, &self.account, rejected)
    }
}

fn models(identity: &EngineIdentity, data: &Path) -> Result<Vec<ModelInfo>, String> {
    let subscription = Subscription::select(identity, data)?;
    let mut options = accounts::model_options(data, &subscription.account, IDS)?;
    Ok(IDS
        .iter()
        .map(|&id| {
            let entry = options.remove(id).unwrap_or_default();
            ModelInfo {
                resolved_id: None,
                release_date: None,
                context_options: ContextOptions {
                    context_windows: entry.windows,
                    auto_compact: (entry.window > 0).then_some(CompactionControl::History),
                    ..Default::default()
                },
                id: id.into(),
                name: id.into(),
                description: "Grok subscription".into(),
                context_window: (entry.window > 0).then_some(entry.window),
                efforts: entry.efforts,
                default_effort: entry.default_effort,
                fast: None,
                modes: vec![
                    PermissionMode::Plan,
                    PermissionMode::Auto,
                    PermissionMode::Full,
                ],
            }
        })
        .collect())
}

fn connect(at: Connection<'_>) -> Result<Box<dyn Engine>, String> {
    let subscription = Subscription::select(at.identity, at.data_dir)?;
    let service = direct::Service {
        target: transport::Target::https(URL.into(), "Grok".into()),
        id: "grok",
        engine: "orcharness-grok",
        prefix: "",
        omit_unknown_output: true,
        cache_hints: false,
    };
    // A session opens without the settings of its models rather than not at all.
    let options =
        accounts::model_options(at.data_dir, &subscription.account, IDS).unwrap_or_default();
    let models = IDS
        .iter()
        .map(|&id| Model {
            id: id.into(),
            name: id.into(),
            context: options.get(id).map_or(0, |entry| entry.window),
            output: 0,
            images: false,
        })
        .collect();
    Ok(Box::new(
        direct::Direct::new(
            service,
            transport::Authorization::Grok(subscription),
            models,
            at.capabilities,
            at.rules.as_deref(),
            at.notes.as_deref(),
        )?
        .with_grok_options(options),
    ))
}

/// The public CLI proxy headers documented by xAI and used in Hermes'
/// hermes_cli/auth_xai.py. Keep them out of arbitrary compatible endpoints.
pub(super) fn headers(
    request: reqwest::RequestBuilder,
    model: &str,
    conversation: &str,
) -> Result<reqwest::RequestBuilder, String> {
    if !IDS.contains(&model) {
        return Err("The requested model is not in the Grok subscription catalog".into());
    }
    Ok(request
        .header("X-XAI-Token-Auth", "xai-grok-cli")
        .header("x-authenticateresponse", "authenticate-response")
        .header("x-grok-client-mode", "headless")
        .header("x-grok-client-version", accounts::CLI_VERSION)
        .header("x-grok-client-identifier", "grok-shell")
        .header("x-grok-conv-id", conversation)
        .header("x-grok-model-override", model)
        .header(reqwest::header::ACCEPT, "text/event-stream"))
}

/// Keep the length of a possible credential prefix for each field assembled
/// by Response::chunk. The prefix table avoids copying access tokens and
/// rescanning a long credential on each byte of a fragmented stream.
pub(super) struct EchoGuard<'a> {
    key: &'a str,
    fallback: Vec<usize>,
    prefixes: BTreeMap<(&'static str, u64), usize>,
}

impl<'a> EchoGuard<'a> {
    pub(super) fn new(key: &'a SecretValue) -> Self {
        let key = key.expose();
        let mut guard = Self {
            key,
            fallback: vec![0; key.len()],
            prefixes: BTreeMap::new(),
        };
        for (i, byte) in key.bytes().enumerate().skip(1) {
            guard.fallback[i] = guard.advance(guard.fallback[i - 1], byte);
        }
        guard
    }

    fn advance(&self, mut matched: usize, byte: u8) -> usize {
        while matched != 0 && self.key.as_bytes()[matched] != byte {
            matched = self.fallback[matched - 1];
        }
        matched + usize::from(self.key.as_bytes()[matched] == byte)
    }

    fn observe(&mut self, field: &'static str, index: u64, value: &Value) -> Result<(), String> {
        let Some(text) = value.as_str() else {
            return Ok(());
        };
        let slot = (field, index);
        let mut matched = self.prefixes.remove(&slot).unwrap_or_default();
        for byte in text.bytes() {
            matched = self.advance(matched, byte);
            if matched == self.key.len() {
                return Err(Self::DISCARD.into());
            }
        }
        if matched != 0 {
            self.prefixes.insert(slot, matched);
        }
        Ok(())
    }

    const DISCARD: &'static str = "Grok returned credential data. The response was discarded.";

    fn contains_key(&self, value: &Value) -> bool {
        match value {
            Value::String(s) => s.contains(self.key),
            Value::Array(values) => values.iter().any(|v| self.contains_key(v)),
            Value::Object(map) => map
                .iter()
                .any(|(k, v)| k.contains(self.key) || self.contains_key(v)),
            _ => false,
        }
    }

    /// Delay publishing a text delta if the next one could complete a secret.
    /// Tool calls and reasoning details only become visible at the end.
    pub(super) fn hold(&mut self, chunk: &Value) -> Result<bool, String> {
        if self.key.is_empty() || self.contains_key(chunk) {
            return Err(Self::DISCARD.into());
        }
        let delta = &chunk["choices"][0]["delta"];
        for field in ["content", "reasoning"] {
            self.observe(field, 0, &delta[field])?;
        }
        if let Some(calls) = delta["tool_calls"].as_array() {
            for call in calls {
                let i = call["index"].as_u64().unwrap_or_default();
                self.observe("id", i, &call["id"])?;
                for field in ["name", "arguments"] {
                    self.observe(field, i, &call["function"][field])?;
                }
            }
        }
        if let Some(details) = delta["reasoning_details"].as_array() {
            for item in details {
                let i = item["index"].as_u64().unwrap_or_default();
                for field in ["text", "data", "summary"] {
                    self.observe(field, i, &item[field])?;
                }
            }
        }
        Ok(self.prefixes.contains_key(&("content", 0))
            || self.prefixes.contains_key(&("reasoning", 0)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn fragmented_tool_arguments_are_checked_on_their_own_stream() {
        let key = SecretValue::new("abcabcabc123".into());
        let mut guard = EchoGuard::new(&key);
        let tool = |index: u8, arguments: &str| {
            json!({"choices":[{"delta":{
                "tool_calls":[{"index":index,"function":{"arguments":arguments}}]
            }}]})
        };
        assert_eq!(guard.hold(&tool(2, "abcabcabcabc")), Ok(false));
        assert_eq!(guard.hold(&tool(1, "123")), Ok(false));
        assert_eq!(
            guard.hold(&tool(2, "123")),
            Err(EchoGuard::DISCARD.to_owned())
        );
    }
}
