//! DEV-ESC-97: the pinned Codex installed by npm, pnpm and Bun (in a temporary
//! folder, never the user's installs) starts under the engine sandbox, with and
//! without a `NODE_OPTIONS` that preloads a file outside the readable roots (as
//! cmux hands its terminals). Starting is `initialize` answered: no model call.
//!
//! Needs the network and the three installers: ignored by default. Run with
//! `ORCHARNESS_KERNEL_CONTRACT_REQUIRED=1 cargo test -p orcharness-kernel-engine-codex --test installers -- --ignored`
//! (a missing installer then fails instead of skipping).
#![cfg(unix)]
use orcharness_kernel_engine_codex::{CodexConfig, EngineSandbox, CODEX_VERSION};
use orcharness_kernel_sandbox::testing::{backend_or_skip, install_global, INSTALLERS};

#[test]
#[ignore = "installs Codex with npm, pnpm and bun (network)"]
fn codex_installed_by_each_package_manager_starts_under_the_engine_sandbox() {
    if backend_or_skip().is_none() {
        return;
    }
    let root = tempfile::tempdir().unwrap();
    // Under the temporary folder: a denied root of the engine profile.
    let preload = root.path().join("preload.cjs");
    std::fs::write(&preload, "process.env.ORCHARNESS_KERNEL_PRELOADED = '1';\n").unwrap();
    let package = format!("@openai/codex@{CODEX_VERSION}");
    for installer in INSTALLERS {
        let Some(program) = install_global(installer, &package, "codex", root.path()) else {
            continue;
        };
        for options in [None, Some(format!("--require {}", preload.display()))] {
            // The only test of this binary: nothing else reads the environment meanwhile.
            match &options {
                Some(value) => std::env::set_var("NODE_OPTIONS", value),
                None => std::env::remove_var("NODE_OPTIONS"),
            }
            let data = tempfile::tempdir().unwrap();
            let mut config = CodexConfig::isolated(data.path());
            config.program = vec![program.clone().into()];
            config.sandbox = Some(EngineSandbox::default());
            let (_server, version) = config
                .connect_versioned()
                .unwrap_or_else(|e| panic!("{installer}, NODE_OPTIONS {options:?}: {e}"));
            assert_eq!(version.as_deref(), Some(CODEX_VERSION), "{installer}");
        }
    }
}
