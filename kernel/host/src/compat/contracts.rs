//! Each driver declares the suites which validate its installed CLI without a paid model
//! call: its engine crate does (`CONTRACT`), so that the CLI matches local results with the
//! same digest (`orcharness_kernel_core::compat::validation::Contract`).
pub use orcharness_kernel_core::compat::validation::Contract;
pub use orcharness_kernel_engine_acp::grok::CONTRACT as GROK;
#[cfg(feature = "agy")]
pub use orcharness_kernel_engine_acp::native::agy::CONTRACT as AGY;
pub use orcharness_kernel_engine_acp::opencode::CONTRACT as OPENCODE;
pub use orcharness_kernel_engine_claude::CONTRACT as CLAUDE;
pub use orcharness_kernel_engine_codex::CONTRACT as CODEX;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engines::{descriptors, EngineChoice};
    use std::path::Path;

    fn modules(dir: &Path, root: &Path, all: &mut Vec<String>) {
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                modules(&path, root, all);
            } else if path
                .extension()
                .is_some_and(|ext| ext == "rs" || ext == "ts")
            {
                all.push(
                    path.strip_prefix(root)
                        .unwrap()
                        .to_str()
                        .unwrap()
                        .replace('\\', "/"),
                );
            }
        }
    }

    #[test]
    fn claude_fingerprints_every_sdk_bridge_module() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../claude-sdk/src");
        let mut files = Vec::new();
        modules(&root, &root, &mut files);
        for file in files {
            let path = format!("bridge/{file}");
            assert!(
                CLAUDE.sources.iter().any(|(name, _)| *name == path),
                "{path}"
            );
        }
    }

    #[test]
    fn each_registered_cli_declares_its_suite_and_all_its_adapter_modules() {
        for entry in descriptors() {
            if entry.program.is_none() {
                continue;
            }
            let driver = EngineChoice::parse(entry.id).unwrap();
            let contract = driver
                .contract()
                .unwrap_or_else(|| panic!("{} must declare a local contract", entry.id));
            assert!(driver.program_env().is_some());
            let root = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("..")
                .join(contract.package.trim_start_matches("orcharness-kernel-"));
            for suite in contract.suites() {
                let path = format!("tests/{suite}.rs");
                assert!(root.join(&path).is_file(), "{path}");
                assert!(
                    contract.sources.iter().any(|(file, _)| *file == path),
                    "{path} must invalidate results"
                );
            }
            let mut actual = Vec::new();
            modules(&root.join("src"), &root, &mut actual);
            // The native modules are compiled, and so counted, only where the ACP crate
            // builds them (its feature `agy`, whatever the host's).
            if contract.package == "orcharness-kernel-engine-acp"
                && !orcharness_kernel_engine_acp::NATIVE
            {
                actual.retain(|module| !module.starts_with("src/native/"));
            }
            let mut included: Vec<_> = contract
                .sources
                .iter()
                .map(|(name, _)| name.to_string())
                .filter(|name| name.starts_with("src/"))
                .collect();
            actual.sort();
            included.sort();
            assert_eq!(
                actual, included,
                "{}: new modules must invalidate results",
                entry.id
            );
        }
        assert_ne!(CODEX.digest(), CLAUDE.digest());
        assert_ne!(CLAUDE.digest(), OPENCODE.digest());
        assert_eq!(
            CLAUDE.suites().collect::<Vec<_>>(),
            ["contract", "sdk_contract"]
        );
        assert_eq!(CODEX.suites().collect::<Vec<_>>(), ["contract"]);
        assert_eq!(OPENCODE.suites().collect::<Vec<_>>(), ["opencode"]);
        #[cfg(feature = "agy")]
        {
            assert_ne!(OPENCODE.digest(), AGY.digest());
            // `validate-engine agy` builds its suite with the feature that compiles it.
            assert_eq!(AGY.features, ["agy"]);
        }
    }
}
