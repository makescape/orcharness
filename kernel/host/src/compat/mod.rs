//! The compatibility manifest of the engines' programs (DEV-ESC-82), after T3 Code's
//! (`providerCompatibility.ts`, `model-manifest.json` of pingdotgg/t3code): for each engine
//! and range of orcharness versions, which program versions are `supported`, `graceful`,
//! `unsupported` or `broken`; any other is `unknown`. What a manifest says offline is
//! `orcharness_kernel_core::compat`'s, shared with the CLI and the bench; the choice of a program
//! (`programs/`) and the window only read [`Compatibility`].
//!
//! The manifest in use is the embedded one ([`EMBEDDED`]), holding only what a contract test
//! checked, with this machine's local contract results ([`validation`]). Nothing is read
//! online: the manifest once fetched from makescape/orcharness-compat never differed
//! from the embedded one, and that repository is gone (06/12/2026). A
//! `compat-manifest.json` an older build cached in the data directory is not read.
pub mod contracts;
pub mod validation;
/// Read by orcharness-kernel-core, whose rule of which version runs (`engine_program`) compares with it.
pub use orcharness_kernel_core::semver;

pub use orcharness_kernel_core::compat::{
    Compatibility, Manifest, Policy, RangeStatus, Status, EMBEDDED,
};
pub use orcharness_rpc::programs::Origin;

use std::path::Path;
use std::sync::Arc;

/// The manifest in use on a machine.
#[derive(Debug, Clone)]
pub struct Current {
    /// Compatibility manifest currently used for program selection.
    pub manifest: Arc<Manifest>,
    /// Always [`Origin::Embedded`]: the RPC contract keeps its other values.
    pub origin: Origin,
}

/// The manifest in use: the embedded one with the local contract results of `data_dir`,
/// read afresh each time (a result recorded meanwhile counts without a restart).
pub fn current(data_dir: &Path) -> Current {
    validation::apply(
        Current {
            manifest: Arc::new(Manifest::embedded()),
            origin: Origin::Embedded,
        },
        data_dir,
    )
}

