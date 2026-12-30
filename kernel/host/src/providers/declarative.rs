//! Declarative provider instances (flag `providers.declarative`, experimental): one
//! compiled driver, [`DRIVER`], for OpenAI-compatible HTTPS endpoints, so that adding a
//! provider of that family is an entry of `providers.json`, never code:
//!
//! ```json
//! "openai-compatible-groq": {
//!   "driver": "openai-compatible", "label": "Groq", "auth": "api-key",
//!   "home": { "managed": "instances/openai-compatible-groq" },
//!   "environment": [{ "name": "OPENAI_COMPATIBLE_API_KEY",
//!                     "secret": "provider-env-openai-compatible-groq-openai_compatible_api_key" }],
//!   "baseUrl": "https://api.groq.com/openai/v1", "protocol": "openai-chat",
//!   "models": [{ "id": "llama-3.3-70b-versatile", "contextTokens": 131072 }]
//! }
//! ```
//!
//! The engine is the OpenRouter direct engine on the instance's address
//! (`engines::compatible_engine`): same transport, same tool loop, same limits. HTTPS
//! only, checked here and enforced again by the client; no redirect is followed. The
//! key lives in the machine's vault like any instance's, is masked in the task and
//! taints it when masked. An instance sets an identity only: sandbox, permission modes
//! and `engine_env` are those of every kernel-isolated engine.
//!
//! Whatever is wrong (flag off, malformed entry, an address that is not https, a missing
//! key) leaves the instance listed unavailable with its reason, never on another identity.
use super::model::{Instance, InstanceId};
use super::store;
use crate::engines::{self, ApiTarget, Connection, EngineChoice, EngineIdentity};
use crate::model_catalog::openrouter::Model;
use orcharness_kernel_core::engine::{Engine, ModelInfo};
use orcharness_kernel_core::engine_env::SecretValue;
use orcharness_kernel_core::flags::{Flag, Flags, FLAGS_ENV};
use orcharness_kernel_core::permissions::PermissionMode;
use serde_json::Value;
use std::io::Read;
use std::path::Path;
use std::time::Duration;

/// The driver id of the declarative instances, in `providers.json` and the journal.
pub const DRIVER: &str = "openai-compatible";
/// The variable its key is kept under: always a reference to the vault.
pub const KEY_VAR: &str = "OPENAI_COMPATIBLE_API_KEY";
/// The only protocol of phase 1: `POST <baseUrl>/chat/completions`, streamed (SSE), tools.
pub const PROTOCOL: &str = "openai-chat";
/// What `models` says to read the list from `GET <baseUrl>/models` with the key.
pub const DISCOVER: &str = "discover";

const OFF: &str = "declarative instance: the flag providers.declarative is off on this machine";
const MAX_URL: usize = 2048;
const MAX_MODELS: usize = 256;
const MAX_MODEL_ID: usize = 256;
const MAX_NAME: usize = 128;
const DISCOVERY_TIMEOUT: Duration = Duration::from_secs(20);
const MAX_DISCOVERY_BYTES: u64 = 4 * 1024 * 1024;

/// Whether `engine` is the declarative driver.
pub(super) fn is(engine: EngineChoice) -> bool {
    engine.id() == DRIVER
}

/// The flag as the machine says it now (`flags.json`, `ORCHARNESS_KERNEL_FLAGS`): applied without a
/// restart. Flags that cannot be read count as off, with their reason.
pub(crate) fn flag_on(data_dir: &Path) -> Result<(), String> {
    let env = std::env::var(FLAGS_ENV).ok();
    match Flags::load(data_dir, env.as_deref(), &[]) {
        Ok(flags) if flags.on(Flag::ProvidersDeclarative) => Ok(()),
        Ok(_) => Err(OFF.into()),
        Err(e) => Err(format!(
            "declarative instance: flags unreadable ({e}), providers.declarative taken as off"
        )),
    }
}

/// Adds the declarative driver to the registry the window reads (`harness_engines`)
/// while the flag is on; off, the list stays what it was.
pub(crate) fn describe(data_dir: &Path, engines: &mut Value) -> Result<(), String> {
    if flag_on(data_dir).is_err() {
        return Ok(());
    }
    let entry = serde_json::to_value(&*engines::DECLARATIVE).map_err(|e| e.to_string())?;
    engines
        .as_array_mut()
        .ok_or("engine registry unreadable")?
        .push(entry);
    Ok(())
}

