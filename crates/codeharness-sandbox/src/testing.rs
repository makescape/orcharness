//! For tests only: skipping a test that cannot run on this machine, and saying so.
//!
//! Stable libtest has no runtime skip, so a skipped test returns early and is
//! still reported `ok`. The skip is therefore written straight to the stderr of
//! the test binary, which libtest does not capture (`eprintln!` would vanish
//! with the output of a passing test): `cargo test` prints one `SAUTÉ` line per
//! skipped test, with its reason. Under `CODEHARNESS_CONTRACT_REQUIRED=1` a skip
//! fails the test instead.

use std::fmt::Display;
use std::io::Write;
use std::panic::Location;

/// `CODEHARNESS_CONTRACT_REQUIRED=1`: nothing may be skipped (CI of the contracts).
pub const REQUIRED_ENV: &str = "CODEHARNESS_CONTRACT_REQUIRED";

/// Skips the calling test for `reason`, or fails it under [`REQUIRED_ENV`].
/// The caller returns right after.
#[track_caller]
pub fn skip(reason: impl Display) {
    let at = Location::caller();
    let thread = std::thread::current();
    let test = thread.name().unwrap_or("?");
    let required = std::env::var(REQUIRED_ENV).is_ok_and(|v| v == "1");
    assert!(
        !required,
        "{test} ({at}) ne peut pas tourner ici : {reason} ; {REQUIRED_ENV}=1 interdit de le sauter"
    );
    // One write, so that the line is not cut by what other tests print meanwhile.
    let line = format!("SAUTÉ {test} ({at}) : {reason}\n");
    let _ = std::io::stderr().lock().write_all(line.as_bytes());
}

/// The sandbox backend of this machine, or `None` once the calling test is
/// skipped for want of one. A test that needs a sandbox is mandatory as soon
/// as [`crate::backend`] gives one, on any platform.
#[track_caller]
pub fn backend_or_skip() -> Option<&'static str> {
    let backend = crate::backend();
    if backend.is_none() {
        skip(format_args!(
            "exige un sandbox, aucun ici : {}",
            crate::unsupported_reason()
        ));
    }
    backend
}

/// Whether Seatbelt is the backend, for a test of the Seatbelt profile itself
/// (no other backend applies it); otherwise the calling test is skipped.
#[track_caller]
pub fn seatbelt_or_skip() -> bool {
    let backend = crate::backend();
    if backend != Some("seatbelt") {
        skip(format_args!(
            "teste le profil Seatbelt (macOS), backend ici : {}",
            backend.unwrap_or("aucun")
        ));
    }
    backend == Some("seatbelt")
}

/// The one folder under which tests that run a real sandboxed kernel make their data:
/// `%SystemDrive%\codeharness-tmp` on Windows, the system temporary folder elsewhere.
///
/// Git cannot run in an AppContainer under `C:\Users` (it cannot `stat` it), so on Windows
/// such tests stay outside the profile, as the data directory does (`docs/agents/windows.md`),
/// but in this single folder rather than scattered at the root of the drive. Each test takes
/// a folder of its own beneath it (a `TempDir` with the prefix [`SANDBOX_TEST_PREFIX`]), removed
/// when the test ends; one older than an hour was left by an interrupted run and is removed
/// here.
pub fn sandbox_temp_root() -> std::path::PathBuf {
    #[cfg(windows)]
    {
        let drive = std::env::var("SystemDrive").unwrap_or_else(|_| "C:".into());
        let root = std::path::PathBuf::from(format!(r"{drive}\codeharness-tmp"));
        std::fs::create_dir_all(&root).expect("dossier des tests sandboxés");
        let stale = std::time::Duration::from_secs(3600);
        for entry in std::fs::read_dir(&root).into_iter().flatten().flatten() {
            let old = entry
                .metadata()
                .and_then(|meta| meta.modified())
                .ok()
                .and_then(|at| at.elapsed().ok())
                .is_some_and(|age| age > stale);
            let ours = entry
                .file_name()
                .to_string_lossy()
                .starts_with(SANDBOX_TEST_PREFIX);
            if old && ours {
                let _ = std::fs::remove_dir_all(entry.path());
            }
        }
        root
    }
    #[cfg(not(windows))]
    std::env::temp_dir()
}

/// The prefix of a test's own folder under [`sandbox_temp_root`].
pub const SANDBOX_TEST_PREFIX: &str = "codeharness-test-";

/// The package managers an engine is installed with by the installer tests of
/// the engine crates (DEV-ESC-97), ignored by default: they need the network.
pub const INSTALLERS: [&str; 3] = ["npm", "pnpm", "bun"];

/// Installs `package` (`name@version`) globally with `installer` (one of
/// [`INSTALLERS`]) under `root`, never into the user's own installs (npm
/// `--prefix`, pnpm `PNPM_HOME` and store, Bun `BUN_INSTALL`), and returns the
/// program `bin` as the installer links it. `None` once the calling test is
/// skipped: the installer is missing.
#[track_caller]
pub fn install_global(
    installer: &str,
    package: &str,
    bin: &str,
    root: &std::path::Path,
) -> Option<std::path::PathBuf> {
    use std::process::Command;
    let found = Command::new(installer)
        .arg("--version")
        .output()
        .is_ok_and(|o| o.status.success());
    if !found {
        skip(format_args!(
            "{installer} introuvable pour installer {package}"
        ));
        return None;
    }
    let home = root.join(installer);
    let mut command = Command::new(installer);
    let bins = match installer {
        "npm" => {
            command
                .args(["install", "--global", "--no-fund", "--no-audit", "--prefix"])
                .arg(&home)
                .arg("--cache")
                .arg(root.join("npm-cache"));
            vec![home.join("bin")]
        }
        "pnpm" => {
            // A package with a postinstall (Claude Code copies its native binary
            // there) is built only when allowed (pnpm 10 and later).
            let name = package.rsplit_once('@').map_or(package, |(name, _)| name);
            let inherited = std::env::var_os("PATH").unwrap_or_default();
            let path = std::env::join_paths(
                [home.join("bin"), home.clone()]
                    .into_iter()
                    .chain(std::env::split_paths(&inherited)),
            )
            .expect("PATH");
            command
                .env("PNPM_HOME", &home)
                .env("PATH", path)
                .args(["add", "--global"])
                .arg(format!("--allow-build={name}"))
                .arg("--store-dir")
                .arg(root.join("pnpm-store"));
            // pnpm 11 links into `bin`, earlier ones into PNPM_HOME itself.
            vec![home.join("bin"), home.clone()]
        }
        "bun" => {
            command.env("BUN_INSTALL", &home).args(["add", "--global"]);
            vec![home.join("bin")]
        }
        other => panic!("installeur inconnu : {other}"),
    };
    // Nothing of this process's environment loads code into the installer either.
    let output = command
        .arg(package)
        .env_remove("NODE_OPTIONS")
        .current_dir(root)
        .output()
        .unwrap_or_else(|e| panic!("{installer} : {e}"));
    assert!(
        output.status.success(),
        "{installer} n'a pas installé {package} : {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let program = bins.iter().map(|dir| dir.join(bin)).find(|p| p.is_file());
    Some(program.unwrap_or_else(|| panic!("{installer} n'a pas lié {bin} dans {bins:?}")))
}
