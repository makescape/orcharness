//! The compatibility manifest of the engines' programs (DEV-ESC-82), after T3 Code's
//! (`providerCompatibility.ts`, `model-manifest.json` of pingdotgg/t3code): for each engine
//! and range of orcharness versions, which program versions are `supported`, `graceful`,
//! `unsupported` or `broken`; any other is `unknown`. The only owner of what a manifest
//! says of a version: orcharness-kernel-host (`compat/`) and the CLI and the bench ([`offline`])
//! read it with the same code.
//!
//! One manifest is embedded ([`EMBEDDED`]), holding only what a contract test checked; it
//! is the only one in use. Nothing is read online any more (06/12/2026), and the
//! `compat-manifest.json` that builds up to 0.2.12 cached in the data directory is not
//! read. A manifest given to [`Manifest::parse`] restricts, never widens
//! ([`Manifest::resolve`]). Local contract results ([`validation`]) make an exact version
//! `supported` on one machine.
pub mod validation;

use crate::engine_program::Word;
use crate::semver::{satisfies, valid_range, Version};
use serde::{Deserialize, Serialize};
use std::path::Path;

/// The manifest built into this orcharness: what the contract tests validated.
pub const EMBEDDED: &str = include_str!("manifest.json");

/// The embedded manifest supports `version` of `engine` for this orcharness.
fn embedded_supports(engine: &str, version: Version, orcharness_version: &str) -> bool {
    static EMBEDDED_MANIFEST: std::sync::OnceLock<Manifest> = std::sync::OnceLock::new();
    EMBEDDED_MANIFEST
        .get_or_init(Manifest::embedded)
        .policy(engine, orcharness_version)
        .is_some_and(|policy| policy.status_of(version) == Status::Supported)
}

/// How a program version stands with this orcharness. The same words as the window reads
/// (`orcharness_rpc::programs::Status`, into which orcharness-kernel-host turns it).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Status {
    /// Checked by a contract test: orcharness runs it.
    Supported,
    /// Runs, with part of what orcharness expects.
    Graceful,
    /// Out of the range this orcharness supports.
    Unsupported,
    /// Known not to work with this orcharness.
    Broken,
    /// Nobody checked it.
    Unknown,
}

impl Status {
    /// What it says of running the version ([`crate::engine_program::runs`]).
    pub fn word(self) -> Word {
        match self {
            Status::Supported => Word::Supported,
            Status::Unknown | Status::Graceful => Word::Unchecked,
            Status::Unsupported | Status::Broken => Word::Refused,
        }
    }

    /// Stable status string used in manifests and compatibility responses.
    pub fn as_str(self) -> &'static str {
        match self {
            Status::Supported => "supported",
            Status::Graceful => "graceful",
            Status::Unsupported => "unsupported",
            Status::Broken => "broken",
            Status::Unknown => "unknown",
        }
    }
}

/// What the user reads of a program's version.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Compatibility {
    /// Compatibility judgment for the chosen engine and version.
    pub status: Status,
    /// Said to the user, in French; `None` for a supported version.
    pub message: Option<String>,
    /// Exact engine version recommended by the applicable policy, if given.
    pub recommended_version: Option<String>,
    /// Engine version range recommended by the applicable policy, if given.
    pub recommended_range: Option<String>,
}

/// Compatibility rule for one range of engine versions.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RangeStatus {
    /// Semantic-version range matched against the observed engine version.
    pub range: String,
    /// Status applied if this entry is the first matching range.
    pub status: Status,
}

/// The rule of one engine for a range of orcharness versions.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Policy {
    /// Its id in the registry (`codex`, `claude`, `opencode`…).
    pub engine: String,
    /// The orcharness versions it is for.
    pub orcharness_range: String,
    /// Engine version range the policy recommends for installations.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recommended_range: Option<String>,
    /// Specific engine version the policy recommends for installations.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recommended_version: Option<String>,
    /// The first range holding a version gives its status.
    pub ranges: Vec<RangeStatus>,
}

/// Versioned compatibility rules distributed for the supported adapters.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Manifest {
    /// Its revision: a manifest of a lower one never replaces a higher one.
    pub version: u64,
    /// Optional publication date carried by the manifest.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updated_at: Option<String>,
    /// Engine policies consulted to classify installed versions.
    #[serde(default)]
    pub compatibility: Vec<Policy>,
    /// Populated only from local contract results, never deserialized from a remote manifest.
    #[serde(skip)]
    local_versions: Vec<(String, String)>,
}

