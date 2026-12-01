//! The compatibility manifest of the engines' programs (DEV-ESC-82), after T3 Code's
//! (`providerCompatibility.ts`, `model-manifest.json` of pingdotgg/t3code): for each engine
//! and range of termorcharness versions, which program versions are `supported`, `graceful`,
//! `unsupported` or `broken`; any other is `unknown`. What a manifest says offline is
//! `termorcharness_core::compat`'s, shared with the CLI and the bench; the choice of a program
//! (`programs/`) and the window only read [`Compatibility`].
//!
//! One manifest is embedded ([`EMBEDDED`]), holding only what a contract test checked. A
//! newer one may be read online ([`online`], the only part that needs the network): HTTPS
//! only, at most once an hour, kept in `compat-manifest.json` of the data directory; one
//! that does not read, or whose `version` is lower than the one known, is ignored. It is
//! published in the public repository makescape/termorcharness-compat ([`PUBLISHED_URL`]);
//! `TERMORCHARNESS_COMPAT_URL` sets another address, or `off` none, and without one nothing is
//! requested.
pub mod contracts;
mod online;
pub mod validation;
/// Read by termorcharness-core, whose rule of which version runs (`engine_program`) compares with it.
pub use termorcharness_core::semver;

pub use online::{current, refresh, refresh_in_background, Current, Origin, CACHE_FILE};

pub use termorcharness_core::compat::{
    Compatibility, Manifest, Policy, RangeStatus, Status, EMBEDDED,
};

/// Where the manifest is published: the public repository makescape/termorcharness-compat (decided
/// on 08/11/2026, termorcharness's own repository being private).
pub const PUBLISHED_URL: &str =
    "https://raw.githubusercontent.com/makescape/termorcharness-compat/main/manifest.json";
/// The address read online: the published one, never in the tests of this crate, which
/// reach no network.
pub const COMPAT_URL: Option<&str> = if cfg!(test) {
    None
} else {
    Some(PUBLISHED_URL)
};
/// Overrides [`COMPAT_URL`]: an `https://` address, or `off` for none.
pub const URL_ENV: &str = "TERMORCHARNESS_COMPAT_URL";

