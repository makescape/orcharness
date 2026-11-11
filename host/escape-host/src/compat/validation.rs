//! Local, model-free contract results. Remote manifests can revoke them, never create them.
use super::{Current, Manifest, Status};
use serde::{Deserialize, Serialize};
use std::path::Path;
use std::sync::Arc;
pub mod runner;

pub const FILE: &str = "compat-validations.json";
const MAX_BYTES: u64 = 32 * 1024;

/// A result is valid only for this adapter's source and this platform.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Validation {
    #[serde(default = "legacy_codex")]
    pub engine: String,
    pub version: String,
    pub contract: String,
    pub platform: String,
}

pub fn platform() -> String {
    format!("{}-{}", std::env::consts::ARCH, std::env::consts::OS)
}

/// Compatibility alias for the first version of the local validation tool.
pub fn contract() -> String {
    super::contracts::CODEX.digest()
}

fn legacy_codex() -> String {
    "codex".into()
}

pub fn result(version: String) -> Result<Validation, String> {
    result_for("codex", version)
}

pub fn result_for(engine: &str, version: String) -> Result<Validation, String> {
    let driver = crate::engines::EngineChoice::parse(engine)?;
    let contract = driver.contract().ok_or_else(|| {
        format!(
            "{} ne déclare pas de contrat de validation locale",
            driver.name()
        )
    })?;
    if super::semver::Version::parse_stable(&version).is_none() {
        return Err("version stable du moteur attendue".into());
    }
    Ok(Validation {
        engine: engine.into(),
        version,
        contract: contract.digest(),
        platform: platform(),
    })
}

fn read(data_dir: &Path) -> Result<Vec<Validation>, String> {
    use std::io::Read;
    let file = match std::fs::File::open(data_dir.join(FILE)) {
        Ok(file) => file,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e.to_string()),
    };
    let mut bytes = Vec::new();
    file.take(MAX_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| e.to_string())?;
    if bytes.len() as u64 > MAX_BYTES {
        return Err("fichier de validations trop volumineux".into());
    }
    serde_json::from_slice(&bytes).map_err(|e| e.to_string())
}

/// Called only after the complete contract suite succeeds. Replaces one version's result atomically.
pub fn save(data_dir: &Path, validation: Validation) -> Result<(), String> {
    use std::io::Write;
    std::fs::create_dir_all(data_dir).map_err(|e| e.to_string())?;
    #[cfg(unix)]
    let _lock = {
        use std::os::fd::AsRawFd;
        let lock =
            escape_platform::private_file(std::fs::OpenOptions::new().write(true).create(true))
                .open(data_dir.join("compat-validations.lock"))
                .map_err(|e| e.to_string())?;
        if unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
            return Err("une validation est en cours d’enregistrement : réessaie".into());
        }
        ValidationLock(lock)
    };
    let mut all = read(data_dir)?;
    all.retain(|v| {
        v.engine != validation.engine
            || v.version != validation.version
            || v.platform != validation.platform
    });
    all.push(validation);
    let bytes = serde_json::to_vec_pretty(&all).map_err(|e| e.to_string())?;
    if bytes.len() as u64 > MAX_BYTES {
        return Err("trop de validations locales".into());
    }
    let mut file = tempfile::NamedTempFile::new_in(data_dir).map_err(|e| e.to_string())?;
    escape_platform::restrict_file(file.path()).map_err(|e| e.to_string())?;
    file.write_all(&bytes)
        .and_then(|()| file.as_file().sync_all())
        .map_err(|e| e.to_string())?;
    file.persist(data_dir.join(FILE))
        .map_err(|e| e.to_string())?;
    Ok(())
}

/// A child forked by another thread may inherit the descriptor until exec. Closing
/// ours alone would leave its shared flock held; release it explicitly first.
#[cfg(unix)]
struct ValidationLock(std::fs::File);

#[cfg(unix)]
impl Drop for ValidationLock {
    fn drop(&mut self) {
        use std::os::fd::AsRawFd;
        unsafe { libc::flock(self.0.as_raw_fd(), libc::LOCK_UN) };
    }
}