impl crate::HarnessHost {
    /// The engine a window's call names: [`EngineChoice::parse`], plus this driver while
    /// its flag is on. Off, the name is refused with the words it always got.
    pub(crate) fn engine_named(&self, name: &str) -> Result<EngineChoice, String> {
        EngineChoice::parse(name).or_else(|refused| match self.ready_ref() {
            Ok(ready) if name == DRIVER => {
                EngineChoice::parse_on(name, &ready.data_dir).map_err(|_| refused)
            }
            _ => Err(refused),
        })
    }
}

/// A model an instance declares, or one its endpoint listed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct DeclaredModel {
    pub release_date: Option<String>,
    pub id: String,
    pub name: Option<String>,
    pub context: Option<u64>,
    pub output: Option<u64>,
    pub images: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Models {
    Listed(Vec<DeclaredModel>),
    Discover,
}

/// A declarative instance, checked: where it sends, under which name, which models.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Declared {
    /// Its label, or the driver's name: how errors and the catalog name it.
    pub name: String,
    pub chat_url: String,
    pub models_url: String,
    pub models: Models,
}

/// What makes a declarative entry usable, beyond what every API-key instance checks
/// (`env::check`, `endpoint::of`): its address, protocol and models.
pub(super) fn check(instance: &Instance) -> Result<Declared, String> {
    if instance.endpoint.is_some() {
        return Err(
            "declarative instance: no orcharness endpoint (endpoint), its address is baseUrl"
                .into(),
        );
    }
    let base = base_url(instance.base_url.as_ref())?;
    match instance.protocol.as_deref() {
        Some(PROTOCOL) => {}
        Some(other) => {
            return Err(format!(
                "declarative instance: unknown protocol {other:?} (only {PROTOCOL:?} is supported)"
            ))
        }
        None => {
            return Err(format!(
                "declarative instance: protocol missing ({PROTOCOL:?})"
            ))
        }
    }
    let models = models_of(instance.models.as_ref())?;
    let name = instance
        .label
        .as_deref()
        .map(str::trim)
        .filter(|label| !label.is_empty())
        .unwrap_or("the OpenAI-compatible endpoint")
        .to_owned();
    Ok(Declared {
        name,
        chat_url: format!("{base}/chat/completions"),
        models_url: format!("{base}/models"),
        models,
    })
}

/// The base address, without a trailing `/`: https, a host, no credentials, no query
/// or fragment. Anything else is refused, never rewritten into something that works.
fn base_url(value: Option<&Value>) -> Result<String, String> {
    let text = match value {
        None => return Err("declarative instance: address missing (baseUrl)".into()),
        Some(Value::String(text)) => text.as_str(),
        Some(_) => return Err("declarative instance: baseUrl is not an address".into()),
    };
    if text.len() > MAX_URL || text.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err("declarative instance: invalid baseUrl".into());
    }
    let url = reqwest::Url::parse(text)
        .map_err(|e| format!("declarative instance: baseUrl unreadable ({e})"))?;
    if url.scheme() != "https" {
        return Err(format!(
            "declarative instance: baseUrl in {}:// refused, orcharness only sends a key over https://",
            url.scheme()
        ));
    }
    if url.host_str().is_none_or(str::is_empty) {
        return Err("declarative instance: baseUrl without a host".into());
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err(
            "declarative instance: baseUrl carries no credentials, the key goes in the vault"
                .into(),
        );
    }
    if url.query().is_some() || url.fragment().is_some() {
        return Err("declarative instance: baseUrl without query or fragment".into());
    }
    Ok(url.as_str().trim_end_matches('/').to_owned())
}

fn model_id(value: Option<&Value>) -> Result<String, String> {
    let id = value
        .and_then(Value::as_str)
        .ok_or("model without an identifier (id)")?;
    if id.is_empty()
        || id.len() > MAX_MODEL_ID
        || id.chars().any(|c| c.is_whitespace() || c.is_control())
    {
        return Err(format!("invalid model identifier: {id:?}"));
    }
    Ok(id.to_owned())
}

