//! The compatibility manifest of the engines' programs (DEV-ESC-82), after T3 Code's
//! (`providerCompatibility.ts`, `model-manifest.json` of pingdotgg/t3code): for each engine
//! and range of escape versions, which program versions are `supported`, `graceful`,
//! `unsupported` or `broken`; any other is `unknown`. The only owner of that rule: the
//! choice of a program (`programs/`) and the window only read [`Compatibility`].
//!
//! One manifest is embedded ([`EMBEDDED`]), holding only what a contract test checked. A
//! newer one may be read online ([`online`]): HTTPS only, at most once an hour, kept in
//! `compat-manifest.json` of the data directory; one that does not read, or whose
//! `version` is lower than the one known, is ignored. It is published in the public
//! repository makescape/escape-compat ([`PUBLISHED_URL`]); `ESCAPE_COMPAT_URL` sets another
//! address, or `off` none, and without one nothing is requested.
pub mod contracts;
mod online;
pub mod semver;
pub mod validation;

pub use online::{current, refresh, refresh_in_background, Current, Origin, CACHE_FILE};

use self::semver::{satisfies, valid_range, Version};
use serde::{Deserialize, Serialize};

/// Where the manifest is published: the public repository makescape/escape-compat (decided
/// on 08/11/2026, escape's own repository being private).
pub const PUBLISHED_URL: &str =
    "https://raw.githubusercontent.com/makescape/escape-compat/main/manifest.json";
/// The address read online: the published one, never in the tests of this crate, which
/// reach no network.
pub const COMPAT_URL: Option<&str> = if cfg!(test) {
    None
} else {
    Some(PUBLISHED_URL)
};
/// Overrides [`COMPAT_URL`]: an `https://` address, or `off` for none.
pub const URL_ENV: &str = "ESCAPE_COMPAT_URL";

/// The manifest built into this escape: what the contract tests validated.
pub const EMBEDDED: &str = include_str!("manifest.json");

/// The embedded manifest supports `version` of `engine` for this escape.
fn embedded_supports(engine: &str, version: Version, escape_version: &str) -> bool {
    static EMBEDDED_MANIFEST: std::sync::OnceLock<Manifest> = std::sync::OnceLock::new();
    EMBEDDED_MANIFEST
        .get_or_init(Manifest::embedded)
        .policy(engine, escape_version)
        .is_some_and(|policy| policy.status_of(version) == Status::Supported)
}

pub use escape_rpc::programs::Status;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RangeStatus {
    pub range: String,
    pub status: Status,
}

/// The rule of one engine for a range of escape versions.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Policy {
    /// Its id in the registry (`codex`, `claude`, `opencode`…).
    pub engine: String,
    /// The escape versions it is for.
    pub escape_range: String,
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

