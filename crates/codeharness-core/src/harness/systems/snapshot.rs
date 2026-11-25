use super::Manifest;
use crate::harness::fs::{list_beneath, read_package_file, EntryKind};
use crate::harness::trust::declare::{listing_digest, sha256};
use std::collections::BTreeMap;
use std::path::{Component, Path};

const MAX_ENTRIES: usize = 512;
const MAX_DEPTH: usize = 12;
const MAX_FILES: usize = 256;
const MAX_FILE: usize = 256 * 1024;
const MAX_BYTES: usize = 4 * 1024 * 1024;

pub struct Snapshot {
    files: BTreeMap<String, Vec<u8>>,
    bytes: usize,
    entries: usize,
}

impl Snapshot {
    /// Walk from the filesystem root so the selected folder and its parents
    /// are subject to the same no-follow rules as files inside the package.
    pub fn capture(path: &Path) -> Result<Self, String> {
        if !path.is_absolute() || path.components().any(|part| part == Component::ParentDir) {
            return Err("Le chemin du système doit être absolu et sans parent (..)".into());
        }
        let root = path
            .ancestors()
            .last()
            .ok_or("Chemin du système invalide")?;
        let relative = path
            .strip_prefix(root)
            .map_err(|_| "Chemin du système invalide")?;
        if relative.as_os_str().is_empty() {
            return Err("Choisis un dossier de système sous la racine du volume".into());
        }
        let prefix = relative
            .components()
            .map(|part| match part {
                Component::Normal(name) => name.to_str().filter(|name| !name.contains('\\')),
                _ => None,
            })
            .collect::<Option<Vec<_>>>()
            .ok_or("Chemin du système invalide")?
            .join("/");
        let mut snapshot = Self {
            files: BTreeMap::new(),
            bytes: 0,
            entries: 0,
        };
        snapshot.walk(root, &prefix, "", 0)?;
        Ok(snapshot)
    }

    pub fn manifest(&self) -> Result<Manifest, String> {
        Manifest::read(self)
    }

    pub fn digest(&self) -> String {
        let listing: Vec<_> = self
            .files
            .iter()
            .map(|(path, bytes)| (path.clone(), sha256(bytes)))
            .collect();
        listing_digest(&listing)
    }

    pub fn files(&self) -> impl Iterator<Item = (&str, &[u8])> {
        self.files
            .iter()
            .map(|(path, bytes)| (path.as_str(), bytes.as_slice()))
    }

    pub fn text(&self, path: &str) -> Result<&str, String> {
        let bytes = self
            .files
            .get(path)
            .ok_or_else(|| format!("{path} est absent du système"))?;
        std::str::from_utf8(bytes).map_err(|_| format!("{path} doit être en UTF-8"))
    }

    pub(in crate::harness) fn contains(&self, path: &str) -> bool {
        self.files.contains_key(path)
    }

    fn walk(&mut self, root: &Path, prefix: &str, dir: &str, depth: usize) -> Result<(), String> {
        if depth > MAX_DEPTH {
            return Err(format!(
                "{dir} : profondeur de dossier supérieure à {MAX_DEPTH}"
            ));
        }
        let source = if dir.is_empty() {
            prefix.to_owned()
        } else {
            format!("{prefix}/{dir}")
        };
        let (entries, more) = list_beneath(root, &source, MAX_ENTRIES - self.entries)
            .map_err(|error| format!("{source} : {error}"))?;
        if more {
            return Err(format!("Le système dépasse {MAX_ENTRIES} entrées"));
        }
        self.entries += entries.len();
        for entry in entries {
            if entry.name.contains(['\\', '\u{fffd}']) || entry.name.chars().any(char::is_control) {
                return Err(format!("{source} : nom de fichier invalide"));
            }
            let path = if dir.is_empty() {
                entry.name
            } else {
                format!("{dir}/{}", entry.name)
            };
            match entry.kind {
                EntryKind::Link => return Err(format!("{path} est un lien")),
                EntryKind::Dir => self.walk(root, prefix, &path, depth + 1)?,
                EntryKind::File => self.capture_file(root, prefix, path)?,
            }
        }
        Ok(())
    }

    fn capture_file(&mut self, root: &Path, prefix: &str, path: String) -> Result<(), String> {
        if self.files.len() == MAX_FILES {
            return Err(format!("Le système dépasse {MAX_FILES} fichiers"));
        }
        let limit = MAX_FILE.min(MAX_BYTES - self.bytes);
        let (bytes, truncated) = read_package_file(root, &format!("{prefix}/{path}"), limit as u64)
            .map_err(|error| format!("{path} : {error}"))?;
        if truncated {
            return Err(format!(
                "{path} : taille maximale du fichier ou du système dépassée"
            ));
        }
        self.bytes += bytes.len();
        self.files.insert(path, bytes);
        Ok(())
    }
}
