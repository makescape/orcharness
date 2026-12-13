//! The catalog of imported orchestration packages in the data directory: an index of at most
//! 256 entries, each with its digest, and their revocation.
use super::{manifest::slug, Manifest, Snapshot};
use crate::flags::Flag;
use crate::harness::{read_beneath, write_beneath, Harness, HarnessError};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

const INDEX: &str = "index.json";
const MAX_SYSTEMS: usize = 256;
const INDEX_LIMIT: u64 = 512 * 1024;

/// Identity of the exact imported package used by a system task.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SystemBinding {
    /// System identifier from the package manifest.
    pub id: String,
    /// Version declared by the imported package.
    pub version: String,
    /// Content digest pinning the package bytes.
    pub digest: String,
}

/// Current catalog entry for one imported orchestration system.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CatalogEntry {
    /// Identity of the latest imported package under this system ID.
    #[serde(flatten)]
    pub binding: SystemBinding,
    /// Display name from the selected package's manifest.
    pub name: String,
    /// Unix milliseconds when this package version was imported.
    pub imported_at_ms: u64,
    /// Whether the user revoked this system and its bindings.
    pub revoked: bool,
}

type Index = BTreeMap<String, CatalogEntry>;

impl Harness {
    /// Validates a package snapshot and publishes it in the local system catalog.
    pub fn import_system(&self, path: &Path) -> Result<CatalogEntry, HarnessError> {
        let root = self.systems_root()?;
        let snapshot = Snapshot::capture(path).map_err(HarnessError::System)?;
        let manifest = snapshot.manifest().map_err(HarnessError::System)?;
        let binding = SystemBinding {
            id: manifest.id,
            version: manifest.version,
            digest: snapshot.digest(),
        };
        let _lock = lock_catalog(&root)?;
        let mut index = read_index(&root)?;
        if let Some(current) = index.get(&binding.id) {
            if current.revoked {
                return Err(revoked(&binding.id));
            }
            if current.binding == binding {
                verify_snapshot(&root, &binding)?;
                return Ok(current.clone());
            }
        } else if index.len() >= MAX_SYSTEMS {
            return Err(HarnessError::System(format!(
                "The catalog already holds {MAX_SYSTEMS} systems"
            )));
        }

        publish_snapshot(&root, &binding, &snapshot)?;
        let entry = CatalogEntry {
            binding,
            name: manifest.name,
            imported_at_ms: SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_err(|error| HarnessError::System(error.to_string()))?
                .as_millis()
                .try_into()
                .map_err(|_| HarnessError::System("Invalid import timestamp".into()))?,
            revoked: false,
        };
        index.insert(entry.binding.id.clone(), entry.clone());
        write_index(&root, &index)?;
        Ok(entry)
    }

    /// Lists catalogued systems, including revoked entries.
    pub fn systems(&self) -> Result<Vec<CatalogEntry>, HarnessError> {
        let root = self.systems_root()?;
        Ok(read_index(&root)?.into_values().collect())
    }

    /// Reads the catalog entry for a system ID.
    pub fn inspect_system(&self, id: &str) -> Result<CatalogEntry, HarnessError> {
        let root = self.systems_root()?;
        read_index(&root)?.remove(id).ok_or_else(|| unknown(id))
    }

    /// Marks the system revoked so its packages cannot be loaded by bound tasks.
    pub fn revoke_system(&self, id: &str) -> Result<CatalogEntry, HarnessError> {
        let root = self.systems_root()?;
        let _lock = lock_catalog(&root)?;
        let mut index = read_index(&root)?;
        let entry = index.get_mut(id).ok_or_else(|| unknown(id))?;
        if entry.revoked {
            return Ok(entry.clone());
        }
        entry.revoked = true;
        let entry = entry.clone();
        write_index(&root, &index)?;
        Ok(entry)
    }

    /// Reads and verifies the exact snapshot named by an active system binding.
    pub fn system_snapshot(&self, binding: &SystemBinding) -> Result<Snapshot, HarnessError> {
        let root = self.systems_root()?;
        require_active_system(&root, &binding.id)?;
        verify_snapshot(&root, binding)
    }

    pub(super) fn revision_snapshot(
        &self,
        id: &str,
        digest: &str,
    ) -> Result<(Snapshot, Manifest), HarnessError> {
        let root = self.systems_root()?;
        require_active_system(&root, id)?;
        read_snapshot(&root, id, digest)
    }

