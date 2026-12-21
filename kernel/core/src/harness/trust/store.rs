//! The decisions, one file per project in `trust/` of the data directory, named after
//! the project's path: what the user trusted, declaration by declaration.
use super::declare::{sha256, Declaration};
use serde::{Deserialize, Serialize};
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

const DIR: &str = "trust";

/// Saved trust decision for the observed declarations of a project.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TrustRecord {
    /// The project: the repository all its worktrees share, or the folder.
    pub project: PathBuf,
    /// Unix milliseconds when the user made the trust decision.
    pub decided_at_ms: i64,
    /// Exact declarations covered by the saved decision.
    pub declarations: Vec<Declaration>,
}

fn file(data_dir: &Path, project: &Path) -> PathBuf {
    let digest = sha256(project.as_os_str().as_encoded_bytes());
    data_dir.join(DIR).join(format!("{}.json", &digest[..32]))
}

/// The decision kept for `project`. One that cannot be read is no decision: the user
/// is asked again, and nothing is loaded meanwhile.
pub fn read(data_dir: &Path, project: &Path) -> std::io::Result<Option<TrustRecord>> {
    let data = match std::fs::read(file(data_dir, project)) {
        Ok(data) => data,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    Ok(serde_json::from_slice::<TrustRecord>(&data)
        .ok()
        .filter(|record| record.project == project))
}

/// Written whole or not at all: another session of the project may read it meanwhile.
pub fn write(data_dir: &Path, record: &TrustRecord) -> std::io::Result<()> {
    let path = file(data_dir, &record.project);
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let partial = path.with_extension(format!("{}.tmp", std::process::id()));
    std::fs::write(&partial, serde_json::to_vec_pretty(record)?)?;
    std::fs::rename(&partial, &path).inspect_err(|_| {
        let _ = std::fs::remove_file(&partial);
    })
}

/// Whether there was a decision to remove.
pub fn remove(data_dir: &Path, project: &Path) -> std::io::Result<bool> {
    match std::fs::remove_file(file(data_dir, project)) {
        Ok(()) => Ok(true),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e),
    }
}

/// Every decision kept, newest first. A file that does not read is left out.
pub fn list(data_dir: &Path) -> std::io::Result<Vec<TrustRecord>> {
    let entries = match std::fs::read_dir(data_dir.join(DIR)) {
        Ok(entries) => entries,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e),
    };
    let mut records = Vec::new();
    for entry in entries {
        let path = entry?.path();
        if path.extension().is_none_or(|ext| ext != "json") {
            continue;
        }
        let record = std::fs::read(&path)
            .ok()
            .and_then(|data| serde_json::from_slice::<TrustRecord>(&data).ok());
        // Named after its project, or not one of ours.
        if let Some(record) = record.filter(|r| file(data_dir, &r.project) == path) {
            records.push(record);
        }
    }
    records.sort_by_key(|r| std::cmp::Reverse(r.decided_at_ms));
    Ok(records)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::harness::trust::declare::DeclarationKind;

    fn record(project: &str, at: i64) -> TrustRecord {
        TrustRecord {
            project: PathBuf::from(project),
            decided_at_ms: at,
            declarations: vec![Declaration {
                rules: None,
                kind: DeclarationKind::Mcp,
                name: "a".into(),
                source: ".mcp.json".into(),
                sha256: "0".repeat(64),
                detail: String::new(),
            }],
        }
    }

    #[test]
    fn a_decision_is_kept_per_project_and_removed_on_request() {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path();
        assert_eq!(read(data, Path::new("/p/one")).unwrap(), None);
        assert!(list(data).unwrap().is_empty());
        write(data, &record("/p/one", 1)).unwrap();
        write(data, &record("/p/two", 2)).unwrap();
        assert_eq!(
            read(data, Path::new("/p/one")).unwrap(),
            Some(record("/p/one", 1))
        );
        let listed: Vec<PathBuf> = list(data).unwrap().into_iter().map(|r| r.project).collect();
        assert_eq!(listed, [PathBuf::from("/p/two"), PathBuf::from("/p/one")]);
        assert!(remove(data, Path::new("/p/one")).unwrap());
        assert!(!remove(data, Path::new("/p/one")).unwrap());
        assert_eq!(read(data, Path::new("/p/one")).unwrap(), None);
        // A damaged file is no decision, and no error that would stop a session.
        std::fs::write(file(data, Path::new("/p/two")), "{").unwrap();
        assert_eq!(read(data, Path::new("/p/two")).unwrap(), None);
        assert!(list(data).unwrap().is_empty());
        // Nor is one moved under another project's name.
        let moved = serde_json::to_vec(&record("/p/three", 3)).unwrap();
        std::fs::write(file(data, Path::new("/p/two")), moved).unwrap();
        assert_eq!(read(data, Path::new("/p/two")).unwrap(), None);
        assert!(list(data).unwrap().is_empty());
    }
}