/// [`Compatibility`] as the window reads it (`termorcharness_rpc::programs`).
pub fn wire(compatibility: &Compatibility) -> termorcharness_rpc::programs::Compatibility {
    use termorcharness_rpc::programs::Status as Wire;
    termorcharness_rpc::programs::Compatibility {
        status: match compatibility.status {
            Status::Supported => Wire::Supported,
            Status::Graceful => Wire::Graceful,
            Status::Unsupported => Wire::Unsupported,
            Status::Broken => Wire::Broken,
            Status::Unknown => Wire::Unknown,
        },
        message: compatibility.message.clone(),
        recommended_version: compatibility.recommended_version.clone(),
        recommended_range: compatibility.recommended_range.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// termorcharness-core's word and the window's read the same, whatever the status.
    #[test]
    fn the_wire_compatibility_reads_as_termorcharness_cores() {
        for status in [
            Status::Supported,
            Status::Graceful,
            Status::Unsupported,
            Status::Broken,
            Status::Unknown,
        ] {
            let compatibility = Compatibility {
                status,
                message: Some("m".into()),
                recommended_version: None,
                recommended_range: Some("=1.0.0".into()),
            };
            assert_eq!(
                serde_json::to_value(&compatibility).unwrap(),
                serde_json::to_value(wire(&compatibility)).unwrap()
            );
        }
    }

    /// A manifest read online may break a version, never vouch for one this build did not
    /// check: termorcharness's isolation of Codex and OpenCode was measured on the embedded ones.
    #[test]
    fn an_online_manifest_narrows_and_never_widens() {
        let online = Manifest::parse(
            br#"{"version": 99, "compatibility": [
                {"engine": "opencode", "termorcharnessRange": ">=0.0.0", "ranges": [
                    {"range": ">=2.0.0", "status": "supported"}]},
                {"engine": "codex", "termorcharnessRange": ">=0.0.0", "ranges": [
                    {"range": "=0.164.0", "status": "broken"}]}]}"#,
        )
        .unwrap();
        let wider = online.resolve("opencode", "OpenCode", Some("2.3.0"));
        assert_eq!(wider.status, Status::Unknown);
        let validated = online.resolve(
            "opencode",
            "OpenCode",
            Some(termorcharness_engine_acp::opencode::OPENCODE_VERSION),
        );
        assert_eq!(validated.status, Status::Supported);
        let broken = online.resolve(
            "codex",
            "Codex",
            Some(termorcharness_engine_codex::CODEX_VERSION),
        );
        assert_eq!(broken.status, Status::Broken);
    }

    /// A change of a validated version must come with the manifest: a version the
    /// contract test checked is the only one the embedded manifest supports.
    #[test]
    fn the_embedded_manifest_supports_the_validated_versions_only() {
        let manifest = Manifest::embedded();
        let validated = [
            ("codex", termorcharness_engine_codex::CODEX_VERSION),
            ("claude", termorcharness_engine_claude::CLAUDE_VERSION),
            (
                "opencode",
                termorcharness_engine_acp::opencode::OPENCODE_VERSION,
            ),
        ];
        assert_eq!(manifest.compatibility.len(), validated.len());
        for (engine, version) in validated {
            let policy = manifest
                .policy(engine, termorcharness_core::VERSION)
                .unwrap();
            assert_eq!(policy.recommended_version.as_deref(), Some(version));
            for entry in &policy.ranges {
                assert_eq!(entry.range, format!("={version}"), "{engine}");
                assert_eq!(entry.status, Status::Supported, "{engine}");
            }
            let found = manifest.resolve(engine, engine, Some(version));
            assert_eq!((found.status, found.message), (Status::Supported, None));
        }
        // Nothing else is said: never a version made up as broken.
        let pinned = termorcharness_engine_codex::CODEX_VERSION;
        let (prefix, patch) = pinned.rsplit_once('.').unwrap();
        let newer = format!("{prefix}.{}", patch.parse::<u64>().unwrap() + 1);
        let other = manifest.resolve("codex", "Codex", Some(&newer));
        assert_eq!(other.status, Status::Unknown);
        assert_eq!(
            other.message,
            Some(format!("Codex {newer} n’a pas été vérifié avec cette version de termorcharness. Version recommandée : {pinned}."))
        );
        assert_eq!(
            manifest.resolve("gemini", "Gemini", Some("1.0.0")).status,
            Status::Unknown
        );
    }

    /// The CLI and the bench reach no manifest but read the embedded one's word of Codex
    /// from the engine crate (`termorcharness_engine_codex::embedded_status`): the two must agree.
    #[test]
    fn the_embedded_manifest_says_of_codex_what_the_cli_reads() {
        let manifest = Manifest::embedded();
        let validated = termorcharness_engine_codex::CODEX_VERSION;
        for version in [
            Some(validated),
            Some("0.0.1"),
            Some("0.163.9"),
            Some("0.167.1"),
            Some("9.0.0"),
            Some("0.168.0-alpha.1"),
            Some("codex"),
            None,
        ] {
            let status = manifest.resolve("codex", "Codex", version).status;
            assert_eq!(
                serde_json::to_value(status).unwrap(),
                termorcharness_engine_codex::embedded_status(version),
                "{version:?}"
            );
        }
    }

    fn policy(ranges: serde_json::Value) -> Manifest {
        Manifest::parse(
            serde_json::json!({ "version": 2, "compatibility": [
                { "engine": "claude", "termorcharnessRange": ">=0.1.0", "recommendedRange": ">=2.1.300", "ranges": ranges }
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
            Some("Claude Code 1.9.0 est connu pour ne pas marcher avec cette version de termorcharness. Version recommandée : >=2.1.300.")
        );
    }

    #[test]
    fn a_policy_holds_for_its_termorcharness_versions_only() {
        let manifest = policy(serde_json::json!([{ "range": "=2.1.319", "status": "supported" }]));
        let at = |termorcharness: &str| {
            manifest
                .resolve_for("claude", "Claude", Some("2.1.319"), termorcharness)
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
        assert!(one(
            serde_json::json!({ "engine": "codex", "termorcharnessRange": "~1", "ranges": [] })
        )
        .is_err());
        assert!(
            one(
                serde_json::json!({ "engine": "codex", "termorcharnessRange": ">=0.1.0",
            "ranges": [{ "range": "=1.0.0", "status": "fine" }] })
            )
            .is_err(),
            "unknown status"
        );
        assert!(one(serde_json::json!({ "engine": "codex", "termorcharnessRange": ">=0.1.0", "recommendedVersion": "1.0.0",
            "ranges": [{ "range": "=1.0.0", "status": "graceful" }] })).is_err(), "recommended but not supported");
        assert!(one(
            serde_json::json!({ "engine": "", "termorcharnessRange": ">=0.1.0", "ranges": [] })
        )
        .is_err());
        assert!(Manifest::parse(b"pas du json").is_err());
        // Fields it does not know are left aside: a later manifest may add some.
        let later = parse(
            serde_json::json!({ "version": 3, "models": {}, "compatibility": [
                { "engine": "codex", "termorcharnessRange": ">=0.1.0", "notes": "x", "ranges": [{ "range": "=1.0.0", "status": "supported" }] }
            ]}),
        );
        assert_eq!(later.unwrap().version, 3);
    }
}
