//! OpenCode's `mcp` section (`packages/schema/src/config/mcp.ts`): `{"mcp": {"timeout":
//! {…}, "servers": {"<name>": {…}}}}`, the shape of orcharness's own `mcp.json`
//! (owner decision, 08/12/2026) and of OpenCode's files, read too: the user's
//! `opencode.json[c]` ([`global_files`]) and a trusted project's ([`project_servers`]).
//!
//! OpenCode's files are JSONC and accept its older form
//! (`packages/core/src/config/normalize.ts`): a server directly under `mcp.<name>`,
//! `enabled` for `disabled`, a number as a `timeout` (the same bound for every phase),
//! `experimental.mcp_timeout` (catalog and execution). orcharness's own file is
//! plain JSON in the current form only.
use super::format::json_error;
use orcharness_kernel_mcp::PhaseTimeouts;
use serde_json::{Map, Value};
use std::path::{Path, PathBuf};
use std::time::Duration;

/// The files OpenCode reads in a configuration folder, the later one winning.
pub const NAMES: [&str; 2] = ["opencode.json", "opencode.jsonc"];

/// The longest bound a file may set: 2^31 - 1 ms (about 24.8 days), the longest timer
/// Node, and so OpenCode, keeps. A longer one is refused, never added to a clock.
pub const LONGEST: u64 = i32::MAX as u64;

/// A phase's bound in milliseconds, as OpenCode writes it; `None` leaves the one below.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Timeout {
    pub startup: Option<u64>,
    pub catalog: Option<u64>,
    pub execution: Option<u64>,
}

impl Timeout {
    /// `{startup, catalog, execution}`, each a positive integer of milliseconds, or one
    /// such number for all three (OpenCode's older form). An object none of whose keys is
    /// a phase is refused; other keys are ignored. `field` names it in a refusal.
    pub fn parse(field: &str, value: &Value) -> Result<Self, String> {
        let bound = |value: &Value| value.as_u64().filter(|ms| (1..=LONGEST).contains(ms));
        let refused = || {
            format!("{field} expects milliseconds (an integer from 1 to {LONGEST}) for startup, catalog and execution")
        };
        if let Some(ms) = bound(value) {
            return Ok(Self {
                startup: Some(ms),
                catalog: Some(ms),
                execution: Some(ms),
            });
        }
        let object = value.as_object().ok_or_else(refused)?;
        let phase = |key: &str| match object.get(key) {
            None => Ok(None),
            Some(value) => bound(value).map(Some).ok_or_else(refused),
        };
        let timeout = Self {
            startup: phase("startup")?,
            catalog: phase("catalog")?,
            execution: phase("execution")?,
        };
        if !object.is_empty() && timeout.is_empty() {
            return Err(refused());
        }
        Ok(timeout)
    }

    /// This one with each phase `over` sets replaced: OpenCode's key-by-key merge.
    pub fn then(self, over: Self) -> Self {
        Self {
            startup: over.startup.or(self.startup),
            catalog: over.catalog.or(self.catalog),
            execution: over.execution.or(self.execution),
        }
    }

    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }

    pub fn phases(&self) -> PhaseTimeouts {
        let duration = |ms: Option<u64>| ms.map(Duration::from_millis);
        PhaseTimeouts {
            startup: duration(self.startup),
            catalog: duration(self.catalog),
            execution: duration(self.execution),
        }
    }

    fn value(&self) -> Value {
        let mut object = Map::new();
        for (key, ms) in [
            ("startup", self.startup),
            ("catalog", self.catalog),
            ("execution", self.execution),
        ] {
            if let Some(ms) = ms {
                object.insert(key.into(), ms.into());
            }
        }
        Value::Object(object)
    }
}

/// The `mcp` section of one file: its global bounds and its servers, in order, each as
/// OpenCode's current form (the older one converted), not checked yet; and the file's
/// `permissions`, as written ([`crate::mcp_permissions::parse`] reads it).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Document {
    pub timeout: Timeout,
    pub servers: Vec<(String, Value)>,
    pub permissions: Option<Value>,
}

