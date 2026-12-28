//! Local, model-free contract results. A manifest can revoke them, never create them.
//! Reading and matching them is `orcharness_kernel_core::compat::validation`'s, shared with the CLI;
//! here, what records one after its suite ran ([`runner`], which needs cargo).
use super::{Current, Manifest};
use std::path::Path;
use std::sync::Arc;
pub mod runner;

pub use orcharness_kernel_core::compat::validation::{platform, read, Validation, FILE, MAX_BYTES};

/// Compatibility alias for the first version of the local validation tool.
pub fn contract() -> String {
    super::contracts::CODEX.digest()
}

/// Builds the local validation record for this version of Codex.
pub fn result(version: String) -> Result<Validation, String> {
    result_for("codex", version)
}

/// Builds a version validation record tied to this engine's contract digest.
pub fn result_for(engine: &str, version: String) -> Result<Validation, String> {
    let driver = crate::engines::EngineChoice::parse(engine)?;
    let contract = driver
        .contract()
        .ok_or_else(|| format!("{} declares no local validation contract", driver.name()))?;
    if super::semver::Version::parse_stable(&version).is_none() {
        return Err("stable engine version expected".into());
    }
    Ok(Validation {
        engine: engine.into(),
        version,
        contract: contract.digest(),
        platform: platform(),
    })
}

/// Called only after the complete contract suite succeeds. Replaces one version's result atomically.
pub fn save(data_dir: &Path, validation: Validation) -> Result<(), String> {
    use std::io::Write;
    std::fs::create_dir_all(data_dir).map_err(|e| e.to_string())?;
    #[cfg(unix)]
    let _lock = {
        use std::os::fd::AsRawFd;
        let lock = orcharness_kernel_platform::private_file(
            std::fs::OpenOptions::new().write(true).create(true),
        )
        .open(data_dir.join("compat-validations.lock"))
        .map_err(|e| e.to_string())?;
        if unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
            return Err("a validation is being saved: try again".into());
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
        return Err("too many local validations".into());
    }
    let mut file = tempfile::NamedTempFile::new_in(data_dir).map_err(|e| e.to_string())?;
    orcharness_kernel_platform::restrict_file(file.path()).map_err(|e| e.to_string())?;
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
    let manifest: &mut Manifest = Arc::make_mut(&mut current.manifest);
    let digest = |engine: &str| {
        crate::engines::EngineChoice::parse(engine)
            .ok()
            .and_then(|engine| engine.contract())
            .map(|contract| contract.digest())
    };
    match orcharness_kernel_core::compat::validation::matching(data_dir, digest) {
        Ok(found) => manifest.set_local_versions(found),
        Err(error) => {
            manifest.set_local_versions(Vec::new());
            eprintln!(
                "[orcharness] {}",
                orcharness_kernel_core::compat::validation::ignored(&error)
            );
        }
    }
    current
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::compat::{Origin, Status};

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
        unknown.engine = "openrouter".into();
        save(dir.path(), unknown).unwrap();
        assert_eq!(
            loaded(dir.path())
                .manifest
                .resolve("openrouter", "OpenRouter", Some(version))
                .status,
            Status::Unknown
        );
        assert!(result_for("openrouter", version.into()).is_err());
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
        // No restart is needed after recording a result.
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
        // A manifest's revocation always wins, including over a previously successful result.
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
                    origin: Origin::Embedded,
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
        // Nothing writes the cache older builds kept.
        assert!(!dir.path().join("compat-manifest.json").exists());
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
