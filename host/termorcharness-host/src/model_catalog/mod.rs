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
pub enum Source {
    ModelsDev,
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
            Err(format!("catalogue {} invalide ou vide", self.file()))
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
            return Err("cache de plus de 32 Mio".into());
        }
        let cached: Cached = serde_json::from_slice(&bytes).map_err(|e| e.to_string())?;
        if cached.source != source.url() {
            return Err("source du cache incorrecte".into());
        }
        source.validate(&cached.document)?;
        Ok(cached)
    })();
    if let Err(error) = &read {
        if path(data_dir, source).exists() {
            eprintln!(
                "[termorcharness] catalogue {} illisible, copie embarquée utilisée : {error}",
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

/// `off` keeps the catalogs this host has, downloading none: a test binary of its own
/// (`tests/*.rs`), which the library's `cfg!(test)` does not cover, reaches no network.
pub const REFRESH_ENV: &str = "TERMORCHARNESS_MODEL_CATALOG";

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
                    online::refresh(&data_dir, source);
                }
                std::thread::park_timeout(std::time::Duration::from_secs(3600));
            });
        if let Err(error) = spawned {
            eprintln!("[termorcharness] catalogues non actualisés : {error}");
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
    machine.spawn("model-catalog", move |machine| loop {
        if machine.wait(std::time::Duration::ZERO) {
            break;
        }
        for source in [Source::ModelsDev, Source::OpenRouter] {
            if machine.wait(std::time::Duration::ZERO) {
                break;
            }
            online::refresh(&data_dir, source);
        }
        if machine.wait(std::time::Duration::from_secs(3600)) {
            break;
        }
    })
}
