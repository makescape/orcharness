//! The pinned Codex version, its official packages and where an installed copy lives.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

/// The Codex version the contract test (`tests/contract.rs`) validated: the one escape
/// installs, and the only one the CLI and the bench drive in escape mode. The app also
/// runs the machine's Codex in another version that its compatibility manifest says is
/// supported (`compat/` of `escape-host`, DEV-ESC-82). Bump it after the contract test
/// passes against the new version, and update [`PACKAGES`] and that manifest.
pub const CODEX_VERSION: &str = "0.164.0";

/// sha256 of the official package of [`CODEX_VERSION`], per target, as GitHub
/// publishes them for the release.
const PACKAGES: [(&str, &str); 6] = [
    (
        "aarch64-apple-darwin",
        "dd99e9092270691a67bdde7be04ac283dea9da8e86cbde356c2cc851a79205fa",
    ),
    (
        "x86_64-apple-darwin",
        "cfb2a9988d7ea448511166a35789af07a0065d1117db54350b17d46cf03d0294",
    ),
    (
        "aarch64-pc-windows-msvc",
        "735deb6af84fd927084429f7a371ee38670a013baace6df24985780f7ef67355",
    ),
    (
        "x86_64-pc-windows-msvc",
        "700116be3143576d006467af8576f7f4c9dada1feddfdb7f69743bfde0997018",
    ),
    (
        "aarch64-unknown-linux-musl",
        "5918add6c7e9cf1e14a9af1b4c0f4bf1d24a43903faac26df5dc4c019ea91bd5",
    ),
    (
        "x86_64-unknown-linux-musl",
        "3ec55053109608d5038f7e50750f7d25f768dfd740fef071aa710e2559b63aac",
    ),
];

/// The official package of the pinned Codex for this machine.
#[derive(Debug, Clone, PartialEq)]
pub struct Release {
    /// `<version>-<target>`, the layout of Codex's own standalone installer.
    pub name: String,
    pub url: String,
    pub sha256: &'static str,
}

impl Release {
    /// Where escape keeps it: the engine sandbox can read the data directory.
    pub fn dir(&self, data_dir: &Path) -> PathBuf {
        data_dir.join("runtime/codex").join(&self.name)
    }
}

pub fn release() -> Option<Release> {
    let system = if cfg!(windows) {
        "pc-windows-msvc"
    } else if cfg!(target_os = "linux") {
        "unknown-linux-musl"
    } else {
        "apple-darwin"
    };
    let target = format!("{}-{system}", std::env::consts::ARCH);
    let (_, sha256) = PACKAGES.iter().find(|(name, _)| *name == target)?;
    Some(Release {
        name: format!("{CODEX_VERSION}-{target}"),
        url: format!(
            "https://github.com/openai/codex/releases/download/rust-v{CODEX_VERSION}/codex-package-{target}.tar.gz"
        ),
        sha256,
    })
}

/// The program of escape's copy of the pinned Codex, where it is or would be.
pub fn installed_program(data_dir: &Path) -> Option<PathBuf> {
    release().map(|release| {
        release
            .dir(data_dir)
            .join(format!("bin/codex{}", std::env::consts::EXE_SUFFIX))
    })
}

/// A Codex found on the PATH gives way to the one escape installed: that one
/// is at the pinned version.
pub(crate) fn prefer_installed(program: OsString, data_dir: &Path) -> OsString {
    match installed_program(data_dir) {
        Some(path) if program == "codex" && path.exists() => path.into(),
        _ => program,
    }
}

/// The pinned release kept by Codex's standalone installer, untouched by later updates,
/// if it is on this machine.
pub fn standalone_program() -> Option<PathBuf> {
    // Same `<version>-<target>` as escape's own copy, Linux included.
    let pinned = release()
        .zip(escape_platform::home_dir())
        .map(|(release, home)| {
            home.join(".codex/packages/standalone/releases")
                .join(release.name)
                .join(format!("bin/codex{}", std::env::consts::EXE_SUFFIX))
        })?;
    pinned.exists().then_some(pinned)
}

/// The Codex binary of the CLI and the bench when `ESCAPE_CODEX` is not set: the pinned
/// release kept by the standalone installer, else `codex` from the PATH. Any other
/// version is refused by the engine.
pub fn default_program() -> OsString {
    standalone_program().map_or_else(|| "codex".into(), PathBuf::into_os_string)
}

/// `userAgent` reads `<client>/<version> (<os>) …`.
pub fn version_from_user_agent(agent: &str) -> Option<String> {
    let (_, version) = agent.split_whitespace().next()?.split_once('/')?;
    (!version.is_empty()).then(|| version.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_package_of_this_machine_is_the_pinned_version() {
        let release = release().unwrap();
        assert!(release.url.contains(&format!("rust-v{CODEX_VERSION}/")));
        assert!(release.url.ends_with(".tar.gz"));
        assert_eq!(release.sha256.len(), 64);
    }

    #[test]
    fn the_installed_codex_replaces_the_one_of_the_path_only() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(prefer_installed("codex".into(), dir.path()), "codex");
        let name = format!("bin/codex{}", std::env::consts::EXE_SUFFIX);
        let binary = release().unwrap().dir(dir.path()).join(name);
        std::fs::create_dir_all(binary.parent().unwrap()).unwrap();
        std::fs::write(&binary, "").unwrap();
        assert_eq!(prefer_installed("codex".into(), dir.path()), binary);
        assert_eq!(
            prefer_installed("/pinned/codex".into(), dir.path()),
            "/pinned/codex"
        );
    }

    #[test]
    fn the_version_is_read_from_the_user_agent() {
        let agent =
            "escape-harness/0.164.0 (Mac OS 26.6.2; arm64) ghostty/1.3.2 (escape-harness; 0.0.1)";
        assert_eq!(version_from_user_agent(agent).as_deref(), Some("0.164.0"));
        assert_eq!(version_from_user_agent("codex"), None);
        assert_eq!(version_from_user_agent("codex/ (x)"), None);
        assert_eq!(version_from_user_agent(""), None);
    }
}
