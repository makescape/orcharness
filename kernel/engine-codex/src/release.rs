//! The pinned Codex version, its official packages, where an installed copy lives, and
//! which Codex the CLI and the bench start.

use orcharness_kernel_core::compat::Manifest;
use orcharness_kernel_core::engine_program::{self, ProgramChoice, Spec};
use std::ffi::OsString;
use std::path::{Path, PathBuf};

/// The Codex version the contract test (`tests/contract.rs`) validated: the one orcharness
/// installs, and the oldest one orcharness mode runs. The app, the CLI and the bench run the
/// machine's Codex at this version or, unchecked, at a newer one the compatibility manifest
/// does not refuse (`orcharness_kernel_core::engine_program`; the app with the manifest in use on the
/// machine, the CLI and the bench by [`choose_program`] with the same manifest read
/// offline). Bump it after the contract test passes against the new version, and update
/// [`PACKAGES`] and that manifest (`orcharness_kernel_core::compat`).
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
    /// Download URL of the pinned platform artifact.
    pub url: String,
    /// Published SHA-256 digest verified before installing the artifact.
    pub sha256: &'static str,
}

impl Release {
    /// Where orcharness keeps it: the engine sandbox can read the data directory.
    pub fn dir(&self, data_dir: &Path) -> PathBuf {
        data_dir.join("runtime/codex").join(&self.name)
    }
}

/// Returns the pinned package for this platform when an official target is available.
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

/// The program of orcharness's copy of the pinned Codex, where it is or would be.
pub fn installed_program(data_dir: &Path) -> Option<PathBuf> {
    release().map(|release| {
        release
            .dir(data_dir)
            .join(format!("bin/codex{}", std::env::consts::EXE_SUFFIX))
    })
}

/// A Codex found on the PATH gives way to the one orcharness installed: that one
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
    // Same `<version>-<target>` as orcharness's own copy, Linux included.
    let pinned = release()
        .zip(orcharness_kernel_platform::home_dir())
        .map(|(release, home)| {
            home.join(".codex/packages/standalone/releases")
                .join(release.name)
                .join(format!("bin/codex{}", std::env::consts::EXE_SUFFIX))
        })?;
    pinned.exists().then_some(pinned)
}

/// The Codex binary of [`CodexConfig::isolated`](crate::CodexConfig::isolated) when
/// `ORCHARNESS_KERNEL_CODEX` is not set: the pinned release kept by the standalone installer, else
/// `codex` from the PATH, accepted at [`CODEX_VERSION`] alone. What the contract tests
/// validate by default; orcharness-kernel-host replaces it with its choice, and the CLI and the bench
/// with [`choose_program`]'s.
pub fn default_program() -> OsString {
    standalone_program().map_or_else(|| "codex".into(), PathBuf::into_os_string)
}

/// The Codex programs of this machine, in preference order: the first `codex` along the
/// PATH of the login shell (the user's current CLI), then the validated release kept by
/// Codex's standalone installer. orcharness-kernel-host weighs them with the manifest in use on the
/// machine (`programs/`), the CLI and the bench by [`choose_program`].
pub fn machine_programs() -> Vec<PathBuf> {
    let path = orcharness_kernel_platform::shell_path::login_path();
    orcharness_kernel_platform::shell_path::find_all("codex", &path)
        .into_iter()
        .take(1)
        .chain(standalone_program())
        .collect()
}

/// What the embedded compatibility manifest (`orcharness_kernel_core::compat::EMBEDDED`) says of a
/// Codex version: `supported` for [`CODEX_VERSION`] alone, `unknown` for any other, never a
/// refusal. orcharness-kernel-host's test `the_embedded_manifest_says_of_codex_what_the_cli_reads`
/// holds it so. The CLI and the bench weigh their Codex with the manifest the app would use
/// ([`choose_program`]), this one when no data directory is given.
pub fn embedded_status(version: Option<&str>) -> &'static str {
    Manifest::embedded()
        .resolve(SPEC.id, SPEC.name, version)
        .status
        .as_str()
}

/// Codex to [`engine_program::choose`].
const SPEC: Spec<'static> = Spec {
    id: "codex",
    name: "Codex",
    command: "codex",
    validated: CODEX_VERSION,
};