impl Manifest {
    /// Reads and checks a manifest; refused whole at the first fault.
    pub fn parse(bytes: &[u8]) -> Result<Self, String> {
        let manifest: Self = serde_json::from_slice(bytes)
            .map_err(|e| format!("unreadable compatibility manifest: {e}"))?;
        manifest.check()?;
        Ok(manifest)
    }

    /// The manifest of this build.
    pub fn embedded() -> Self {
        Self::parse(EMBEDDED.as_bytes()).expect("the embedded manifest reads")
    }

    /// The `(engine, version)` pairs a local contract result validated on this machine
    /// ([`validation::matching`]): they replace those set before.
    pub fn set_local_versions(&mut self, versions: Vec<(String, String)>) {
        self.local_versions = versions;
    }

    /// Every range reads, and a recommended version is stable and supported, as T3 Code
    /// checks its policies.
    fn check(&self) -> Result<(), String> {
        for policy in &self.compatibility {
            let fault =
                |what: &str| Err(format!("compatibility manifest, {}: {what}", policy.engine));
            let ranges = policy.ranges.iter().map(|r| r.range.as_str());
            let mut all = std::iter::once(policy.orcharness_range.as_str())
                .chain(policy.recommended_range.as_deref())
                .chain(ranges);
            if policy.engine.is_empty() {
                return fault("engine without a name");
            }
            if let Some(bad) = all.find(|range| !valid_range(range)) {
                return fault(&format!("invalid range \"{bad}\""));
            }
            if let Some(recommended) = &policy.recommended_version {
                let Some(version) = Version::parse_stable(recommended) else {
                    return fault(&format!("invalid recommended version \"{recommended}\""));
                };
                let in_range = policy
                    .recommended_range
                    .as_deref()
                    .is_none_or(|range| satisfies(version, range));
                if !in_range || policy.status_of(version) != Status::Supported {
                    return fault(&format!(
                        "the recommended version {recommended} is not supported"
                    ));
                }
            }
        }
        Ok(())
    }

    /// The policy of `engine` for this orcharness, `orcharness_version`.
    pub fn policy(&self, engine: &str, orcharness_version: &str) -> Option<&Policy> {
        let orcharness = Version::parse_stable(orcharness_version)?;
        self.compatibility.iter().find(|policy| {
            policy.engine == engine && satisfies(orcharness, &policy.orcharness_range)
        })
    }

    /// How `version` of `engine` (named `name` to the user) stands with this orcharness.
    pub fn resolve(&self, engine: &str, name: &str, version: Option<&str>) -> Compatibility {
        self.resolve_for(engine, name, version, crate::VERSION)
    }

    /// `version` of `engine` is `supported` here by a local contract result alone: neither
    /// manifest supports it, and none refuses it.
    pub fn validated_here(&self, engine: &str, version: Option<&str>) -> bool {
        self.status(engine, version, crate::VERSION).1
    }

    /// The status of `version`, and whether a local contract result alone made it
    /// `supported`.
    fn status(
        &self,
        engine: &str,
        version: Option<&str>,
        orcharness_version: &str,
    ) -> (Status, bool) {
        let policy = self.policy(engine, orcharness_version);
        let stable = version.and_then(Version::parse_stable);
        let status = match (policy, stable) {
            (Some(policy), Some(stable)) => policy.status_of(stable),
            _ => Status::Unknown,
        };
        // A manifest other than the embedded one narrows, never widens: what runs (Codex and
        // OpenCode with their own tools cut by a configuration measured on one version) stays
        // what the contract tests of this build checked.
        let status = match (status, stable) {
            (Status::Supported, Some(stable))
                if !embedded_supports(engine, stable, orcharness_version) =>
            {
                Status::Unknown
            }
            (status, _) => status,
        };
        if validation::supports(&self.local_versions, engine, version, status) {
            (Status::Supported, true)
        } else {
            (status, false)
        }
    }

