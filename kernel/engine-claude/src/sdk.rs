//! Optional transport through the pinned public Agent SDK. Authentication remains
//! in the selected Claude Code binary; the bridge never opens its credentials. It passes
//! Claude Code the environment orcharness built: the CLI's access token, when the CLI
//! account runs under the engine sandbox on Linux and Windows ([`crate::accounts`]).
use crate::{ClaudeConfig, Mode};
use std::path::{Path, PathBuf};
use std::process::Command;

/// 2 (01/12/2026): `--termorcharness-sdk-harness-compaction`; a kept session no longer turns
/// Claude Code's compaction off. A bridge of another protocol is passed over ([`program`]).
/// 3 (10/12/2026): the bridge's options are renamed with the harness (`--termorch-sdk-session`,
/// `--termorch-sdk-resume`, `--termorch-sdk-harness-compaction`); a bridge of protocol 2 is passed over.
/// 4 (10/12/2026): the protocol options now use the `--orcharness-sdk-` prefix.
/// 5 (12/12/2026): the MCP tool list contains the Plan tool in every mode.
/// 8 (28/12/2026): `--orcharness-sdk-resume` with `--orcharness-sdk-session` forks a conversation
/// into that new session ([`crate::ClaudeConfig::fork_from`]).
pub const PROTOCOL_VERSION: u64 = 8;

/// Written beside the bridge by its build (`kernel/claude-sdk/scripts/build.ts`) and shipped with
/// it (`scripts-package.ts`): the protocol it speaks, read without running anything.
pub const METADATA: &str = "bridge.json";

/// The bridge's argument naming the Claude Code binary it drives.
const CLI_FLAG: &str = "--orcharness-sdk-cli";

/// The Claude Code binary of a program, also when the bridge stands in front of it.
pub(crate) fn claude_program(program: &[std::ffi::OsString]) -> Vec<std::ffi::OsString> {
    match program {
        [_, flag, cli] if flag == CLI_FLAG => vec![cli.clone()],
        _ => program.to_vec(),
    }
}

/// Embedded at compilation: an installed application never reads a project manifest.
pub fn version() -> std::io::Result<String> {
    version_from(include_str!("../../claude-sdk/package.json"))
}

fn version_from(manifest: &str) -> std::io::Result<String> {
    let package: serde_json::Value = serde_json::from_str(manifest)?;
    let version = package["dependencies"]["@anthropic-ai/claude-agent-sdk"]
        .as_str()
        .ok_or_else(|| std::io::Error::other("Claude SDK version missing from the manifest"))?;
    let parts: Vec<_> = version.split('.').collect();
    if parts.len() != 3
        || parts
            .iter()
            .any(|p| p.is_empty() || !p.bytes().all(|b| b.is_ascii_digit()))
    {
        return Err(std::io::Error::other(
            "the Claude SDK needs an exact stable version",
        ));
    }
    Ok(version.to_owned())
}

fn bridge_name() -> String {
    format!(
        "orcharness-kernel-claude-sdk{}",
        std::env::consts::EXE_SUFFIX
    )
}

/// Resolves the SDK bridge from the explicit override, managed runtime or shipped executable.
pub fn program(data: &Path) -> std::io::Result<PathBuf> {
    let explicit = std::env::var_os("ORCHARNESS_KERNEL_CLAUDE_SDK").map(PathBuf::from);
    let candidates = match explicit {
        Some(path) => vec![path],
        None => std::iter::once(data.join("runtime/claude-sdk").join(bridge_name()))
            .chain(shipped_candidates())
            .collect(),
    };
    choose(&candidates)
}

/// Where the application ships its bridge, beside its own binary.
fn shipped_candidates() -> Vec<PathBuf> {
    let name = bridge_name();
    std::env::current_exe()
        .ok()
        .into_iter()
        .flat_map(|p| {
            let parent = p.parent().unwrap_or(Path::new("/")).to_owned();
            [
                parent.join(&name),
                parent.join("runtime/claude-sdk").join(&name),
                parent.join("../Resources/runtime/claude-sdk").join(&name),
            ]
        })
        .collect()
}

/// The bridge shipped with the application, chosen as [`program`] chooses: what a launch
/// falls back to, once, when the bridge chosen first no longer is the one checked. None
/// when `ORCHARNESS_KERNEL_CLAUDE_SDK` names one: that choice is not overridden.
pub fn shipped() -> Option<PathBuf> {
    if std::env::var_os("ORCHARNESS_KERNEL_CLAUDE_SDK").is_some() {
        return None;
    }
    choose(&shipped_candidates()).ok()
}

