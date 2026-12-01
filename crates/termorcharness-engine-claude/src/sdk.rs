//! Optional transport through the pinned public Agent SDK. Authentication remains
//! in the selected Claude Code binary; the bridge never opens its credentials.
use crate::{ClaudeConfig, Mode};
use std::path::{Path, PathBuf};
use std::process::Command;

/// 2 (01/12/2026): `--termorcharness-sdk-harness-compaction`; a kept session no longer turns
/// Claude Code's compaction off. A bridge of another protocol is passed over ([`program`]).
pub const PROTOCOL_VERSION: u64 = 2;

/// The bridge's answer to this flag says the protocol it speaks; an older one refuses it.
const PROTOCOL_PROBE: &str = "--termorcharness-sdk-protocol";

/// Embedded at compilation: an installed application never reads a project manifest.
pub fn version() -> std::io::Result<String> {
    version_from(include_str!("../../../claude-sdk/package.json"))
}

fn version_from(manifest: &str) -> std::io::Result<String> {
    let package: serde_json::Value = serde_json::from_str(manifest)?;
    let version = package["dependencies"]["@anthropic-ai/claude-agent-sdk"]
        .as_str()
        .ok_or_else(|| std::io::Error::other("version du SDK Claude absente du manifeste"))?;
    let parts: Vec<_> = version.split('.').collect();
    if parts.len() != 3
        || parts
            .iter()
            .any(|p| p.is_empty() || !p.bytes().all(|b| b.is_ascii_digit()))
    {
        return Err(std::io::Error::other(
            "le SDK Claude demande une version stable exacte",
        ));
    }
    Ok(version.to_owned())
}

pub fn program(data: &Path) -> std::io::Result<PathBuf> {
    let name = format!("termorcharness-claude-sdk{}", std::env::consts::EXE_SUFFIX);
    let explicit = std::env::var_os("TERMORCHARNESS_CLAUDE_SDK").map(PathBuf::from);
    let candidates = match explicit {
        Some(path) => vec![path],
        None => std::iter::once(data.join("runtime/claude-sdk").join(&name))
            .chain(std::env::current_exe().ok().into_iter().flat_map(|p| {
                let parent = p.parent().unwrap_or(Path::new("/"));
                [
                    parent.join(&name),
                    parent.join("runtime/claude-sdk").join(&name),
                    parent.join("../Resources/runtime/claude-sdk").join(&name),
                ]
            }))
            .collect(),
    };
    choose(&candidates)
}

/// The first bridge found that speaks [`PROTOCOL_VERSION`]: one left by an older version in
/// the data folder is passed over for the one shipped with the application.
fn choose(candidates: &[PathBuf]) -> std::io::Result<PathBuf> {
    let found: Vec<&PathBuf> = candidates
        .iter()
        .filter(|p| p.is_absolute() && p.is_file())
        .collect();
    if found.is_empty() {
        return Err(std::io::Error::other(missing(candidates)));
    }
    found
        .iter()
        .find(|bridge| speaks(bridge) == Some(PROTOCOL_VERSION))
        .map(|bridge| (*bridge).clone())
        .ok_or_else(|| {
            let found: Vec<_> = found.iter().map(|p| p.display().to_string()).collect();
            std::io::Error::other(format!(
                "Claude Agent SDK indisponible : aucun pont termorcharness-claude-sdk du protocole \
                 {PROTOCOL_VERSION} (trouvés : {}). Réinstaller termorcharness, ou désactiver le \
                 flag claude.sdk (claude.sdk=off).",
                found.join(", ")
            ))
        })
}

/// The protocol `bridge` says it speaks, asked once per file (path, size, modification).
fn speaks(bridge: &Path) -> Option<u64> {
    use std::collections::HashMap;
    use std::sync::Mutex;
    type Seen = HashMap<(PathBuf, u64, Option<std::time::SystemTime>), Option<u64>>;
    static SEEN: Mutex<Option<Seen>> = Mutex::new(None);
    let meta = std::fs::metadata(bridge).ok()?;
    let key = (bridge.to_path_buf(), meta.len(), meta.modified().ok());
    if let Some(known) = SEEN
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .get_or_insert_with(HashMap::new)
        .get(&key)
    {
        return *known;
    }
    let version = probe(bridge);
    SEEN.lock()
        .unwrap_or_else(|p| p.into_inner())
        .get_or_insert_with(HashMap::new)
        .insert(key, version);
    version
}

