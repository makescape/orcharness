//! `programs`: the engine programs this CLI would start now, with their versions, read
//! by the owners of the choice (`claude::default_program`, `Options::codex_program`,
//! `claude::sdk::program`), never looked up again by a script. No account, no network,
//! no session: only each program's `--version`. Benchmark launchers record this output
//! so that the version they record is, by construction, the one that runs.
use crate::cli::Options;
use serde_json::{json, Value};
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};
use termorcharness::claude;

const VERSION_TIMEOUT: Duration = Duration::from_secs(5);

/// The first word of `<program> --version` that looks like `x.y.z`, within 5 s, without
/// any Claude or Anthropic variable and with the updater off: reading a version never
/// changes the program nor hands it an identity. `None` when it does not answer.
pub(crate) fn version_of(program: &Path) -> Option<String> {
    let mut command = Command::new(program);
    command
        .arg("--version")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .env("DISABLE_AUTOUPDATER", "1");
    for (key, _) in std::env::vars_os() {
        let key = key.to_string_lossy();
        if key.starts_with("CLAUDE") || key.starts_with("ANTHROPIC") {
            command.env_remove(key.as_ref());
        }
    }
    let mut child = command.spawn().ok()?;
    let started = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if started.elapsed() < VERSION_TIMEOUT => {
                std::thread::sleep(Duration::from_millis(20))
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    }
    let mut text = String::new();
    std::io::Read::read_to_string(&mut child.stdout.take()?, &mut text).ok()?;
    text.split_whitespace()
        .map(|word| word.trim_start_matches('v'))
        .find(|word| {
            let parts: Vec<&str> = word.split('.').collect();
            parts.len() == 3
                && parts
                    .iter()
                    .all(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()))
        })
        .map(str::to_owned)
}

/// Where a bare command name resolves along `PATH`, else as given.
fn located(program: &OsStr) -> PathBuf {
    termorcharness::sandbox::find_program(program).unwrap_or_else(|| PathBuf::from(program))
}

pub fn report(options: &Options) -> Result<Value, String> {
    let compat = options.compat();
    let named = std::env::var_os("TERMORCHARNESS_CLAUDE").is_some_and(|v| !v.is_empty());
    let claude_path = located(&claude::default_program());
    let claude_version = claude_path
        .is_file()
        .then(|| version_of(&claude_path))
        .flatten();
    let claude_status = claude_version.as_deref().map(|v| {
        compat
            .manifest
            .resolve("claude", "Claude Code", Some(v))
            .status
            .as_str()
    });
    let (_, codex, _) = options.codex_program()?;
    let sdk = claude::sdk::program(&options.data_dir()).ok();
    Ok(json!({
        "format": "termorcharness-programs/1",
        "claude": {
            "source": if named { "TERMORCHARNESS_CLAUDE" } else if claude_path.is_file() { "machine" } else { "missing" },
            "path": claude_path.is_file().then(|| claude_path.display().to_string()),
            "version": claude_version,
            "status": claude_status,
            "locallyValidated": claude_version.as_deref().is_some_and(|v| compat.manifest.validated_here("claude", Some(v))),
        },
        "codex": codex.journal(),
        "claudeSdk": { "path": sdk.map(|p| p.display().to_string()) },
    }))
}

pub fn show(options: &Options) -> Result<(), String> {
    let report = report(options)?;
    if options.json {
        println!(
            "{}",
            serde_json::to_string_pretty(&report).map_err(|e| e.to_string())?
        );
        return Ok(());
    }
    let line = |engine: &Value| {
        format!(
            "{} {} ({}{})",
            engine["path"].as_str().unwrap_or("introuvable"),
            engine["version"].as_str().unwrap_or("version illisible"),
            engine["status"].as_str().unwrap_or("statut inconnu"),
            if engine["locallyValidated"] == true {
                ", validée sur cette machine"
            } else {
                ""
            }
        )
    };
    println!("Claude Code : {}", line(&report["claude"]));
    println!("Codex       : {}", line(&report["codex"]));
    println!(
        "SDK Claude  : {}",
        report["claudeSdk"]["path"]
            .as_str()
            .unwrap_or("introuvable (TERMORCHARNESS_CLAUDE_SDK)")
    );
    Ok(())
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn script(dir: &Path, name: &str, body: &str) -> PathBuf {
        let path = dir.join(name);
        std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        path
    }

    #[test]
    fn a_version_is_read_from_the_program_itself_and_never_guessed() {
        let dir = tempfile::tempdir().unwrap();
        let claude = script(dir.path(), "claude", "echo '2.1.322 (Claude Code)'");
        assert_eq!(version_of(&claude).as_deref(), Some("2.1.322"));
        let codex = script(dir.path(), "codex", "echo 'codex-cli 0.167.1'");
        assert_eq!(version_of(&codex).as_deref(), Some("0.167.1"));
        // No version printed, a failure, or a program gone: no version, never a default.
        let mute = script(dir.path(), "mute", "echo hello");
        assert_eq!(version_of(&mute), None);
        assert_eq!(version_of(&dir.path().join("absent")), None);
    }
}