    /// [`Self::resolve`] for another orcharness version than this one.
    pub fn resolve_for(
        &self,
        engine: &str,
        name: &str,
        version: Option<&str>,
        orcharness_version: &str,
    ) -> Compatibility {
        let policy = self.policy(engine, orcharness_version);
        let (status, _) = self.status(engine, version, orcharness_version);
        let original = policy.and_then(|p| p.recommended_version.clone());
        let recommended_version = self
            .local_versions
            .iter()
            .filter(|(driver, _)| driver == engine)
            .map(|(_, version)| version)
            .filter(|v| {
                Version::parse_stable(v).is_some_and(|v| {
                    policy.is_none_or(|p| {
                        matches!(p.status_of(v), Status::Unknown | Status::Supported)
                    })
                })
            })
            .chain(original.iter())
            .max_by_key(|v| Version::parse_stable(v))
            .cloned();
        let recommended_range = if recommended_version != original {
            recommended_version.as_ref().map(|v| format!("={v}"))
        } else {
            policy.and_then(|p| p.recommended_range.clone())
        };
        let named = match version {
            Some(version) => format!("{name} {version}"),
            None => format!("{name}, of unreadable version,"),
        };
        let message = match status {
            Status::Supported => None,
            Status::Graceful => Some(format!(
                "{named} is only partly supported by this version of orcharness."
            )),
            Status::Unsupported => Some(format!(
                "{named} is outside the range this version of orcharness supports."
            )),
            Status::Broken => Some(format!(
                "{named} is known not to work with this version of orcharness."
            )),
            Status::Unknown => Some(format!(
                "{named} was not checked with this version of orcharness."
            )),
        };
        let recommendation = recommended_version.as_ref().or(recommended_range.as_ref());
        Compatibility {
            status,
            message: message.map(|message| match recommendation {
                Some(recommended) => format!("{message} Recommended version: {recommended}."),
                None => message,
            }),
            recommended_version,
            recommended_range,
        }
    }
}

impl Policy {
    fn status_of(&self, version: Version) -> Status {
        self.ranges
            .iter()
            .find(|entry| satisfies(version, &entry.range))
            .map_or(Status::Unknown, |entry| entry.status)
    }
}

/// The manifest in use on a machine: what the CLI and the bench weigh their programs with,
/// as the app would.
#[derive(Debug, Clone)]
pub struct Offline {
    /// Effective manifest assembled from the offline inputs.
    pub manifest: Manifest,
    /// What was found and ignored, in French: said on stderr and in the journal.
    pub ignored: Vec<String>,
}

impl Offline {
    /// The manifest of this build alone, no local result: without a data directory.
    pub fn embedded() -> Self {
        Self {
            manifest: Manifest::embedded(),
            ignored: Vec::new(),
        }
    }

    /// `manifest` of a program's journal event: which manifest gave its status. `origin`
    /// is always `embedded` now; the field stays for the journal's readers.
    pub fn journal(&self) -> serde_json::Value {
        serde_json::json!({
            "origin": "embedded",
            "version": self.manifest.version,
            "ignored": self.ignored,
        })
    }
}

/// The manifest the app would use in `data_dir`, without any request: the embedded one,
/// with the local contract results of this machine whose digest `contract` gives for their
/// engine (`None`: unknown driver, nothing it validates). Without `data_dir`, the embedded
/// manifest alone.
pub fn offline(data_dir: Option<&Path>, contract: impl Fn(&str) -> Option<String>) -> Offline {
    let Some(data_dir) = data_dir else {
        return Offline::embedded();
    };
    let mut offline = Offline::embedded();
    match validation::matching(data_dir, contract) {
        Ok(found) => offline.manifest.set_local_versions(found),
        Err(error) => offline.ignored.push(validation::ignored(&error)),
    }
    offline
}

#[cfg(test)]
mod tests {
    use super::validation::{platform, Validation, FILE};
    use super::*;
    use serde_json::json;

    const DIGEST: &str = "digest-of-the-adapter";

    /// The digest of each driver as the CLI gives it: `opencode` alone here.
    fn contract(engine: &str) -> Option<String> {
        (engine == "opencode").then(|| DIGEST.to_owned())
    }

    fn manifest(version: u64, ranges: serde_json::Value) -> serde_json::Value {
        json!({ "version": version, "compatibility": [
            { "engine": "opencode", "orcharnessRange": ">=0.0.0", "ranges": ranges }
        ]})
    }