fn models_of(value: Option<&Value>) -> Result<Models, String> {
    let fail = |reason: String| format!("declarative instance: {reason}");
    let list = match value {
        None => return Err(fail(format!("models missing (a list, or {DISCOVER:?})"))),
        Some(Value::String(word)) if word == DISCOVER => return Ok(Models::Discover),
        Some(Value::Array(list)) => list,
        Some(_) => return Err(fail(format!("models is a list of models, or {DISCOVER:?}"))),
    };
    if list.is_empty() || list.len() > MAX_MODELS {
        return Err(fail(format!("1 to {MAX_MODELS} declared models")));
    }
    let mut models: Vec<DeclaredModel> = Vec::new();
    for entry in list {
        let fields = entry
            .as_object()
            .ok_or_else(|| fail("a model is an object".into()))?;
        if let Some(unknown) = fields.keys().find(|key| {
            !["id", "name", "contextTokens", "maxOutputTokens", "images"].contains(&key.as_str())
        }) {
            return Err(fail(format!("unknown model field: {unknown:?}")));
        }
        let id = model_id(fields.get("id")).map_err(fail)?;
        let positive = |key: &str| -> Result<Option<u64>, String> {
            match fields.get(key) {
                None => Ok(None),
                Some(value) => value
                    .as_u64()
                    .filter(|n| *n > 0)
                    .map(Some)
                    .ok_or_else(|| fail(format!("{key} of {id}: a positive integer"))),
            }
        };
        let name = match fields.get("name") {
            None => None,
            Some(Value::String(name))
                if !name.trim().is_empty()
                    && name.chars().count() <= MAX_NAME
                    && !name.chars().any(char::is_control) =>
            {
                Some(name.trim().to_owned())
            }
            Some(_) => return Err(fail(format!("invalid name of model {id}"))),
        };
        let images = match fields.get("images") {
            None => false,
            Some(Value::Bool(images)) => *images,
            Some(_) => return Err(fail(format!("images of {id}: true or false"))),
        };
        let model = DeclaredModel {
            release_date: None,
            name,
            context: positive("contextTokens")?,
            output: positive("maxOutputTokens")?,
            images,
            id,
        };
        if models.iter().any(|known| known.id == model.id) {
            return Err(fail(format!("model {} declared twice", model.id)));
        }
        models.push(model);
    }
    Ok(Models::Listed(models))
}

/// The models of `declared`: its list, or what its endpoint lists now with `key`. A
/// failure is an error with its reason, never an invented list.
fn resolve(declared: &Declared, key: &SecretValue) -> Result<Vec<DeclaredModel>, String> {
    match &declared.models {
        Models::Listed(models) => Ok(models.clone()),
        Models::Discover => discover(&declared.models_url, true, &declared.name, key),
    }
}

/// `GET <baseUrl>/models`, the OpenAI shape (`{"data": [{"id": …}]}`). `https` is false
/// only for the loopback mocks of the tests. The key goes in the header only, never in
/// an error; no redirect is followed.
fn discover(
    url: &str,
    https: bool,
    name: &str,
    key: &SecretValue,
) -> Result<Vec<DeclaredModel>, String> {
    let client = reqwest::blocking::Client::builder()
        .user_agent("orcharness-desktop")
        .https_only(https)
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(DISCOVERY_TIMEOUT)
        .timeout(DISCOVERY_TIMEOUT)
        .build()
        .map_err(|_| "HTTPS client unavailable".to_owned())?;
    let response = client
        .get(url)
        .bearer_auth(key.expose())
        .send()
        .map_err(|_| format!("{name} unreachable or answer timed out"))?;
    let status = response.status();
    if status == reqwest::StatusCode::UNAUTHORIZED || status == reqwest::StatusCode::FORBIDDEN {
        return Err(format!("key refused by {name} (HTTP {})", status.as_u16()));
    }
    if !status.is_success() {
        return Err(format!("{name} answered HTTP {}", status.as_u16()));
    }
    let mut bytes = Vec::new();
    response
        .take(MAX_DISCOVERY_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| format!("model list of {name} interrupted"))?;
    if bytes.len() as u64 > MAX_DISCOVERY_BYTES {
        return Err(format!("model list of {name} too long"));
    }
    let answer: Value =
        serde_json::from_slice(&bytes).map_err(|_| format!("model list of {name} unreadable"))?;
    let data = answer["data"]
        .as_array()
        .ok_or_else(|| format!("model list of {name} without data"))?;
    let mut models: Vec<DeclaredModel> = Vec::new();
    for entry in data {
        // An entry without a usable id is left out, never guessed.
        let Ok(id) = model_id(entry.get("id")) else {
            continue;
        };
        if models.iter().any(|known| known.id == id) {
            continue;
        }
        models.push(DeclaredModel {
            release_date: crate::model_catalog::created_date(entry),
            id,
            name: None,
            context: None,
            output: None,
            images: false,
        });
        if models.len() == MAX_MODELS {
            break;
        }
    }
    if models.is_empty() {
        return Err(format!("{name} lists no model"));
    }
    Ok(models)
}

