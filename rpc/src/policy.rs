//! The rules an organization sets on a machine (`policyProtocol`), and the audit log they may ask
//! for (`auditProtocol`).
//!
//! The rules are one file of the administrator, outside every setting and variable. Each engine
//! reads it when it starts and compares it again before every turn, on the values that turn would
//! really run with. A refusal is an ordinary error whose text starts with `policy:{key}: `, where
//! `{key}` is the key of the file that refuses, or `invalid`, `changed` or `audit`.
use serde::de::{DeserializeSeed, Error, MapAccess, SeqAccess, Visitor};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Number, Value};
use std::collections::BTreeMap;
use std::fmt;

/// The version of the rules this build enforces and announces.
pub const POLICY_PROTOCOL: u32 = 1;
/// The version of the audit log this build writes and serves.
pub const AUDIT_PROTOCOL: u32 = 1;
/// The most lines one `harness_audit` answers.
pub const AUDIT_PAGE: usize = 500;

/// The rules in `harness_status`. Absent from an older engine, which enforces none: a client on a
/// machine that has rules must not use it.
#[derive(Debug, Default, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct PolicyCapabilities {
    /// Version 1 enforces the rules of this machine and serves `harness_policy`.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub policy_protocol: Option<u32>,
    /// Where the rules stand now.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub policy_state: Option<PolicyState>,
    /// SHA-256 of the file this engine applies, in lowercase hexadecimal. Absent without one.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub policy_digest: Option<String>,
    /// Version 1 keeps the audit log when the rules ask for it, and serves `harness_audit` and
    /// `harness_audit_note`.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub audit_protocol: Option<u32>,
}

/// Where the rules of a machine stand for the engine that answers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub enum PolicyState {
    /// No file: nothing is imposed.
    None,
    /// The rules read when the engine started are the file's, and hold.
    Applied,
    /// The file is there and cannot be used: no turn starts.
    Invalid,
    /// The file is no longer the one read when the engine started: no turn starts until the
    /// engine does again.
    Changed,
}

/// An engine and how it signs in, as `engines` names them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub enum PolicyEngine {
    /// Claude Code on an account.
    #[serde(rename = "claude")]
    Claude,
    /// Codex on an account.
    #[serde(rename = "codex")]
    Codex,
    /// Grok on an account.
    #[serde(rename = "grok")]
    Grok,
    /// OpenCode, which chooses its providers itself.
    #[serde(rename = "opencode")]
    Opencode,
    /// Claude Code billed to an Anthropic API key.
    #[serde(rename = "claude:api")]
    ClaudeApi,
    /// Claude Code through OpenRouter.
    #[serde(rename = "claude:openrouter")]
    ClaudeOpenrouter,
}

impl PolicyEngine {
    /// Every value `engines` takes.
    pub const ALL: [Self; 6] = [
        Self::Claude,
        Self::Codex,
        Self::Grok,
        Self::Opencode,
        Self::ClaudeApi,
        Self::ClaudeOpenrouter,
    ];

    /// As the file writes it.
    pub fn name(self) -> &'static str {
        match self {
            Self::Claude => "claude",
            Self::Codex => "codex",
            Self::Grok => "grok",
            Self::Opencode => "opencode",
            Self::ClaudeApi => "claude:api",
            Self::ClaudeOpenrouter => "claude:openrouter",
        }
    }

    /// The value the file writes `name`.
    pub fn parse(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|engine| engine.name() == name)
    }
}

/// The widest permission mode, from the narrowest.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub enum PolicyMode {
    /// Reads only.
    Plan,
    /// Works in the sandbox and asks for the rest.
    Auto,
    /// Full access (YOLO).
    Full,
}

impl PolicyMode {
    /// As the file and the wire write it.
    pub fn name(self) -> &'static str {
        match self {
            Self::Plan => "plan",
            Self::Auto => "auto",
            Self::Full => "full",
        }
    }

    /// The mode the file writes `name`.
    pub fn parse(name: &str) -> Option<Self> {
        [Self::Plan, Self::Auto, Self::Full]
            .into_iter()
            .find(|mode| mode.name() == name)
    }
}

/// What a command may reach, and with it the web search of the engines.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub enum PolicyNetwork {
    /// As without a rule: cards, or Claude Code's own judgement in Auto.
    Cards,
    /// The public package registries alone, and no web.
    Registries,
    /// Nothing.
    None,
}

