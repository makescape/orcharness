//! Public model catalogs, local first. These describe models, never account access
//! or permission to execute them. Keys and account-specific responses do not enter
//! this cache. The official OpenRouter document stays separate from models.dev.
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex};

mod online;
pub(crate) mod openrouter;
#[cfg(test)]
mod tests;
mod view;

const DAY_MS: i64 = 86_400_000;
const MAX_BYTES: u64 = 32 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
/// Provider for model catalog metadata cached by the host.
pub enum Source {
    /// Model and pricing metadata from models.dev.
    ModelsDev,
    /// OpenRouter model catalog and supported request parameters.
    OpenRouter,
}

impl Source {
    fn file(self) -> &'static str {
        match self {
            Self::ModelsDev => "models-dev.json",
            Self::OpenRouter => "openrouter.json",
        }
    }

    fn url(self) -> &'static str {
        match self {
            Self::ModelsDev => "https://models.dev/api.json?type=all",
            Self::OpenRouter => "https://openrouter.ai/api/v1/models",
        }
    }

    fn embedded(self) -> &'static str {
        match self {
            Self::ModelsDev => include_str!("models-dev.json"),
            Self::OpenRouter => include_str!("openrouter.json"),
        }
    }

    fn validate(self, value: &Value) -> Result<(), String> {
        let valid = match self {
            Self::ModelsDev => value.as_object().is_some_and(|providers| {
                !providers.is_empty()
                    && providers.iter().all(|(id, p)| {
                        p["id"].as_str() == Some(id)
                            && p["models"].as_object().is_some_and(|models| {
                                models.iter().all(|(id, m)| {
                                    m["id"].as_str() == Some(id) && m["name"].is_string()
                                })
                            })
                    })
            }),
            Self::OpenRouter => value["data"].as_array().is_some_and(|models| {
                !models.is_empty()
                    && models
                        .iter()
                        .all(|m| m["id"].is_string() && m["name"].is_string())
                    && openrouter::models(value).is_ok()
            }),
        };
        if valid {
            Ok(())
        } else {
            Err(format!("catalog {} invalid or empty", self.file()))
        }
    }
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Cached {
    source: String,
    checked_at_ms: i64,
    fetched_at_ms: i64,
    etag: Option<String>,
    error: Option<String>,
    document: Value,
}

struct State {
    cached: Cached,
    document: Arc<Value>,
    refreshing: bool,
    needs_save: bool,
}

type Key = (PathBuf, Source);
static KNOWN: LazyLock<Mutex<HashMap<Key, State>>> = LazyLock::new(Mutex::default);

fn path(data_dir: &Path, source: Source) -> PathBuf {
    data_dir.join("model-catalog").join(source.file())
}

fn load(data_dir: &Path, source: Source) -> State {
    let snapshot: Value =
        serde_json::from_str(include_str!("snapshot.json")).expect("snapshot metadata");
    let embedded_at = snapshot["downloadedAtMs"].as_i64().expect("snapshot date");
    let read = (|| -> Result<Cached, String> {
        use std::io::Read;
        let file = std::fs::File::open(path(data_dir, source)).map_err(|e| e.to_string())?;
        let mut bytes = Vec::new();
        file.take(MAX_BYTES + 1)
            .read_to_end(&mut bytes)
            .map_err(|e| e.to_string())?;
        if bytes.len() as u64 > MAX_BYTES {
            return Err("cache over 32 MiB".into());
        }
        let cached: Cached = serde_json::from_slice(&bytes).map_err(|e| e.to_string())?;
        if cached.source != source.url() {
            return Err("wrong cache source".into());
        }
        source.validate(&cached.document)?;
        Ok(cached)
    })();
    if let Err(error) = &read {
        if path(data_dir, source).exists() {
            eprintln!(
                "[orcharness] catalog {} unreadable, embedded copy used: {error}",
                source.file()
            );
        }
    }
    // A newer app can bring a fresher snapshot than an old offline cache.
    let cached = read.ok().filter(|c| c.fetched_at_ms >= embedded_at);
    let needs_save = cached.is_none();
    let cached = cached.unwrap_or_else(|| {
        let document: Value =
            serde_json::from_str(source.embedded()).expect("validated embedded catalog");
        Cached {
            source: source.url().into(),
            checked_at_ms: embedded_at,
            fetched_at_ms: embedded_at,
            etag: None,
            error: None,
            document,
        }
    });
    State {
        document: Arc::new(cached.document.clone()),
        cached,
        refreshing: false,
        needs_save,
    }
}

