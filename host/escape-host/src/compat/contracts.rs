//! Each driver declares the suite which can validate its installed CLI without a paid model call.
use sha2::{Digest, Sha256};
use std::sync::OnceLock;

pub struct Contract {
    pub package: &'static str,
    pub suite: &'static str,
    pub version_env: &'static str,
    pub sources: &'static [(&'static str, &'static [u8])],
    hash: OnceLock<String>,
}

impl Contract {
    pub fn digest(&self) -> String {
        self.hash
            .get_or_init(|| {
                let mut hash = Sha256::new();
                for (name, bytes) in self.sources {
                    hash.update(name.as_bytes());
                    hash.update([0]);
                    hash.update(bytes);
                }
                hash.update(include_bytes!(concat!(
                    env!("CARGO_MANIFEST_DIR"),
                    "/../../Cargo.lock"
                )));
                hash.update(include_bytes!(concat!(
                    env!("CARGO_MANIFEST_DIR"),
                    "/../../crates/escape-core/src/engine_env.rs"
                )));
                hash.update(include_bytes!(concat!(
                    env!("CARGO_MANIFEST_DIR"),
                    "/../../crates/escape-sandbox/src/lib.rs"
                )));
                hash.update(escape_core::VERSION.as_bytes());
                format!("{:x}", hash.finalize())
            })
            .clone()
    }
}

macro_rules! source {
    ($package:literal, $path:literal) => {
        (
            $path,
            include_bytes!(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/../../crates/",
                $package,
                "/",
                $path
            )) as &[u8],
        )
    };
}

pub static CODEX: Contract = Contract {
    package: "escape-engine-codex",
    suite: "contract",
    version_env: "ESCAPE_CODEX_CONTRACT_VERSION",
    hash: OnceLock::new(),
    sources: &[
        source!("escape-engine-codex", "src/lib.rs"),
        source!("escape-engine-codex", "src/config.rs"),
        source!("escape-engine-codex", "src/client.rs"),
        source!("escape-engine-codex", "src/engine.rs"),
        source!("escape-engine-codex", "src/tools.rs"),
        source!("escape-engine-codex", "src/catalog.rs"),
        source!("escape-engine-codex", "src/auth.rs"),
        source!("escape-engine-codex", "src/accounts.rs"),
        source!("escape-engine-codex", "src/release.rs"),
        source!("escape-engine-codex", "tests/contract.rs"),
        source!("escape-engine-codex", "Cargo.toml"),
    ],
};

pub static CLAUDE: Contract = Contract {
    package: "escape-engine-claude",
    suite: "contract",
    version_env: "ESCAPE_CLAUDE_CONTRACT_VERSION",
    hash: OnceLock::new(),
    sources: &[
        source!("escape-engine-claude", "src/accounts.rs"),
        source!("escape-engine-claude", "src/auth.rs"),
        source!("escape-engine-claude", "src/context.rs"),
        source!("escape-engine-claude", "src/engine/account.rs"),
        source!("escape-engine-claude", "src/engine/catalog.rs"),
        source!("escape-engine-claude", "src/engine/control.rs"),
        source!("escape-engine-claude", "src/engine/events.rs"),
        source!("escape-engine-claude", "src/engine/mcp.rs"),
        source!("escape-engine-claude", "src/engine/mod.rs"),
        source!("escape-engine-claude", "src/engine/usage.rs"),
        source!("escape-engine-claude", "src/lib.rs"),
        source!("escape-engine-claude", "src/stream.rs"),
        source!("escape-engine-claude", "src/sdk.rs"),
        source!("escape-engine-claude", "tests/sdk_contract.rs"),
        source!("escape-engine-claude", "tests/contract.rs"),
        source!("escape-engine-claude", "Cargo.toml"),
        (
            "bridge/main.ts",
            include_bytes!(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/../../claude-sdk/src/main.ts"
            )),
        ),
        (
            "bridge/protocol.ts",
            include_bytes!(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/../../claude-sdk/src/protocol.ts"
            )),
        ),
        (
            "bridge/package.json",
            include_bytes!(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/../../claude-sdk/package.json"
            )),
        ),
        (
            "bridge/bun.lock",
            include_bytes!(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/../../claude-sdk/bun.lock"
            )),
        ),
    ],
};

pub static OPENCODE: Contract = Contract {
    package: "escape-engine-acp",
    suite: "opencode",
    version_env: "ESCAPE_OPENCODE_CONTRACT_VERSION",
    hash: OnceLock::new(),
    sources: &[
        source!("escape-engine-acp", "src/bridge/fifo.rs"),
        source!("escape-engine-acp", "src/bridge/mod.rs"),
        source!("escape-engine-acp", "src/catalog.rs"),
        source!("escape-engine-acp", "src/check.rs"),
        source!("escape-engine-acp", "src/client.rs"),
        source!("escape-engine-acp", "src/engine/mod.rs"),
        source!("escape-engine-acp", "src/engine/turn.rs"),
        source!("escape-engine-acp", "src/lib.rs"),
        source!("escape-engine-acp", "src/mcp.rs"),
        source!("escape-engine-acp", "src/opencode.rs"),
        source!("escape-engine-acp", "src/rpc.rs"),
        source!("escape-engine-acp", "src/setup.rs"),
        source!("escape-engine-acp", "tests/opencode.rs"),
        source!("escape-engine-acp", "Cargo.toml"),
    ],
};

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
            } else if path.extension().is_some_and(|ext| ext == "rs") {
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
                .join("../../crates")
                .join(contract.package);
            assert!(root
                .join("tests")
                .join(format!("{}.rs", contract.suite))
                .is_file());
            let mut actual = Vec::new();
            modules(&root.join("src"), &root, &mut actual);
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
    }
}
