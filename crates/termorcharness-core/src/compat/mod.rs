//! The compatibility manifest of the engines' programs (DEV-ESC-82), after T3 Code's
//! (`providerCompatibility.ts`, `model-manifest.json` of pingdotgg/t3code): for each engine
//! and range of termorcharness versions, which program versions are `supported`, `graceful`,
//! `unsupported` or `broken`; any other is `unknown`. The only owner of what a manifest
//! says of a version, offline: termorcharness-host (`compat/`, which adds the online refresh and
//! writes the cache) and the CLI and the bench ([`offline`]) read it with the same code.
//!
//! One manifest is embedded ([`EMBEDDED`]), holding only what a contract test checked. A
//! newer one, read online by termorcharness-host, is kept in [`cache::CACHE_FILE`] of the data
//! directory; one that does not read, or whose `version` is out of [`cache::acceptable`],
//! is ignored. It restricts, never widens ([`Manifest::resolve`]). Local contract results
//! ([`validation`]) make an exact version `supported` on one machine.
pub mod cache;
pub mod validation;

use crate::engine_program::Word;
use crate::semver::{satisfies, valid_range, Version};
use serde::{Deserialize, Serialize};
use std::path::Path;

/// The manifest built into this termorcharness: what the contract tests validated.
pub const EMBEDDED: &str = include_str!("manifest.json");

/// The embedded manifest supports `version` of `engine` for this termorcharness.
fn embedded_supports(engine: &str, version: Version, termorcharness_version: &str) -> bool {
    static EMBEDDED_MANIFEST: std::sync::OnceLock<Manifest> = std::sync::OnceLock::new();
    EMBEDDED_MANIFEST
        .get_or_init(Manifest::embedded)
        .policy(engine, termorcharness_version)
        .is_some_and(|policy| policy.status_of(version) == Status::Supported)
}

/// How a program version stands with this termorcharness. The same words as the window reads
/// (`termorcharness_rpc::programs::Status`, into which termorcharness-host turns it).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Status {
    /// Checked by a contract test: termorcharness runs it.
    Supported,
    /// Runs, with part of what termorcharness expects.
    Graceful,
    /// Out of the range this termorcharness supports.
    Unsupported,
    /// Known not to work with this termorcharness.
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
    pub status: Status,
    /// Said to the user, in French; `None` for a supported version.
    pub message: Option<String>,
    pub recommended_version: Option<String>,
    pub recommended_range: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RangeStatus {
    pub range: String,
    pub status: Status,
}