/// Checked again right before a launch: chosen earlier by its path, the file may have been
/// replaced since by another build ([`MISMATCH`] then).
pub fn still_speaks(bridge: &Path) -> bool {
    runnable(bridge) && speaks(bridge) == Some(PROTOCOL_VERSION)
}

/// Why a launch refuses its bridge: not the one checked, or another protocol at `initialize`.
pub const MISMATCH: &str = "Claude SDK protocol or version incompatible";

/// The first bridge found whose metadata ([`METADATA`] beside it) names it, gives its sha256
/// and says it speaks [`PROTOCOL_VERSION`]: one left by an older version in the data folder,
/// which has none, another protocol, or metadata of another build beside it, is passed over
/// for the one shipped with the application.
/// Nothing is run to find out. On Unix a file this process may not execute is no bridge: a
/// copy left in `0644`, or one owned by root in `0744` under a user's daemon, would otherwise
/// mask the shipped one and fail at launch.
fn choose(candidates: &[PathBuf]) -> std::io::Result<PathBuf> {
    let found: Vec<&PathBuf> = candidates
        .iter()
        .filter(|p| p.is_absolute() && runnable(p))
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
                "Claude Agent SDK unavailable: no orcharness-kernel-claude-sdk bridge of protocol \
                 {PROTOCOL_VERSION} (found: {}, each with its {METADATA}). Reinstall \
                 orcharness, or turn off the claude.sdk flag (claude.sdk=off).",
                found.join(", ")
            ))
        })
}

/// A file this process may execute, as the kernel decides for its effective ids
/// (`faccessat` with `AT_EACCESS`), not by reading mode bits that belong to another owner.
fn runnable(path: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        let Ok(name) = std::ffi::CString::new(path.as_os_str().as_bytes()) else {
            return false;
        };
        path.is_file()
            // SAFETY: `name` is a valid NUL-terminated string that outlives the call.
            && unsafe {
                libc::faccessat(libc::AT_FDCWD, name.as_ptr(), libc::X_OK, libc::AT_EACCESS)
            } == 0
    }
    #[cfg(not(unix))]
    path.is_file()
}

/// The protocol the metadata beside `bridge` gives it, when it names that very file and its
/// sha256: an older binary beside the metadata of a newer build speaks none.
fn speaks(bridge: &Path) -> Option<u64> {
    let text = std::fs::read_to_string(bridge.parent()?.join(METADATA)).ok()?;
    let metadata: serde_json::Value = serde_json::from_str(&text).ok()?;
    let named = bridge.file_name()?.to_str()?;
    if metadata["executable"].as_str() != Some(named) {
        return None;
    }
    let digest = metadata["sha256"].as_str()?;
    (sha256(bridge)? == digest)
        .then(|| metadata["protocolVersion"].as_u64())
        .flatten()
}

/// The sha256 of `path`. On Unix, read once per version of the file for the daemon's life
/// (a bridge weighs about 100 MB and every engine start chooses one): its size, device,
/// inode, modification time and status change time (`ctime`, which the kernel sets at every
/// write or rename and no `touch` can set back). Elsewhere, read every time.
fn sha256(path: &Path) -> Option<String> {
    let mut file = std::fs::File::open(path).ok()?;
    #[cfg(unix)]
    {
        use std::collections::HashMap;
        use std::os::unix::fs::MetadataExt;
        use std::sync::{LazyLock, Mutex};
        type Stamp = (u64, u64, u64, i64, i64, i64, i64);
        static KNOWN: LazyLock<Mutex<HashMap<PathBuf, (Stamp, String)>>> =
            LazyLock::new(Default::default);
        let stamp = |file: &std::fs::File| -> Option<Stamp> {
            let m = file.metadata().ok()?;
            Some((
                m.len(),
                m.dev(),
                m.ino(),
                m.mtime(),
                m.mtime_nsec(),
                m.ctime(),
                m.ctime_nsec(),
            ))
        };
        let before = stamp(&file)?;
        if let Some((seen, digest)) = KNOWN.lock().unwrap_or_else(|p| p.into_inner()).get(path) {
            if *seen == before {
                return Some(digest.clone());
            }
        }
        let digest = digest_of(&mut file)?;
        // Changed while read: no answer kept, the next choice reads it again.
        if stamp(&file)? == before {
            KNOWN
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .insert(path.to_owned(), (before, digest.clone()));
        }
        Some(digest)
    }
    #[cfg(not(unix))]
    digest_of(&mut file)
}