pub(super) fn apply(mut current: Current, data_dir: &Path) -> Current {
    Arc::make_mut(&mut current.manifest).local_versions.clear();
    match read(data_dir) {
        Ok(all) => {
            Arc::make_mut(&mut current.manifest).local_versions = all
                .into_iter()
                .filter(|v| v.platform == platform())
                .filter(|v| {
                    crate::engines::EngineChoice::parse(&v.engine)
                        .ok()
                        .and_then(|engine| engine.contract())
                        .is_some_and(|contract| contract.digest() == v.contract)
                })
                .filter(|v| super::semver::Version::parse_stable(&v.version).is_some())
                .map(|v| (v.engine, v.version))
                .collect();
        }
        Err(error) => eprintln!("[escape] validations locales des moteurs ignorées : {error}"),
    }
    current
}

pub(super) fn supports(
    manifest: &Manifest,
    engine: &str,
    version: Option<&str>,
    status: Status,
) -> bool {
    status == Status::Unknown
        && version.is_some_and(|version| {
            manifest
                .local_versions
                .iter()
                .any(|(driver, v)| driver == engine && v == version)
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::compat::{Origin, CACHE_FILE};

    #[test]
    fn engines_are_independent_and_legacy_results_are_codex_only() {
        let dir = tempfile::tempdir().unwrap();
        let version = "9.9.9";
        let codex = result_for("codex", version.into()).unwrap();
        let mut legacy = serde_json::to_value(&codex).unwrap();
        legacy.as_object_mut().unwrap().remove("engine");
        std::fs::write(
            dir.path().join(FILE),
            serde_json::to_vec(&vec![legacy]).unwrap(),
        )
        .unwrap();
        let manifest = loaded(dir.path()).manifest;
        assert_eq!(
            manifest.resolve("codex", "Codex", Some(version)).status,
            Status::Supported
        );
        for engine in ["claude", "opencode"] {
            assert_eq!(
                manifest.resolve(engine, engine, Some(version)).status,
                Status::Unknown
            );
            save(dir.path(), result_for(engine, version.into()).unwrap()).unwrap();
            let view = loaded(dir.path())
                .manifest
                .resolve(engine, engine, Some(version));
            assert_eq!(view.status, Status::Supported);
            assert_eq!(view.recommended_version.as_deref(), Some(version));
        }
        assert_eq!(read(dir.path()).unwrap().len(), 3);
        // A record cannot borrow another driver's successful contract.
        let mut forged = codex.clone();
        forged.engine = "claude".into();
        save(dir.path(), forged).unwrap();
        assert_eq!(
            loaded(dir.path())
                .manifest
                .resolve("claude", "Claude", Some(version))
                .status,
            Status::Unknown
        );
        let mut unknown = codex;
        unknown.engine = "grok".into();
        save(dir.path(), unknown).unwrap();
        assert_eq!(
            loaded(dir.path())
                .manifest
                .resolve("grok", "Grok", Some(version))
                .status,
            Status::Unknown
        );
        assert!(result_for("grok", version.into()).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn releasing_a_validation_unlocks_even_when_a_child_keeps_a_descriptor() {
        use std::os::fd::AsRawFd;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("lock");
        let first = std::fs::File::create(&path).unwrap();
        assert_eq!(
            unsafe { libc::flock(first.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) },
            0
        );
        let inherited = first.try_clone().unwrap();
        drop(ValidationLock(first));
        let second = std::fs::File::open(&path).unwrap();
        assert_eq!(
            unsafe { libc::flock(second.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) },
            0
        );
        drop(ValidationLock(second));
        drop(inherited);
    }

    fn loaded(dir: &Path) -> Current {
        apply(
            Current {
                manifest: Arc::new(Manifest::embedded()),
                origin: Origin::Embedded,
            },
            dir,
        )
    }

    #[test]
    fn exact_local_contract_is_live_and_remote_data_cannot_supply_it() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(
            loaded(dir.path())
                .manifest
                .resolve("codex", "Codex", Some("0.167.0"))
                .status,
            Status::Unknown
        );
        save(dir.path(), result("0.167.0".into()).unwrap()).unwrap();
        // No restart or online refresh is needed after recording a result.
        let current = crate::compat::current(dir.path());
        assert_eq!(
            current
                .manifest
                .resolve("codex", "Codex", Some("0.168.0"))
                .recommended_version
                .as_deref(),
            Some("0.167.0")
        );
        assert_eq!(
            current
                .manifest
                .resolve("codex", "Codex", Some("0.167.0"))
                .status,
            Status::Supported
        );
        assert_eq!(
            current
                .manifest
                .resolve("codex", "Codex", Some("0.168.0"))
                .status,
            Status::Unknown
        );
        assert_eq!(
            current
                .manifest
                .resolve("opencode", "OpenCode", Some("0.167.0"))
                .status,
            Status::Unknown
        );
        let bytes = serde_json::to_value(&*current.manifest).unwrap();
        assert!(bytes.get("localCodexVersions").is_none());
        let injected = Manifest::parse(br#"{"version":99,"local_versions":["0.167.0"]}"#).unwrap();
        assert_eq!(
            injected.resolve("codex", "Codex", Some("0.167.0")).status,
            Status::Unknown
        );
        // A remote revocation always wins, including over a previously successful result.
        for status in [Status::Broken, Status::Unsupported, Status::Graceful] {
            let mut revoked = Manifest::embedded();
            revoked.compatibility[0].ranges.insert(
                0,
                super::super::RangeStatus {
                    range: "=0.167.0".into(),
                    status,
                },
            );
            let revoked = apply(
                Current {
                    manifest: Arc::new(revoked),
                    origin: Origin::Online,
                },
                dir.path(),
            );
            assert_eq!(
                revoked
                    .manifest
                    .resolve("codex", "Codex", Some("0.167.0"))
                    .status,
                status
            );
        }
        assert!(!dir.path().join(CACHE_FILE).exists());
    }

    #[test]
    fn stale_wrong_platform_and_malformed_results_never_enable_a_version() {
        let dir = tempfile::tempdir().unwrap();
        let mut stale = result("0.167.0".into()).unwrap();
        stale.contract = "old adapter".into();
        save(dir.path(), stale).unwrap();
        let status = || {
            loaded(dir.path())
                .manifest
                .resolve("codex", "Codex", Some("0.167.0"))
                .status
        };
        assert_eq!(status(), Status::Unknown);
        let mut elsewhere = result("0.167.0".into()).unwrap();
        elsewhere.platform = "another-platform".into();
        save(dir.path(), elsewhere).unwrap();
        assert_eq!(status(), Status::Unknown);
        std::fs::write(dir.path().join(FILE), "invalid json").unwrap();
        assert_eq!(status(), Status::Unknown);
        assert!(save(dir.path(), result("0.167.0".into()).unwrap()).is_err());
        assert!(result("0.167.0-beta".into()).is_err());
        std::fs::write(dir.path().join(FILE), vec![b' '; MAX_BYTES as usize + 1]).unwrap();
        assert_eq!(status(), Status::Unknown);
    }

    #[test]
    fn repeated_validation_replaces_the_result_and_removal_revokes_it() {
        let dir = tempfile::tempdir().unwrap();
        for _ in 0..2 {
            save(dir.path(), result("0.167.0".into()).unwrap()).unwrap();
        }
        assert_eq!(read(dir.path()).unwrap().len(), 1);
        let previously = loaded(dir.path());
        assert_eq!(
            loaded(dir.path())
                .manifest
                .resolve("codex", "Codex", Some("0.167.0"))
                .status,
            Status::Supported
        );
        std::fs::remove_file(dir.path().join(FILE)).unwrap();
        assert_eq!(
            loaded(dir.path())
                .manifest
                .resolve("codex", "Codex", Some("0.167.0"))
                .status,
            Status::Unknown
        );
        std::fs::write(dir.path().join(FILE), "invalid json").unwrap();
        assert_eq!(
            apply(previously, dir.path())
                .manifest
                .resolve("codex", "Codex", Some("0.167.0"))
                .status,
            Status::Unknown
        );
    }
}
