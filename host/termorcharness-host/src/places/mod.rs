//! The places of this machine's engines (DEV-ESC-45), for « Exécution et file »:
//! how many turns of each engine may run at once, kept in `engine-limits.json` of the
//! data directory and given to the harness at its opening (`HarnessConfig::max_agents`).
//! A limit changed from the window applies at once, without a restart: a turn in line
//! that now has a place starts, a running turn is never stopped.
//!
//! The rule of the line is `termorcharness-core`'s (`harness/places.rs`); this module only keeps
//! the limits of the machine and reads the state of its places.
use crate::engines::{self, EngineChoice};
use crate::HarnessHost;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};
use termorcharness_core::harness::EnginePlaces;

/// Name of the file in the data directory of the machine.
pub const LIMITS_FILE: &str = "engine-limits.json";
/// Bounds of a limit the window may set; without a limit, an engine has as many as asked.
pub const MIN_LIMIT: usize = 1;
pub const MAX_LIMIT: usize = 8;

#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct LimitsFile {
    /// Registry id of an engine, its limit.
    limits: BTreeMap<String, usize>,
}

/// The limits of the machine as the harness applies them, and why the file was not read.
#[derive(Debug, Default)]
pub(crate) struct Limits {
    applied: BTreeMap<String, usize>,
    error: Option<String>,
}

impl Limits {
    pub(crate) fn applied(&self) -> &BTreeMap<String, usize> {
        &self.applied
    }

    pub(crate) fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }
}

pub(crate) type SharedLimits = Mutex<Limits>;

fn lock(limits: &SharedLimits) -> MutexGuard<'_, Limits> {
    limits.lock().unwrap_or_else(|p| p.into_inner())
}

fn path(data_dir: &Path) -> PathBuf {
    data_dir.join(LIMITS_FILE)
}

/// An id as the registry writes them; one no longer in it never matches a turn.
fn engine_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && id
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
}

fn check(limit: Option<usize>) -> Result<(), String> {
    match limit {
        Some(n) if !(MIN_LIMIT..=MAX_LIMIT).contains(&n) => Err(format!(
            "une limite de places va de {MIN_LIMIT} à {MAX_LIMIT}, ou sans limite : pas {n}"
        )),
        _ => Ok(()),
    }
}

/// The limits kept on this machine. Absent: none. A file that does not read, or holds
/// a limit out of bounds, is no limit at all, never half of one, and says why.
pub(crate) fn read(data_dir: &Path) -> Limits {
    let file = path(data_dir);
    let data = match std::fs::read(&file) {
        Ok(data) => data,
        Err(e) if e.kind() == ErrorKind::NotFound => return Limits::default(),
        Err(e) => return unreadable(&file, &e.to_string()),
    };
    let parsed: LimitsFile = match serde_json::from_slice(&data) {
        Ok(parsed) => parsed,
        Err(e) => return unreadable(&file, &e.to_string()),
    };
    for (engine, limit) in &parsed.limits {
        if !engine_id(engine) {
            return unreadable(
                &file,
                &format!("{engine} n'est pas un identifiant de moteur"),
            );
        }
        if let Err(reason) = check(Some(*limit)) {
            return unreadable(&file, &format!("{engine} : {reason}"));
        }
    }
    Limits {
        applied: parsed.limits,
        error: None,
    }
}

fn unreadable(file: &Path, reason: &str) -> Limits {
    Limits {
        applied: BTreeMap::new(),
        error: Some(format!(
            "{} illisible ({reason}) : aucune limite n'est appliquée",
            file.display()
        )),
    }
}

/// Written whole or not at all, private to the user: a reader never sees half of it.
fn write(data_dir: &Path, limits: &BTreeMap<String, usize>) -> std::io::Result<()> {
    std::fs::create_dir_all(data_dir)?;
    let file = path(data_dir);
    let partial = file.with_extension(format!("json.{}.tmp", std::process::id()));
    let body = serde_json::to_vec_pretty(&LimitsFile {
        limits: limits.clone(),
    })?;
    let written = (|| {
        let mut out = termorcharness_platform::private_file(
            std::fs::OpenOptions::new()
                .write(true)
                .create(true)
                .truncate(true),
        )
        .open(&partial)?;
        out.write_all(&body)?;
        out.sync_all()?;
        drop(out);
        std::fs::rename(&partial, &file)
    })();
    if written.is_err() {
        let _ = std::fs::remove_file(&partial);
    }
    written
}