/// The rule of one engine for a range of termorcharness versions.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Policy {
    /// Its id in the registry (`codex`, `claude`, `opencode`…).
    pub engine: String,
    /// The termorcharness versions it is for.
    pub termorcharness_range: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recommended_range: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recommended_version: Option<String>,
    /// The first range holding a version gives its status.
    pub ranges: Vec<RangeStatus>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Manifest {
    /// Its revision: a manifest of a lower one never replaces a higher one.
    pub version: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updated_at: Option<String>,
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
            .map_err(|e| format!("manifeste de compatibilité illisible : {e}"))?;
        manifest.check()?;
        Ok(manifest)
    }

    /// The manifest of this build.
    pub fn embedded() -> Self {
        Self::parse(EMBEDDED.as_bytes()).expect("le manifeste embarqué se lit")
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
            let fault = |what: &str| {
                Err(format!(
                    "manifeste de compatibilité, {} : {what}",
                    policy.engine
                ))
            };
            let ranges = policy.ranges.iter().map(|r| r.range.as_str());
            let mut all = std::iter::once(policy.termorcharness_range.as_str())
                .chain(policy.recommended_range.as_deref())
                .chain(ranges);
            if policy.engine.is_empty() {
                return fault("moteur sans nom");
            }
            if let Some(bad) = all.find(|range| !valid_range(range)) {
                return fault(&format!("plage invalide « {bad} »"));
            }
            if let Some(recommended) = &policy.recommended_version {
                let Some(version) = Version::parse_stable(recommended) else {
                    return fault(&format!("version recommandée invalide « {recommended} »"));
                };
                let in_range = policy
                    .recommended_range
                    .as_deref()
                    .is_none_or(|range| satisfies(version, range));
                if !in_range || policy.status_of(version) != Status::Supported {
                    return fault(&format!(
                        "la version recommandée {recommended} n’est pas prise en charge"
                    ));
                }
            }
        }
        Ok(())
    }

    /// The policy of `engine` for this termorcharness, `termorcharness_version`.
    pub fn policy(&self, engine: &str, termorcharness_version: &str) -> Option<&Policy> {
        let termorcharness = Version::parse_stable(termorcharness_version)?;
        self.compatibility.iter().find(|policy| {
            policy.engine == engine && satisfies(termorcharness, &policy.termorcharness_range)
        })
    }

    /// How `version` of `engine` (named `name` to the user) stands with this termorcharness.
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
        termorcharness_version: &str,
    ) -> (Status, bool) {
        let policy = self.policy(engine, termorcharness_version);
        let stable = version.and_then(Version::parse_stable);
        let status = match (policy, stable) {
            (Some(policy), Some(stable)) => policy.status_of(stable),
            _ => Status::Unknown,
        };
        // A manifest read online narrows, never widens: what runs (Codex and OpenCode with
        // their own tools cut by a configuration measured on one version) stays what the
        // contract tests of this build checked. Online, a version can only become broken.
        let status = match (status, stable) {
            (Status::Supported, Some(stable))
                if !embedded_supports(engine, stable, termorcharness_version) =>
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

    /// [`Self::resolve`] for another termorcharness version than this one.
    pub fn resolve_for(
        &self,
        engine: &str,
        name: &str,
        version: Option<&str>,
        termorcharness_version: &str,
    ) -> Compatibility {
        let policy = self.policy(engine, termorcharness_version);
        let (status, _) = self.status(engine, version, termorcharness_version);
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
            None => format!("{name}, de version illisible,"),
        };
        let message = match status {
            Status::Supported => None,
            Status::Graceful => Some(format!(
                "{named} n’est pris en charge qu’en partie par cette version de termorcharness."
            )),
            Status::Unsupported => Some(format!(
                "{named} est hors de la plage prise en charge par cette version de termorcharness."
            )),
            Status::Broken => Some(format!(
                "{named} est connu pour ne pas marcher avec cette version de termorcharness."
            )),
            Status::Unknown => Some(format!(
                "{named} n’a pas été vérifié avec cette version de termorcharness."
            )),
        };
        let recommendation = recommended_version.as_ref().or(recommended_range.as_ref());
        Compatibility {
            status,
            message: message.map(|message| match recommendation {
                Some(recommended) => format!("{message} Version recommandée : {recommended}."),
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

/// The manifest in use on a machine as far as it reads without the network: what the CLI
/// and the bench weigh their programs with, as the app would.
#[derive(Debug, Clone)]
pub struct Offline {
    pub manifest: Manifest,
    /// Read from [`cache::CACHE_FILE`]; else the embedded one.
    pub cached: bool,
    /// What was found and ignored, in French: said on stderr and in the journal.
    pub ignored: Vec<String>,
}

impl Offline {
    /// The manifest of this build alone, no local result: without a data directory.
    pub fn embedded() -> Self {
        Self {
            manifest: Manifest::embedded(),
            cached: false,
            ignored: Vec::new(),
        }
    }

    /// `manifest` of a program's journal event: which manifest gave its status.
    pub fn journal(&self) -> serde_json::Value {
        serde_json::json!({
            "origin": if self.cached { "cache" } else { "embedded" },
            "version": self.manifest.version,
            "ignored": self.ignored,
        })
    }
}

/// The manifest the app would use in `data_dir`, without any request: the one termorcharness-host
/// cached there if it reads and is acceptable (it restricts, never widens), else the
/// embedded one; with the local contract results of this machine whose digest `contract`
/// gives for their engine (`None`: unknown driver, nothing it validates). Without
/// `data_dir`, the embedded manifest alone.
pub fn offline(data_dir: Option<&Path>, contract: impl Fn(&str) -> Option<String>) -> Offline {
    let Some(data_dir) = data_dir else {
        return Offline::embedded();
    };
    let cached = cache::read(data_dir);
    let mut ignored: Vec<String> = cached.ignored.into_iter().collect();
    let (mut manifest, from_cache) = match cached.manifest {
        Some(manifest) => (manifest, true),
        None => (Manifest::embedded(), false),
    };
    match validation::matching(data_dir, contract) {
        Ok(found) => manifest.set_local_versions(found),
        Err(error) => ignored.push(validation::ignored(&error)),
    }
    Offline {
        manifest,
        cached: from_cache,
        ignored,
    }
}

#[cfg(test)]
mod tests {
    use super::cache::{CacheFile, CACHE_FILE, MAX_LEAD};
    use super::validation::{platform, Validation, FILE};
    use super::*;
    use serde_json::json;

    const DIGEST: &str = "digest-of-the-adapter";

    /// The digest of each driver as the CLI gives it: `opencode` alone here.
    fn contract(engine: &str) -> Option<String> {
        (engine == "opencode").then(|| DIGEST.to_owned())
    }

    fn cache(dir: &Path, manifest: serde_json::Value) {
        let file = CacheFile {
            checked_at_ms: 1,
            manifest: Some(manifest),
        };
        std::fs::write(dir.join(CACHE_FILE), serde_json::to_vec(&file).unwrap()).unwrap();
    }

    fn manifest(version: u64, ranges: serde_json::Value) -> serde_json::Value {
        json!({ "version": version, "compatibility": [
            { "engine": "opencode", "termorcharnessRange": ">=0.0.0", "ranges": ranges }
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
        assert!(!embedded.cached && embedded.ignored.is_empty());
        assert_eq!(embedded.manifest, Manifest::embedded());
        let dir = tempfile::tempdir().unwrap();
        let empty = offline(Some(dir.path()), contract);
        assert!(!empty.cached && empty.ignored.is_empty());
        assert_eq!(empty.manifest, Manifest::embedded());
        assert_eq!(empty.journal()["origin"], "embedded");
    }

    /// The cache can break a version, never vouch for one this build did not check.
    #[test]
    fn a_cached_manifest_restricts_and_never_widens() {
        let dir = tempfile::tempdir().unwrap();
        cache(
            dir.path(),
            manifest(
                5,
                json!([
                    { "range": "=2.2.6", "status": "broken" },
                    { "range": "=2.2.7", "status": "unsupported" },
                    { "range": ">=2.2.8", "status": "supported" },
                ]),
            ),
        );
        let read = offline(Some(dir.path()), contract);
        assert!(read.cached && read.ignored.is_empty());
        assert_eq!(read.journal()["origin"], "cache");
        assert_eq!(status(&read, "2.2.6"), Status::Broken);
        assert_eq!(status(&read, "2.2.7"), Status::Unsupported);
        assert_eq!(status(&read, "2.2.8"), Status::Unknown);
        assert_eq!(status(&read, "2.3.0"), Status::Unknown);
        assert_eq!(
            read.manifest
                .resolve("opencode", "OpenCode", Some("2.2.6"))
                .message
                .as_deref(),
            Some("OpenCode 2.2.6 est connu pour ne pas marcher avec cette version de termorcharness.")
        );
    }

    #[test]
    fn an_unreadable_oversized_damaged_or_older_cache_is_ignored_and_said() {
        let embedded = Manifest::embedded().version;
        let broken = json!([{ "range": ">=0.0.0", "status": "broken" }]);
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(CACHE_FILE);
        type Write<'a> = Box<dyn Fn() + 'a>;
        let cases: Vec<(&str, Write)> = vec![
            (
                "not json",
                Box::new(|| std::fs::write(&path, "pas du json").unwrap()),
            ),
            (
                "oversized",
                Box::new(|| {
                    let mut file = serde_json::to_vec(&CacheFile {
                        checked_at_ms: 1,
                        manifest: Some(manifest(embedded + 1, broken.clone())),
                    })
                    .unwrap();
                    file.extend(std::iter::repeat_n(b' ', 2 * 1024 * 1024));
                    std::fs::write(&path, file).unwrap();
                }),
            ),
            (
                "damaged manifest",
                Box::new(|| {
                    cache(
                        dir.path(),
                        json!({ "version": embedded + 1, "compatibility": [
                    { "engine": "opencode", "termorcharnessRange": "~1", "ranges": [] }] }),
                    )
                }),
            ),
            (
                "older",
                Box::new(|| cache(dir.path(), manifest(embedded - 1, broken.clone()))),
            ),
            (
                "too far ahead",
                Box::new(|| {
                    cache(
                        dir.path(),
                        manifest(embedded + MAX_LEAD + 1, broken.clone()),
                    )
                }),
            ),
            (
                "unreadable",
                Box::new(|| {
                    std::fs::remove_file(&path).ok();
                    std::fs::create_dir(&path).unwrap();
                }),
            ),
        ];
        for (case, write) in cases {
            write();
            let read = offline(Some(dir.path()), contract);
            assert!(!read.cached, "{case}");
            assert_eq!(read.manifest, Manifest::embedded(), "{case}");
            assert_eq!(read.ignored.len(), 1, "{case}");
            assert!(
                read.ignored[0].contains(CACHE_FILE),
                "{case}: {:?}",
                read.ignored
            );
            assert_eq!(
                read.journal()["ignored"][0],
                read.ignored[0].as_str(),
                "{case}"
            );
            assert_eq!(status(&read, "2.2.6"), Status::Supported, "{case}");
        }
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
        assert!(!read.manifest.validated_here("opencode", Some("2.2.6")));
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
        // A cached refusal wins over a local result.
        validations(dir.path(), &[validation("2.2.8")]);
        cache(
            dir.path(),
            manifest(5, json!([{ "range": "=2.2.8", "status": "broken" }])),
        );
        let read = offline(Some(dir.path()), contract);
        assert_eq!(status(&read, "2.2.8"), Status::Broken);
        assert!(!read.manifest.validated_here("opencode", Some("2.2.8")));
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
            assert!(read.ignored[0].starts_with("validations locales des moteurs ignorées"));
        }
    }
}
