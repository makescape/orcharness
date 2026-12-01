//! `providers.json` of a machine's data directory: its instances, never a secret.
//! Written whole through a private temporary file renamed over it, so a crash leaves
//! the old file or the new one. An entry of a driver this build does not know is kept
//! as it was read, and written back unchanged.
use super::model::{Instance, InstanceId};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::io::Write;
use std::path::{Path, PathBuf};

pub const FILE: &str = "providers.json";
/// The version this build writes; a newer file is read but never written over.
const VERSION: u32 = 1;

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Book {
    #[serde(default)]
    pub version: u32,
    /// By id. Kept as read: an entry termorcharness cannot decode stays for a newer build.
    #[serde(default)]
    pub instances: BTreeMap<String, Value>,
    /// Ids of removed instances, never given again: an old journal naming one must
    /// not land on another identity.
    #[serde(default)]
    pub removed: BTreeSet<String>,
}

impl Book {
    /// The instance `id` as this build reads it; `None` when absent, an error when
    /// present but not decodable.
    pub fn get(&self, id: &InstanceId) -> Option<Result<Instance, String>> {
        self.instances.get(id.as_str()).map(decode)
    }

    pub fn put(&mut self, id: &InstanceId, instance: &Instance) -> Result<(), String> {
        let value = serde_json::to_value(instance).map_err(|e| e.to_string())?;
        self.instances.insert(id.as_str().to_owned(), value);
        Ok(())
    }

    /// Takes the entry out and keeps its id from being given again.
    pub fn remove(&mut self, id: &InstanceId) {
        self.instances.remove(id.as_str());
        self.removed.insert(id.as_str().to_owned());
    }
}

pub fn decode(value: &Value) -> Result<Instance, String> {
    serde_json::from_value(value.clone()).map_err(|e| format!("instance illisible : {e}"))
}

pub fn path(data_dir: &Path) -> PathBuf {
    data_dir.join(FILE)
}

/// The machine's book; empty before the first write. A file that cannot be read is
/// an error, never an empty book that the next write would replace.
pub fn load(data_dir: &Path) -> Result<Book, String> {
    let path = path(data_dir);
    let text = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Ok(Book {
                version: VERSION,
                ..Book::default()
            })
        }
        Err(e) => return Err(format!("{} illisible : {e}", path.display())),
    };
    serde_json::from_str(&text).map_err(|e| {
        format!(
            "{} illisible ({e}) : termorcharness ne le réécrit pas, corrige-le ou retire-le",
            path.display()
        )
    })
}

/// Writes the book whole. Refused over a file of a newer version, which this build
/// would partly lose.
pub fn save(data_dir: &Path, book: &Book) -> Result<(), String> {
    if book.version > VERSION {
        return Err(format!(
            "{} vient d’une version plus récente de termorcharness (version {}) : il n’est pas réécrit",
            FILE, book.version
        ));
    }
    let book = Book {
        version: VERSION,
        ..book.clone()
    };
    let text = serde_json::to_string_pretty(&book).map_err(|e| e.to_string())?;
    let target = path(data_dir);
    let temp = data_dir.join(format!(".{FILE}.{}.tmp", std::process::id()));
    let written = (|| {
        let mut file = termorcharness_platform::private_file(
            std::fs::OpenOptions::new()
                .write(true)
                .create(true)
                .truncate(true),
        )
        .open(&temp)?;
        file.write_all(text.as_bytes())?;
        file.sync_all()?;
        std::fs::rename(&temp, &target)
    })();
    if let Err(e) = written {
        let _ = std::fs::remove_file(&temp);
        return Err(format!("{} non enregistré : {e}", target.display()));
    }
    Ok(())
}