fn with_state<T>(data_dir: &Path, source: Source, f: impl FnOnce(&mut State) -> T) -> T {
    let mut known = KNOWN.lock().unwrap_or_else(|p| p.into_inner());
    f(known
        .entry((data_dir.to_owned(), source))
        .or_insert_with(|| load(data_dir, source)))
}

/// No network and no wait for an in-flight refresh. Catalog capabilities do not
/// establish that the user's key can use a model or that an engine supports it.
pub fn current(data_dir: &Path, source: Source) -> Arc<Value> {
    with_state(data_dir, source, |state| Arc::clone(&state.document))
}

/// OpenAI-compatible endpoints and OpenRouter report Unix seconds.
pub(crate) fn created_date(model: &Value) -> Option<String> {
    let seconds = model["created"].as_i64().filter(|v| *v > 0)?;
    Some(
        chrono::DateTime::from_timestamp(seconds, 0)?
            .date_naive()
            .to_string(),
    )
}

fn public_date(catalog: &Value, engine: &str, id: &str) -> Option<String> {
    let (provider, id) = match engine {
        "codex" => ("openai", id),
        "claude" => ("anthropic", id.split('[').next()?),
        "grok" => ("xai", id),
        _ => id.split_once('/').unwrap_or((engine, id)),
    };
    let models = &catalog[provider]["models"];
    let mut entry = &models[id];
    if entry.is_null() && provider == "anthropic" {
        if let Some((base, suffix)) = id.rsplit_once('-') {
            if suffix.len() == 8 && suffix.bytes().all(|b| b.is_ascii_digit()) {
                entry = &models[base];
            }
        }
    }
    entry["release_date"].as_str().map(str::to_owned)
}

/// Enrich the engine's own list without changing capabilities, order or aliases.
pub(crate) fn release_dates(
    data: &Path,
    engine: &str,
    models: &mut [orcharness_kernel_core::engine::ModelInfo],
) {
    if engine == "openrouter" {
        let catalog = current(data, Source::OpenRouter);
        let dates: HashMap<_, _> = catalog["data"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|m| Some((m["id"].as_str()?, created_date(m)?)))
            .collect();
        for model in models {
            let id = model.id.strip_prefix("openrouter/").unwrap_or(&model.id);
            model.release_date = dates.get(id).cloned();
        }
    } else {
        let catalog = current(data, Source::ModelsDev);
        for model in models {
            if model.release_date.is_none() {
                let id = model.resolved_id.as_deref().unwrap_or(&model.id);
                model.release_date = public_date(&catalog, engine, id);
            }
        }
    }
}

// Keep at least a quarter of the window for output and instructions, and
// extra room for tool schemas and the engine's own rules.
fn handoff_room(window: u64, output: u64) -> u64 {
    window.saturating_sub((window / 4).max(output).saturating_add(4096))
}

fn model_room(model: &Value) -> Option<u64> {
    let limit = &model["limit"];
    let window = limit["context"].as_u64().filter(|n| *n > 0)?;
    Some(handoff_room(window, limit["output"].as_u64().unwrap_or(0)))
}

/// Claude Code resolves its default and family aliases when it starts. Before
/// launch, use the smallest usable allowance across the possible resolutions.
fn claude_room(models: &Value, name: &str) -> Option<u64> {
    let name = name.strip_suffix("[1m]").unwrap_or(name);
    if let Some(model) = models.get(name) {
        return model_room(model);
    }
    let mut smallest = None;
    for (id, model) in models.as_object()? {
        let Some(suffix) = id.strip_prefix("claude-") else {
            continue;
        };
        if name != "default" && suffix.split('-').next() != Some(name) {
            continue;
        }
        // A missing limit for any candidate makes the lower bound unknown.
        let room = model_room(model)?;
        smallest = Some(room.min(smallest.unwrap_or(u64::MAX)));
    }
    smallest
}

