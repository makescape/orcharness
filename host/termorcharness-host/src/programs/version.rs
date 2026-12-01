//! The version a program prints for `--version`, read within 5 s and kept per file: its
//! real path, size and modification date. A program replaced in place (an update) is read
//! again; a failure is never kept.
//!
//! Probes use a private working directory, home, temporary and XDG folders. ACP probes
//! start from the ACP launch allowlist; other probes remove known engine variables.
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant, SystemTime};

/// Longest wait for `--version`.
const TIMEOUT: Duration = Duration::from_secs(5);
/// A version line is short: the rest is not read.
const MAX_OUTPUT: usize = 64 * 1024;

type Key = (PathBuf, u64, Option<SystemTime>, bool);

type CachedVersion = (Instant, Option<String>);
static VERSIONS: LazyLock<Mutex<HashMap<Key, CachedVersion>>> = LazyLock::new(Mutex::default);

/// The file a program is, and what says it changed.
fn key(program: &Path, acp: bool) -> Option<Key> {
    let real = termorcharness_platform::canonicalize(program).ok()?;
    let meta = std::fs::metadata(&real).ok()?;
    meta.is_file()
        .then(|| (real, meta.len(), meta.modified().ok(), acp))
}

/// The version `program` prints; `Ok(None)` when it prints none. `scratch` is a private
/// folder of termorcharness's, its home for the call.
pub fn read(program: &Path, scratch: &Path) -> Result<Option<String>, String> {
    read_version(program, scratch, false, false)
}

pub(crate) fn is_acp(engine: &str) -> bool {
    termorcharness_engine_acp::agent(engine).is_some()
        || termorcharness_engine_acp::native::agent(engine).is_some()
}

/// Reads a version with the launch policy of the engine it belongs to.
pub(crate) fn read_engine(
    engine: &str,
    program: &Path,
    scratch: &Path,
    fresh: bool,
) -> Result<Option<String>, String> {
    read_version(program, scratch, fresh, is_acp(engine))
}

fn read_version(
    program: &Path,
    scratch: &Path,
    fresh: bool,
    acp: bool,
) -> Result<Option<String>, String> {
    let started = Instant::now();
    let key = key(program, acp);
    if !fresh {
        if let Some(key) = &key {
            let known = VERSIONS.lock().unwrap_or_else(|p| p.into_inner());
            if let Some((_, Some(version))) = known.get(key) {
                return Ok(Some(version.clone()));
            }
        }
    }
    let version = run(program, scratch, acp).map(|printed| parse(&printed));
    if let Some(key) = key {
        let mut known = VERSIONS.lock().unwrap_or_else(|p| p.into_inner());
        let value = version.as_ref().ok().and_then(|version| version.clone());
        let entry = known.entry(key).or_insert_with(|| (started, value.clone()));
        if started > entry.0 {
            *entry = (started, value);
        }
    }
    version
}

fn run(program: &Path, scratch: &Path, acp: bool) -> Result<String, String> {
    let home = scratch.join("home");
    std::fs::create_dir_all(&home).map_err(|e| e.to_string())?;
    termorcharness_platform::restrict_dir(scratch).map_err(|e| e.to_string())?;
    let mut command = Command::new(program);
    command.arg("--version").current_dir(&home);
    if acp {
        termorcharness_engine_acp::apply_inherited_env(&mut command);
    } else {
        for (name, _) in std::env::vars_os() {
            if termorcharness_kernel::is_engine_variable(&name) {
                command.env_remove(name);
            }
        }
        // A program installed by npm needs `node` from the login shell's PATH.
        command.env("PATH", termorcharness_platform::shell_path::login_path());
    }
    for name in [
        "HOME",
        "TMPDIR",
        "XDG_CONFIG_HOME",
        "XDG_DATA_HOME",
        "XDG_STATE_HOME",
        "XDG_CACHE_HOME",
    ] {
        command.env(name, &home);
    }
    let ran = crate::maintenance::process::run(command, TIMEOUT, MAX_OUTPUT)
        .map_err(|e| format!("{} ne démarre pas : {e}", program.display()))?;
    let Some(status) = ran.status else {
        return Err(format!(
            "{} --version : sans réponse après {} s",
            program.display(),
            TIMEOUT.as_secs()
        ));
    };
    if !status.success() {
        return Err(format!(
            "{} --version a échoué ({status})",
            program.display()
        ));
    }
    Ok(ran.stdout.text())
}

