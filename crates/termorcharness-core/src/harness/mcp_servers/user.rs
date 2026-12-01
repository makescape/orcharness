//! The user's file, `mcp.json` in the data directory of the machine: the same
//! `mcpServers` format as a project's `.mcp.json`. The window changes one server at
//! a time; anything else in the file (another key, an unknown field of a server)
//! is kept as written. Private to the user, written whole or not at all.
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
        Err(e) => return Err(format!("{} : {e}", file.display())),
        Ok(meta) if meta.len() > LIMIT => {
            return Err(format!("{} : plus de {} Kio", file.display(), LIMIT / 1024))
        }
        Ok(_) => std::fs::read(&file).map_err(|e| format!("{} : {e}", file.display()))?,
    };
    match serde_json::from_slice::<Value>(&data) {
        Ok(Value::Object(map)) => match map.get("mcpServers") {
            None | Some(Value::Object(_)) => Ok(map),
            Some(_) => Err(format!(
                "{} : mcpServers n'est pas un objet",
                file.display()
            )),
        },
        Ok(_) => Err(format!("{} : un objet JSON est attendu", file.display())),
        Err(e) => Err(format!("{} : JSON illisible : {e}", file.display())),
    }
}

/// `mcpServers` of the file, in its order.
pub fn servers(file: &Map<String, Value>) -> Vec<(String, Value)> {
    match file.get("mcpServers") {
        Some(Value::Object(servers)) => servers
            .iter()
            .map(|(name, value)| (name.clone(), value.clone()))
            .collect(),
        _ => Vec::new(),
    }
}

/// Changes `mcpServers` with `change` and writes the file back, private to the user.
pub fn update(
    data_dir: &Path,
    change: impl FnOnce(&mut Map<String, Value>) -> Result<(), String>,
) -> Result<(), String> {
    let mut file = read(data_dir)?;
    let servers = file
        .entry("mcpServers")
        .or_insert_with(|| Value::Object(Map::new()));
    let Value::Object(servers) = servers else {
        return Err("mcpServers n'est pas un objet".into());
    };
    change(servers)?;
    write(data_dir, &Value::Object(file)).map_err(|e| format!("{} : {e}", path(data_dir).display()))
}

fn write(data_dir: &Path, value: &Value) -> std::io::Result<()> {
    use std::io::Write;
    std::fs::create_dir_all(data_dir)?;
    let target = path(data_dir);
    let partial = data_dir.join(format!("{FILE}.{}.tmp", std::process::id()));
    let written = (|| {
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create(true).truncate(true);
        let mut out = termorcharness_platform::private_file(&mut options).open(&partial)?;
        out.write_all(&serde_json::to_vec_pretty(value)?)?;
        out.write_all(b"\n")?;
        out.sync_all()?;
        drop(out);
        termorcharness_platform::restrict_file(&partial)?;
        std::fs::rename(&partial, &target)
    })();
    if written.is_err() {
        let _ = std::fs::remove_file(&partial);
    }
    written
}