/// The Codex of the CLI and the bench, chosen as orcharness-kernel-host chooses the app's (same
/// places, same rule, `orcharness_kernel_core::engine_program`), with `manifest`, the one the app
/// would use (`orcharness_kernel_core::compat::offline`): `ORCHARNESS_KERNEL_CODEX` first, whatever it is; else
/// the first of [`machine_programs`] whose version orcharness runs (the validated one, or a
/// newer one the manifest neither refuses nor excludes, unchecked); else orcharness's copy of
/// the validated version in `data_dir`; else none. Runs `--version` of the programs it
/// weighs.
pub fn choose_program(data_dir: &Path, manifest: &Manifest) -> ProgramChoice {
    let named = std::env::var_os("ORCHARNESS_KERNEL_CODEX")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from);
    let machine = match named {
        Some(_) => Vec::new(),
        None => machine_programs(),
    };
    choose_with(
        named,
        machine,
        installed_program(data_dir),
        manifest,
        read_version,
    )
}

fn choose_with(
    named: Option<PathBuf>,
    machine: Vec<PathBuf>,
    copy: Option<PathBuf>,
    manifest: &Manifest,
    read: impl Fn(&Path) -> Option<String>,
) -> ProgramChoice {
    engine_program::choose(&SPEC, named, machine, copy, manifest, read)
}

/// `<program> --version` (`codex-cli 0.167.1`), within 5 s, without orcharness's identity
/// variables; `None` when it does not answer.
fn read_version(program: &Path) -> Option<String> {
    let mut command = std::process::Command::new(program);
    command.arg("--version");
    crate::config::withhold_inherited_identity(&mut command);
    let output = crate::config::run_bounded(command, std::time::Duration::from_secs(5)).ok()?;
    String::from_utf8_lossy(&output)
        .split_whitespace()
        .last()
        .map(str::to_owned)
}

