//! A host open is not proof that it owns every file in a directory.
use super::fs;
use std::io::Write;
use std::path::Path;

pub(super) const MARKER: &str = ".orcharness-data-owner";
const CONTENT: &[u8] = b"orcharness data directory v1\n";

// Exact top-level names only. Never accept an arbitrary prefix or a project file.
const ENTRIES: &[&str] = &[
    MARKER,
    "journal.sqlite3",
    "journal.sqlite3-wal",
    "journal.sqlite3-shm",
    "repos",
    "worktrees",
    "sessions",
    // Markers of the tasks prepared ahead of their first message (`prepare`).
    "prepared",
    "transcripts",
    "scratch",
    "index",
    "runtime",
    "runtime-context",
    // The conversations of a CLI that tasks go on in (`native_import`).
    "native-imports",
    // Variables of task kernels kept for a reopening (`orcharness-kernel-python` `state.rs`).
    "kernel-state",
    "systems",
    // The user's decisions on what a project declares (core `trust::store`).
    "trust",
    // The notes the user approved (core `memory::store`).
    "memory",
    // The extensions the user installed, and what their servers keep (core `extensions::index`).
    "extensions",
    "extension-data",
    // The log the rules of an organization ask for (core `audit`): never erased while they do.
    "audit",
    "worked-folders",
    "programs",
    "model-catalog",
    // Left by the native OpenCode driver, removed on 01/12/2026: a reset still clears it.
    "native-opencode",
    "claude-home",
    "claude-accounts",
    "claude-cli",
    "codex-cli",
    "runs",
    "codex-home",
    "codex-accounts",
    "grok-home",
    "instances",
    "acp",
    "secrets",
    // Locks of plan declarations (core `plan::run`) and plan commands (`sessions`).
    "plan-locks",
    "plan-control-locks",
    "providers.json",
    "provider-identities.json",
    "secret-identities.json",
    "api-drivers.json",
    "flags.json",
    "mcp.json",
    "engine-limits.json",
    "engine-limits.json.illisible",
    "engine-fallbacks.json",
    "engine-fallbacks.json.illisible",
    "schedules.json.illisible",
    "secret-identities.json.illisible",
    // The native OpenCode driver's settings, removed with it on 01/12/2026.
    "opencode-native.json",
    "schedules.json",
    "worker-projects.json",
    "schedules-state.json",
    "schedules-state.json.illisible",
    // The compatibility manifest cached by builds that read it online, until 0.2.12:
    // no longer read, still removed by a reset.
    "compat-manifest.json",
    "compat-validations.json",
    "compat-validations.lock",
    "api.sock",
    "orcharness-kerneld.sock",
    "termorch-kerneld.lock",
    "orcharness-kerneld.log",
    "server.lock",
];

/// What a version that wrote `flags.json` beside it left when it was killed: `flags.<pid>.tmp`.
fn is_flags_part(name: &str) -> bool {
    let pid = name
        .strip_prefix("flags.")
        .and_then(|n| n.strip_suffix(".tmp"));
    pid.is_some_and(|pid| !pid.is_empty() && pid.bytes().all(|b| b.is_ascii_digit()))
}

fn inspect(data: &Path) -> Result<Vec<std::ffi::OsString>, String> {
    fs::protect(data)?;
    fs::plain_dir(data)?;
    let mut unknown = Vec::new();
    let mut entries = Vec::new();
    for entry in std::fs::read_dir(data).map_err(|e| e.to_string())? {
        let entry = entry.map_err(|e| e.to_string())?;
        let name = entry.file_name();
        let plain = || entry.file_type().is_ok_and(|kind| kind.is_file());
        let known = |name: &str| ENTRIES.contains(&name) || (is_flags_part(name) && plain());
        if !name.to_str().is_some_and(known) {
            unknown.push(name.to_string_lossy().into_owned());
        }
        entries.push(name);
    }
    unknown.sort();
    if !unknown.is_empty() {
        return Err(format!(
            "reset refused: entries not managed by orcharness: {}",
            unknown.join(", ")
        ));
    }
    Ok(entries)
}

/// Called before the host creates files. It never refuses an opening: ownership only
/// gates a factory reset ([`verify`]). It claims a root that is new (empty) or already
/// holds orcharness's journal, never a git repository; any other root stays unclaimed, so a
/// reset of it is refused.
pub(crate) fn opening(data: &Path) -> Result<(), String> {
    // A filesystem root, the home folder or a folder of the user's tools is never a data
    // directory: refused before anything is written there.
    fs::protect(data)?;
    if !fs::exists(data)? {
        orcharness_kernel_platform::private_dir(data).map_err(|e| e.to_string())?;
    }
    if fs::exists(&data.join(MARKER))? {
        return Ok(());
    }
    let entries: Vec<std::ffi::OsString> = std::fs::read_dir(data)
        .map_err(|e| e.to_string())?
        .map(|entry| entry.map(|e| e.file_name()).map_err(|e| e.to_string()))
        .collect::<Result<_, _>>()?;
    let project = entries.iter().any(|name| name == ".git");
    if !project && (entries.is_empty() || entries.iter().any(|name| name == "journal.sqlite3")) {
        // Never a reason to refuse the opening: without its marker the directory only
        // cannot be reset. Another opening that claimed it first is as good.
        if let Err(error) = claim(data) {
            eprintln!("[orcharness] ownership marker not saved, reset unavailable: {error}");
        }
    }
    Ok(())
}

/// Writes the marker whole, next to it in the same folder, then moves it in place.
fn claim(data: &Path) -> Result<(), String> {
    let mut file = tempfile::NamedTempFile::new_in(data).map_err(|e| e.to_string())?;
    file.write_all(CONTENT)
        .and_then(|()| file.as_file().sync_all())
        .map_err(|e| e.to_string())?;
    match file.persist_noclobber(data.join(MARKER)) {
        Ok(_) => fs::sync_parent(&data.join(MARKER)),
        Err(error) if error.error.kind() == std::io::ErrorKind::AlreadyExists => Ok(()),
        Err(error) => Err(error.error.to_string()),
    }
}

/// Before a reset: the root must be claimed, hold no git repository, and every top-level
/// entry must be one orcharness writes (unrelated files may have appeared since opening).
pub(super) fn verify(data: &Path) -> Result<(), String> {
    if fs::exists(&data.join(".git"))? {
        return Err("reset refused: this data folder is a git repository".into());
    }
    inspect(data)?;
    let path = data.join(MARKER);
    let meta = std::fs::symlink_metadata(&path).map_err(|e| {
        format!(
            "orcharness ownership not confirmed ({}): {e}",
            path.display()
        )
    })?;
    if !meta.is_file()
        || meta.file_type().is_symlink()
        || meta.len() != CONTENT.len() as u64
        || std::fs::read(path).map_err(|e| e.to_string())? != CONTENT
    {
        return Err("invalid orcharness ownership marker: no folder deleted".into());
    }
    Ok(())
}
