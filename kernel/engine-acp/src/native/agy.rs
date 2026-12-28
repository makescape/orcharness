//! Google Antigravity CLI (`agy acp`), the first native ACP agent.
//!
//! Terms checked 01/12/2026 (Antigravity Additional Terms, section 6): running the unmodified
//! `agy` through its supported interfaces, ACP included, is allowed. Forbidden, and never done
//! here: using its credentials or entitlements outside its runtime (orcharness never reads its
//! keyring or token files, not even for quotas), modifying or bypassing its runtime, using it
//! as a raw model proxy, sharing one subscription across users.
use crate::{program_on_path, AcpAgent, AgentEnv};
use orcharness_kernel_core::compat::validation::Contract;
use orcharness_kernel_core::contract_source;
use std::path::Path;

/// `agentInfo.version` this entry was written for. Not yet validated by a run of the real
/// binary (`docs/agents/acp-native-agents.md`): the app runs the machine's version, which
/// `initialize` must then report.
pub const AGY_VERSION: &str = "1.5.16";

/// The model-free suite that validates the native driver (`tests/acp_native.rs`), over every
/// module of this crate: a change to any of them invalidates its results. Built with the
/// feature `agy`; its test of the candidate program reads `ORCHARNESS_KERNEL_AGY`.
pub static CONTRACT: Contract = Contract::new(
    "orcharness-kernel-engine-acp",
    "acp_native",
    "ORCHARNESS_KERNEL_AGY_CONTRACT_VERSION",
    &[
        contract_source!("src/bridge/fifo.rs"),
        contract_source!("src/bridge/mod.rs"),
        contract_source!("src/catalog.rs"),
        contract_source!("src/check.rs"),
        contract_source!("src/client.rs"),
        contract_source!("src/engine/mod.rs"),
        contract_source!("src/engine/tests.rs"),
        contract_source!("src/engine/turn.rs"),
        contract_source!("src/grok.rs"),
        contract_source!("src/lib.rs"),
        contract_source!("src/machine.rs"),
        contract_source!("src/mcp.rs"),
        contract_source!("src/native/agy.rs"),
        contract_source!("src/native/mod.rs"),
        contract_source!("src/native/permission.rs"),
        contract_source!("src/native/tree.rs"),
        contract_source!("src/native/turn.rs"),
        contract_source!("src/opencode.rs"),
        contract_source!("src/opencode/cleanup.rs"),
        contract_source!("src/opencode-read.ts"),
        contract_source!("src/rpc.rs"),
        contract_source!("src/setup.rs"),
        contract_source!("tests/acp_native.rs"),
        contract_source!("tests/fake_native_acp.py"),
        contract_source!("Cargo.toml"),
    ],
)
.with_features(&["agy"]);

/// The native CLI uses its existing profile and OS keyring.
fn profile_env(_: &Path) -> std::io::Result<AgentEnv> {
    Ok([
        "HOME",
        #[cfg(unix)]
        "XDG_CONFIG_HOME",
        #[cfg(unix)]
        "XDG_DATA_HOME",
        #[cfg(unix)]
        "XDG_STATE_HOME",
        #[cfg(unix)]
        "XDG_CACHE_HOME",
        #[cfg(target_os = "linux")]
        "XDG_RUNTIME_DIR",
        #[cfg(target_os = "linux")]
        "DBUS_SESSION_BUS_ADDRESS",
        #[cfg(windows)]
        "USERPROFILE",
        #[cfg(windows)]
        "APPDATA",
        #[cfg(windows)]
        "LOCALAPPDATA",
    ]
    .into_iter()
    .filter_map(|name| std::env::var_os(name).map(|value| (name.into(), value)))
    .collect())
}

/// Registry entry for the Antigravity CLI in native ACP mode.
pub static AGY: AcpAgent = AcpAgent {
    found: None,
    id: "agy",
    name: "Antigravity",
    logo: "antigravity",
    program: |_| program_on_path("agy"),
    args: &["acp"],
    agent_name: "Antigravity ACP Server",
    version: AGY_VERSION,
    env: profile_env,
    loopback: false,
    setup: None,
};