/// JSON or JSONC text as a value; why not by position only, never a value of the file.
pub fn parse_text(text: &str) -> Result<Value, String> {
    // A byte order mark, as some editors write one, is no JSON.
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let json = crate::jsonc::without_jsonc(text).ok_or("comment /* never closed")?;
    serde_json::from_str(&json).map_err(|e| json_error(&e))
}

/// The `mcp` section of `root`, a whole configuration file. `legacy` accepts OpenCode's
/// older form, as OpenCode does in its own files.
pub fn document(root: &Value, legacy: bool) -> Result<Document, String> {
    let root = root.as_object().ok_or("a JSON object is expected")?;
    let mut document = Document {
        permissions: root.get("permissions").cloned(),
        ..Document::default()
    };
    if legacy {
        if let Some(value) = root.get("experimental").and_then(|e| e.get("mcp_timeout")) {
            let ms = value
                .as_u64()
                .filter(|ms| (1..=LONGEST).contains(ms))
                .ok_or_else(|| {
                    format!("experimental.mcp_timeout expects milliseconds (an integer from 1 to {LONGEST})")
                })?;
            // OpenCode never applied it to connecting.
            document.timeout.catalog = Some(ms);
            document.timeout.execution = Some(ms);
        }
    }
    let mcp = match root.get("mcp") {
        None | Some(Value::Null) => return Ok(document),
        Some(Value::Object(mcp)) => mcp,
        Some(_) => return Err("mcp is not an object".into()),
    };
    let mut older = Vec::new();
    let mut current = Vec::new();
    for (key, value) in mcp {
        let direct = matches!(
            value.get("type").and_then(Value::as_str),
            Some("local" | "remote")
        );
        match key.as_str() {
            "servers" if !direct => match value {
                Value::Object(servers) => current.extend(servers.clone()),
                _ => return Err("mcp.servers is not an object".into()),
            },
            "timeout" if !direct => {
                document.timeout = document.timeout.then(Timeout::parse("mcp.timeout", value)?)
            }
            // `{"enabled": false}` alone: OpenCode leaves such an entry out.
            _ if legacy
                && value.get("type").is_none()
                && value.get("enabled").is_some_and(Value::is_boolean) => {}
            _ if legacy => older.push((key.clone(), converted(value))),
            _ => {
                let key = match orcharness_kernel_mcp::valid_name(key) {
                    true => key.as_str(),
                    false => "?",
                };
                return Err(format!(
                    "mcp.{key}: only mcp.timeout and mcp.servers are read (OpenCode format)"
                ));
            }
        }
    }
    // A server in the current form wins over one of the same name in the older form.
    for (name, server) in older.into_iter().chain(current) {
        document.servers.retain(|(kept, _)| *kept != name);
        document.servers.push((name, server));
    }
    Ok(document)
}

/// A server of OpenCode's older form in the current one: `enabled` becomes `disabled`,
/// the camelCase keys of `oauth` their snake_case names (the camelCase one winning).
fn converted(server: &Value) -> Value {
    let Some(object) = server.as_object() else {
        return server.clone();
    };
    let mut object = object.clone();
    if let Some(enabled) = object.remove("enabled") {
        if let Some(enabled) = enabled.as_bool() {
            object.insert("disabled".into(), Value::Bool(!enabled));
        }
    }
    if let Some(Value::Object(oauth)) = object.get_mut("oauth") {
        for (snake, camel) in [
            ("client_id", "clientId"),
            ("client_secret", "clientSecret"),
            ("callback_port", "callbackPort"),
            ("redirect_uri", "redirectUri"),
        ] {
            if let Some(value) = oauth.remove(camel) {
                oauth.insert(snake.into(), value);
            }
        }
    }
    Value::Object(object)
}

