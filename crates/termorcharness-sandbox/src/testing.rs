//! For tests only: skipping a test that cannot run on this machine, and saying so.
//!
//! Stable libtest has no runtime skip, so a skipped test returns early and is
//! still reported `ok`. The skip is therefore written straight to the stderr of
//! the test binary, which libtest does not capture (`eprintln!` would vanish
//! with the output of a passing test): `cargo test` prints one `SAUTÉ` line per
//! skipped test, with its reason. Under `TERMORCHARNESS_CONTRACT_REQUIRED=1` a skip
//! fails the test instead.

use std::fmt::Display;
use std::io::Write;
use std::panic::Location;

/// `TERMORCHARNESS_CONTRACT_REQUIRED=1`: nothing may be skipped (CI of the contracts).
pub const REQUIRED_ENV: &str = "TERMORCHARNESS_CONTRACT_REQUIRED";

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

/// Set in the child of [`run_with_home`]: the fake home it runs with.
const CHILD_HOME: &str = "TERMORCHARNESS_TEST_CHILD_HOME";

/// In the child of [`run_with_home`], the fake home that is its `HOME`; `None` in a
/// test process of its own.
pub fn child_home() -> Option<std::path::PathBuf> {
    std::env::var_os(CHILD_HOME).map(Into::into)
}

/// Runs the test `test` (its full name, `module::name`) alone in a child of this test
/// binary whose `HOME` is `home`, made empty here, and fails unless it passed: for a
/// test of what is granted from the user's home (only the user's home is readable,
/// `check_profile`), never run with the user's own. The caller returns right after.
pub fn run_with_home(test: &str, home: &std::path::Path) {
    std::fs::create_dir_all(home).unwrap();
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", test, "--nocapture", "--test-threads=1"])
        .env(CHILD_HOME, home)
        .env("HOME", home)
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    // The child's skips, as its own.
    let _ = std::io::stderr().lock().write_all(stderr.as_bytes());
    assert!(output.status.success(), "{stdout}\n{stderr}");
    assert!(stdout.contains("1 passed"), "{stdout}\n{stderr}");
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
/// `%SystemDrive%\termorcharness-tmp` on Windows, the system temporary folder elsewhere.
///
/// Git cannot run in an AppContainer under `C:\Users` (it cannot `stat` it), so on Windows
/// such tests stay outside the profile, as the data directory does (`docs/agents/windows.md`),
/// but in this single folder rather than scattered at the root of the drive. Each test takes
/// a folder of its own beneath it (a `TempDir` named with [`sandbox_test_prefix`]), removed
/// when the test ends. That removal often fails on Windows (a kernel still holds its files
/// as the test returns), so every folder whose test process has ended is removed here, by
/// the next test that asks for the root: never one of a test still running.
pub fn sandbox_temp_root() -> std::path::PathBuf {
    #[cfg(windows)]
    {
        let drive = std::env::var("SystemDrive").unwrap_or_else(|_| "C:".into());
        let root = std::path::PathBuf::from(format!(r"{drive}\termorcharness-tmp"));
        std::fs::create_dir_all(&root).expect("dossier des tests sandboxés");
        for entry in std::fs::read_dir(&root).into_iter().flatten().flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            let Some(rest) = name.strip_prefix(SANDBOX_TEST_PREFIX) else {
                continue;
            };
            // `<pid>-<random>`; a folder without a pid (written before the pid was in its
            // name) is ended once it is an hour old.
            let ended = match rest
                .split_once('-')
                .and_then(|(pid, _)| pid.parse::<u32>().ok())
            {
                Some(pid) => !alive(pid),
                None => entry
                    .metadata()
                    .and_then(|meta| meta.modified())
                    .ok()
                    .and_then(|at| at.elapsed().ok())
                    .is_some_and(|age| age > std::time::Duration::from_secs(3600)),
            };
            if ended {
                let _ = std::fs::remove_dir_all(entry.path());
            }
        }
        root
    }
    #[cfg(not(windows))]
    std::env::temp_dir()
}

/// The start of every test folder's name under [`sandbox_temp_root`].
pub const SANDBOX_TEST_PREFIX: &str = "termorcharness-test-";

/// The prefix of this test process's folders: [`SANDBOX_TEST_PREFIX`], then its pid, which
/// [`sandbox_temp_root`] reads to know whether the folder is still in use.
pub fn sandbox_test_prefix() -> String {
    format!("{SANDBOX_TEST_PREFIX}{}-", std::process::id())
}

/// Whether process `pid` is still running (Windows). One that cannot be opened for another
/// reason than not existing counts as running: its folder is kept.
#[cfg(windows)]
fn alive(pid: u32) -> bool {
    use windows_sys::Win32::Foundation::{CloseHandle, GetLastError, ERROR_INVALID_PARAMETER};
    use windows_sys::Win32::System::Threading::{
        GetExitCodeProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
    };
    /// `STILL_ACTIVE`: the exit code of a process that has not exited.
    const STILL_ACTIVE: u32 = 259;
    // SAFETY: a handle opened here, read once and closed once.
    unsafe {
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if process.is_null() {
            return GetLastError() != ERROR_INVALID_PARAMETER;
        }
        let mut code = 0u32;
        let read = GetExitCodeProcess(process, &mut code);
        CloseHandle(process);
        read == 0 || code == STILL_ACTIVE
    }
}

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
