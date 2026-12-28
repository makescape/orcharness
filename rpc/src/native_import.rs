//! A session that goes on in a conversation started outside the harness, in the provider's own
//! CLI on this machine (`nativeImportProtocol`): what `harness_status` declares per provider,
//! the question asked before offering it (`harness_native_import_check`), and the
//! `nativeImport` of a keyed `harness_start`.
//!
//! The client names the conversation by what it read of it: its id and the digest of its file.
//! It never sends a path: the host looks for the conversation in the CLI's own history, and
//! reads there, itself, where it was held and which account owns it. The original is only ever
//! read: the engine goes on in a session of its own, made from a copy the host keeps.
//!
//! Send `nativeImport` only to a host that announces the protocol, for a provider it says
//! `resumable`: an older one ignores the field and would start a new, empty conversation.
use serde::{Deserialize, Serialize};

/// Longest conversation file a host takes in, in bytes.
pub const MAX_SOURCE_BYTES: u64 = 64 * 1024 * 1024;

/// The CLI a conversation comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "snake_case")]
pub enum ImportProvider {
    /// Claude Code (`~/.claude/projects`).
    Claude,
    /// Codex (`~/.codex/sessions`).
    Codex,
}

impl ImportProvider {
    /// Its name on the wire.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Claude => "claude",
            Self::Codex => "codex",
        }
    }
}

/// The conversation to go on in, as the client read it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct NativeImport {
    /// The CLI it was held in.
    pub provider: ImportProvider,
    /// Its id there (`sessionId` of Claude Code, thread id of Codex): a UUID.
    pub external_id: String,
    /// Lowercase hex SHA-256 of the bytes of its file when the client read it. Any change
    /// since, a message added in the CLI included, is a refusal: read it again first.
    pub revision: String,
    /// The account expected, as `harness_native_import_check` answered it. Required by
    /// `harness_start`; optional in the check, which then only compares it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional = nullable))]
    pub account_binding: Option<String>,
}

impl NativeImport {
    /// Checks the form of the request, before anything is looked for.
    pub fn validate(&self) -> Result<(), String> {
        let id = self.external_id.as_bytes();
        let uuid = id.len() == 36
            && id.iter().enumerate().all(|(at, byte)| match at {
                8 | 13 | 18 | 23 => *byte == b'-',
                _ => matches!(byte, b'0'..=b'9' | b'a'..=b'f'),
            });
        if !uuid {
            return Err("nativeImport.externalId must be the conversation's lowercase UUID".into());
        }
        if !is_digest(&self.revision) {
            return Err("nativeImport.revision must be a lowercase hex SHA-256".into());
        }
        if self
            .account_binding
            .as_deref()
            .is_some_and(|b| !is_digest(b))
        {
            return Err("nativeImport.accountBinding must be the one the check answered".into());
        }
        Ok(())
    }
}

fn is_digest(text: &str) -> bool {
    text.len() == 64
        && text
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

/// The additional field of a keyed `harness_start`. The other fields keep their meaning: the
/// message is the first one sent after the imported conversation.
#[derive(Debug, Default, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct StartNativeImport {
    /// `nativeImportProtocol: 1`. Goes on in this conversation, or answers
    /// [`NativeImportStartRefused`] and starts nothing: never a summary in its place.
    #[serde(default)]
    #[cfg_attr(test, ts(optional = nullable))]
    pub native_import: Option<NativeImport>,
}

/// `harness_native_import_check`: whether a start with these fields would go on in the
/// conversation. Reads only: no session, no engine, no request to a model.
#[derive(Debug, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct NativeImportCheck {
    /// The project the session would work in.
    pub repo: String,
    /// The engine it would run on, as for `harness_start`.
    pub engine: String,
    /// Its account, as for `harness_start`.
    #[serde(default)]
    #[cfg_attr(test, ts(optional = nullable))]
    pub account: Option<String>,
    /// Its provider instance, which wins over `account`, as for `harness_start`.
    #[serde(default)]
    #[cfg_attr(test, ts(optional = nullable))]
    pub instance: Option<String>,
    /// The conversation.
    pub native_import: NativeImport,
}

/// The answer to a [`NativeImportCheck`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum NativeImportAnswer {
    /// A start would go on in it, as things stand. `harness_start` checks it all again.
    Ready(NativeImportReady),
    /// A start would be refused.
    Refused(NativeImportRefused),
}

/// What the host found by itself.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct NativeImportReady {
    /// The folder the conversation was held in.
    pub origin: String,
    /// An opaque digest of the account that owns the conversation and is signed in now: no
    /// address, no name. Give it back in `nativeImport.accountBinding`.
    pub account_binding: String,
    /// Size of its file, in bytes.
    pub source_bytes: u64,
}

/// `harness_start` answers this instead of a session when it refuses `nativeImport`. Nothing
/// was started and the idempotency key is free.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct NativeImportStartRefused {
    /// Why.
    pub native_import_refused: NativeImportRefused,
}

/// Why a conversation is not gone on with.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct NativeImportRefused {
    /// For the client.
    pub code: NativeImportRefusal,
    /// For the user, in a sentence.
    pub reason: String,
    /// With `already_adopted`: the session that goes on in it.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub task_id: Option<String>,
}