/// [`Compatibility`] as the window reads it (`orcharness_rpc::programs`).
pub fn wire(compatibility: &Compatibility) -> orcharness_rpc::programs::Compatibility {
    use orcharness_rpc::programs::Status as Wire;
    orcharness_rpc::programs::Compatibility {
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

    /// orcharness-kernel-core's word and the window's read the same, whatever the status.
    #[test]
    fn the_wire_compatibility_reads_as_orcharness_kernel_cores() {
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

    /// A manifest other than the embedded one may break a version, never vouch for one this
    /// build did not check: orcharness's isolation of Codex and OpenCode was measured on
    /// the embedded ones.
    #[test]
    fn another_manifest_narrows_and_never_widens() {
        let online = Manifest::parse(
            br#"{"version": 99, "compatibility": [
                {"engine": "opencode", "orcharnessRange": ">=0.0.0", "ranges": [
                    {"range": ">=2.0.0", "status": "supported"}]},
                {"engine": "codex", "orcharnessRange": ">=0.0.0", "ranges": [
                    {"range": "=0.164.0", "status": "broken"}]}]}"#,
        )
        .unwrap();
        let wider = online.resolve("opencode", "OpenCode", Some("2.3.0"));
        assert_eq!(wider.status, Status::Unknown);
        let validated = online.resolve(
            "opencode",
            "OpenCode",
            Some(orcharness_kernel_engine_acp::opencode::OPENCODE_VERSION),
        );
        assert_eq!(validated.status, Status::Supported);
        let broken = online.resolve(
            "codex",
            "Codex",
            Some(orcharness_kernel_engine_codex::CODEX_VERSION),
        );
        assert_eq!(broken.status, Status::Broken);
    }

    /// A change of a validated version must come with the manifest: a version the
    /// contract test checked is the only one the embedded manifest supports.
    #[test]
    fn the_embedded_manifest_supports_the_validated_versions_only() {
        let manifest = Manifest::embedded();
        let validated = [
            ("codex", orcharness_kernel_engine_codex::CODEX_VERSION),
            ("claude", orcharness_kernel_engine_claude::CLAUDE_VERSION),
            (
                "opencode",
                orcharness_kernel_engine_acp::opencode::OPENCODE_VERSION,
            ),
            ("grok", orcharness_kernel_engine_acp::grok::GROK_VERSION),
        ];
        assert_eq!(manifest.compatibility.len(), validated.len());
        for (engine, version) in validated {
            let policy = manifest
                .policy(engine, orcharness_kernel_core::VERSION)
                .unwrap();
            assert_eq!(policy.recommended_version.as_deref(), Some(version));
            // Keep managed installation pins independent of exact client versions
            // that passed the local contract. Never admit untested intermediates.
            let (other, untested) = match engine {
                "codex" => ("0.179.0", ["0.164.1", "0.178.0", "0.179.1"]),
                "claude" => ("2.1.319", ["2.1.320", "2.1.352", "2.1.354"]),
                "opencode" => ("2.6.4", ["2.5.2", "2.6.3", "2.6.5"]),
                "grok" => (version, ["1.0.106", "1.0.115", "1.0.117"]),
                _ => unreachable!(),
            };
            for untested in untested {
                assert_eq!(
                    manifest.resolve(engine, engine, Some(untested)).status,
                    Status::Unknown
                );
            }
            // One exact version for a driver validated once (Grok).
            let mut checked = vec![version, other];
            checked.dedup();
            assert_eq!(
                policy.recommended_range.as_deref(),
                Some(
                    match other == version {
                        true => format!("={version}"),
                        false => format!("={version} || ={other}"),
                    }
                    .as_str()
                )
            );
            assert_eq!(policy.ranges.len(), checked.len(), "{engine}");
            for (entry, checked) in policy.ranges.iter().zip(checked) {
                assert_eq!(entry.range, format!("={checked}"), "{engine}");
                assert_eq!(entry.status, Status::Supported, "{engine}");
                let found = manifest.resolve(engine, engine, Some(checked));
                assert_eq!((found.status, found.message), (Status::Supported, None));
            }
        }
        // Nothing else is said: never a version made up as broken.
        let pinned = orcharness_kernel_engine_codex::CODEX_VERSION;
        let (prefix, patch) = pinned.rsplit_once('.').unwrap();
        let newer = format!("{prefix}.{}", patch.parse::<u64>().unwrap() + 1);
        let other = manifest.resolve("codex", "Codex", Some(&newer));
        assert_eq!(other.status, Status::Unknown);
        assert_eq!(
            other.message,
            Some(format!("Codex {newer} was not checked with this version of orcharness. Recommended version: {pinned}."))
        );
        assert_eq!(
            manifest.resolve("gemini", "Gemini", Some("1.0.0")).status,
            Status::Unknown
        );
    }

    /// The CLI and the bench reach no manifest but read the embedded one's word of Codex
    /// from the engine crate (`orcharness_kernel_engine_codex::embedded_status`): the two must agree.
    #[test]
    fn the_embedded_manifest_says_of_codex_what_the_cli_reads() {
        let manifest = Manifest::embedded();
        let validated = orcharness_kernel_engine_codex::CODEX_VERSION;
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
                orcharness_kernel_engine_codex::embedded_status(version),
                "{version:?}"
            );
        }
    }

    fn policy(versions: &str, ranges: serde_json::Value) -> Manifest {
        Manifest::parse(
            serde_json::json!({ "version": 2, "compatibility": [
                { "engine": "claude", "orcharnessRange": versions, "recommendedRange": ">=2.1.300", "ranges": ranges }
            ]})
            .to_string()
            .as_bytes(),
        )
        .unwrap()
    }

    #[test]
    fn the_first_range_that_holds_gives_the_status_and_its_message() {
        let manifest = policy(
            ">=0.0.1",
            serde_json::json!([
                { "range": ">=2.1.300", "status": "supported" },
                { "range": ">=2.1.111 <2.1.300", "status": "graceful" },
                { "range": ">=2.0.0 <2.1.111", "status": "unsupported" },
                { "range": "<2.0.0", "status": "broken" },
            ]),
        );
        let status = |v: &str| manifest.resolve("claude", "Claude Code", Some(v)).status;
        assert_eq!(status("2.1.319"), Status::Supported);
        assert_eq!(status("2.1.200"), Status::Graceful);
        assert_eq!(status("2.0.5"), Status::Unsupported);
        assert_eq!(status("1.9.0"), Status::Broken);
        // A prerelease or a version that does not read is unknown, as in T3 Code.
        assert_eq!(status("2.1.400-beta"), Status::Unknown);
        let unread = manifest.resolve("claude", "Claude Code", None);
        assert_eq!(unread.status, Status::Unknown);
        assert!(unread.message.unwrap().contains("unreadable"));
        let broken = manifest.resolve("claude", "Claude Code", Some("1.9.0"));
        assert_eq!(
            broken.message.as_deref(),
            Some("Claude Code 1.9.0 is known not to work with this version of orcharness. Recommended version: >=2.1.300.")
        );
    }

    #[test]
    fn a_policy_holds_for_its_orcharness_kernel_versions_only() {
        let manifest = policy(
            ">=0.1.0",
            serde_json::json!([{ "range": "=2.1.319", "status": "supported" }]),
        );
        let at = |orcharness: &str| {
            manifest
                .resolve_for("claude", "Claude", Some("2.1.319"), orcharness)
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
            serde_json::json!({ "engine": "codex", "orcharnessRange": "~1", "ranges": [] })
        )
        .is_err());
        assert!(
            one(
                serde_json::json!({ "engine": "codex", "orcharnessRange": ">=0.1.0",
            "ranges": [{ "range": "=1.0.0", "status": "fine" }] })
            )
            .is_err(),
            "unknown status"
        );
        assert!(one(serde_json::json!({ "engine": "codex", "orcharnessRange": ">=0.1.0", "recommendedVersion": "1.0.0",
            "ranges": [{ "range": "=1.0.0", "status": "graceful" }] })).is_err(), "recommended but not supported");
        assert!(one(
            serde_json::json!({ "engine": "", "orcharnessRange": ">=0.1.0", "ranges": [] })
        )
        .is_err());
        assert!(Manifest::parse(b"not json").is_err());
        // Fields it does not know are left aside: a later manifest may add some.
        let later = parse(
            serde_json::json!({ "version": 3, "models": {}, "compatibility": [
                { "engine": "codex", "orcharnessRange": ">=0.1.0", "notes": "x", "ranges": [{ "range": "=1.0.0", "status": "supported" }] }
            ]}),
        );
        assert_eq!(later.unwrap().version, 3);
    }
}
