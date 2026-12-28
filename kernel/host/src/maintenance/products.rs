//! What orcharness knows of how each engine of the registry is distributed: its program's
//! name, its npm packages and its own installer, if it has one. An engine absent from
//! here (an ACP agent added later) is only recognized when Homebrew owns it.
use std::path::{Path, PathBuf};

/// The installer an engine ships itself, which updates in place.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NativeInstaller {
    /// `~/.local/bin/claude` and `~/.local/share/claude/`: `claude update`.
    Claude,
    /// `<CODEX_HOME>/packages/standalone/…`: `codex update`, with that `CODEX_HOME`.
    CodexStandalone,
    /// `~/.opencode/bin/opencode`, written by `curl … opencode.ai/install | bash`:
    /// `opencode upgrade --method curl`.
    OpenCode,
    /// `~/.grok/downloads/grok-<version>-…`, linked from `~/.grok/bin` and `~/.local/bin`:
    /// `grok update`.
    Grok,
}

impl NativeInstaller {
    /// Its name in the window's view (`owner.installer`) and in its lock key.
    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Claude => "claude",
            Self::CodexStandalone => "codex-standalone",
            Self::OpenCode => "opencode",
            Self::Grok => "grok",
        }
    }

    /// The program a terminal runs. The window shows this (`codex update`), never the
    /// path of the binary orcharness starts.
    pub(crate) fn program(self) -> &'static str {
        match self {
            Self::Claude => "claude",
            Self::CodexStandalone => "codex",
            Self::OpenCode => "opencode",
            Self::Grok => "grok",
        }
    }

    /// The arguments that update it in place.
    pub(crate) fn args(self) -> &'static [&'static str] {
        match self {
            Self::Claude | Self::CodexStandalone | Self::Grok => &["update"],
            // Its own updater would guess the method again; it was proven here.
            Self::OpenCode => &["upgrade", "--method", "curl"],
        }
    }

    /// Only a program at its own place is its own: elsewhere the updater could act on
    /// another install. `claude update`, as T3 Code runs it, finds its own.
    pub(crate) fn requires_its_path(self) -> bool {
        !matches!(self, Self::Claude)
    }
}

/// How one engine is distributed.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Product {
    /// The program's name along the PATH.
    pub binary: &'static str,
    /// Its npm packages, the current one first. OpenCode 2 is `@opencode/cli`, its
    /// 1.x line `opencode-ai`: the path proves which one a global install is.
    pub packages: &'static [&'static str],
    pub native: Option<NativeInstaller>,
}

const CODEX: Product = Product {
    binary: "codex",
    packages: &["@openai/codex"],
    native: Some(NativeInstaller::CodexStandalone),
};

const CLAUDE: Product = Product {
    binary: "claude",
    packages: &["@anthropic-ai/claude-code"],
    native: Some(NativeInstaller::Claude),
};

const OPENCODE: Product = Product {
    binary: "opencode",
    packages: &["@opencode/cli", "opencode-ai"],
    native: Some(NativeInstaller::OpenCode),
};

const GROK: Product = Product {
    binary: "grok",
    packages: &[],
    native: Some(NativeInstaller::Grok),
};

/// The product of an engine of the registry, by its id; an unknown one has its id
/// for program name, and nothing else known.
pub(crate) fn of(engine: &'static str) -> Product {
    match engine {
        "codex" => CODEX,
        "claude" => CLAUDE,
        "opencode" => OPENCODE,
        "grok" => GROK,
        other => Product {
            binary: other,
            packages: &[],
            native: None,
        },
    }
}

/// Where the installer of `product` puts its program, for a machine whose login PATH
/// does not have it: `~/.local/bin` of Claude and Codex, `~/.opencode/bin`.
pub(crate) fn usual_places(product: &Product, home: &Path) -> Vec<PathBuf> {
    let exe = std::env::consts::EXE_SUFFIX;
    let name = format!("{}{exe}", product.binary);
    match product.native {
        Some(NativeInstaller::Claude | NativeInstaller::CodexStandalone) => {
            vec![home.join(".local/bin").join(name)]
        }
        Some(NativeInstaller::OpenCode) => vec![home.join(".opencode/bin").join(name)],
        Some(NativeInstaller::Grok) => vec![home.join(".grok/bin").join(name)],
        None => Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every engine of the registry is known here, or is generic by design: Antigravity
    /// installs and updates by its own official installer, which orcharness does not drive.
    #[test]
    fn every_engine_of_the_registry_is_described() {
        for id in crate::engines::ENGINE_IDS.iter() {
            let runtime = crate::engines::EngineChoice::parse(id).unwrap().runtime();
            if runtime.is_api() {
                continue;
            }
            if runtime.id() == "agy" {
                let product = of(runtime.id());
                assert_eq!(product.binary, "agy");
                assert!(product.native.is_none() && product.packages.is_empty());
                continue;
            }
            let product = of(runtime.id());
            assert_eq!(product.binary, runtime.id());
            let native = product.native.expect(id);
            assert_eq!(native.program(), product.binary);
            // Grok is no npm package: its installer alone is known.
            assert_eq!(product.packages.is_empty(), id == &"grok", "{id}");
        }
        let unknown = of("other");
        assert!(unknown.native.is_none() && unknown.packages.is_empty());
    }

    #[test]
    fn the_installers_update_in_place() {
        assert_eq!(NativeInstaller::Claude.args(), ["update"]);
        assert_eq!(
            NativeInstaller::OpenCode.args(),
            ["upgrade", "--method", "curl"]
        );
        assert!(!NativeInstaller::Claude.requires_its_path());
        assert!(NativeInstaller::CodexStandalone.requires_its_path());
    }
}