/// The machine's places, as shown in « Exécution et file ».
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PlacesView {
    /// Each engine of the registry, in its order, then any other the harness counts.
    pub engines: Vec<EnginePlaces>,
    /// Why the file of the limits was not read; no limit applies meanwhile.
    pub error: Option<String>,
    pub file: String,
    pub min_limit: usize,
    pub max_limit: usize,
}

impl HarnessHost {
    /// Limits, turns holding a place and turns in line, for each engine.
    pub fn engine_places(&self) -> Result<PlacesView, String> {
        let ready = self.ready_ref()?;
        let error = lock(&ready.limits).error.clone();
        let mut counted = ready.harness.engine_places();
        // A limit kept for an engine this host does not see (agy behind its gate) is no row.
        counted.retain(|places| {
            engines::GATED
                .iter()
                .all(|entry| entry.id != places.engine || entry.is_open(&ready.flags))
        });
        let mut engines: Vec<EnginePlaces> = engines::registry(&ready.flags)
            .map(|entry| {
                let id = entry.id;
                match counted.iter().position(|p| p.engine == id) {
                    Some(at) => counted.remove(at),
                    None => EnginePlaces {
                        engine: id.to_owned(),
                        limit: None,
                        running: Vec::new(),
                        queued: Vec::new(),
                    },
                }
            })
            .collect();
        engines.extend(counted);
        Ok(PlacesView {
            engines,
            error,
            file: path(&ready.data_dir).display().to_string(),
            min_limit: MIN_LIMIT,
            max_limit: MAX_LIMIT,
        })
    }

    /// Keeps a new limit for `engine` (`None`: none) and applies it now.
    pub fn set_engine_limit(
        &self,
        engine: EngineChoice,
        limit: Option<usize>,
    ) -> Result<PlacesView, String> {
        self.admit(engine)?;
        self.apply_engine_limit(engine.id(), limit)
    }

    /// The file first: a limit that could not be kept is not applied either, so what
    /// the screen shows is what the next launch will apply.
    fn apply_engine_limit(&self, engine: &str, limit: Option<usize>) -> Result<PlacesView, String> {
        check(limit)?;
        let ready = self.ready_ref()?;
        {
            let mut limits = lock(&ready.limits);
            let mut next = limits.applied.clone();
            match limit {
                Some(n) => next.insert(engine.to_owned(), n),
                None => next.remove(engine),
            };
            let file = path(&ready.data_dir);
            if limits.error.is_some() {
                // The user decides anew over a file that did not read: keep it aside.
                let aside = file.with_extension("json.illisible");
                let _ = std::fs::rename(&file, &aside);
            }
            write(&ready.data_dir, &next)
                .map_err(|e| format!("limites non enregistrées dans {} : {e}", file.display()))?;
            ready
                .harness
                .set_engine_limit(engine, limit)
                .map_err(|e| e.to_string())?;
            limits.applied = next;
            limits.error = None;
        }
        self.engine_places()
    }
}

/// `harness_engine_places` and `harness_set_engine_limit`, by the names of the console.
pub(crate) fn rpc(host: &HarnessHost, method: &str, params: Value) -> Result<Value, String> {
    let view = match method {
        "harness_engine_places" => host.engine_places()?,
        "harness_set_engine_limit" => {
            #[derive(Deserialize)]
            #[serde(deny_unknown_fields)]
            struct Call {
                engine: String,
                limit: Option<usize>,
            }
            let call: Call = serde_json::from_value(params).map_err(|e| e.to_string())?;
            host.set_engine_limit(host.admitted(&call.engine)?, call.limit)?
        }
        other => return Err(format!("méthode inconnue : {other}")),
    };
    serde_json::to_value(view).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests;