/// The servers of a project's OpenCode file, each with its file's `mcp.timeout` folded
/// into its own `timeout`: what the user's trust is given to, and what the loader reads
/// again. A project's global bounds apply to its own servers only, never to the
/// user's.
pub fn project_servers(text: &str) -> Result<Vec<(String, Value)>, String> {
    let document = document(&parse_text(text)?, true)?;
    Ok(document
        .servers
        .into_iter()
        .map(|(name, mut server)| {
            if let (false, Some(object)) = (document.timeout.is_empty(), server.as_object_mut()) {
                let own = match object.get("timeout") {
                    None | Some(Value::Null) => Ok(Timeout::default()),
                    Some(value) => Timeout::parse("timeout", value),
                };
                // A server whose own `timeout` does not read keeps it, refused later.
                if let Ok(own) = own {
                    object.insert("timeout".into(), document.timeout.then(own).value());
                }
            }
            (name, server)
        })
        .collect())
}

/// The `permissions` of a project's OpenCode file, as written: what the user's trust is
/// given to ([`crate::harness::trust`]), and what the loader reads again.
pub fn project_permissions(text: &str) -> Result<Option<Value>, String> {
    let root = parse_text(text)?;
    let root = root.as_object().ok_or("a JSON object is expected")?;
    Ok(root
        .get("permissions")
        .filter(|value| !value.is_null())
        .cloned())
}

/// OpenCode's global files, the later winning: `opencode.json` then `opencode.jsonc` of
/// `$OPENCODE_CONFIG_DIR`, else `$XDG_CONFIG_HOME/opencode`, else `~/.config/opencode`;
/// then `$OPENCODE_CONFIG`, a file. Only absolute paths are taken: the daemon's working
/// folder means nothing to the user. `OPENCODE_CONFIG_CONTENT` is not read (see
/// `docs/agents/mcp-servers.md`).
pub fn global_files() -> Vec<PathBuf> {
    let variable = |name: &str| {
        std::env::var_os(name)
            .filter(|value| !value.is_empty())
            .map(PathBuf::from)
            .filter(|path| path.is_absolute())
    };
    let folder = variable("OPENCODE_CONFIG_DIR")
        .or_else(|| variable("XDG_CONFIG_HOME").map(|dir| dir.join("opencode")))
        .or_else(|| {
            orcharness_kernel_platform::home_dir().map(|home| home.join(".config/opencode"))
        });
    let mut files: Vec<PathBuf> = folder
        .map(|folder| NAMES.iter().map(|name| folder.join(name)).collect())
        .unwrap_or_default();
    files.extend(variable("OPENCODE_CONFIG"));
    files
}

/// OpenCode's file `file` holds more than servers (providers, agents): read up to this.
const GLOBAL_LIMIT: u64 = 4 * 1024 * 1024;

