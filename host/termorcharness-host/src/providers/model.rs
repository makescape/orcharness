//! What an instance is: an id, its driver (an entry of `ENGINES`), a name, where its
//! identity lives (`Home`), how it signs in, and whether sessions may start on it.
use serde::{Deserialize, Serialize};
use std::fmt;
use std::path::{Component, Path, PathBuf};

const MAX_ID: usize = 64;
/// Suffix of the instance a driver borrows from the machine's own CLI login.
pub const BORROWED_SUFFIX: &str = "cli";

/// An instance's id: the driver's id for its default instance (`claude`), else
/// `<driver>-<slug>`. Lowercase ASCII letters, digits and `-`, starting with a letter:
/// it becomes a lock key, a journal field and part of nothing on disk.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct InstanceId(String);

impl InstanceId {
    pub fn parse(value: &str) -> Result<Self, String> {
        let valid = !value.is_empty()
            && value.len() <= MAX_ID
            && value.as_bytes()[0].is_ascii_lowercase()
            && value
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
        if valid {
            Ok(Self(value.to_owned()))
        } else {
            Err(format!("identifiant d’instance invalide : {value:?}"))
        }
    }

    /// The default instance of `driver`: its own id, with no entry needed in the file.
    pub fn default_of(driver: &str) -> Self {
        Self(driver.to_owned())
    }

    /// `<driver>-<suffix>`: a driver id and an account id or slug, both already of
    /// these characters, so the result always parses again.
    pub fn of(driver: &str, suffix: &str) -> Self {
        Self(format!("{driver}-{suffix}"))
    }

    /// The instance on the machine's own CLI login of `driver` (`claude-cli`).
    pub fn borrowed_of(driver: &str) -> Self {
        Self::of(driver, BORROWED_SUFFIX)
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl TryFrom<String> for InstanceId {
    type Error = String;
    fn try_from(value: String) -> Result<Self, String> {
        Self::parse(&value)
    }
}

impl From<InstanceId> for String {
    fn from(id: InstanceId) -> Self {
        id.0
    }
}

impl fmt::Display for InstanceId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Where an instance's identity lives.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Home {
    /// A folder of the data directory, made and erased by termorcharness: relative, below it.
    Managed(String),
    /// The machine's own CLI login: termorcharness uses it, never signs it in or out, never
    /// erases it.
    Borrowed,
}

impl Home {
    /// The folder of a managed home, refused if it would leave the data directory.
    pub fn managed_dir(&self, data_dir: &Path) -> Result<Option<PathBuf>, String> {
        let Self::Managed(relative) = self else {
            return Ok(None);
        };
        let path = Path::new(relative);
        let below = !relative.is_empty()
            && path
                .components()
                .all(|component| matches!(component, Component::Normal(_)));
        if !below {
            return Err(format!(
                "dossier d’instance invalide : {relative:?} sort des données de termorcharness"
            ));
        }
        Ok(Some(data_dir.join(path)))
    }
}

pub use termorcharness_rpc::providers::{AuthMethod, Endpoint};

/// An environment variable of an instance: a literal, or a reference to a secret of
/// the machine's vault. Never a value of a secret in the file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EnvVar {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub secret: Option<String>,
}

/// An instance as `providers.json` keeps it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Instance {
    pub driver: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    pub home: Home,
    pub auth: AuthMethod,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub environment: Vec<EnvVar>,
    #[serde(default = "enabled")]
    pub enabled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created_at_ms: Option<i64>,
    /// The account id it had before instances (`claude-accounts/<id>`), by which old
    /// journals and sessions name it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub legacy_account: Option<String>,
    /// For an instance billed to the API; absent from an older one: its driver's direct
    /// endpoint.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub endpoint: Option<Endpoint>,
    /// Never written by termorcharness. For the drivers of termorcharness's own endpoints, an entry naming
    /// an address of its own is unavailable: they only send to their constants. For the
    /// OpenAI-compatible driver (`super::declarative`), the HTTPS address it calls.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_url: Option<serde_json::Value>,
    /// The wire protocol of a declarative instance (`openai-chat`); read only for the
    /// OpenAI-compatible driver (`super::declarative`), ignored by the others as before.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub protocol: Option<String>,
    /// The models of a declarative instance: a list, or `"discover"`. Kept as read, so
    /// a malformed one leaves the instance listed unavailable with its reason.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub models: Option<serde_json::Value>,
}

fn enabled() -> bool {
    true
}

pub use termorcharness_rpc::providers::Availability;

/// An instance as the window sees it: no secret, no path of the machine.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct InstanceView {
    pub id: InstanceId,
    pub driver: String,
    /// `None`: the window names it (its driver's provider, « Compte du CLI »).
    pub label: Option<String>,
    pub auth: AuthMethod,
    pub borrowed: bool,
    /// The default instance of its driver: it cannot be removed, only renamed or disabled.
    pub default: bool,
    pub availability: Availability,
    pub created_at_ms: Option<i64>,
    pub legacy_account: Option<String>,
    /// Signed in to the same account as this earlier instance of its driver (the
    /// borrowed login first): the window hides it wherever it is chosen. Absent otherwise.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub duplicate_of: Option<InstanceId>,
    /// Where an instance billed to the API sends its requests; `null` for the others.
    pub endpoint: Option<Endpoint>,
    /// The HTTPS address a declarative instance calls (`providers.declarative`), as its
    /// entry writes it. Absent for every other instance.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub base_url: Option<String>,
}