/// The first word that reads as a version: `codex-cli 0.164.0`, `2.1.319 (Claude Code)`,
/// `opencode v2.2.6`. A prerelease stays as printed, and the manifest does not know it.
pub fn parse(printed: &str) -> Option<String> {
    printed.split_whitespace().find_map(|word| {
        let word = word.trim_matches(|c: char| matches!(c, '(' | ')' | ',' | ';' | '"' | '\''));
        let word = word.strip_prefix('v').unwrap_or(word);
        let looks = word.starts_with(|c: char| c.is_ascii_digit())
            && word.contains('.')
            && word
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '+'));
        looks.then(|| word.to_owned())
    })
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    #[test]
    fn the_version_is_the_first_word_that_reads_as_one() {
        assert_eq!(parse("codex-cli 0.164.0\n").as_deref(), Some("0.164.0"));
        assert_eq!(parse("2.1.319 (Claude Code)").as_deref(), Some("2.1.319"));
        assert_eq!(parse("opencode v2.2.6").as_deref(), Some("2.2.6"));
        assert_eq!(parse("1.0.0-beta.2").as_deref(), Some("1.0.0-beta.2"));
        assert_eq!(parse("tool, version (v3.4.5)").as_deref(), Some("3.4.5"));
        assert_eq!(parse("aucune version ici 12"), None);
        assert_eq!(parse(""), None);
    }

    #[cfg(unix)]
    pub(crate) fn fake(dir: &Path, name: &str, script: &str) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let path = dir.join(name);
        std::fs::write(&path, format!("#!/bin/sh\n{script}\n")).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        path
    }

    #[cfg(unix)]
    #[test]
    fn a_version_is_read_once_per_file_and_again_once_it_changes() {
        let dir = tempfile::tempdir().unwrap();
        let scratch = dir.path().join("scratch");
        let count = dir.path().join("count");
        let script =
            |version: &str| format!("echo x >> '{}'; echo 'outil {version}'", count.display());
        let program = fake(dir.path(), "outil", &script("1.2.3"));
        assert_eq!(read(&program, &scratch).unwrap().as_deref(), Some("1.2.3"));
        assert_eq!(read(&program, &scratch).unwrap().as_deref(), Some("1.2.3"));
        let runs = || std::fs::read_to_string(&count).unwrap().lines().count();
        assert_eq!(runs(), 1, "read once");
        // Replaced by an update: a new size, read again.
        fake(dir.path(), "outil", &format!("{}  ", script("1.20.30")));
        assert_eq!(
            read(&program, &scratch).unwrap().as_deref(),
            Some("1.20.30")
        );
        assert_eq!(runs(), 2);
    }

    #[cfg(unix)]
    #[test]
    fn a_fresh_read_updates_the_version_of_an_unchanged_launcher() {
        let dir = tempfile::tempdir().unwrap();
        let scratch = dir.path().join("scratch");
        let payload = dir.path().join("version");
        let program = fake(
            dir.path(),
            "launcher",
            &format!("cat '{}'", payload.display()),
        );
        std::fs::write(&payload, "1.2.3").unwrap();
        assert_eq!(read(&program, &scratch).unwrap().as_deref(), Some("1.2.3"));
        std::fs::write(&payload, "1.2.4").unwrap();
        assert_eq!(read(&program, &scratch).unwrap().as_deref(), Some("1.2.3"));
        assert_eq!(
            read_version(&program, &scratch, true, false)
                .unwrap()
                .as_deref(),
            Some("1.2.4")
        );
        assert_eq!(read(&program, &scratch).unwrap().as_deref(), Some("1.2.4"));
        std::fs::remove_file(&payload).unwrap();
        assert!(read_version(&program, &scratch, true, false).is_err());
        assert!(read(&program, &scratch).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn the_program_runs_in_termorcharness_s_folders() {
        let dir = tempfile::tempdir().unwrap();
        let scratch = dir.path().join("scratch");
        let printing = fake(
            dir.path(),
            "vars",
            "echo \"$HOME $TMPDIR $XDG_CONFIG_HOME $XDG_DATA_HOME $(pwd -P)\"",
        );
        let printed = run(&printing, &scratch, false).unwrap();
        let home = termorcharness_platform::canonicalize(scratch.join("home")).unwrap();
        let words: Vec<&str> = printed.split_whitespace().collect();
        assert_eq!(words.len(), 5, "{printed}");
        for word in &words[..4] {
            assert_eq!(
                termorcharness_platform::canonicalize(Path::new(word)).unwrap(),
                home,
                "{printed}"
            );
        }
        assert_eq!(Path::new(words[4]), home);
    }

    #[cfg(unix)]
    #[test]
    fn a_program_that_fails_or_hangs_is_told_and_not_kept() {
        let dir = tempfile::tempdir().unwrap();
        let scratch = dir.path().join("scratch");
        let failing = fake(dir.path(), "panne", "echo 1.0.0; exit 3");
        assert!(read(&failing, &scratch).unwrap_err().contains("a échoué"));
        let hanging = fake(dir.path(), "lent", "exec sleep 30");
        let started = Instant::now();
        assert!(read(&hanging, &scratch)
            .unwrap_err()
            .contains("sans réponse"));
        assert!(started.elapsed() < Duration::from_secs(15));
        assert!(read(&dir.path().join("absent"), &scratch).is_err());
        // Fixed in place: read again, the failure was not kept.
        fake(dir.path(), "panne", "echo 1.0.1");
        assert_eq!(read(&failing, &scratch).unwrap().as_deref(), Some("1.0.1"));
    }

    #[cfg(unix)]
    #[test]
    fn a_descendant_holding_stdout_does_not_hang_the_version_read() {
        let dir = tempfile::tempdir().unwrap();
        let program = fake(dir.path(), "launcher", "sleep 30 & echo 1.2.3");
        let started = Instant::now();
        assert_eq!(
            read(&program, &dir.path().join("scratch"))
                .unwrap()
                .as_deref(),
            Some("1.2.3")
        );
        assert!(started.elapsed() < Duration::from_secs(15));
    }
}