    fn systems_root(&self) -> Result<PathBuf, HarnessError> {
        if !cfg!(feature = "orchestration") || !self.config.flags.on(Flag::OrchestrationSystems) {
            return Err(HarnessError::System(
                "The flag orchestration.systems is off".into(),
            ));
        }
        Ok(orcharness_kernel_platform::canonicalize(&self.config.data_dir)?.join("systems"))
    }
}

fn unknown(id: &str) -> HarnessError {
    HarnessError::System(format!("Unknown system \"{id}\""))
}

fn revoked(id: &str) -> HarnessError {
    HarnessError::System(format!("The system \"{id}\" was revoked"))
}

fn require_active_system(root: &Path, id: &str) -> Result<(), HarnessError> {
    let entry = read_index(root)?.remove(id).ok_or_else(|| unknown(id))?;
    if entry.revoked {
        return Err(revoked(id));
    }
    Ok(())
}

fn lock_catalog(root: &Path) -> Result<File, HarnessError> {
    if let Ok(metadata) = fs::symlink_metadata(root) {
        if !metadata.is_dir() || metadata.file_type().is_symlink() {
            return Err(HarnessError::System(
                "The catalog is not an ordinary folder".into(),
            ));
        }
    }
    orcharness_kernel_platform::private_dir(root)?;
    let mut options = OpenOptions::new();
    options.read(true).write(true).create(true).truncate(false);
    let file =
        orcharness_kernel_platform::private_file(&mut options).open(root.join("catalog.lock"))?;
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        match file.try_lock() {
            Ok(()) => return Ok(file),
            Err(std::fs::TryLockError::WouldBlock) if std::time::Instant::now() < deadline => {
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            Err(std::fs::TryLockError::WouldBlock) => {
                return Err(HarnessError::System(
                    "The catalog is busy. Try again.".into(),
                ));
            }
            Err(std::fs::TryLockError::Error(error)) => return Err(error.into()),
        }
    }
}

fn read_index(root: &Path) -> Result<Index, HarnessError> {
    match fs::symlink_metadata(root) {
        Ok(metadata) if metadata.is_dir() && !metadata.file_type().is_symlink() => {}
        Ok(_) => {
            return Err(HarnessError::System(
                "The catalog is not an ordinary folder".into(),
            ))
        }
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(Index::new()),
        Err(error) => return Err(error.into()),
    }
    let data = match read_beneath(root, INDEX, INDEX_LIMIT) {
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(Index::new()),
        Err(error) => return Err(error.into()),
        Ok((_, true)) => return Err(HarnessError::System("System catalog too large".into())),
        Ok((data, false)) => data,
    };
    serde_json::from_slice(&data).map_err(|error| HarnessError::System(format!("{INDEX}: {error}")))
}

fn write_index(root: &Path, index: &Index) -> Result<(), HarnessError> {
    let mut staging = tempfile::NamedTempFile::new_in(root)?;
    let bytes =
        serde_json::to_vec(index).map_err(|error| HarnessError::System(error.to_string()))?;
    staging.write_all(&bytes)?;
    staging.as_file().sync_all()?;
    staging
        .persist(root.join(INDEX))
        .map_err(|error| error.error)?;
    sync_dir(root)?;
    Ok(())
}

fn publish_snapshot(
    root: &Path,
    binding: &SystemBinding,
    snapshot: &Snapshot,
) -> Result<(), HarnessError> {
    let directory = root.join(&binding.id);
    let target = directory.join(&binding.digest);
    orcharness_kernel_platform::private_dir(&directory)?;
    match fs::symlink_metadata(&target) {
        Ok(_) => return verify_snapshot(root, binding).map(drop),
        Err(error) if error.kind() == ErrorKind::NotFound => {}
        Err(error) => return Err(error.into()),
    }
    let staging = tempfile::Builder::new()
        .prefix(".part-")
        .tempdir_in(&directory)?;
    let mut dirs = std::collections::BTreeSet::new();
    for (path, bytes) in snapshot.files() {
        write_beneath(staging.path(), path, bytes)?;
        let file = staging.path().join(path);
        orcharness_kernel_platform::sync_file(&file)?;
        dirs.extend(
            file.ancestors()
                .skip(1)
                .take_while(|path| *path != staging.path())
                .map(Path::to_path_buf),
        );
    }
    let copied = Snapshot::capture(staging.path()).map_err(HarnessError::System)?;
    if copied.digest() != binding.digest {
        return Err(HarnessError::System(
            "The digest of the copied system changed".into(),
        ));
    }
    for dir in dirs.iter().rev() {
        sync_dir(dir)?;
    }
    sync_dir(staging.path())?;
    fs::rename(staging.path(), &target)?;
    sync_dir(&directory)?;
    sync_dir(root)?;
    Ok(())
}