pub use escape_rpc::programs::Compatibility;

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
            let mut all = std::iter::once(policy.escape_range.as_str())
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

    /// The policy of `engine` for this escape, `escape_version`.
    pub fn policy(&self, engine: &str, escape_version: &str) -> Option<&Policy> {
        let escape = Version::parse_stable(escape_version)?;
        self.compatibility
            .iter()
            .find(|policy| policy.engine == engine && satisfies(escape, &policy.escape_range))
    }

    /// How `version` of `engine` (named `name` to the user) stands with this escape.
    pub fn resolve(&self, engine: &str, name: &str, version: Option<&str>) -> Compatibility {
        self.resolve_for(engine, name, version, escape_core::VERSION)
    }

    fn resolve_for(
        &self,
        engine: &str,
        name: &str,
        version: Option<&str>,
        escape_version: &str,
    ) -> Compatibility {
        let policy = self.policy(engine, escape_version);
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
                if !embedded_supports(engine, stable, escape_version) =>
            {
                Status::Unknown
            }
            (status, _) => status,
        };
        let status = if validation::supports(self, engine, version, status) {
            Status::Supported
        } else {
            status
        };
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
                "{named} n’est pris en charge qu’en partie par cette version d’escape."
            )),
            Status::Unsupported => Some(format!(
                "{named} est hors de la plage prise en charge par cette version d’escape."
            )),
            Status::Broken => Some(format!(
                "{named} est connu pour ne pas marcher avec cette version d’escape."
            )),
            Status::Unknown => Some(format!(
                "{named} n’a pas été vérifié avec cette version d’escape."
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

#[cfg(test)]
mod tests {
    use super::*;

    /// A manifest read online may break a version, never vouch for one this build did not
    /// check: escape's isolation of Codex and OpenCode was measured on the embedded ones.
    #[test]
    fn an_online_manifest_narrows_and_never_widens() {
        let online = Manifest::parse(
            br#"{"version": 99, "compatibility": [
                {"engine": "opencode", "escapeRange": ">=0.0.0", "ranges": [
                    {"range": ">=2.0.0", "status": "supported"}]},
                {"engine": "codex", "escapeRange": ">=0.0.0", "ranges": [
                    {"range": "=0.164.0", "status": "broken"}]}]}"#,
        )
        .unwrap();
        let wider = online.resolve("opencode", "OpenCode", Some("2.3.0"));
        assert_eq!(wider.status, Status::Unknown);
        let validated = online.resolve(
            "opencode",
            "OpenCode",
            Some(escape_engine_acp::opencode::OPENCODE_VERSION),
        );
        assert_eq!(validated.status, Status::Supported);
        let broken = online.resolve("codex", "Codex", Some(escape_engine_codex::CODEX_VERSION));
        assert_eq!(broken.status, Status::Broken);
    }

    /// A change of a validated version must come with the manifest: a version the
    /// contract test checked is the only one the embedded manifest supports.
    #[test]
    fn the_embedded_manifest_supports_the_validated_versions_only() {
        let manifest = Manifest::embedded();
        let validated = [
            ("codex", escape_engine_codex::CODEX_VERSION),
            ("claude", escape_engine_claude::CLAUDE_VERSION),
            ("opencode", escape_engine_acp::opencode::OPENCODE_VERSION),
        ];
        assert_eq!(manifest.compatibility.len(), validated.len());
        for (engine, version) in validated {
            let policy = manifest.policy(engine, escape_core::VERSION).unwrap();
            assert_eq!(policy.recommended_version.as_deref(), Some(version));
            for entry in &policy.ranges {
                assert_eq!(entry.range, format!("={version}"), "{engine}");
                assert_eq!(entry.status, Status::Supported, "{engine}");
            }
            let found = manifest.resolve(engine, engine, Some(version));
            assert_eq!((found.status, found.message), (Status::Supported, None));
        }
        // Nothing else is said: never a version made up as broken.
        let other = manifest.resolve("codex", "Codex", Some("0.165.0"));
        assert_eq!(other.status, Status::Unknown);
        assert_eq!(
            other.message.as_deref(),
            Some("Codex 0.165.0 n’a pas été vérifié avec cette version d’escape. Version recommandée : 0.164.0.")
        );
        assert_eq!(
            manifest.resolve("gemini", "Gemini", Some("1.0.0")).status,
            Status::Unknown
        );
    }

    fn policy(ranges: serde_json::Value) -> Manifest {
        Manifest::parse(
            serde_json::json!({ "version": 2, "compatibility": [
                { "engine": "claude", "escapeRange": ">=0.1.0", "recommendedRange": ">=2.1.300", "ranges": ranges }
            ]})
            .to_string()
            .as_bytes(),
        )
        .unwrap()
    }

    #[test]
    fn the_first_range_that_holds_gives_the_status_and_its_message() {
        let manifest = policy(serde_json::json!([
            { "range": ">=2.1.300", "status": "supported" },
            { "range": ">=2.1.111 <2.1.300", "status": "graceful" },
            { "range": ">=2.0.0 <2.1.111", "status": "unsupported" },
            { "range": "<2.0.0", "status": "broken" },
        ]));
        let status = |v: &str| manifest.resolve("claude", "Claude Code", Some(v)).status;
        assert_eq!(status("2.1.319"), Status::Supported);
        assert_eq!(status("2.1.200"), Status::Graceful);
        assert_eq!(status("2.0.5"), Status::Unsupported);
        assert_eq!(status("1.9.0"), Status::Broken);
        // A prerelease or a version that does not read is unknown, as in T3 Code.
        assert_eq!(status("2.1.400-beta"), Status::Unknown);
        let unread = manifest.resolve("claude", "Claude Code", None);
        assert_eq!(unread.status, Status::Unknown);
        assert!(unread.message.unwrap().contains("illisible"));
        let broken = manifest.resolve("claude", "Claude Code", Some("1.9.0"));
        assert_eq!(
            broken.message.as_deref(),
            Some("Claude Code 1.9.0 est connu pour ne pas marcher avec cette version d’escape. Version recommandée : >=2.1.300.")
        );
    }

    #[test]
    fn a_policy_holds_for_its_escape_versions_only() {
        let manifest = policy(serde_json::json!([{ "range": "=2.1.319", "status": "supported" }]));
        let at = |escape: &str| {
            manifest
                .resolve_for("claude", "Claude", Some("2.1.319"), escape)
                .status
        };
        assert_eq!(at("0.1.0"), Status::Supported);
        assert_eq!(at("0.0.9"), Status::Unknown);
    }

    #[test]
    fn a_manifest_with_a_fault_is_refused_whole() {
        let parse = |value: serde_json::Value| Manifest::parse(value.to_string().as_bytes());
        let one = |policy: serde_json::Value| {
            parse(serde_json::json!({ "version": 2, "compatibility": [policy] }))
        };
        assert!(
            parse(serde_json::json!({ "compatibility": [] })).is_err(),
            "no version"
        );
        assert!(
            one(serde_json::json!({ "engine": "codex", "escapeRange": "~1", "ranges": [] }))
                .is_err()
        );
        assert!(
            one(
                serde_json::json!({ "engine": "codex", "escapeRange": ">=0.1.0",
            "ranges": [{ "range": "=1.0.0", "status": "fine" }] })
            )
            .is_err(),
            "unknown status"
        );
        assert!(one(serde_json::json!({ "engine": "codex", "escapeRange": ">=0.1.0", "recommendedVersion": "1.0.0",
            "ranges": [{ "range": "=1.0.0", "status": "graceful" }] })).is_err(), "recommended but not supported");
        assert!(
            one(serde_json::json!({ "engine": "", "escapeRange": ">=0.1.0", "ranges": [] }))
                .is_err()
        );
        assert!(Manifest::parse(b"pas du json").is_err());
        // Fields it does not know are left aside: a later manifest may add some.
        let later = parse(
            serde_json::json!({ "version": 3, "models": {}, "compatibility": [
                { "engine": "codex", "escapeRange": ">=0.1.0", "notes": "x", "ranges": [{ "range": "=1.0.0", "status": "supported" }] }
            ]}),
        );
        assert_eq!(later.unwrap().version, 3);
    }
}