/// `userAgent` reads `<client>/<version> (<os>) …`.
pub fn version_from_user_agent(agent: &str) -> Option<String> {
    let (_, version) = agent.split_whitespace().next()?.split_once('/')?;
    (!version.is_empty()).then(|| version.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(unix)]
    use orcharness_kernel_core::compat::Status;

    #[cfg(unix)]
    fn embedded() -> Manifest {
        Manifest::embedded()
    }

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

    /// A fake `codex` running `body`.
    #[cfg(unix)]
    fn fake(dir: &Path, name: &str, body: &str) -> PathBuf {
        let path = dir.join(name);
        crate::executable_fixture::write(&path, format!("#!/bin/sh\n{body}\n"), 0o755);
        path
    }

    #[cfg(unix)]
    #[test]
    fn the_machines_latest_codex_runs_journaled_as_unchecked() {
        let dir = tempfile::tempdir().unwrap();
        let latest = fake(dir.path(), "codex", "echo 'codex-cli 0.167.1'");
        let pinned = fake(dir.path(), "pinned", "echo 'codex-cli 0.164.0'");
        let copy = fake(dir.path(), "copy", "exit 9");
        let choice = choose_with(
            None,
            vec![latest.clone(), pinned],
            Some(copy),
            &embedded(),
            read_version,
        );
        assert_eq!(
            (choice.source, &choice.program, &choice.accepted),
            ("machine", &latest, &vec!["0.167.1".to_owned()])
        );
        // Unchecked by the contract test: journaled as the manifest says, never `supported`.
        let journal = choice.journal();
        assert_eq!(
            (&journal["path"], &journal["version"], &journal["status"]),
            (
                &serde_json::json!(latest.display().to_string()),
                &serde_json::json!("0.167.1"),
                &serde_json::json!("unknown")
            )
        );
    }

    #[cfg(unix)]
    #[test]
    fn the_validated_codex_runs_journaled_as_supported() {
        let dir = tempfile::tempdir().unwrap();
        let older = fake(dir.path(), "codex", "echo 'codex-cli 0.160.0'");
        let pinned = fake(dir.path(), "pinned", "echo 'codex-cli 0.164.0'");
        // An older current CLI gives way to the validated release kept by the installer.
        let choice = choose_with(
            None,
            vec![older.clone(), pinned.clone()],
            None,
            &embedded(),
            read_version,
        );
        assert_eq!(
            (choice.source, &choice.program, &choice.accepted),
            ("machine", &pinned, &vec![CODEX_VERSION.to_owned()])
        );
        let journal = choice.journal();
        assert_eq!(
            (&journal["version"], &journal["status"]),
            (
                &serde_json::json!(CODEX_VERSION),
                &serde_json::json!("supported")
            )
        );
        assert_eq!(journal["machine"]["version"], "0.160.0");
    }

    #[cfg(unix)]
    #[test]
    fn an_older_codex_is_refused_unless_orcharness_kernel_s_copy_is_there() {
        let dir = tempfile::tempdir().unwrap();
        let older = fake(dir.path(), "codex", "echo 'codex-cli 0.160.0'");
        let silent = fake(dir.path(), "silent", "exit 1");
        let none = choose_with(
            None,
            vec![silent, older.clone()],
            Some(dir.path().join("absent")),
            &embedded(),
            read_version,
        );
        // Started as is, the engine refuses it: only the validated version passes.
        assert_eq!(
            (none.source, &none.program, &none.accepted, none.status),
            ("missing", &older, &vec![CODEX_VERSION.to_owned()], None)
        );
        let journal = none.journal();
        assert!(journal["path"].is_null() && journal["status"].is_null());
        assert_eq!(journal["machine"]["version"], "0.160.0");
        // orcharness's copy of the validated version is taken instead.
        let copy = fake(dir.path(), "copy", "exit 9");
        let choice = choose_with(
            None,
            vec![older],
            Some(copy.clone()),
            &embedded(),
            read_version,
        );
        assert_eq!(
            (choice.source, &choice.program, &choice.accepted),
            ("orcharness", &copy, &vec![CODEX_VERSION.to_owned()])
        );
        // Nothing at all: `codex` from the PATH, for the engine to say it is missing.
        let nothing = choose_with(None, Vec::new(), None, &embedded(), read_version);
        assert_eq!(nothing.program, PathBuf::from("codex"));
        assert!(nothing.machine.is_none());
    }

    #[cfg(unix)]
    #[test]
    fn the_program_named_by_orcharness_kernel_codex_comes_first() {
        let dir = tempfile::tempdir().unwrap();
        let latest = fake(dir.path(), "codex", "echo 'codex-cli 0.167.1'");
        let named = fake(dir.path(), "named", "echo 'codex-cli 0.160.0'");
        let choice = choose_with(
            Some(named.clone()),
            vec![latest.clone()],
            None,
            &embedded(),
            read_version,
        );
        assert!(choice.named && choice.source == "machine");
        // Older: started, and refused by the engine, which accepts the validated one alone.
        assert_eq!(
            (&choice.program, &choice.accepted),
            (&named, &vec![CODEX_VERSION.to_owned()])
        );
        // Newer: accepted at its own version, unchecked.
        let choice = choose_with(
            Some(latest.clone()),
            Vec::new(),
            None,
            &embedded(),
            read_version,
        );
        assert_eq!(
            (&choice.program, &choice.accepted, choice.status),
            (&latest, &vec!["0.167.1".to_owned()], Some(Status::Unknown))
        );
        // A name that does not answer stays the program: the engine says why it fails.
        let absent = dir.path().join("absent");
        let choice = choose_with(
            Some(absent.clone()),
            Vec::new(),
            None,
            &embedded(),
            read_version,
        );
        assert_eq!(
            (&choice.program, choice.version.as_deref(), &choice.accepted),
            (&absent, None, &vec![CODEX_VERSION.to_owned()])
        );
    }

    #[test]
    fn the_version_is_read_from_the_user_agent() {
        let agent = "orcharness/0.164.0 (Mac OS 26.6.2; arm64) ghostty/1.3.2 (orcharness; 0.0.1)";
        assert_eq!(version_from_user_agent(agent).as_deref(), Some("0.164.0"));
        assert_eq!(version_from_user_agent("codex"), None);
        assert_eq!(version_from_user_agent("codex/ (x)"), None);
        assert_eq!(version_from_user_agent(""), None);
    }
}