impl NativeImportRefused {
    /// A refusal that names no session.
    pub fn new(code: NativeImportRefusal, reason: impl Into<String>) -> Self {
        Self {
            code,
            reason: reason.into(),
            task_id: None,
        }
    }
}

/// The reasons of a refusal.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "snake_case")]
pub enum NativeImportRefusal {
    /// This engine cannot go on in a conversation of that provider here.
    EngineUnsupported,
    /// The CLI's history on this machine has no such conversation.
    NotFound,
    /// It is there, but no longer as the client read it.
    SourceChanged,
    /// Its file cannot be taken in: too large, a link, or not a conversation.
    SourceUnreadable,
    /// It was held outside the project of the session.
    OtherProject,
    /// It belongs to another account than the one signed in, or that account changed since
    /// the check.
    OtherAccount,
    /// It does not name its account, or the one signed in cannot be told.
    AccountUnverified,
    /// A session goes on in it already ([`NativeImportRefused::task_id`]).
    AlreadyAdopted,
}

/// What this host can do for one provider.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct NativeImportProvider {
    /// The CLI the conversations come from.
    pub provider: ImportProvider,
    /// Whether a session can go on in one of them. Each conversation is still checked.
    pub resumable: bool,
    /// Why not.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub refused: Option<NativeImportRefused>,
}

impl NativeImportProvider {
    /// A provider whose conversations can be gone on with.
    pub fn resumable(provider: ImportProvider) -> Self {
        Self {
            provider,
            resumable: true,
            refused: None,
        }
    }

    /// A provider whose conversations stay archives here.
    pub fn unsupported(provider: ImportProvider, reason: &str) -> Self {
        Self {
            provider,
            resumable: false,
            refused: Some(NativeImportRefused::new(
                NativeImportRefusal::EngineUnsupported,
                reason,
            )),
        }
    }
}

/// Support announced in `harness_status`. Absent on older hosts.
#[derive(Debug, Default, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct NativeImportCapabilities {
    /// Version 1: `harness_native_import_check`, and `nativeImport` of a keyed `harness_start`.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub native_import_protocol: Option<u32>,
    /// One entry per provider this host knows. A provider without one is not supported.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    #[cfg_attr(test, ts(as = "Option<Vec<NativeImportProvider>>", optional))]
    pub native_import_providers: Vec<NativeImportProvider>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{from_value, json, to_value, Value};

    fn sent() -> Value {
        json!({
            "provider": "claude",
            "externalId": "b5e86387-c62b-4f07-9d59-c199316e9574",
            "revision": "ab".repeat(32),
        })
    }

    #[test]
    fn a_conversation_is_named_by_its_id_and_digest_never_by_a_path() {
        from_value::<NativeImport>(sent())
            .unwrap()
            .validate()
            .unwrap();
        for (field, value) in [
            ("path", json!("/home/me/.claude/projects/x.jsonl")),
            ("origin", json!("/srv/project")),
            ("provider", json!("grok")),
        ] {
            let mut other = sent();
            other[field] = value;
            assert!(from_value::<NativeImport>(other).is_err(), "{field}");
        }
        for (field, value) in [
            ("externalId", "../../etc/passwd"),
            ("externalId", "B5E86387-C62B-4F07-9D59-C199316E9574"),
            ("externalId", "b5e86387-c62b-4f07-9d59-c199316e957"),
            ("revision", "ab"),
            ("accountBinding", "me@example.com"),
        ] {
            let mut other = sent();
            other[field] = json!(value);
            let other = from_value::<NativeImport>(other).unwrap();
            assert!(other.validate().is_err(), "{field} {value}");
        }
    }

    #[test]
    fn a_host_that_supports_nothing_says_nothing() {
        let silent = to_value(NativeImportCapabilities::default()).unwrap();
        assert_eq!(silent, json!({}));
        let said = to_value(NativeImportCapabilities {
            native_import_protocol: Some(1),
            native_import_providers: vec![
                NativeImportProvider::resumable(ImportProvider::Claude),
                NativeImportProvider::unsupported(ImportProvider::Codex, "Why."),
            ],
        })
        .unwrap();
        assert_eq!(
            said,
            json!({ "nativeImportProtocol": 1, "nativeImportProviders": [
                { "provider": "claude", "resumable": true },
                { "provider": "codex", "resumable": false,
                  "refused": { "code": "engine_unsupported", "reason": "Why." } },
            ] })
        );
    }

    #[test]
    fn a_refused_start_is_told_from_a_session() {
        let refused = NativeImportStartRefused {
            native_import_refused: NativeImportRefused {
                task_id: Some("desk-1".into()),
                ..NativeImportRefused::new(NativeImportRefusal::AlreadyAdopted, "Why.")
            },
        };
        assert_eq!(
            to_value(refused).unwrap(),
            json!({ "nativeImportRefused":
                { "code": "already_adopted", "reason": "Why.", "taskId": "desk-1" } })
        );
        let answer = NativeImportAnswer::Refused(NativeImportRefused::new(
            NativeImportRefusal::OtherProject,
            "Why.",
        ));
        assert_eq!(
            to_value(answer).unwrap(),
            json!({ "status": "refused", "code": "other_project", "reason": "Why." })
        );
    }
}