/// What a rule closes: the one value `remote` and `updates` take.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub enum PolicyOff {
    /// Closed.
    Off,
}

/// An MCP server the rules allow, started or reached as they describe it. Never the value of a
/// variable: only the names are told.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct PolicyServer {
    /// The program, by its absolute path, and its arguments.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub command: Option<Vec<String>>,
    /// The address, for a remote server.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub url: Option<String>,
    /// The names of the only variables it gets.
    pub environment: Vec<String>,
}

/// How long the audit log is kept.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct PolicyAudit {
    /// Days, 30 to 1095.
    pub retention_days: u32,
}

/// The rules as an engine applies them. A key that is absent leaves its choice to the user.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct PolicyRules {
    /// The engines that may run, each with how it signs in.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub engines: Option<Vec<PolicyEngine>>,
    /// The widest mode.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub max_mode: Option<PolicyMode>,
    /// What a command may reach.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub network: Option<PolicyNetwork>,
    /// `false`: no Docker, no command outside the sandbox, none of the user's `hooks.json`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub host_commands: Option<bool>,
    /// The MCP servers a session may have, by name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub mcp: Option<BTreeMap<String, PolicyServer>>,
    /// Paired devices, links and the control over MCP. The client applies it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub remote: Option<PolicyOff>,
    /// The updates of the application and of its engines. The client applies it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub updates: Option<PolicyOff>,
    /// The audit log is kept.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub audit: Option<PolicyAudit>,
}

/// What is wrong with the file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct PolicyProblem {
    /// The key at fault (`engines`, `mcp.tool.command`), or `file` for the file itself.
    pub key: String,
    /// One sentence, without the value of a variable.
    pub reason: String,
}

/// Where the audit log stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub enum AuditState {
    /// It is written.
    Open,
    /// Past 80 % of its limit: it still is.
    NearlyFull,
    /// It could not be written, or reached its limit: no turn starts.
    Closed,
}

/// The audit log in `harness_policy`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct AuditStatus {
    /// Where it stands.
    pub state: AuditState,
    /// What it holds.
    pub bytes: u64,
    /// What it may hold.
    pub limit_bytes: u64,
    /// Why it is closed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub reason: Option<String>,
}

/// `harness_policy`, without parameters: the rules this engine applies.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct PolicyView {
    /// Where the rules stand now.
    pub state: PolicyState,
    /// Who sets them, by the name the file gives.
    pub organization: Option<String>,
    /// SHA-256 of the file this engine read when it started.
    pub digest: Option<String>,
    /// Those rules, `null` without a usable file.
    pub rules: Option<PolicyRules>,
    /// What is wrong, when `state` is `invalid`.
    pub problem: Option<PolicyProblem>,
    /// The audit log, when the rules ask for one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub audit: Option<AuditStatus>,
}

/// Who asked for an action, as the client that sends it says. An engine cannot check it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub enum AuditActor {
    /// The user, at this machine.
    #[default]
    User,
    /// A paired device or a link.
    Device,
    /// Another program, through the client's control over MCP.
    Mcp,
    /// Nobody just now: a schedule, a goal, a background command that ended.
    Schedule,
}

impl AuditActor {
    /// As the log writes it.
    pub fn name(self) -> &'static str {
        match self {
            Self::User => "user",
            Self::Device => "device",
            Self::Mcp => "mcp",
            Self::Schedule => "schedule",
        }
    }

    /// `actor` of a request; absent, the user.
    pub fn of(params: &Value) -> Result<Self, String> {
        match params.get("actor") {
            None | Some(Value::Null) => Ok(Self::User),
            Some(actor) => serde_json::from_value(actor.clone())
                .map_err(|_| "`actor` is user, device, mcp or schedule".into()),
        }
    }
}

/// `actor` of `harness_start`, `harness_resume`, `harness_send`, `harness_send_fresh` and
/// `harness_answer`: who the audit log names.
#[derive(Debug, Clone, Copy, Default, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct AuditedBy {
    /// Absent: the user. An older engine ignores it.
    #[serde(default)]
    #[cfg_attr(test, ts(optional))]
    pub actor: Option<AuditActor>,
}