    fn status(offline: &Offline, version: &str) -> Status {
        offline
            .manifest
            .resolve("opencode", "OpenCode", Some(version))
            .status
    }

    fn validations(dir: &Path, all: &[Validation]) {
        std::fs::write(dir.join(FILE), serde_json::to_vec(all).unwrap()).unwrap();
    }

    fn validation(version: &str) -> Validation {
        Validation {
            engine: "opencode".into(),
            version: version.into(),
            contract: DIGEST.into(),
            platform: platform(),
        }
    }

    #[test]
    fn without_a_data_directory_or_its_files_the_embedded_manifest_stands() {
        let embedded = offline(None, contract);
        assert!(embedded.ignored.is_empty());
        assert_eq!(embedded.manifest, Manifest::embedded());
        let dir = tempfile::tempdir().unwrap();
        let empty = offline(Some(dir.path()), contract);
        assert!(empty.ignored.is_empty());
        assert_eq!(empty.manifest, Manifest::embedded());
        assert_eq!(empty.journal()["origin"], "embedded");
    }

    /// Builds up to 0.2.12 cached a manifest read online in `compat-manifest.json`: it is
    /// no longer read, so a stale copy restricts nothing and is not even said.
    #[test]
    fn a_compatibility_cache_left_by_an_older_build_is_not_read() {
        let dir = tempfile::tempdir().unwrap();
        let stale = json!({ "checkedAtMs": 1, "manifest": manifest(
            Manifest::embedded().version + 1,
            json!([{ "range": ">=0.0.0", "status": "broken" }]),
        )});
        std::fs::write(dir.path().join("compat-manifest.json"), stale.to_string()).unwrap();
        let read = offline(Some(dir.path()), contract);
        assert!(read.ignored.is_empty());
        assert_eq!(read.manifest, Manifest::embedded());
        assert_eq!(read.journal()["origin"], "embedded");
        assert_eq!(status(&read, "2.5.1"), Status::Supported);
    }

    #[test]
    fn a_local_result_validates_its_engine_version_digest_and_platform_only() {
        let dir = tempfile::tempdir().unwrap();
        let mut other_digest = validation("2.2.9");
        other_digest.contract = "another adapter".into();
        let mut other_platform = validation("2.2.10");
        other_platform.platform = "another-platform".into();
        let mut other_engine = validation("2.2.11");
        other_engine.engine = "codex".into();
        validations(
            dir.path(),
            &[
                validation("2.2.8"),
                other_digest,
                other_platform,
                other_engine,
                validation("2.3.0-beta"),
            ],
        );
        let read = offline(Some(dir.path()), contract);
        assert!(read.ignored.is_empty());
        assert_eq!(status(&read, "2.2.8"), Status::Supported);
        assert!(read.manifest.validated_here("opencode", Some("2.2.8")));
        // The embedded manifest's own word is no local validation.
        assert!(!read.manifest.validated_here("opencode", Some("2.5.1")));
        for version in ["2.2.9", "2.2.10", "2.2.11", "2.3.0-beta", "2.2.7"] {
            assert_eq!(status(&read, version), Status::Unknown, "{version}");
            assert!(!read.manifest.validated_here("opencode", Some(version)));
        }
        // Codex's digest is unknown here: its results validate nothing.
        let mut codex = validation("0.170.0");
        codex.engine = "codex".into();
        validations(dir.path(), &[codex]);
        let read = offline(Some(dir.path()), contract);
        assert_eq!(
            read.manifest
                .resolve("codex", "Codex", Some("0.170.0"))
                .status,
            Status::Unknown
        );
    }

    #[test]
    fn a_damaged_or_oversized_validation_file_validates_nothing_and_is_said() {
        let dir = tempfile::tempdir().unwrap();
        for bytes in [
            b"invalid json".to_vec(),
            vec![b' '; super::validation::MAX_BYTES as usize + 1],
        ] {
            std::fs::write(dir.path().join(FILE), bytes).unwrap();
            let read = offline(Some(dir.path()), contract);
            assert_eq!(status(&read, "2.2.8"), Status::Unknown);
            assert_eq!(read.ignored.len(), 1);
            assert!(read.ignored[0].starts_with("local engine validations ignored"));
        }
    }
}
