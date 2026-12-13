//! The user's file, `mcp.json` in the data directory of the machine, in OpenCode's
//! shape (owner decision, 08/12/2026): `{"mcp": {"timeout": {…}, "servers": {…}}}`,
//! plain JSON ([`super::opencode`]). The window changes one server at a time; anything
//! else in the file (another key, an unknown field of a server) is kept as written.
//! Private to the user, written whole or not at all.
use super::format::Entry;
use super::opencode::{self, Document};
use crate::harness::RulesFor;
use serde_json::{Map, Value};
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

pub const FILE: &str = "mcp.json";
/// A file larger than this is not read: it is no list of servers.
const LIMIT: u64 = 256 * 1024;

pub fn path(data_dir: &Path) -> PathBuf {
    data_dir.join(FILE)
}

/// The whole file; an absent one is empty. One that does not read is an error, never
/// an empty list that a write would then replace.
pub fn read(data_dir: &Path) -> Result<Map<String, Value>, String> {
    let file = path(data_dir);
    let data = match std::fs::metadata(&file) {
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(Map::new()),
        Err(e) => return Err(format!("{}: {e}", file.display())),
        Ok(meta) if meta.len() > LIMIT => {
            return Err(format!(
                "{}: more than {} KiB",
                file.display(),
                LIMIT / 1024
            ))
        }
        Ok(_) => std::fs::read(&file).map_err(|e| format!("{}: {e}", file.display()))?,
    };
    let shown = |e: &dyn std::fmt::Display| format!("{}: {e}", file.display());
    match serde_json::from_slice::<Value>(&data) {
        // The shape before 08/12/2026: never read, and so never written over.
        Ok(Value::Object(map)) if map.contains_key("mcpServers") => Err(shown(
            &"mcpServers is no longer read: move these servers under mcp.servers, in the OpenCode format",
        )),
        Ok(Value::Object(map)) => {
            opencode::document(&Value::Object(map.clone()), false).map_err(|e| shown(&e))?;
            Ok(map)
        }
        Ok(_) => Err(shown(&"a JSON object is expected")),
        Err(e) => Err(shown(&super::format::json_error(&e))),
    }
}

/// The `mcp` section of the file, checked by [`read`].
pub fn document(file: &Map<String, Value>) -> Document {
    opencode::document(&Value::Object(file.clone()), false).unwrap_or_default()
}

/// Changes `mcp.servers` with `change` and writes the file back, private to the user.
pub fn update<T>(
    data_dir: &Path,
    change: impl FnOnce(&mut Map<String, Value>) -> Result<T, String>,
) -> Result<T, String> {
    let mut file = read(data_dir)?;
    let mcp = file
        .entry("mcp")
        .or_insert_with(|| Value::Object(Map::new()));
    let servers = mcp
        .as_object_mut()
        .ok_or("mcp is not an object")?
        .entry("servers")
        .or_insert_with(|| Value::Object(Map::new()));
    let Value::Object(servers) = servers else {
        return Err("mcp.servers is not an object".into());
    };
    let changed = change(servers)?;
    write(data_dir, &Value::Object(file))
        .map_err(|e| format!("{}: {e}", path(data_dir).display()))?;
    Ok(changed)
}

fn write(data_dir: &Path, value: &Value) -> std::io::Result<()> {
    use std::io::Write;
    std::fs::create_dir_all(data_dir)?;
    let target = path(data_dir);
    let partial = data_dir.join(format!("{FILE}.{}.tmp", std::process::id()));
    let written = (|| {
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create(true).truncate(true);
        let mut out = orcharness_kernel_platform::private_file(&mut options).open(&partial)?;
        out.write_all(&serde_json::to_vec_pretty(value)?)?;
        out.write_all(b"\n")?;
        out.sync_all()?;
        drop(out);
        orcharness_kernel_platform::restrict_file(&partial)?;
        std::fs::rename(&partial, &target)
    })();
    if written.is_err() {
        let _ = std::fs::remove_file(&partial);
    }
    written
}

/// The user's MCP servers of an agent, read for its engine only
/// (`HarnessConfig::native_mcp`): Claude Code's `mcpServers` of `.claude.json`,
/// Codex's `[mcp_servers]` of `config.toml`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NativeMcp {
    /// Native engine whose MCP configuration format applies.
    pub engine: RulesFor,
    /// Native engine file read for the task's MCP declarations.
    pub file: PathBuf,
}

/// `.claude.json` holds more than servers (projects, history): read up to this.
const NATIVE_LIMIT: u64 = 32 * 1024 * 1024;

/// Where Claude Code and Codex keep their user's servers, from the variables they read
/// too: `$CLAUDE_CONFIG_DIR/.claude.json`, else `~/.claude.json`; `$CODEX_HOME/config.toml`,
/// else `~/.codex/config.toml`.
pub fn native_mcp_files() -> Vec<NativeMcp> {
    let variable = |name: &str| {
        std::env::var_os(name)
            .filter(|dir| !dir.is_empty())
            .map(PathBuf::from)
            .filter(|dir| dir.is_absolute())
    };
    let home = orcharness_kernel_platform::home_dir();
    let claude = match variable("CLAUDE_CONFIG_DIR") {
        Some(dir) => Some(dir.join(".claude.json")),
        None => home.as_ref().map(|home| home.join(".claude.json")),
    };
    let codex = variable("CODEX_HOME")
        .or_else(|| home.as_ref().map(|home| home.join(".codex")))
        .map(|dir| dir.join("config.toml"));
    [(RulesFor::Claude, claude), (RulesFor::Codex, codex)]
        .into_iter()
        .filter_map(|(engine, file)| {
            Some(NativeMcp {
                engine,
                file: file?,
            })
        })
        .collect()
}

/// The servers of an agent's own file, each checked as any declared server is
/// ([`Entry::parse`]) or why not; an absent file has none. One that does not read is
/// an error. A reason names the file, the server, the field or the position, never
/// any text of a value.
pub fn native_servers(native: &NativeMcp) -> Result<Vec<super::codex::Named>, String> {
    let file = &native.file;
    let shown = |e: &dyn std::fmt::Display| format!("{}: {e}", file.display());
    let data = match std::fs::metadata(file) {
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(shown(&e)),
        Ok(meta) if meta.len() > NATIVE_LIMIT => {
            return Err(shown(&format!("more than {} MiB", NATIVE_LIMIT >> 20)))
        }
        Ok(_) => std::fs::read(file).map_err(|e| shown(&e))?,
    };
    match native.engine {
        RulesFor::Codex => {
            let text = String::from_utf8(data).map_err(|_| shown(&"not UTF-8"))?;
            super::codex::entries(&text).map_err(|e| shown(&e))
        }
        _ => match serde_json::from_slice::<Value>(&data) {
            Ok(Value::Object(map)) => Ok(match map.get("mcpServers") {
                Some(Value::Object(servers)) => servers
                    .iter()
                    .map(|(name, server)| (name.clone(), Entry::parse(name, server)))
                    .collect(),
                None => Vec::new(),
                Some(_) => return Err(shown(&"mcpServers is not an object")),
            }),
            Ok(_) => Err(shown(&"a JSON object is expected")),
            Err(e) => Err(shown(&super::format::json_error(&e))),
        },
    }
}