/// What a client does by itself and tells the log (`harness_audit_note`): no other action has a
/// name here.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub enum AuditNoteEvent {
    /// It asks whether a newer version exists.
    UpdateChecked,
    /// It installs one.
    UpdateInstalled,
    /// It lets other devices in.
    AccessOpened,
    /// It no longer does.
    AccessClosed,
    /// It invites a device.
    AccessInvited,
    /// It takes back the access of one.
    AccessRevoked,
    /// It shares a link to a session.
    LinkShared,
    /// It writes an export of the log.
    LogExported,
}

impl AuditNoteEvent {
    /// Every one of them.
    pub const ALL: [Self; 8] = [
        Self::UpdateChecked,
        Self::UpdateInstalled,
        Self::AccessOpened,
        Self::AccessClosed,
        Self::AccessInvited,
        Self::AccessRevoked,
        Self::LinkShared,
        Self::LogExported,
    ];

    /// As the log writes it.
    pub fn name(self) -> &'static str {
        match self {
            Self::UpdateChecked => "update.checked",
            Self::UpdateInstalled => "update.installed",
            Self::AccessOpened => "access.opened",
            Self::AccessClosed => "access.closed",
            Self::AccessInvited => "access.invited",
            Self::AccessRevoked => "access.revoked",
            Self::LinkShared => "link.shared",
            Self::LogExported => "log.exported",
        }
    }
}

/// What a note may say beside its event.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AuditNoteDetail {
    /// The version of an update. Written without what follows a `+`, and as `other` when it is no
    /// version.
    #[serde(default)]
    #[cfg_attr(test, ts(optional))]
    pub version: Option<String>,
    /// How many lines an export holds.
    #[serde(default)]
    #[cfg_attr(test, ts(optional))]
    pub lines: Option<u64>,
}

/// `harness_audit_note`: one action of the client, written before it happens. Answers `null`, and
/// writes nothing where the rules ask for no log. An error starts with `policy:`: the log did not
/// take it, and an action that widens anything must not happen.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AuditNote {
    /// What the client is about to do.
    pub event: AuditNoteEvent,
    /// What it says of it.
    #[serde(default)]
    #[cfg_attr(test, ts(optional))]
    pub detail: Option<AuditNoteDetail>,
    /// Who asked for it; absent, the user.
    #[serde(default)]
    #[cfg_attr(test, ts(optional))]
    pub actor: Option<AuditActor>,
}

/// `harness_audit`: a page of the audit log.
#[derive(Debug, Clone, Default, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AuditQuery {
    /// The lines before this one; absent, the last ones.
    #[serde(default)]
    #[cfg_attr(test, ts(optional))]
    pub before_seq: Option<u64>,
    /// At most this many, 1 to 500; absent, 500.
    #[serde(default)]
    #[cfg_attr(test, ts(optional))]
    pub limit: Option<usize>,
}

/// A page of the log, its lines from the oldest. Each is the exact text of the file, without its
/// end of line: what an export must keep, byte for byte.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct AuditPage {
    /// JSON objects ([`AuditLine`]), as text.
    pub lines: Vec<String>,
    /// Older lines remain.
    pub has_more: bool,
}

/// One line of the log, for a client that shows it.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct AuditLine {
    /// Its number, one more than the line before.
    pub seq: u64,
    /// Unix time in milliseconds.
    pub ts_ms: u64,
    /// Drawn at random for this log: never the name of the machine.
    pub machine: String,
    /// The system account.
    pub user: String,
    /// Who asked.
    pub actor: String,
    /// What happened (`turn.started`, `card.decided`…).
    pub event: String,
    /// The session, when there is one.
    pub session: Option<String>,
    /// Its turn, when there is one.
    pub turn: Option<u64>,
    /// The last folder of the project, never its path.
    pub project: Option<String>,
    /// Words, numbers and yes or no, never a text.
    #[cfg_attr(test, ts(type = "Record<string, string | number | boolean>"))]
    pub detail: Map<String, Value>,
    /// SHA-256 of the rules in force.
    pub policy: String,
    /// `hash` of the line before, across files; 64 zeros for the first of all.
    pub prev: String,
    /// SHA-256 of this line's own text up to `,"hash"`.
    pub hash: String,
}