/// Runs `bridge --termorcharness-sdk-protocol`, with no environment and no input, for 5 s at
/// most: it starts no Claude Code and reads nothing.
fn probe(bridge: &Path) -> Option<u64> {
    use std::io::Read;
    use std::process::Stdio;
    let mut command = Command::new(bridge);
    command
        .arg(PROTOCOL_PROBE)
        .env_clear()
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    // A bridge just written can be busy for a moment (ETXTBSY) while another thread forks.
    let mut attempts = 0;
    let mut child = loop {
        match command.spawn() {
            Ok(child) => break child,
            Err(error) if error.raw_os_error() == Some(26) && attempts < 5 => {
                attempts += 1;
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
            Err(_) => return None,
        }
    };
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if std::time::Instant::now() < deadline => {
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    };
    let mut out = String::new();
    child.stdout.take()?.read_to_string(&mut out).ok()?;
    if !status.success() {
        return None;
    }
    let answer: serde_json::Value = serde_json::from_str(out.trim()).ok()?;
    answer["bridgeVersion"].as_u64()
}

/// Says where the bridge was looked for and the two ways out; the caller never falls back to
/// `claude -p` on its own, which would hide a broken installation.
fn missing(candidates: &[PathBuf]) -> String {
    let searched: Vec<_> = candidates.iter().map(|p| p.display().to_string()).collect();
    format!(
        "Claude Agent SDK indisponible : termorcharness-claude-sdk introuvable (cherché : {}). \
         Réinstaller termorcharness ou définir TERMORCHARNESS_CLAUDE_SDK sur le binaire du pont ; \
         pour revenir à `claude -p`, désactiver le flag claude.sdk (claude.sdk=off).",
        searched.join(", ")
    )
}

pub(super) fn command(config: &ClaudeConfig, bridge: &Path) -> std::io::Result<Command> {
    if config.mode != Mode::Termorcharness || config.program.len() != 1 {
        return Err(std::io::Error::other(
            "le SDK demande un binaire Claude Code et le mode kernel",
        ));
    }
    let cli = termorcharness_sandbox::resolve_program(&config.program[0])
        .ok_or_else(|| std::io::Error::other("binaire Claude Code introuvable pour le SDK"))?;
    let mut config = config.clone();
    // Both executables are readable, but no new writable root or network right.
    if let Some(profile) = &mut config.sandbox {
        profile.readable.push(cli.clone());
        profile
            .readable
            .extend(termorcharness_sandbox::program_support(&cli));
    }
    config.program = vec![
        bridge.as_os_str().to_owned(),
        "--termorcharness-sdk-cli".into(),
        cli.into_os_string(),
    ];
    let mut command = config.base_command()?;
    command.env("TERMORCHARNESS_SDK_BRIDGE", "1");
    Ok(command)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_dependency_upgrade_supplies_the_version_without_a_second_pin() {
        assert_eq!(
            version_from(r#"{"dependencies":{"@anthropic-ai/claude-agent-sdk":"0.4.0"}}"#).unwrap(),
            "0.4.0"
        );
        for manifest in [
            r#"{"dependencies":{"@anthropic-ai/claude-agent-sdk":"^0.4.0"}}"#,
            r#"{"dependencies":{"@anthropic-ai/claude-agent-sdk":"latest"}}"#,
            r#"{"dependencies":{}}"#,
            "invalid JSON",
        ] {
            assert!(version_from(manifest).is_err());
        }
    }

    #[test]
    fn a_missing_bridge_names_the_places_searched_and_the_way_back() {
        let message = missing(&[PathBuf::from(
            "/opt/termorcharness/termorcharness-claude-sdk",
        )]);
        for part in [
            "/opt/termorcharness/termorcharness-claude-sdk",
            "TERMORCHARNESS_CLAUDE_SDK",
            "claude.sdk=off",
        ] {
            assert!(message.contains(part), "{message}");
        }
    }

    /// A bridge left by an older version first in line (the data folder's) is passed over
    /// for the one that speaks this protocol; none that does is refused, saying so.
    #[cfg(unix)]
    #[test]
    fn an_older_bridge_is_passed_over_for_the_one_shipped() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let script = |name: &str, body: &str| {
            let path = dir.path().join(name);
            std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
            path
        };
        // Protocol 1 refused the probe as an unknown argument.
        let old = script("old", "echo 'Unsupported SDK bridge argument' >&2; exit 1");
        let other = script("other", "echo '{\"bridgeVersion\":1}'");
        let shipped = script(
            "shipped",
            &format!(
                "[ \"$1\" = {PROTOCOL_PROBE} ] && echo '{{\"bridgeVersion\":{PROTOCOL_VERSION}}}'"
            ),
        );
        assert_eq!(
            choose(&[old.clone(), other.clone(), shipped.clone()]).unwrap(),
            shipped
        );
        let refused = choose(&[old, other]).unwrap_err().to_string();
        assert!(refused.contains("protocole"), "{refused}");
    }
}