fn verify_snapshot(root: &Path, binding: &SystemBinding) -> Result<Snapshot, HarnessError> {
    let (snapshot, manifest) = read_snapshot(root, &binding.id, &binding.digest)?;
    if manifest.version != binding.version {
        return Err(HarnessError::System(
            "The manifest no longer matches the binding".into(),
        ));
    }
    Ok(snapshot)
}

fn read_snapshot(
    root: &Path,
    id: &str,
    digest: &str,
) -> Result<(Snapshot, Manifest), HarnessError> {
    if !slug(id)
        || digest.len() != 64
        || !digest
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    {
        return Err(HarnessError::System("Invalid system binding".into()));
    }
    // A lower-level I/O diagnostic can also contain the full caller-supplied path.
    let snapshot = Snapshot::capture(&root.join(id).join(digest)).map_err(|_| {
        HarnessError::System(
            "Cannot open the selected system revision. Check the installed digests.".into(),
        )
    })?;
    if snapshot.digest() != digest {
        return Err(HarnessError::System(
            "The digest of the installed system changed".into(),
        ));
    }
    let manifest = snapshot.manifest().map_err(HarnessError::System)?;
    if manifest.id != id {
        return Err(HarnessError::System(
            "The manifest no longer matches the binding".into(),
        ));
    }
    Ok((snapshot, manifest))
}

fn sync_dir(path: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    File::open(path)?.sync_all()?;
    #[cfg(not(unix))]
    let _ = path;
    Ok(())
}

#[cfg(all(test, feature = "orchestration"))]
mod tests {
    use super::*;
    use crate::flags::Flags;
    use crate::harness::{HarnessConfig, NullSink};
    use crate::permissions::{Decision, StaticApprover};
    use std::sync::Arc;

    fn open(data: &Path, enabled: bool) -> Harness {
        let mut config = HarnessConfig::new(data);
        config.flags = Flags::load(data, enabled.then_some("orchestration.systems"), &[]).unwrap();
        Harness::open(
            config,
            Arc::new(StaticApprover(Decision::Allow)),
            Arc::new(NullSink),
        )
        .unwrap()
    }