/// The last line of an exported log, after its lines and in the same file: what makes a removed
/// end visible.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AuditExportEnd {
    /// The version of this format, 1.
    pub export: u32,
    /// How many lines come before this one.
    pub lines: u64,
    /// `seq` of the first of them.
    pub first_seq: u64,
    /// `seq` of the last of them.
    pub last_seq: u64,
    /// `hash` of the last of them.
    pub head: String,
}

/// The JSON of `bytes`, refused when an object names a key twice: two readers could otherwise
/// keep a different one.
pub fn strict_json(bytes: &[u8]) -> Result<Value, String> {
    let mut reader = serde_json::Deserializer::from_slice(bytes);
    let value = Strict.deserialize(&mut reader);
    value
        .and_then(|value| reader.end().map(|()| value))
        .map_err(|error| error.to_string())
}

#[derive(Clone, Copy)]
struct Strict;

impl<'de> DeserializeSeed<'de> for Strict {
    type Value = Value;

    fn deserialize<D: serde::Deserializer<'de>>(self, reader: D) -> Result<Value, D::Error> {
        reader.deserialize_any(self)
    }
}

impl<'de> Visitor<'de> for Strict {
    type Value = Value;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a JSON value")
    }

    fn visit_unit<E>(self) -> Result<Value, E> {
        Ok(Value::Null)
    }

    fn visit_bool<E>(self, value: bool) -> Result<Value, E> {
        Ok(Value::Bool(value))
    }

    fn visit_i64<E>(self, value: i64) -> Result<Value, E> {
        Ok(Value::Number(value.into()))
    }

    fn visit_u64<E>(self, value: u64) -> Result<Value, E> {
        Ok(Value::Number(value.into()))
    }

    fn visit_f64<E: Error>(self, value: f64) -> Result<Value, E> {
        Number::from_f64(value)
            .map(Value::Number)
            .ok_or_else(|| E::custom("not a number"))
    }

    fn visit_str<E>(self, value: &str) -> Result<Value, E> {
        Ok(Value::String(value.to_owned()))
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut items: A) -> Result<Value, A::Error> {
        let mut all = Vec::new();
        while let Some(item) = items.next_element_seed(self)? {
            all.push(item);
        }
        Ok(Value::Array(all))
    }

    fn visit_map<A: MapAccess<'de>>(self, mut entries: A) -> Result<Value, A::Error> {
        let mut all = Map::new();
        while let Some(key) = entries.next_key::<String>()? {
            if all.contains_key(&key) {
                return Err(A::Error::custom(format!("the key {key:?} is there twice")));
            }
            let value = entries.next_value_seed(self)?;
            all.insert(key, value);
        }
        Ok(Value::Object(all))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_key_named_twice_is_no_json_wherever_it_is() {
        let same = br#"{"a": [1, -2, 1.5, null, true, {"b": "c"}]}"#;
        assert_eq!(
            strict_json(same).unwrap(),
            json!({"a": [1, -2, 1.5, null, true, {"b": "c"}]})
        );
        for twice in [
            r#"{"a": 1, "a": 1}"#,
            r#"{"mcp": {"t": {}, "t": {}}}"#,
            r#"[{"a": {"b": 1, "b": 2}}]"#,
        ] {
            let error = strict_json(twice.as_bytes()).unwrap_err();
            assert!(error.contains("there twice"), "{twice}: {error}");
        }
        for broken in ["", "{", "{} {}", "{\"a\": }", "nul"] {
            assert!(strict_json(broken.as_bytes()).is_err(), "{broken}");
        }
    }

    #[test]
    fn the_names_of_the_file_are_those_of_the_wire() {
        for engine in PolicyEngine::ALL {
            assert_eq!(json!(engine), engine.name());
            assert_eq!(PolicyEngine::parse(engine.name()), Some(engine));
        }
        for mode in [PolicyMode::Plan, PolicyMode::Auto, PolicyMode::Full] {
            assert_eq!(json!(mode), mode.name());
        }
        assert!(PolicyMode::Plan < PolicyMode::Auto && PolicyMode::Auto < PolicyMode::Full);
        for actor in ["user", "device", "mcp", "schedule"] {
            assert_eq!(
                AuditActor::of(&json!({"actor": actor})).unwrap().name(),
                actor
            );
        }
        assert_eq!(AuditActor::of(&json!({})).unwrap(), AuditActor::User);
        assert!(AuditActor::of(&json!({"actor": "someone"})).is_err());
    }
}
