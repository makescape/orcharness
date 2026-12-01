//! The copy termorcharness-host keeps of the last manifest read online, `compat-manifest.json` of
//! the data directory: read here, with no network, by termorcharness-host at its start and by the
//! CLI and the bench. Only termorcharness-host requests a manifest and writes this file
//! (`compat/online.rs`). A file that does not read, too large, or whose manifest's
//! `version` is out of [`acceptable`], gives no manifest: the embedded one stands.
use super::Manifest;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::io::Read;
use std::path::Path;

/// The copy of the last manifest read online, in the data directory of the machine.
pub const CACHE_FILE: &str = "compat-manifest.json";
/// How far past the embedded manifest's revision a manifest read online may go.
pub const MAX_LEAD: u64 = 1000;
/// A manifest is a few kilobytes and one read online is at most 512 KiB; written back
/// indented, it stays far below this. Past it, the file is not one termorcharness-host wrote.
const MAX_BYTES: u64 = 2 * 1024 * 1024;

/// A revision this build accepts: never below `known`, never far past its own (a
/// mistaken huge revision would otherwise hold every later correction off for good).
pub fn acceptable(version: u64, known: u64) -> bool {
    let embedded = Manifest::embedded().version;
    version >= known && version <= embedded.saturating_add(MAX_LEAD)
}

/// The file, as termorcharness-host writes it.
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CacheFile {
    pub checked_at_ms: i64,
    /// The manifest read online; `None` while none ever was.
    #[serde(default)]
    pub manifest: Option<Value>,
}

/// What [`read`] found.
#[derive(Debug, Default)]
pub struct Cached {
    /// The last attempt online, when the file reads.
    pub checked_at_ms: Option<i64>,
    /// The manifest to use instead of the embedded one.
    pub manifest: Option<Manifest>,
    /// Why a file that is there gives no manifest, in French.
    pub ignored: Option<String>,
}

/// The cache of `data_dir`, without any request. No file: nothing, and nothing to say.
pub fn read(data_dir: &Path) -> Cached {
    let ignored = |checked_at_ms, why: String| Cached {
        checked_at_ms,
        manifest: None,
        ignored: Some(format!(
            "manifeste de compatibilité en cache ({CACHE_FILE}) ignoré : {why}"
        )),
    };
    let bytes = match std::fs::File::open(data_dir.join(CACHE_FILE)) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Cached::default(),
        Err(e) => return ignored(None, e.to_string()),
        Ok(file) => {
            let mut bytes = Vec::new();
            if let Err(e) = file.take(MAX_BYTES + 1).read_to_end(&mut bytes) {
                return ignored(None, e.to_string());
            }
            bytes
        }
    };
    if bytes.len() as u64 > MAX_BYTES {
        return ignored(None, format!("plus de {MAX_BYTES} octets"));
    }
    let file = match serde_json::from_slice::<CacheFile>(&bytes) {
        Ok(file) => file,
        Err(e) => return ignored(None, format!("illisible : {e}")),
    };
    let checked_at_ms = Some(file.checked_at_ms);
    let Some(value) = file.manifest else {
        return Cached {
            checked_at_ms,
            ..Cached::default()
        };
    };
    let manifest = match Manifest::parse(value.to_string().as_bytes()) {
        Ok(manifest) => manifest,
        Err(e) => return ignored(checked_at_ms, e),
    };
    // A newer termorcharness embeds a newer manifest than an older one fetched.
    let embedded = Manifest::embedded().version;
    if !acceptable(manifest.version, embedded) {
        return ignored(
            checked_at_ms,
            format!(
                "version {} hors de {embedded}..={}",
                manifest.version,
                embedded.saturating_add(MAX_LEAD)
            ),
        );
    }
    Cached {
        checked_at_ms,
        manifest: Some(manifest),
        ignored: None,
    }
}