fn digest_of(file: &mut std::fs::File) -> Option<String> {
    use sha2::{Digest, Sha256};
    use std::io::Read;
    let (mut hasher, mut buffer) = (Sha256::new(), vec![0u8; 64 * 1024]);
    loop {
        let read = file.read(&mut buffer).ok()?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    Some(format!("{:x}", hasher.finalize()))
}

/// Says where the bridge was looked for and the two ways out; the caller never falls back to
/// `claude -p` on its own, which would hide a broken installation.
fn missing(candidates: &[PathBuf]) -> String {
    let searched: Vec<_> = candidates.iter().map(|p| p.display().to_string()).collect();
    format!(
        "Claude Agent SDK unavailable: orcharness-kernel-claude-sdk not found (searched: {}). \
         Reinstall orcharness or set ORCHARNESS_KERNEL_CLAUDE_SDK to the bridge binary; \
         to go back to `claude -p`, turn off the claude.sdk flag (claude.sdk=off).",
        searched.join(", ")
    )
}

pub(super) fn command(config: &ClaudeConfig, bridge: &Path) -> std::io::Result<Command> {
    if config.mode != Mode::Orcharness || config.program.len() != 1 {
        return Err(std::io::Error::other(
            "the SDK needs a Claude Code binary and the kernel mode",
        ));
    }
    let cli = orcharness_kernel_sandbox::resolve_program(&config.program[0])
        .ok_or_else(|| std::io::Error::other("Claude Code binary not found for the SDK"))?;
    let mut config = config.clone();
    // Both executables are readable, but no new writable root or network right.
    if let Some(profile) = &mut config.sandbox {
        profile.readable.push(cli.clone());
        profile
            .readable
            .extend(orcharness_kernel_sandbox::program_support(&cli));
    }
    config.program = vec![
        bridge.as_os_str().to_owned(),
        CLI_FLAG.into(),
        cli.into_os_string(),
    ];
    let mut command = config.base_command()?;
    command.env("ORCHARNESS_KERNEL_SDK_BRIDGE", "1");
    Ok(command)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// sha256 of `not run`, the content of every bridge these tests write.
    const NOT_RUN: &str = "b4a984371bc54d7a29fe053304249c9d0283ad7510d4e802d133aadf107950dc";

    #[test]
    fn the_digest_of_the_test_bridges_is_the_one_they_name() {
        use sha2::{Digest, Sha256};
        assert_eq!(format!("{:x}", Sha256::digest(b"not run")), NOT_RUN);
    }

    /// An older binary left beside the metadata of a newer build (the protocol it names is
    /// this one, its sha256 is another file's) is passed over, and so is metadata without a
    /// sha256; the one shipped, whose metadata gives its own, is chosen. A file replaced in
    /// place is read again.
    #[test]
    fn metadata_of_another_build_does_not_make_an_older_binary_speak() {
        let dir = tempfile::tempdir().unwrap();
        let bridge = |folder: &str, content: &str, digest: Option<&str>| {
            let folder = dir.path().join(folder);
            std::fs::create_dir_all(&folder).unwrap();
            let path = folder.join("orcharness-kernel-claude-sdk");
            std::fs::write(&path, content).unwrap();
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
            }
            let mut metadata = serde_json::json!({ "executable": "orcharness-kernel-claude-sdk", "protocolVersion": PROTOCOL_VERSION });
            if let Some(digest) = digest {
                metadata["sha256"] = digest.into();
            }
            std::fs::write(folder.join(METADATA), metadata.to_string()).unwrap();
            path
        };
        let older = bridge("older", "protocol 1 build", Some(NOT_RUN));
        let unbound = bridge("unbound", "not run", None);
        let shipped = bridge("shipped", "not run", Some(NOT_RUN));
        let all = [older.clone(), unbound.clone(), shipped.clone()];
        assert_eq!(choose(&all).unwrap(), shipped);
        assert!(choose(&[older, unbound]).is_err());
        assert_eq!(speaks(&shipped), Some(PROTOCOL_VERSION));
        std::fs::write(&shipped, "replaced in place, longer").unwrap();
        assert_eq!(speaks(&shipped), None);
    }

    /// Chosen by its path, then replaced by another build before the launch: checked again
    /// right before it ([`still_speaks`]), it is refused, and the launch falls back to the
    /// shipped bridge (`engine::launch`).
    #[test]
    fn a_bridge_replaced_after_its_choice_is_refused_before_the_launch() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("orcharness-kernel-claude-sdk");
        std::fs::write(&path, "not run").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let metadata = serde_json::json!({ "executable": "orcharness-kernel-claude-sdk", "protocolVersion": PROTOCOL_VERSION, "sha256": NOT_RUN });
        std::fs::write(dir.path().join(METADATA), metadata.to_string()).unwrap();
        assert_eq!(choose(std::slice::from_ref(&path)).unwrap(), path);
        assert!(still_speaks(&path));
        let replacement = dir.path().join("replacement");
        std::fs::write(&replacement, "an older protocol 1 build").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&replacement, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        std::fs::rename(&replacement, &path).unwrap();
        assert!(runnable(&path));
        assert!(!still_speaks(&path));
    }

    /// Rewritten in place with the same size, its modification time set back: same inode,
    /// size and date, another content. The cache still reads it again (its `ctime` moved).
    #[cfg(unix)]
    #[test]
    fn a_bridge_rewritten_in_place_with_the_same_size_and_date_is_read_again() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("orcharness-kernel-claude-sdk");
        std::fs::write(&path, "not run").unwrap();
        let modified = std::fs::metadata(&path).unwrap().modified().unwrap();
        assert_eq!(sha256(&path).as_deref(), Some(NOT_RUN));
        // Past the coarse clock tick of file times on older kernels.
        std::thread::sleep(std::time::Duration::from_millis(20));
        let file = std::fs::OpenOptions::new().write(true).open(&path).unwrap();
        std::io::Write::write_all(&mut &file, b"now run").unwrap();
        file.set_modified(modified).unwrap();
        drop(file);
        let after = std::fs::metadata(&path).unwrap();
        assert_eq!((after.len(), after.modified().unwrap()), (7, modified));
        assert_ne!(sha256(&path).as_deref(), Some(NOT_RUN));
    }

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
            "/opt/orcharness/orcharness-kernel-claude-sdk",
        )]);
        for part in [
            "/opt/orcharness/orcharness-kernel-claude-sdk",
            "ORCHARNESS_KERNEL_CLAUDE_SDK",
            "claude.sdk=off",
        ] {
            assert!(message.contains(part), "{message}");
        }
    }

    /// A bridge left by an older version first in line (the data folder's) is passed over
    /// for the one whose metadata says this protocol; none that does is refused, saying so.
    /// Nothing runs: the bridges here are plain text that would fail if run.
    #[test]
    fn an_older_bridge_is_passed_over_for_the_one_shipped() {
        let dir = tempfile::tempdir().unwrap();
        let bridge = |folder: &str, metadata: Option<serde_json::Value>| {
            let folder = dir.path().join(folder);
            std::fs::create_dir_all(&folder).unwrap();
            let path = folder.join("orcharness-kernel-claude-sdk");
            std::fs::write(&path, "not run").unwrap();
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
            }
            if let Some(metadata) = metadata {
                std::fs::write(folder.join(METADATA), metadata.to_string()).unwrap();
            }
            path
        };
        let named = |protocol: u64| serde_json::json!({ "executable": "orcharness-kernel-claude-sdk", "protocolVersion": protocol, "sha256": NOT_RUN });
        let none = bridge("none", None);
        let older = bridge("older", Some(named(1)));
        let other = bridge(
            "other",
            Some(
                serde_json::json!({ "executable": "x", "protocolVersion": PROTOCOL_VERSION, "sha256": NOT_RUN }),
            ),
        );
        let shipped = bridge("shipped", Some(named(PROTOCOL_VERSION)));
        let all = [none.clone(), older.clone(), other.clone(), shipped.clone()];
        assert_eq!(choose(&all).unwrap(), shipped);
        let refused = choose(&[none, older, other]).unwrap_err().to_string();
        assert!(refused.contains("protocol"), "{refused}");
    }

    /// A copy this process may not execute, valid metadata and all, would fail at launch
    /// with `Permission denied`: it is passed over for the shipped bridge. `0655` has execute
    /// bits, for others than its owner, the user running the test.
    #[cfg(unix)]
    #[test]
    fn a_bridge_without_execute_permission_does_not_mask_the_shipped_one() {
        use std::os::unix::fs::PermissionsExt;
        // SAFETY: `geteuid` has no precondition.
        if unsafe { libc::geteuid() } == 0 {
            orcharness_kernel_sandbox::testing::skip("root runs any file with an x bit");
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let metadata = serde_json::json!({ "executable": "orcharness-kernel-claude-sdk", "protocolVersion": PROTOCOL_VERSION, "sha256": NOT_RUN });
        let bridge = |folder: &str, mode: u32| {
            let folder = dir.path().join(folder);
            std::fs::create_dir_all(&folder).unwrap();
            let path = folder.join("orcharness-kernel-claude-sdk");
            std::fs::write(&path, "not run").unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode)).unwrap();
            std::fs::write(folder.join(METADATA), metadata.to_string()).unwrap();
            path
        };
        let copied = bridge("data", 0o644);
        let others = bridge("others", 0o655);
        let shipped = bridge("shipped", 0o755);
        let all = [copied.clone(), others.clone(), shipped.clone()];
        assert_eq!(choose(&all).unwrap(), shipped);
        assert!(choose(&[copied, others]).is_err());
    }
}