fn info(declared: &Declared, model: &DeclaredModel) -> ModelInfo {
    let description = match model.context {
        Some(tokens) => format!("Via {} · context {} k", declared.name, tokens / 1000),
        None => format!("Via {}", declared.name),
    };
    ModelInfo {
        input_modalities: Vec::new(),
        resolved_id: None,
        release_date: model.release_date.clone(),
        context_options: Default::default(),
        context_window: model.context,
        id: model.id.clone(),
        name: model.name.clone().unwrap_or_else(|| model.id.clone()),
        description,
        efforts: Vec::new(),
        default_effort: None,
        fast: None,
        // Those of every kernel-isolated API engine (OpenRouter's): the instance sets no right.
        modes: vec![
            PermissionMode::Plan,
            PermissionMode::Auto,
            PermissionMode::Full,
        ],
    }
}

fn engine_model(model: &DeclaredModel) -> Model {
    let context = model.context.unwrap_or(0);
    // 0: not declared, the request leaves the output limit to the endpoint.
    let output = match (model.output, model.context) {
        (Some(output), Some(context)) => output.min(context),
        (Some(output), None) => output,
        (None, _) => 0,
    };
    Model {
        id: model.id.clone(),
        name: model.name.clone().unwrap_or_else(|| model.id.clone()),
        context,
        output,
        images: model.images,
    }
}

/// The declarative instance a bound identity runs on, checked again now (the file may
/// have changed since the session was bound), and its key. Its id is the identity's
/// account: an API-key instance runs under its own id (`launch::bind_entry`).
fn bound(identity: &EngineIdentity, data_dir: &Path) -> Result<(Declared, SecretValue), String> {
    let id = InstanceId::parse(identity.account.as_str())?;
    let engine = EngineChoice::declarative();
    let book = store::load(data_dir)?;
    let entry = super::launch::entry_of(&book, engine, &id)?;
    super::launch::require_ready(data_dir, engine, &id, &entry)?;
    let home = entry.home.managed_dir(data_dir)?;
    if identity.home.is_none() || identity.home != home {
        return Err(format!("instance {id}: its folder does not match"));
    }
    if identity.endpoint.is_some() || identity.secret_env.names() != [KEY_VAR] {
        return Err(format!(
            "instance {id}: a connection with its own key ({KEY_VAR}) is required"
        ));
    }
    let key = identity
        .secret_env
        .values()
        .next()
        .ok_or_else(|| format!("instance {id}: key missing"))?
        .clone();
    Ok((check(&entry)?, key))
}

/// The catalog of a declarative instance (`Driver::Api::models`): its declared models,
/// or those its endpoint lists with its key.
pub(crate) fn models(identity: &EngineIdentity, data_dir: &Path) -> Result<Vec<ModelInfo>, String> {
    let (declared, key) = bound(identity, data_dir)?;
    Ok(resolve(&declared, &key)?
        .iter()
        .map(|model| info(&declared, model))
        .collect())
}

/// Connects a declarative instance (`Driver::Api::connect`). The flag must be on both
/// for the harness (as the task journals it) and on the machine now.
pub(crate) fn connect(at: Connection<'_>) -> Result<Box<dyn Engine>, String> {
    if !at.flags.on(Flag::ProvidersDeclarative) {
        return Err(format!(
            "{OFF} for this harness (turned on since it opened? restart orcharness)"
        ));
    }
    let (declared, key) = bound(at.identity, at.data_dir)?;
    let models = resolve(&declared, &key)?;
    engines::compatible_engine(
        ApiTarget::https(declared.chat_url.clone(), declared.name.clone()),
        key,
        models.iter().map(engine_model).collect(),
        at.capabilities,
        at.rules.as_deref(),
        at.notes.as_deref(),
    )
}

#[cfg(test)]
mod tests;
