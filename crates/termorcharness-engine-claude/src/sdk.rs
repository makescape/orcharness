//! Optional transport through the pinned public Agent SDK. Authentication remains
//! in the selected Claude Code binary; the bridge never opens its credentials. It passes
//! Claude Code the environment termorcharness built: the CLI's access token, when the CLI
//! account runs under the engine sandbox on Linux and Windows ([`crate::accounts`]).
use crate::{ClaudeConfig, Mode};
use std::path::{Path, PathBuf};
use std::process::Command;

pub const PROTOCOL_VERSION: u64 = 1;

/// The bridge's argument naming the Claude Code binary it drives.
const CLI_FLAG: &str = "--termorcharness-sdk-cli";

/// The Claude Code binary of a program, also when the bridge stands in front of it.
pub(crate) fn claude_program(program: &[std::ffi::OsString]) -> Vec<std::ffi::OsString> {
    match program {
        [_, flag, cli] if flag == CLI_FLAG => vec![cli.clone()],
        _ => program.to_vec(),
    }
}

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
    candidates
        .iter()
        .find(|p| p.is_absolute() && p.is_file())
        .cloned()
        .ok_or_else(|| std::io::Error::other(missing(&candidates)))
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
        CLI_FLAG.into(),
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
}