/// A conservative byte budget for portable text. A byte is treated as one token;
/// when the target's model is unknown, reserve space from a 32 Ki-token window.
pub(crate) fn handoff_budget(
    data_dir: &Path,
    target: &crate::providers::Instance,
    model: Option<&str>,
    prompt_bytes: usize,
) -> usize {
    let engine = target.driver.as_str();
    let claude =
        engine == "claude" && target.endpoint != Some(crate::providers::Endpoint::Openrouter);
    let model = model.or(claude.then_some("default"));
    let room = model.and_then(|model| match engine {
        "codex" | "claude" => {
            let provider = if engine == "codex" {
                "openai"
            } else {
                "anthropic"
            };
            let catalog = current(data_dir, Source::ModelsDev);
            let models = &catalog[provider]["models"];
            if claude {
                claude_room(models, model)
            } else {
                model_room(&models[model])
            }
        }
        "openrouter" => {
            let catalog = current(data_dir, Source::OpenRouter);
            let model = model.strip_prefix("openrouter/").unwrap_or(model);
            let entry = catalog["data"]
                .as_array()?
                .iter()
                .find(|m| m["id"] == model)?;
            Some(handoff_room(
                entry["context_length"].as_u64().filter(|n| *n > 0)?,
                entry["top_provider"]["max_completion_tokens"]
                    .as_u64()
                    .unwrap_or(0),
            ))
        }
        _ => None,
    });
    room.unwrap_or_else(|| handoff_room(32_768, 0))
        .saturating_sub(prompt_bytes as u64) as usize
}

/// `off` keeps the catalogs this host has, downloading none: a test binary of its own
/// (`tests/*.rs`), which the library's `cfg!(test)` does not cover, reaches no network.
pub const REFRESH_ENV: &str = "ORCHARNESS_KERNEL_MODEL_CATALOG";

fn refresh_off() -> bool {
    std::env::var(REFRESH_ENV).is_ok_and(|value| value == "off")
}

/// Starts the public catalog updater for this host. Tests never access the network.
/// Each source is checked at most once per day, including failed attempts and
/// across app restarts. Readers keep the last valid document during downloads.
pub fn start(data_dir: &Path) {
    if cfg!(test) || refresh_off() {
        return;
    }
    {
        let data_dir = data_dir.to_owned();
        let spawned = std::thread::Builder::new()
            .name("model-catalog".into())
            .spawn(move || loop {
                for source in [Source::ModelsDev, Source::OpenRouter] {
                    online::refresh(&data_dir, source, &|source| source.url().into(), &|| false);
                }
                std::thread::park_timeout(std::time::Duration::from_secs(3600));
            });
        if let Err(error) = spawned {
            eprintln!("[orcharness] catalogs not refreshed: {error}");
        }
    }
}

/// The host owns and joins this runner before factory reset moves its files.
pub(crate) fn start_managed(
    data_dir: &Path,
    machine: &Arc<crate::reset::gate::Machine>,
) -> Result<(), String> {
    if cfg!(test) || refresh_off() {
        return Ok(());
    }
    let data_dir = data_dir.to_owned();
    machine.spawn("model-catalog", move |machine| {
        keep_fresh(&data_dir, &machine, &|source| source.url().into())
    })
}

/// The job of [`start_managed`], until the machine stops.
fn keep_fresh(
    data_dir: &Path,
    machine: &crate::reset::gate::Machine,
    address: &dyn Fn(Source) -> String,
) {
    let stopped = || machine.wait(std::time::Duration::ZERO);
    while !stopped() {
        for source in [Source::ModelsDev, Source::OpenRouter] {
            if stopped() {
                return;
            }
            online::refresh(data_dir, source, address, &stopped);
        }
        machine.wait(std::time::Duration::from_secs(3600));
    }
}