    fn example() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../cli/tests/fixtures/systems/example")
            .canonicalize()
            .unwrap()
    }

    fn copy_example(to: &Path) {
        for (name, bytes) in Snapshot::capture(&example()).unwrap().files() {
            write_beneath(to, name, bytes).unwrap();
        }
    }

    #[test]
    fn flags_off_do_not_open_the_catalog_or_change_default_task_metadata() {
        let directory = tempfile::tempdir().unwrap();
        let harness = open(directory.path(), false);
        assert!(harness.import_system(&example()).is_err());
        assert!(harness.systems().is_err());
        assert!(!directory.path().join("systems").exists());
        assert!(harness
            .config
            .flags
            .snapshot()
            .get("orchestration.systems")
            .is_none());
    }

    #[test]
    fn import_pins_the_bytes_across_updates_restart_and_revocation() {
        let dir = tempfile::tempdir().unwrap();
        let source = tempfile::tempdir().unwrap();
        let source = source.path().canonicalize().unwrap();
        copy_example(&source);
        let harness = open(dir.path(), true);
        let initial = harness.import_system(&source).unwrap();
        assert_eq!(harness.import_system(&source).unwrap(), initial);
        fs::write(source.join("orchestrator.md"), "Use the updated mission.").unwrap();
        let updated = harness.import_system(&source).unwrap();
        assert_ne!(initial.binding.digest, updated.binding.digest);
        assert!(harness
            .system_snapshot(&initial.binding)
            .unwrap()
            .text("orchestrator.md")
            .unwrap()
            .starts_with("Describe the mission"));
        drop(harness);
        let harness = open(dir.path(), true);
        assert_eq!(harness.systems().unwrap(), vec![updated.clone()]);
        assert!(harness.revoke_system("example").unwrap().revoked);
        assert!(harness.revoke_system("example").unwrap().revoked);
        assert!(harness.system_snapshot(&initial.binding).is_err());
        assert!(harness.system_snapshot(&updated.binding).is_err());
        assert!(harness.import_system(&source).is_err());
    }

    #[test]
    fn staged_snapshot_uses_captured_bytes_even_after_source_changes() {
        let source = tempfile::tempdir().unwrap();
        let source = source.path().canonicalize().unwrap();
        copy_example(&source);
        let snapshot = Snapshot::capture(&source).unwrap();
        let manifest = snapshot.manifest().unwrap();
        let binding = SystemBinding {
            id: manifest.id,
            version: manifest.version,
            digest: snapshot.digest(),
        };
        fs::write(source.join("orchestrator.md"), "Changed after capture").unwrap();
        let installed = tempfile::tempdir().unwrap();
        let installed = installed.path().canonicalize().unwrap();
        publish_snapshot(&installed, &binding, &snapshot).unwrap();
        assert_eq!(
            verify_snapshot(&installed, &binding)
                .unwrap()
                .text("orchestrator.md")
                .unwrap(),
            snapshot.text("orchestrator.md").unwrap()
        );
        fs::write(
            installed
                .join(&binding.id)
                .join(&binding.digest)
                .join("orchestrator.md"),
            "Tampered",
        )
        .unwrap();
        assert!(verify_snapshot(&installed, &binding).is_err());
    }

    #[test]
    fn invalid_manifest_and_oversized_file_publish_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let source = tempfile::tempdir().unwrap();
        let source = source.path().canonicalize().unwrap();
        copy_example(&source);
        let harness = open(dir.path(), true);
        let manifest_file = source.join("system.json");
        let baseline: serde_json::Value =
            serde_json::from_slice(&fs::read(&manifest_file).unwrap()).unwrap();
        for (field, invalid) in [
            ("schemaVersion", serde_json::json!(2)),
            ("maxMode", serde_json::json!("full")),
            ("orchestrator", serde_json::json!("../orchestrator.md")),
            ("agents", serde_json::json!(["missing"])),
        ] {
            let mut manifest = baseline.clone();
            manifest[field] = invalid;
            fs::write(&manifest_file, manifest.to_string()).unwrap();
            assert!(harness.import_system(&source).is_err(), "{field}");
        }
        fs::write(&manifest_file, baseline.to_string()).unwrap();
        fs::write(source.join("oversized"), vec![0; 256 * 1024 + 1]).unwrap();
        assert!(harness.import_system(&source).is_err());
        assert!(harness.systems().unwrap().is_empty());
        assert!(!dir.path().join("systems/example").exists());
    }

    #[test]
    fn a_package_requiring_a_retired_flag_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let source = tempfile::tempdir().unwrap();
        let source = source.path().canonicalize().unwrap();
        copy_example(&source);
        let manifest_file = source.join("system.json");
        let mut manifest: serde_json::Value =
            serde_json::from_slice(&fs::read(&manifest_file).unwrap()).unwrap();
        manifest["requires"] = serde_json::json!(["orchestration.systems", "orchestration.mail"]);
        fs::write(&manifest_file, manifest.to_string()).unwrap();
        let harness = open(dir.path(), true);
        let error = harness.import_system(&source).unwrap_err().to_string();
        assert!(error.contains("retired flag"), "{error}");
        assert!(harness.systems().unwrap().is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn links_as_the_package_root_or_inside_it_are_refused() {
        use std::os::unix::fs::symlink;
        let dir = tempfile::tempdir().unwrap();
        let dir = dir.path().canonicalize().unwrap();
        let source = dir.join("example");
        fs::create_dir(&source).unwrap();
        copy_example(&source);
        symlink(&source, dir.join("linked")).unwrap();
        assert!(Snapshot::capture(&dir.join("linked")).is_err());
        fs::hard_link(source.join("orchestrator.md"), dir.join("outside")).unwrap();
        assert!(Snapshot::capture(&source).is_err());
        fs::remove_file(dir.join("outside")).unwrap();
        symlink(dir.join("linked"), source.join("nested")).unwrap();
        assert!(Snapshot::capture(&source).is_err());
    }

    #[test]
    fn simultaneous_imports_preserve_both_entries() {
        let data = tempfile::tempdir().unwrap();
        let source = tempfile::tempdir().unwrap();
        let other = source.path().canonicalize().unwrap();
        copy_example(&other);
        let path = other.join("system.json");
        let mut manifest: serde_json::Value =
            serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        manifest["id"] = serde_json::json!("other");
        fs::write(&path, manifest.to_string()).unwrap();
        let one = open(data.path(), true);
        let two = open(data.path(), true);
        std::thread::scope(|scope| {
            let a = scope.spawn(|| one.import_system(&example()).unwrap());
            let b = scope.spawn(|| two.import_system(&other).unwrap());
            assert_eq!(a.join().unwrap().binding.id, "example");
            assert_eq!(b.join().unwrap().binding.id, "other");
        });
        assert_eq!(one.systems().unwrap().len(), 2);
    }
}