/// The `mcp` section of one of OpenCode's global files; an absent file has none.
pub fn global_document(file: &Path) -> Result<Document, String> {
    let shown = |e: &dyn std::fmt::Display| format!("{}: {e}", file.display());
    let data = match std::fs::metadata(file) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Document::default()),
        Err(e) => return Err(shown(&e)),
        Ok(meta) if meta.len() > GLOBAL_LIMIT => {
            return Err(shown(&format!("more than {} MiB", GLOBAL_LIMIT >> 20)))
        }
        Ok(_) => std::fs::read(file).map_err(|e| shown(&e))?,
    };
    let text = String::from_utf8(data).map_err(|_| shown(&"not UTF-8"))?;
    parse_text(&text)
        .and_then(|root| document(&root, true))
        .map_err(|e| shown(&e))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn jsonc_with_comments_and_trailing_commas_reads() {
        let text = r#"{
            // The user's servers.
            "mcp": {
                "servers": {
                    "gh": { "type": "local", "command": ["gh-mcp"], }, /* on */
                },
            },
        }"#;
        let document = document(&parse_text(text).unwrap(), false).unwrap();
        assert_eq!(
            document.servers,
            [(
                "gh".to_owned(),
                json!({ "type": "local", "command": ["gh-mcp"] })
            )]
        );
        assert_eq!(
            parse_text("{ \"mcp\": /* never closed").unwrap_err(),
            "comment /* never closed"
        );
        assert!(parse_text("{ \"mcp\": [ }").unwrap_err().contains("line"));
    }

    /// OpenCode's older form, in OpenCode's files only: `mcp.<name>`, `enabled`, a
    /// number as a timeout, camelCase OAuth keys, `experimental.mcp_timeout`, and an
    /// entry of `enabled` alone left out. The current form wins a name.
    #[test]
    fn the_older_opencode_form_reads_in_opencode_files_only() {
        let root = json!({
            "experimental": { "mcp_timeout": 9000 },
            "mcp": {
                "old": { "type": "remote", "url": "https://h/mcp", "enabled": false, "timeout": 5000,
                    "oauth": { "clientId": "camel", "client_id": "snake", "clientSecret": "s" } },
                "both": { "type": "local", "command": ["old"] },
                "toggle": { "enabled": true },
                "timeout": { "startup": 100 },
                "servers": { "both": { "type": "local", "command": ["new"] } },
            },
        });
        let read = document(&root, true).unwrap();
        assert_eq!(
            read.timeout,
            Timeout {
                startup: Some(100),
                catalog: Some(9000),
                execution: Some(9000)
            }
        );
        let names: Vec<&str> = read.servers.iter().map(|(n, _)| n.as_str()).collect();
        assert_eq!(names, ["old", "both"]);
        assert_eq!(
            read.servers[0].1,
            json!({ "type": "remote", "url": "https://h/mcp", "disabled": true, "timeout": 5000,
                "oauth": { "client_id": "camel", "client_secret": "s" } })
        );
        assert_eq!(read.servers[1].1["command"], json!(["new"]));
        // orcharness's own file takes the current form only.
        let error = document(&root, false).unwrap_err();
        assert!(
            error.contains("only mcp.timeout and mcp.servers"),
            "{error}"
        );
        assert!(
            document(&json!({ "experimental": { "mcp_timeout": 9000 } }), false)
                .unwrap()
                .timeout
                .is_empty()
        );
    }

    #[test]
    fn a_timeout_is_milliseconds_per_phase_or_one_number_for_all() {
        assert_eq!(
            Timeout::parse("t", &json!({ "catalog": 10, "other": "x" })).unwrap(),
            Timeout {
                catalog: Some(10),
                ..Timeout::default()
            }
        );
        assert_eq!(
            Timeout::parse("t", &json!(7)).unwrap(),
            Timeout {
                startup: Some(7),
                catalog: Some(7),
                execution: Some(7)
            }
        );
        for bad in [
            json!(0),
            json!(-1),
            json!("5"),
            json!({ "startup": 1.5 }),
            json!({ "other": 1 }),
        ] {
            assert!(Timeout::parse("t", &bad).is_err(), "{bad}");
        }
        assert!(Timeout::parse("t", &json!({})).unwrap().is_empty());
        // Past Node's longest timer, refused rather than added to a clock.
        assert!(Timeout::parse("t", &json!(LONGEST)).is_ok());
        for huge in [
            json!(LONGEST + 1),
            json!(u64::MAX),
            json!({ "execution": LONGEST + 1 }),
        ] {
            assert!(Timeout::parse("t", &huge).is_err(), "{huge}");
        }
        let root = json!({ "experimental": { "mcp_timeout": u64::MAX } });
        assert!(document(&root, true).is_err());
    }

    #[test]
    fn a_byte_order_mark_before_the_document_is_skipped() {
        let text = "\u{feff}{ \"mcp\": { \"timeout\": 5, } }";
        assert_eq!(
            parse_text(text).unwrap(),
            json!({ "mcp": { "timeout": 5 } })
        );
    }

    /// A project file's `mcp.timeout` goes into each of its servers, under the server's own.
    #[test]
    fn a_project_file_folds_its_timeout_into_its_servers() {
        let text = r#"{ "mcp": { "timeout": { "startup": 1, "catalog": 2 },
            "servers": { "a": { "type": "local", "command": ["a"], "timeout": { "catalog": 3 } },
                         "b": { "type": "local", "command": ["b"] } } } }"#;
        let servers = project_servers(text).unwrap();
        assert_eq!(
            servers[0].1["timeout"],
            json!({ "startup": 1, "catalog": 3 })
        );
        assert_eq!(
            servers[1].1["timeout"],
            json!({ "startup": 1, "catalog": 2 })
        );
    }
}
