//! MCP servers declared once (DEV-ESC-64): by the user in `mcp.json` of the data
//! directory (OpenCode's shape) and in OpenCode's own `opencode.json[c]`, by a project
//! in its `.mcp.json`, `mcpServers` of `.claude/settings.json`, `opencode.json[c]` or
//! `.opencode/opencode.json[c]`, the latter only once the user trusted it as it is
//! ([`Harness::trusted_declarations`], each file read again and its digest checked).
//! The session's agent's own servers come too (Claude Code's `mcpServers` of
//! `.claude.json`, Codex's `[mcp_servers]` of `config.toml`, [`user::native_servers`]),
//! for that engine only. A server of a higher source replaces the one of the same name
//! whole ([`PROJECT_FILES`], `declared_servers`; the order is in
//! `docs/agents/mcp-servers.md`).
//!
//! - [`format`]: one server of the common `mcpServers` format or of OpenCode's, and
//!   its `${VAR}`, `{env:NAME}` and `{file:path}`
//! - [`opencode`]: OpenCode's `mcp` section, its older form and its files
//! - [`user`]: the user's file, changed one server at a time from the window
//! - [`view`]: what the window reads, and the values of variables
//!
//! The task's [`orcharness_kernel_mcp::Hub`] holds the servers; the model calls them from
//! the kernel through `tools.<server>.<tool>(...)`, or as native tools for a server with
//! `codemode: false` ([`Harness::native_mcp_tools`]), each call decided by the user's
//! permission rules (the `permissions` of the same files, a trusted project's last,
//! [`crate::mcp_permissions`]) then the mode, and journaled. Values of variables are
//! secrets: neither the journal nor the window ever gets one.
mod codex;
mod connect;
mod format;
mod gateway;
mod opencode;
mod prompts;
mod starts;
mod user;
mod view;

use super::extensions::{self, Loaded};
use super::fs::read_beneath;
use super::trust::{mcp_server_digest, sha256, DeclarationKind};
use super::{Harness, HarnessError, RulesFor, Task};
use crate::harness::shown;
use crate::permissions::Rule;
pub(crate) use connect::McpRuntime;
pub use connect::{McpLoginView, McpServerStatus};
pub(in crate::harness) use format::{variable_names, Entry, Kind, Syntax};
pub use gateway::{McpGateway, McpGatewayDecision, McpGatewayServer, McpGatewayStart};
pub use opencode::global_files as opencode_mcp_files;
pub(crate) use opencode::project_permissions as opencode_project_permissions;
pub(crate) use opencode::project_servers as opencode_project_servers;
use opencode::Timeout;
use orcharness_kernel_mcp::{Hub, ServerSpec, Status, Timeouts, TransportKind};
pub use prompts::{McpPromptArgument, McpPromptView};
use serde_json::{json, Value};
pub(super) use starts::START as MCP_START;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
pub use user::{native_mcp_files, NativeMcp};
use view::{tool, variables_of, view, McpTimeoutView};
pub use view::{
    McpFileView, McpProbe, McpServerView, McpSettings, McpTool, McpVariables, ProjectMcpServer,
    ProjectMcpServers,
};

/// Files of a project read for their servers, the later winning a name: the common
/// format, then OpenCode's, in OpenCode's own order. A server of `.codex/config.toml`
/// takes the user's trust too, but orcharness does not load it.
const PROJECT_FILES: [&str; 6] = [
    ".claude/settings.json",
    ".mcp.json",
    "opencode.json",
    "opencode.jsonc",
    ".opencode/opencode.json",
    ".opencode/opencode.jsonc",
];
/// Those of [`PROJECT_FILES`] in OpenCode's format.
pub(crate) const OPENCODE_PROJECT_FILES: [&str; 4] = [
    "opencode.json",
    "opencode.jsonc",
    ".opencode/opencode.json",
    ".opencode/opencode.jsonc",
];
const PROJECT_LIMIT: u64 = 256 * 1024;
/// The longest native tool name: 64 characters, the limit of an API tool name (OpenAI's
/// and Anthropic's), less Claude Code's `mcp__kernel__` before it. A longer one is left
/// out and reached from the kernel's `tools`.
const NATIVE_NAME_LIMIT: usize = 64 - "mcp__kernel__".len();
/// Of a tool's description, what the window shows.
pub(super) const DESCRIPTION_LIMIT: usize = 300;
/// Of a server's instructions, the characters of their escaped form the engine's note
/// keeps (the kernel's bound for a server's error, `MCP_HOST_ERROR_CHARS`).
const INSTRUCTIONS_CHARS: usize = 4000;

/// One change of the user's file at a time, from any window or machine client.
static USER_FILE: Mutex<()> = Mutex::new(());

/// A server of a task and where it was declared, before it reaches the hub.
struct Found {
    source: String,
    file: Option<String>,
    spec: ServerSpec,
}

/// Where a session reaches its servers from: a task of this harness, or the folder of a
/// session another harness runs ([`McpGateway`]).
struct Place<'a> {
    engine: RulesFor,
    root: &'a Path,
    /// The project, for the scope of its own servers' credentials.
    project: PathBuf,
    /// What the folder declares and the user trusts as it is.
    trusted: Vec<super::trust::Declaration>,
    /// What the user last trusted of the project, whatever the folder holds now.
    approved: Vec<super::trust::Declaration>,
    /// The orchestration package's `mcp.json`, once the task may use it.
    system: Option<&'a str>,
    /// Mission workers start no stdio server.
    no_stdio: bool,
    /// The extensions of the project, their copies just checked ([`super::extensions`]).
    extensions: Loaded,
}

/// A server as one source declares it, or why it does not read: a higher source's
/// replaces it whole, even when it does not read.
struct Declared {
    source: String,
    /// The file of a source outside the project; a project's is its `source`.
    file: Option<String>,
    name: String,
    entry: Result<Entry, String>,
}

/// The kernel cell a native MCP tool's call runs as: the call of `tools[server][tool]`
/// with the engine's arguments, each value a JSON string (a valid Python string), its
/// result printed: the model reads it as a cell's output, not as a value's cut repr.
pub(super) fn native_cell(server: &str, tool: &str, input: &Value) -> String {
    let arguments = match input {
        Value::Null => json!({}),
        other => other.clone(),
    };
    let quoted = |text: &str| serde_json::to_string(text).unwrap_or_default();
    format!(
        "print(_orcharness_kernel_native_mcp({}, {}, {}))",
        quoted(server),
        quoted(tool),
        quoted(&arguments.to_string())
    )
}

/// OpenCode's native tools for MCP resources (`tool/plugin/mcp-resource.ts`), given to the
/// engine beside the tools of servers with `codemode: false` once one of them announced
/// resources ([`Harness::native_mcp_tools`]).
pub(super) const LIST_RESOURCES_TOOL: &str = "list_mcp_resources";
pub(super) const READ_RESOURCE_TOOL: &str = "read_mcp_resource";

fn resource_tools() -> [crate::engine::ToolSpec; 2] {
    let server = json!({ "type": "string", "description": "MCP server name as configured." });
    [
        crate::engine::ToolSpec {
            name: LIST_RESOURCES_TOOL.into(),
            description: "List documents, records, and other data exposed by an MCP server. Use \
                this when the user refers to something that is not a local file, such as a URI with \
                a custom scheme, then load a match with read_mcp_resource. Templates are resources \
                addressed by a parameter such as a record ID; fill in the uriTemplate placeholders \
                before reading."
                .into(),
            input_schema: json!({ "type": "object", "properties": { "server": server },
                "required": ["server"] }),
        },
        crate::engine::ToolSpec {
            name: READ_RESOURCE_TOOL.into(),
            description: "Read one MCP resource by server and URI. Not for local files."
                .into(),
            input_schema: json!({ "type": "object", "properties": {
                "server": server,
                "uri": { "type": "string", "description":
                    "Exact resource URI from discovery, an expanded uriTemplate, or the user." },
            }, "required": ["server", "uri"] }),
        },
    ]
}

/// The kernel cell a native resource tool's call runs as: `tools[server].resources()` or
/// `.read(uri)`, the engine's arguments as a JSON string, its result printed.
pub(super) fn native_resource_cell(tool: &str, input: &Value) -> String {
    let quoted = |text: &str| serde_json::to_string(text).unwrap_or_default();
    format!(
        "print(_orcharness_kernel_native_resources({}, {}))",
        quoted(tool),
        quoted(&input.to_string())
    )
}

/// What a task may reach and under which rules ([`Harness::declared_servers`]): its
/// servers, those left out and why, and the user's MCP permission rules in order.
struct Declaration {
    servers: Vec<Found>,
    skipped: Vec<Value>,
    rules: Vec<crate::mcp_permissions::McpRule>,
    /// Every server name declared, on or off, read or not.
    names: std::collections::BTreeSet<String>,
}

/// The rules of a project's `permissions` the user trusted (`declared`), read again
/// beneath `root` without following a link; refused when changed since.
fn project_rules(
    root: &Path,
    declared: &super::trust::Declaration,
) -> Result<(Vec<crate::mcp_permissions::McpRule>, Vec<String>), String> {
    let source = declared.source.as_str();
    let (data, cut) =
        read_beneath(root, source, PROJECT_LIMIT).map_err(|e| format!("{source} not read: {e}"))?;
    if cut {
        return Err(format!("{source}: more than {} KiB", PROJECT_LIMIT / 1024));
    }
    let text = String::from_utf8(data).map_err(|_| format!("{source}: not UTF-8"))?;
    let permissions = opencode::project_permissions(&text)
        .map_err(|e| format!("{source}: {e}"))?
        .ok_or_else(|| format!("{source} no longer declares permissions"))?;
    if mcp_server_digest(&permissions) != declared.sha256 {
        return Err(format!(
            "{source}: permissions changed since the user trusted them"
        ));
    }
    Ok(crate::mcp_permissions::parse(Some(&permissions), source))
}

/// `slot` in place of any server of its name.
fn place(slots: &mut Vec<Declared>, slot: Declared) {
    slots.retain(|kept| kept.name != slot.name);
    slots.push(slot);
}

/// The user's servers: OpenCode's global files, then orcharness's own `mcp.json`, each
/// file's in its order; their `mcp.timeout` merged in that order; the files that do not
/// read, as `(source, file, reason)`.
#[derive(Default)]
struct UserLevel {
    servers: Vec<Declared>,
    timeout: Timeout,
    errors: Vec<(&'static str, String, String)>,
    /// Their `permissions`, in the same order, and why an entry was left out.
    rules: Vec<crate::mcp_permissions::McpRule>,
    rule_errors: Vec<String>,
}

impl UserLevel {
    /// A file that is there but does not read may hold a `deny`: no turn starts without
    /// its rules. A file that is not there holds none. So for a `permissions` that is no
    /// list, and for an entry of it that is no rule (an unknown `effect`, no `action`):
    /// OpenCode drops either with a diagnostic (`packages/core/src/config/normalize.ts`,
    /// `decodeList`), but a dropped `deny` would let a call run, so the turn stops.
    fn readable(&self) -> Result<(), HarnessError> {
        if let Some((_, _, reason)) = self.errors.first() {
            return Err(HarnessError::Mcp(format!(
                "unreadable permission file, no turn starts without its rules (fix it or remove it): {reason}"
            )));
        }
        match self.rule_errors.first() {
            Some(reason) => Err(HarnessError::Mcp(format!(
                "unreadable MCP permission rule, no turn starts without it (fix it or remove it): {reason}"
            ))),
            None => Ok(()),
        }
    }
}

/// `mcpServers[name]` of a project's file read beneath `root`, without following a
/// link; or of `mcp` for OpenCode's, its file's `mcp.timeout` folded in.
fn project_server(root: &Path, source: &str, name: &str) -> Result<Value, String> {
    let (data, cut) =
        read_beneath(root, source, PROJECT_LIMIT).map_err(|e| format!("{source} not read: {e}"))?;
    if cut {
        return Err(format!("{source}: more than {} KiB", PROJECT_LIMIT / 1024));
    }
    let gone = || format!("{source} no longer declares {name}");
    if OPENCODE_PROJECT_FILES.contains(&source) {
        let text = String::from_utf8(data).map_err(|_| format!("{source}: not UTF-8"))?;
        return opencode::project_servers(&text)
            .map_err(|e| format!("{source}: {e}"))?
            .into_iter()
            .find_map(|(declared, server)| (declared == name).then_some(server))
            .ok_or_else(gone);
    }
    let value: Value = serde_json::from_slice(&data)
        .map_err(|e| format!("{source}: {}", format::json_error(&e)))?;
    value
        .get("mcpServers")
        .and_then(|servers| servers.get(name))
        .cloned()
        .ok_or_else(gone)
}

/// The digest a project's server of `source` under `root` is trusted by. For one of
/// OpenCode's, it covers the text of every `{file:…}` it references too, read once here
/// and returned: the server is built from these same bytes ([`project_entry`]), so a
/// referenced file changed after the user's approval asks again. `{env:NAME}` counts by
/// its name only (it is in the declaration): a variable's value is a secret that may
/// change (a token renewed), as `${VAR}` in `.mcp.json`.
pub(crate) fn project_digest(
    root: &Path,
    source: &str,
    server: &Value,
) -> (String, Option<BTreeMap<String, String>>) {
    if !OPENCODE_PROJECT_FILES.contains(&source) {
        return (mcp_server_digest(server), None);
    }
    let base = root.join(source);
    let files = format::referenced_files(server, base.parent().unwrap_or(root));
    if files.is_empty() {
        return (mcp_server_digest(server), Some(files));
    }
    let texts: BTreeMap<&String, String> = files
        .iter()
        .map(|(path, text)| (path, sha256(text.as_bytes())))
        .collect();
    let digest = mcp_server_digest(&json!({ "server": server, "files": texts }));
    (digest, Some(files))
}

/// What the trust card says of a project's server: its command or URL (`summary`), then
/// for one of OpenCode's each `{env:…}` and `{file:…}` it reads, by name, with its field.
pub(crate) fn project_detail(source: &str, server: &Value, summary: String) -> String {
    let read = match OPENCODE_PROJECT_FILES.contains(&source) {
        true => format::references_shown(server),
        false => Vec::new(),
    };
    match read.is_empty() {
        true => summary,
        false => format!("{summary}; reads {}", read.join(", ")),
    }
}

/// A project's server checked in the format of its file `source` under `root`; one of
/// OpenCode's built from `files`, its referenced files as [`project_digest`] read them.
fn project_entry(
    root: &Path,
    source: &str,
    name: &str,
    server: &Value,
    files: Option<BTreeMap<String, String>>,
) -> Result<Entry, String> {
    match OPENCODE_PROJECT_FILES.contains(&source) {
        true => {
            let base = root.join(source);
            let entry = Entry::opencode(name, server, base.parent().unwrap_or(root))?;
            Ok(match files {
                Some(files) => entry.with_files(files),
                None => entry,
            })
        }
        false => Entry::parse(name, server),
    }
}

/// The `source` of an agent's own servers in `mcp.servers`.
fn native_source(engine: RulesFor) -> &'static str {
    match engine {
        RulesFor::Claude => "claude",
        _ => "codex",
    }
}

pub(super) fn parse_system(
    text: &str,
) -> Result<std::collections::BTreeMap<String, Entry>, String> {
    let document: serde_json::Map<String, Value> = serde_json::from_str(text)
        .map_err(|error| format!("mcp.json: {}", format::json_error(&error)))?;
    let Some(servers) = document.get("mcpServers") else {
        return Ok(Default::default());
    };
    servers
        .as_object()
        .ok_or("mcp.json: mcpServers must be an object")?
        .iter()
        .map(|(name, spec)| {
            let entry = Entry::parse(name, spec)?;
            // Trust in a package does not grant access to the machine's
            // environment. Credential bindings belong to the user's MCP setup.
            if !entry.variables().is_empty() {
                return Err(format!(
                    "mcp.json: set up \"{name}\" in the MCP settings to use the machine's variables"
                ));
            }
            Ok((name.clone(), entry))
        })
        .collect()
}

impl Harness {
    /// The user's servers ([`UserLevel`]): OpenCode's global files
    /// (`HarnessConfig::opencode_mcp`), then orcharness's own `mcp.json`.
    fn user_level(&self) -> UserLevel {
        let mut level = UserLevel::default();
        let opencode = self
            .config
            .opencode_mcp
            .iter()
            .map(|file| ("opencode", file.clone(), opencode::global_document(file)));
        let own = user::path(&self.config.data_dir);
        let own = std::iter::once((
            "user",
            own,
            user::read(&self.config.data_dir).map(|file| user::document(&file)),
        ));
        for (source, file, document) in opencode.chain(own) {
            let shown = file.display().to_string();
            let document = match document {
                Ok(document) => document,
                Err(error) => {
                    level.errors.push((source, shown, error));
                    continue;
                }
            };
            level.timeout = level.timeout.then(document.timeout);
            let (rules, skipped) =
                crate::mcp_permissions::parse(document.permissions.as_ref(), &shown);
            level.rules.extend(rules);
            level.rule_errors.extend(skipped);
            let base = file.parent().unwrap_or(Path::new(""));
            for (name, server) in document.servers {
                level.servers.push(Declared {
                    source: source.into(),
                    file: Some(shown.clone()),
                    entry: Entry::opencode(&name, &server, base),
                    name,
                });
            }
        }
        level
    }

    /// « Réglages → MCP »: the user's servers (OpenCode's global ones, then those of
    /// orcharness's file, then the agents' own, [`Self::user_rows`]), then those of
    /// `folders`' projects and of every project with a trust decision, each with its trust.
    pub fn mcp_settings(&self, folders: &[&Path]) -> Result<McpSettings, HarnessError> {
        let mut level = self.user_level();
        let own = user::path(&self.config.data_dir).display().to_string();
        let error = level
            .errors
            .iter()
            .find(|(source, _, _)| *source == "user")
            .map(|(_, _, error)| shown::text(error));
        let opencode_files = self
            .config
            .opencode_mcp
            .iter()
            .map(|file| {
                let written = file.display().to_string();
                McpFileView {
                    present: file.exists(),
                    error: level
                        .errors
                        .iter()
                        .find(|(source, path, _)| *source == "opencode" && *path == written)
                        .map(|(_, _, error)| shown::text(error)),
                    file: shown::text(&written),
                }
            })
            .collect();
        let mut projects = Vec::new();
        let mut seen = Vec::new();
        // Read as written: the servers are looked up by their names, then each row escaped.
        let decided = self.trusted_projects_read()?;
        let listed = folders
            .iter()
            .filter_map(|folder| self.project_trust_read(folder).ok())
            .chain(decided);
        for trust in listed {
            if seen.contains(&trust.project) {
                continue;
            }
            seen.push(trust.project.clone());
            let declared: Vec<_> = trust
                .declarations
                .iter()
                .filter(|d| d.kind == DeclarationKind::Mcp)
                .collect();
            if declared.is_empty() {
                continue;
            }
            let root = Path::new(&trust.project);
            let read: Vec<(String, String, Result<Entry, String>, bool)> = declared
                .iter()
                .map(|d| {
                    let entry = match PROJECT_FILES.contains(&d.source.as_str()) {
                        true => project_server(root, &d.source, &d.name).and_then(|server| {
                            let (_, files) = project_digest(root, &d.source, &server);
                            project_entry(root, &d.source, &d.name, &server, files)
                        }),
                        false => Err(format!(
                            "{}: up for your trust, but orcharness does not load this format (Codex)",
                            d.source
                        )),
                    };
                    let trusted = trust.trusted.iter().any(|t| t.same(d));
                    (d.name.clone(), d.source.clone(), entry, trusted)
                })
                .collect();
            projects.push((trust, read));
        }
        // A server of a higher file replaces one of the same name whole, as a task and
        // the probe see it: the listing shows the one they reach, never a shadowed one.
        let effective = self.user_rows(std::mem::take(&mut level.servers));
        let user_entries = effective.iter().filter_map(|d| d.entry.as_ref().ok());
        let project_entries = projects
            .iter()
            .flat_map(|(_, read)| read.iter().filter_map(|(_, _, e, _)| e.as_ref().ok()));
        let names = variables_of(user_entries.chain(project_entries));
        let found = self.config.mcp_variables.lookup(&names);
        let global = level.timeout;
        Ok(McpSettings {
            file: own,
            servers: effective
                .iter()
                .map(|d| {
                    let read = d.entry.as_ref().map_err(String::as_str);
                    view(&d.name, &d.source, d.file.as_deref(), read, &found, global)
                })
                .collect(),
            error,
            opencode: opencode_files,
            timeout: McpTimeoutView::of(global),
            projects: projects
                .into_iter()
                .map(|(trust, read)| ProjectMcpServers {
                    project: trust.project,
                    state: trust.state,
                    present: trust.present,
                    servers: read
                        .into_iter()
                        .map(|(name, source, entry, trusted)| ProjectMcpServer {
                            server: view(
                                &name,
                                &source,
                                None,
                                entry.as_ref().map_err(String::as_str),
                                &found,
                                global,
                            ),
                            trusted,
                        })
                        .collect(),
                })
                .collect(),
        })
    }

    /// Adds a server to the user's file, in OpenCode's shape; one of the same name is
    /// refused, not replaced.
    pub fn add_mcp_server(&self, name: &str, config: &Value) -> Result<(), HarnessError> {
        let server =
            format::added(name, config, &self.config.data_dir).map_err(HarnessError::Mcp)?;
        self.change_user_file("added", |servers| {
            if servers.contains_key(name) {
                return Err(format!("a server {} already exists", shown::text(name)));
            }
            servers.insert(name.to_owned(), server);
            Ok(name.to_owned())
        })
    }

    /// Removes a server from the writable user configuration by its ID or configured name.
    pub fn remove_mcp_server(&self, name: &str) -> Result<(), HarnessError> {
        self.change_user_file("removed", |servers| {
            let actual = self.editable_server(servers, name)?;
            servers.remove(&actual);
            Ok(actual)
        })
    }

    /// Turns a user's server on or off (`disabled` in the file) for the next sessions.
    pub fn enable_mcp_server(&self, name: &str, enabled: bool) -> Result<(), HarnessError> {
        let kind = if enabled { "enabled" } else { "disabled" };
        self.change_user_file(kind, |servers| {
            let actual = self.editable_server(servers, name)?;
            let server = servers
                .get_mut(&actual)
                .and_then(Value::as_object_mut)
                .ok_or_else(|| self.not_in_own_file(name))?;
            match enabled {
                true => server.remove("disabled"),
                false => server.insert("disabled".into(), Value::Bool(true)),
            };
            Ok(actual)
        })
    }

    fn editable_server(
        &self,
        servers: &serde_json::Map<String, Value>,
        reference: &str,
    ) -> Result<String, String> {
        servers
            .keys()
            .find(|name| matches_server(name, reference))
            .cloned()
            .ok_or_else(|| self.not_in_own_file(reference))
    }

    fn change_user_file(
        &self,
        what: &str,
        change: impl FnOnce(&mut serde_json::Map<String, Value>) -> Result<String, String>,
    ) -> Result<(), HarnessError> {
        let _one = USER_FILE.lock().unwrap_or_else(|p| p.into_inner());
        let name = user::update(&self.config.data_dir, change).map_err(HarnessError::Mcp)?;
        let payload =
            json!({ "server": shown::text(&name), "serverId": server_id(&name), "change": what });
        self.journal.append("", None, "mcp.user_file", payload)?;
        Ok(())
    }

    /// The user's servers outside a task: `servers` (OpenCode's global files, then
    /// orcharness's `mcp.json`) one per name, the later winning; then each agent's own
    /// (Claude Code's, then Codex's, [`user::native_servers`]) under a name none of those
    /// holds, as a task of that engine gets them ([`Self::declared_servers`]: the agent's
    /// file is the lowest source). Claude Code and Codex never meet in one task, so a name
    /// both declare is listed once per agent. An agent's file that does not read gives none.
    fn user_rows(&self, servers: Vec<Declared>) -> Vec<Declared> {
        let mut rows: Vec<Declared> = Vec::new();
        for declared in servers {
            place(&mut rows, declared);
        }
        let taken: std::collections::BTreeSet<String> =
            rows.iter().map(|row| row.name.clone()).collect();
        for native in &self.config.native_mcp {
            let Ok(servers) = user::native_servers(native) else {
                continue;
            };
            for (name, entry) in servers {
                if !taken.contains(&name) {
                    rows.push(Declared {
                        source: native_source(native.engine).into(),
                        file: Some(native.file.display().to_string()),
                        name,
                        entry,
                    });
                }
            }
        }
        rows
    }

    /// Why `name` cannot be changed in orcharness's own file: it is not there, and
    /// another source (an agent's file, OpenCode's) declares it, which orcharness
    /// never writes.
    fn not_in_own_file(&self, name: &str) -> String {
        let rows = self.user_rows(self.user_level().servers);
        match rows.iter().find(|row| matches_server(&row.name, name)) {
            Some(row) => format!(
                "{name} is declared by {} ({}): orcharness does not edit that file, change it there",
                row.source,
                row.file.as_deref().unwrap_or_default()
            ),
            None => format!("no server {name}"),
        }
    }

    /// One of the user's servers as declared ([`Self::user_rows`]), the global bounds
    /// under its own: its source, its file, and its entry. `source` (`claude`, `codex`,
    /// `opencode`, `user`) picks among the rows of `name`; without it, a name two agents
    /// declare differently is refused with the choice named, never picked. For a logout
    /// (`account`), only what the credential depends on must match: the credential is one
    /// per name and URL whichever agent declares it. A login sends the declaration's
    /// headers to the challenge its discovery and scope depend on, so it is no `account`.
    fn user_entry(
        &self,
        name: &str,
        source: Option<&str>,
        account: bool,
    ) -> Result<(String, Option<String>, Entry), HarnessError> {
        let alike = |a: &Result<Entry, String>, b: &Result<Entry, String>| match (a, b) {
            (Ok(a), Ok(b)) if account => same_account(a, b),
            (Ok(a), Ok(b)) => same_declaration(a, b),
            _ => a == b,
        };
        let mut level = self.user_level();
        if let Some((_, _, error)) = level.errors.iter().find(|(source, _, _)| *source == "user") {
            return Err(HarnessError::Mcp(error.clone()));
        }
        let rows = self.user_rows(std::mem::take(&mut level.servers));
        let named: Vec<&Declared> = rows
            .iter()
            .filter(|d| matches_server(&d.name, name))
            .collect();
        let name = shown::text(name);
        let declared = match (source, named.as_slice()) {
            (Some(source), _) => named.iter().find(|d| d.source == source).ok_or_else(|| {
                HarnessError::Mcp(format!("no server {name} from source {source}"))
            })?,
            (None, []) => return Err(HarnessError::Mcp(format!("no server {name}"))),
            (None, [first, rest @ ..]) if rest.iter().all(|d| alike(&d.entry, &first.entry)) => {
                first
            }
            (None, _) => {
                let each: Vec<String> = named
                    .iter()
                    .map(|d| format!("{} ({})", d.source, d.file.as_deref().unwrap_or_default()))
                    .collect();
                let sources: Vec<&str> = named.iter().map(|d| d.source.as_str()).collect();
                return Err(HarnessError::Mcp(format!(
                    "{name} is declared differently by {}: name the source ({}) of the declaration to use",
                    each.join(" and "),
                    sources.join(" or ")
                )));
            }
        };
        let mut entry = declared.entry.clone().map_err(HarnessError::Mcp)?;
        entry.timeout = level.timeout.then(entry.timeout);
        Ok((declared.source.clone(), declared.file.clone(), entry))
    }

    /// One of the user's servers, built with this machine's variables, under the scope a
    /// task gives every server of the user's own files ([`credential_scope`]): a login
    /// here is the credential a later task of any engine reaching it uses. `account`: for
    /// a logout ([`Self::user_entry`]).
    pub(super) fn user_server(
        &self,
        name: &str,
        source: Option<&str>,
        account: bool,
    ) -> Result<ServerSpec, HarnessError> {
        let (_, _, entry) = self.user_entry(name, source, account)?;
        // A credential may always be forgotten, whatever the rules say of its server.
        if !account {
            if let Some(spec) = self.imposed(&entry.name).map_err(HarnessError::Mcp)? {
                return Ok(spec);
            }
        }
        let found = self.config.mcp_variables.lookup(&entry.variables());
        let mut spec = entry.resolve(&found).map_err(HarnessError::Mcp)?;
        spec.credential_scope = USER_SCOPE.into();
        Ok(spec)
    }

    /// Reaches one of the user's servers outside any task, as a session would (its
    /// variables, its startup and catalog bounds, its own over the global ones, its OAuth
    /// credential), and lists its tools: of the user's file, else of OpenCode's global
    /// files, else of an agent's own (`source` picks one, [`Self::user_entry`]). With no
    /// task, a stdio server works in the user's home.
    pub fn probe_mcp_server(
        &self,
        name: &str,
        source: Option<&str>,
    ) -> Result<McpProbe, HarnessError> {
        let (source, file, entry) = self.user_entry(name, source, false)?;
        let name = entry.name.clone();
        // A server's error may quote its stderr or a body: shown on one line.
        let probe = |tools: Vec<McpTool>, status: Status| {
            let error = match &status {
                Status::Failed { error } | Status::NeedsAuth { error } => Some(shown::text(error)),
                Status::Disabled => Some("server off".to_owned()),
                _ => None,
            };
            McpProbe {
                id: server_id(&name),
                name: shown::text(&name),
                source: source.clone(),
                file: file.as_deref().map(shown::text),
                tools,
                status: connect::projected(status),
                error,
            }
        };
        if entry.disabled {
            return Ok(probe(Vec::new(), Status::Disabled));
        }
        let found = self.config.mcp_variables.lookup(&entry.variables());
        let resolved = match self.imposed(&name) {
            Ok(Some(spec)) => Ok(spec),
            Ok(None) => entry.resolve(&found),
            Err(refusal) => Err(refusal),
        };
        let spec = match resolved {
            Ok(mut spec) => {
                spec.credential_scope = USER_SCOPE.into();
                spec
            }
            Err(error) => return Ok(probe(Vec::new(), Status::Failed { error })),
        };
        let mut hub = self.hub(vec![spec], orcharness_kernel_platform::home_dir(), None);
        let listed = hub.tools(Some(&name), &|| false);
        let status = hub.controls().status(&name).unwrap_or(Status::Pending);
        Ok(match listed {
            Ok(listing) => probe(
                listing[&name]
                    .as_array()
                    .map(|tools| tools.iter().map(tool).collect())
                    .unwrap_or_default(),
                status,
            ),
            Err(error) => probe(
                Vec::new(),
                match status {
                    Status::Connected | Status::Pending => Status::Failed { error },
                    other => other,
                },
            ),
        })
    }

    /// A hub whose stdio servers work in `folder` (a task's worktree), each phase
    /// within its default bound ([`Timeouts`]), its remote servers' credentials in the
    /// machine's vault. Of `task`: its id goes with each tool call, and a client reaches
    /// its statuses and switches ([`McpRuntime`]).
    pub(super) fn hub(
        &self,
        servers: Vec<ServerSpec>,
        folder: Option<PathBuf>,
        task: Option<&str>,
    ) -> Hub {
        self.hub_keeping_off(servers, folder, task, &[])
    }

    /// [`Self::hub`] with `off` (servers a client turned off in the task's former hub)
    /// already off when its controls are published: no connect lands in between.
    fn hub_keeping_off(
        &self,
        servers: Vec<ServerSpec>,
        folder: Option<PathBuf>,
        task: Option<&str>,
        off: &[String],
    ) -> Hub {
        let mut hub = Hub::new(servers, Timeouts::default())
            .with_tls(self.config.mcp_tls.clone())
            .with_launcher(self.stdio_launcher(folder.clone()));
        // Checked from the window, a server works in the home: no session wrote there.
        if let Some(folder) = folder.filter(|_| task.is_some()) {
            hub = hub.with_hold(starts::hold(folder));
        }
        if let Some(store) = &self.config.mcp_credentials {
            hub = hub.with_credentials(store.clone());
        }
        if let Some(clients) = &self.config.client_servers {
            hub = hub.with_client_servers(clients.clone());
        }
        hub.controls().keep_off(off);
        self.mcp.watch(&hub.controls());
        if let Some(task) = task {
            hub = hub.with_session(task);
            self.mcp.register(task, &hub.controls());
        }
        hub
    }

    /// The MCP permission rules of `task`, in the order they apply: the user's
    /// (`user_rules`, OpenCode's global files then orcharness's `mcp.json`), then each
    /// of its project's files the user trusted, in [`PROJECT_FILES`] order, last. A file
    /// whose `permissions` the user approved but that changed or went since (edited,
    /// emptied, deleted: the kernel can write the worktree) keeps what it refused or asked
    /// as approved (`deny` and `ask`, from the decision kept), never what it allowed, until
    /// the user approves its new state or withdraws the project's trust: a project cannot
    /// lift its own restrictions behind the user's back. With the reasons of what was left
    /// out.
    fn permission_rules(
        root: &Path,
        approved: Vec<super::trust::Declaration>,
        user_rules: Vec<crate::mcp_permissions::McpRule>,
        trusted: &[super::trust::Declaration],
    ) -> Result<(Vec<crate::mcp_permissions::McpRule>, Vec<String>), HarnessError> {
        let mut rules = user_rules;
        let mut reasons = Vec::new();
        let mut approved: Vec<_> = approved
            .into_iter()
            .filter(|d| d.kind == DeclarationKind::McpPermissions)
            .collect();
        approved.sort_by_key(|d| PROJECT_FILES.iter().position(|file| *file == d.source));
        for kept in approved {
            let current = trusted.iter().find(|d| d.same(&kept));
            let read = current.map(|declared| project_rules(root, declared));
            match read {
                // An entry that is no rule stops the turn, as in the user's files
                // ([`UserLevel::readable`]).
                Some(Ok((_, skipped))) if !skipped.is_empty() => {
                    return Err(HarnessError::Mcp(format!(
                        "unreadable MCP permission rule, no turn starts without it (fix it or remove it): {}",
                        skipped[0]
                    )))
                }
                Some(Ok((found, _))) => rules.extend(found),
                _ => {
                    let (found, _) =
                        crate::mcp_permissions::parse(kept.rules.as_ref(), &kept.source);
                    rules.extend(found.into_iter().filter(|r| r.effect != Rule::Allow));
                    reasons.push(format!(
                        "{}: permissions changed or removed since you trusted them; their refusals and \
                         approved requests stay in force until you approve again",
                        kept.source
                    ));
                }
            }
        }
        Ok((rules, reasons))
    }

    /// The rules of `task` when no server declaration is read (`--mcp` of the CLI, the
    /// bench): the same files as [`Self::permission_rules`], so a `deny` of the user's
    /// holds there too.
    fn rules_alone(&self, task: &mut Task) -> Result<(), HarnessError> {
        let level = self.user_level();
        level.readable()?;
        let trusted = self.trusted_declarations(task)?;
        let approved = self.approved_declarations(task)?;
        task.mcp_rules =
            Self::permission_rules(&task.worktree.path, approved, level.rules, &trusted)?.0;
        Ok(())
    }

    /// The servers `task` may reach now, each source replacing a lower one's server of
    /// the same name whole: the extensions of its project, whose names are their own
    /// (`ext_…`, which a project may not take), the session's agent's own, OpenCode's global files,
    /// orcharness's `mcp.json`, the trusted project's files in [`PROJECT_FILES`] order;
    /// then an orchestration package's (names not taken only) and those given to the
    /// harness (`--mcp`), which replace any. A server that cannot be built is left out,
    /// with its reason. The user's global `mcp.timeout` goes under every file's server.
    fn declared_servers(&self, task: &mut Task) -> Result<Declaration, HarnessError> {
        let extensions = self.extensions_of_task(task)?;
        let system = task.system.as_ref().filter(|_| task.system_ready);
        let system = system.filter(|system| system.snapshot.contains("mcp.json"));
        self.servers_of(Place {
            engine: task.engine,
            root: &task.worktree.path,
            project: super::trust::project_of_task(task)
                .unwrap_or_else(|_| task.worktree.path.clone()),
            trusted: self.trusted_declarations(task)?,
            approved: self.approved_declarations(task)?,
            system: system
                .map(|system| system.snapshot.text("mcp.json"))
                .transpose()
                .map_err(HarnessError::System)?,
            no_stdio: self.task_bars_stdio(&task.id)?,
            extensions,
        })
    }

    /// [`Self::declared_servers`], wherever the session runs.
    fn servers_of(&self, place_of: Place<'_>) -> Result<Declaration, HarnessError> {
        let Place {
            engine,
            root,
            project,
            trusted,
            approved,
            system,
            no_stdio,
            extensions,
        } = place_of;
        let mut slots: Vec<Declared> = Vec::new();
        let mut skipped = Vec::new();
        let mut skip = |name: &str, source: &str, reason: String| {
            // A name that is no server name may be any text of the file: never shown.
            let name = match name.is_empty() || orcharness_kernel_mcp::valid_name(name) {
                true => name,
                false => "?",
            };
            skipped.push(json!({ "name": name, "source": source, "reason": reason }));
        };
        for one in &extensions.each {
            for (name, entry) in one.servers() {
                slots.push(Declared {
                    source: extensions::scope_of(&one.id),
                    file: None,
                    name,
                    entry,
                });
            }
        }
        // The servers the session's agent has itself: the lowest source of the user's own.
        for native in &self.config.native_mcp {
            if native.engine != engine {
                continue;
            }
            let source = native_source(native.engine);
            match user::native_servers(native) {
                Ok(servers) => {
                    for (name, entry) in servers {
                        let file = Some(native.file.display().to_string());
                        let (source, name) = (source.into(), name.clone());
                        place(
                            &mut slots,
                            Declared {
                                source,
                                file,
                                name,
                                entry,
                            },
                        );
                    }
                }
                Err(reason) => skip("", source, reason),
            }
        }
        // OpenCode's global files, then orcharness's own: a name there is its own,
        // even off or not reading.
        let level = self.user_level();
        level.readable()?;
        for slot in level.servers {
            place(&mut slots, slot);
        }
        let (rules, reasons) = Self::permission_rules(root, approved, level.rules, &trusted)?;
        for reason in reasons {
            skip("", "permissions", reason);
        }
        let mut declared: Vec<_> = trusted
            .into_iter()
            .filter(|d| d.kind == DeclarationKind::Mcp)
            .collect();
        // A file later in `PROJECT_FILES` wins; Codex's, never loaded, comes last.
        declared.sort_by_key(|d| {
            PROJECT_FILES
                .iter()
                .position(|file| *file == d.source)
                .unwrap_or(PROJECT_FILES.len())
        });
        for declared in declared {
            let (name, source) = (declared.name.as_str(), declared.source.as_str());
            if self.extensions_enabled() && extensions::reserved(name) {
                let reason = "a project cannot declare a server named ext_…: only an extension can";
                skip(name, source, reason.into());
                continue;
            }
            let entry = match PROJECT_FILES.contains(&source) {
                false => Err("Codex format: orcharness does not load it".to_owned()),
                true => {
                    project_server(root, source, name).and_then(|server| {
                        // The referenced files are read once, for the digest and the server.
                        let (digest, files) = project_digest(root, source, &server);
                        match digest == declared.sha256 {
                            true => project_entry(root, source, name, &server, files),
                            false => Err("changed since the user trusted it".into()),
                        }
                    })
                }
            };
            let (source, name) = (source.to_owned(), name.to_owned());
            place(
                &mut slots,
                Declared {
                    source,
                    file: None,
                    name,
                    entry,
                },
            );
        }
        if let Some(text) = system {
            {
                for (name, entry) in parse_system(text).map_err(HarnessError::System)? {
                    if slots.iter().any(|existing| existing.name == name)
                        || self
                            .config
                            .mcp_servers
                            .iter()
                            .any(|existing| existing.name == name)
                    {
                        skip(
                            &name,
                            "system",
                            "a server of this name is already declared".into(),
                        );
                        continue;
                    }
                    let source = "system".to_owned();
                    let entry = Ok(entry);
                    place(
                        &mut slots,
                        Declared {
                            source,
                            file: None,
                            name,
                            entry,
                        },
                    );
                }
            }
        }
        let mut names: std::collections::BTreeSet<String> =
            slots.iter().map(|slot| slot.name.clone()).collect();
        names.extend(self.config.mcp_servers.iter().map(|spec| spec.name.clone()));
        let mut entries = Vec::new();
        let mut servers: Vec<Found> = Vec::new();
        let barred = |spec: &ServerSpec| no_stdio && spec.transport == TransportKind::Stdio;
        for slot in slots {
            let off = matches!(&slot.entry, Ok(entry) if entry.disabled);
            // Under rules on servers, a declaration only says that this one is wanted: what
            // starts is what they describe, whatever was declared under its name.
            match self.imposed(&slot.name) {
                Ok(None) => {}
                _ if off => continue,
                Ok(Some(spec)) if !barred(&spec) => {
                    let Declared { source, file, .. } = slot;
                    servers.push(Found { source, file, spec });
                    continue;
                }
                Ok(Some(_)) => {
                    let reason = "stdio is unavailable to mission workers";
                    skip(&slot.name, &slot.source, reason.into());
                    continue;
                }
                Err(refusal) => {
                    skip(&slot.name, &slot.source, refusal);
                    continue;
                }
            }
            match slot.entry {
                Ok(entry) if entry.disabled => {}
                Ok(entry) if no_stdio && matches!(entry.kind, format::Kind::Stdio { .. }) => {
                    skip(
                        &entry.name,
                        &slot.source,
                        "stdio is unavailable to mission workers".into(),
                    );
                }
                Ok(mut entry) => {
                    entry.timeout = level.timeout.then(entry.timeout);
                    entries.push((slot.source, slot.file, entry));
                }
                Err(reason) => skip(&slot.name, &slot.source, reason),
            }
        }
        let mut variables: Vec<String> =
            entries.iter().flat_map(|(_, _, e)| e.variables()).collect();
        variables.sort();
        variables.dedup();
        let values = self.config.mcp_variables.lookup(&variables);
        for (source, file, entry) in entries {
            match entry.resolve(&values) {
                Ok(mut spec) => {
                    let from =
                        |one: &&extensions::LoadedOne| extensions::scope_of(&one.id) == source;
                    match extensions.each.iter().find(from) {
                        Some(one) => one.bind(&mut spec),
                        None => spec.credential_scope = credential_scope(&source, &project),
                    }
                    servers.push(Found { source, file, spec })
                }
                Err(reason) => skip(&entry.name, &source, reason),
            }
        }
        for spec in &self.config.mcp_servers {
            servers.retain(|found| found.spec.name != spec.name);
            let spec = match self.imposed(&spec.name) {
                Ok(imposed) => imposed.unwrap_or_else(|| spec.clone()),
                Err(refusal) => {
                    skip(&spec.name, "cli", refusal);
                    continue;
                }
            };
            if barred(&spec) {
                skip(
                    &spec.name,
                    "cli",
                    "stdio is unavailable to mission workers".into(),
                );
                continue;
            }
            servers.push(Found {
                source: "cli".into(),
                file: None,
                spec,
            });
        }
        // What the user's client holds: a declared server of the same name wins, and a
        // mission worker, which nobody watches, gets none.
        let held = self.config.client_servers.as_ref().filter(|_| !no_stdio);
        for name in held.map(|clients| clients.names()).unwrap_or_default() {
            if names.contains(&name) {
                skip(
                    &name,
                    "client",
                    "a server of this name is already declared".into(),
                );
                continue;
            }
            let spec = match self.imposed(&name) {
                Ok(Some(spec)) => Ok(spec),
                Ok(None) => ServerSpec::client(&name),
                Err(refusal) => Err(refusal),
            };
            match spec {
                Ok(spec) => {
                    names.insert(name);
                    servers.push(Found {
                        source: "client".into(),
                        file: None,
                        spec,
                    });
                }
                Err(reason) => skip(&name, "client", reason),
            }
        }
        Ok(Declaration {
            servers,
            skipped,
            rules,
            names,
        })
    }

    /// The server the rules of the organization describe under `name`, ready to start. `None`:
    /// they say nothing of servers. An error: they do not allow this one, or its program is no
    /// longer the administrator's.
    pub(super) fn imposed(&self, name: &str) -> Result<Option<ServerSpec>, String> {
        use crate::org_policy::{trusted_program, Reached};
        let guard = self.org_policy();
        let Some(server) = guard.rules().map(|rules| rules.server(name)) else {
            return Ok(None);
        };
        let Some(server) = server? else {
            return Ok(None);
        };
        let mut spec = match &server.reached {
            Reached::Command(command) => {
                let source = guard.source().ok_or("no rules are read here")?;
                trusted_program(Path::new(&command[0]), source)
                    .map_err(|why| format!("policy:mcp: the program of {name}: {why}."))?;
                ServerSpec::stdio(name, command.clone())?.with_env(server.environment.clone())?
            }
            Reached::Url(url) => ServerSpec::remote(name, TransportKind::StreamableHttp, url)?,
        };
        // Long enough to be a secret, and not a word every answer holds.
        let values = server.environment.iter().map(|(_, value)| value);
        spec.secrets = values.filter(|value| value.len() >= 8).cloned().collect();
        spec.credential_scope = USER_SCOPE.into();
        spec.imposed = true;
        Ok(Some(spec))
    }

    /// `specs` as the rules allow them, and those they leave out, as `mcp.servers` tells it.
    pub(super) fn allowed_servers(
        &self,
        specs: Vec<ServerSpec>,
        source: &str,
    ) -> (Vec<ServerSpec>, Vec<Value>) {
        let mut skipped = Vec::new();
        let kept = specs
            .into_iter()
            .filter_map(|spec| match self.imposed(&spec.name) {
                Ok(imposed) => Some(imposed.unwrap_or(spec)),
                Err(reason) => {
                    skipped.push(json!({ "name": spec.name, "source": source, "reason": reason }));
                    None
                }
            });
        (kept.collect(), skipped)
    }

    /// Servers a driver gives this one task, on top of the harness's, before its
    /// engine starts: a case of the bench brings its own. A name already there is
    /// replaced. Journaled in `mcp.servers`, with the source `driver`.
    pub fn add_task_mcp(
        &self,
        task: &mut Task,
        mut servers: Vec<ServerSpec>,
    ) -> Result<(), HarnessError> {
        if self.task_bars_stdio(&task.id)? {
            servers.retain(|server| server.transport != TransportKind::Stdio);
        }
        let (servers, skipped) = self.allowed_servers(servers, "driver");
        if servers.is_empty() {
            if !skipped.is_empty() {
                let left_out = json!({ "servers": [], "skipped": skipped });
                self.record(&task.id, None, "mcp.servers", left_out)?;
            }
            return Ok(());
        }
        let mut all: Vec<ServerSpec> = task.mcp.as_ref().map_or(&[][..], Hub::servers).to_vec();
        all.retain(|kept| !servers.iter().any(|added| added.name == kept.name));
        let added: Vec<String> = servers.iter().map(|s| s.name.clone()).collect();
        all.extend(servers);
        let hub = self.hub(all, Some(task.worktree.path.clone()), Some(&task.id));
        let statuses = hub.controls();
        let shown: Vec<Value> = hub
            .servers()
            .iter()
            .filter(|spec| added.contains(&spec.name))
            .map(|spec| {
                let mut view = spec.journal();
                view["id"] = json!(server_id(&spec.name));
                view["source"] = json!("driver");
                with_status(&mut view, Some(&statuses), &spec.name);
                view
            })
            .collect();
        task.mcp = Some(hub);
        let mut payload = json!({ "servers": shown, "skipped": skipped });
        let values = self.secret_values(&task.id);
        shown::value(&mut payload, values.as_deref());
        self.record(&task.id, None, "mcp.servers", payload)?;
        Ok(())
    }

    /// The native tools of `task`'s servers with `codemode: false`, for its engine before
    /// it starts (OpenCode registers such a server's tools as direct tools): each named as
    /// OpenCode names it ([`crate::mcp_permissions::tool_name`]), with its server's
    /// description and input schema, masked as every listing is. Those servers are
    /// reached now, within their startup and catalog bounds; one out of reach gives no
    /// native tool and stays reachable from the kernel's `tools`. A name taken by one of
    /// orcharness's own tools, or longer than [`NATIVE_NAME_LIMIT`], is left out. A
    /// tool a server lists twice is offered once; two different tools of one name among
    /// all those offered are both left out, journaled (`mcp.collision`), and stay
    /// reachable from `tools` ([`crate::mcp_permissions::collisions`]). A schema that is not
    /// an object's is given as `{"type": "object"}`. A server that appears after the
    /// engine started is reached from the kernel until its engine starts again.
    /// Remembered for [`Harness::turn_tool`].
    pub fn native_mcp_tools(
        &self,
        task: &mut Task,
    ) -> Result<Vec<crate::engine::ToolSpec>, HarnessError> {
        task.native_mcp.clear();
        task.native_resources = false;
        let control = &task.turn_control;
        let Some(hub) = task.mcp.as_mut() else {
            return Ok(Vec::new());
        };
        let stopped = || control.stopped().is_some();
        let servers: Vec<String> = hub
            .servers()
            .iter()
            .filter(|spec| spec.codemode == Some(false))
            .map(|spec| spec.name.clone())
            .collect();
        // Each tool once, as its server first lists it.
        let mut offered: Vec<(String, String, Value)> = Vec::new();
        for server in &servers {
            let Ok(listing) = hub.tools(Some(server), &stopped) else {
                continue;
            };
            for tool in listing[server].as_array().into_iter().flatten() {
                let Some(name) = tool["name"].as_str() else {
                    continue;
                };
                if !offered
                    .iter()
                    .any(|(s, t, _)| (s, t.as_str()) == (server, name))
                {
                    offered.push((server.clone(), name.to_owned(), tool.clone()));
                }
            }
        }
        // A server that failed or needs a sign-in here says so now, as a host call would:
        // the engine may start with no MCP call to tell it.
        for (kind, payload) in self.shown_mcp_events(&task.id, hub) {
            self.record(&task.id, None, kind, payload)?;
        }
        // OpenCode's two resource tools, once such a server announced resources.
        let resources = servers.iter().any(|s| hub.offers(s, "resources"));
        let pairs: Vec<(String, String)> = offered
            .iter()
            .map(|(s, t, _)| (s.clone(), t.clone()))
            .collect();
        let collisions = crate::mcp_permissions::collisions(&pairs);
        let ours = [
            "run_code",
            "propose_plan",
            crate::engine::DELEGATE_TOOL,
            LIST_RESOURCES_TOOL,
            READ_RESOURCE_TOOL,
        ];
        let mut tools: Vec<crate::engine::ToolSpec> = Vec::new();
        let mut collided = Vec::new();
        for (server, name, tool) in offered {
            let native = crate::mcp_permissions::tool_name(&server, &name);
            if ours.contains(&native.as_str())
                || crate::engine::WORKER_TOOLS.contains(&native.as_str())
                || native.len() > NATIVE_NAME_LIMIT
            {
                continue;
            }
            if let Some(other) = collisions.get(&(server.clone(), name.clone())) {
                let reason = crate::mcp_permissions::collision_note(&server, &name, other);
                collided.push(
                    json!({ "server": server, "tool": name, "name": native, "reason": reason }),
                );
                continue;
            }
            // Every engine takes an object's schema: one that says no type gets it.
            let schema = match &tool["inputSchema"] {
                Value::Object(object) if object.get("type").is_none() => {
                    let mut object = object.clone();
                    object.insert("type".into(), json!("object"));
                    Value::Object(object)
                }
                schema @ Value::Object(object) if object["type"] == "object" => schema.clone(),
                _ => json!({ "type": "object" }),
            };
            tools.push(crate::engine::ToolSpec {
                name: native.clone(),
                description: tool["description"].as_str().unwrap_or_default().to_owned(),
                input_schema: schema,
            });
            task.native_mcp.insert(native, (server.clone(), name));
        }
        for payload in collided {
            self.record(&task.id, None, "mcp.collision", payload)?;
        }
        if resources {
            tools.extend(resource_tools());
            task.native_resources = true;
        }
        // Reached now, before the first message: their instructions come with it.
        self.note_mcp_instructions(task);
        Ok(tools)
    }

    /// The changes of status of `hub`'s servers since the last look (`mcp.status`), as
    /// the journal shows them: a server's words (its stderr) masked on their real lines
    /// first, then on one line; its name, an identifier, kept as it is
    /// ([`shown::identifier`]).
    pub(super) fn shown_mcp_events(
        &self,
        task_id: &str,
        hub: &mut Hub,
    ) -> Vec<(&'static str, Value)> {
        let values = self.secret_values(task_id);
        hub.take_events()
            .into_iter()
            .map(|mut event| {
                let server = event
                    .payload
                    .as_object_mut()
                    .and_then(|p| p.remove("server"));
                shown::value(&mut event.payload, values.as_deref());
                if let Some(Value::String(server)) = server {
                    event.payload["server"] = json!(shown::line(&server, values.as_deref()));
                    event.payload["serverId"] = json!(server_id(&server));
                }
                (event.kind, event.payload)
            })
            .collect()
    }

    pub(super) fn task_bars_stdio(&self, task_id: &str) -> Result<bool, HarnessError> {
        #[cfg(feature = "orchestration")]
        {
            self.is_mission_worker(task_id)
        }
        #[cfg(not(feature = "orchestration"))]
        {
            let _ = task_id;
            Ok(false)
        }
    }

    /// Gives `task` the servers declared now, before its engine starts: whether it
    /// has any, which the engine's instructions say. Journaled (`mcp.servers`) when
    /// the list changes; the servers already reached are kept if it does not.
    pub fn attach_mcp(&self, task: &mut Task) -> Result<bool, HarnessError> {
        let attached = self.sync_mcp(task, false)?;
        self.note_mcp_instructions(task);
        Ok(attached)
    }

    /// Before each turn: a server declared, trusted or turned off since reaches the
    /// task from the next message. The engine hears of servers that were not there
    /// when it started, by a note ahead of the message.
    pub fn refresh_mcp(&self, task: &mut Task) -> Result<bool, HarnessError> {
        let attached = self.sync_mcp(task, true)?;
        self.note_mcp_instructions(task);
        Ok(attached)
    }

    /// Gives the engine, with its next message, the `instructions` of each server
    /// connected since it last heard them, or whose instructions changed: under
    /// [`crate::engine::MCP_SERVER_INSTRUCTIONS`], one line per server, its text quoted
    /// and bounded ([`shown::quoted`], [`INSTRUCTIONS_CHARS`]), as OpenCode adds them to
    /// its session's context. A server connects on its first use, so its instructions
    /// come with the message after it; one never used, failed or turned off gives none.
    pub(super) fn note_mcp_instructions(&self, task: &mut Task) {
        let Some(hub) = task.mcp.as_mut() else {
            return;
        };
        let values = self.secret_values(&task.id);
        let mut lines = Vec::new();
        for (server, text) in hub.instructions() {
            let shown = shown::quoted(&text, values.as_deref(), INSTRUCTIONS_CHARS);
            if task.mcp_instructed.get(&server) != Some(&shown) {
                lines.push(format!("- {}: {shown}", shown::identifier(&server)));
                task.mcp_instructed.insert(server, shown);
            }
        }
        if !lines.is_empty() {
            let head = crate::engine::MCP_SERVER_INSTRUCTIONS;
            task.add_note(format!("{head}\n{}", lines.join("\n")));
        }
    }

    fn sync_mcp(&self, task: &mut Task, started: bool) -> Result<bool, HarnessError> {
        // Declared by anyone or held by the client, a server is a way out.
        if task.offline {
            return Ok(false);
        }
        if !self.config.declared_mcp && !task.system_ready {
            self.rules_alone(task)?;
            return Ok(task.mcp.is_some());
        }
        let Declaration {
            servers: found,
            skipped,
            rules,
            names,
        } = self.declared_servers(task)?;
        task.mcp_rules = rules;
        task.mcp_declared = names;
        let servers: Vec<ServerSpec> = found.iter().map(|f| f.spec.clone()).collect();
        let kept = task
            .mcp
            .as_ref()
            .map_or(servers.is_empty(), |hub| hub.serves(&servers));
        if !kept {
            let had = task.mcp.is_some();
            let folder = Some(task.worktree.path.clone());
            // The old hub's changes not journaled yet (a disconnect between two turns) are
            // journaled before it goes; what a client turned off stays off in the new hub,
            // by name, set before a client can reach it (issue #159).
            let mut off = Vec::new();
            if let Some(old) = task.mcp.as_mut() {
                for (kind, payload) in self.shown_mcp_events(&task.id, old) {
                    self.record(&task.id, None, kind, payload)?;
                }
                off = old.controls().turned_off();
            }
            if servers.is_empty() {
                task.mcp_prompt_collisions.clear();
            }
            task.mcp = (!servers.is_empty())
                .then(|| self.hub_keeping_off(servers, folder, Some(&task.id), &off));
            if started && !had && task.mcp.is_some() {
                let note = crate::engine::MCP_INSTRUCTIONS;
                task.note = Some(match task.note.take() {
                    Some(earlier) => format!("{earlier}\n\n{note}"),
                    None => note.to_owned(),
                });
            }
        }
        let statuses = task.mcp.as_ref().map(Hub::controls);
        let shown: Vec<Value> = found
            .iter()
            .map(|f| {
                let mut view = f.spec.journal();
                view["id"] = json!(server_id(&f.spec.name));
                view["source"] = json!(f.source);
                if let Some(file) = &f.file {
                    view["file"] = json!(file);
                }
                with_status(&mut view, statuses.as_ref(), &f.spec.name);
                view
            })
            .collect();
        let mut payload = json!({ "servers": shown, "skipped": skipped });
        // What files wrote is masked on one line before it is shown.
        let values = self.secret_values(&task.id);
        shown::value(&mut payload, values.as_deref());
        let empty = shown.is_empty() && skipped.is_empty() && task.mcp_journaled.is_none();
        if !empty && task.mcp_journaled.as_ref() != Some(&payload) {
            self.record(&task.id, None, "mcp.servers", payload.clone())?;
            task.mcp_journaled = Some(payload);
        }
        Ok(task.mcp.is_some())
    }
}

/// A stable reference for management and journal correlation. The colon keeps
/// the ID namespace separate from configured names.
pub(super) fn server_id(name: &str) -> String {
    format!("mcp:{}", &sha256(name.as_bytes())[..40])
}

fn matches_server(name: &str, reference: &str) -> bool {
    name == reference || (reference.starts_with("mcp:") && server_id(name) == reference)
}

/// The OAuth credential scope of every server of the user's own files (agents', OpenCode's,
/// orcharness's): one account per name and URL for all of them.
const USER_SCOPE: &str = "user";

/// Who declared a server of `source` for `task`, for its OAuth credential
/// ([`ServerSpec::credential_scope`]): the user, the trusted project (by its folder), or
/// a package. A project's server never reads a user's credential, nor the reverse.
fn credential_scope(source: &str, project: &Path) -> String {
    match source {
        "claude" | "codex" | "opencode" | "user" => USER_SCOPE.into(),
        "system" => "system".into(),
        _ => format!("project:{}", project.display()),
    }
}

/// Two declarations of one server, their position in their files aside (Codex's carry
/// their line, Claude Code's none).
fn same_declaration(a: &Entry, b: &Entry) -> bool {
    let unplaced = |entry: &Entry| Entry {
        line: None,
        ..entry.clone()
    };
    unplaced(a) == unplaced(b)
}

/// Two declarations a logout treats alike: one remote URL as written and the same OAuth
/// settings (client, scope, metadata, callback), so one credential
/// ([`orcharness_kernel_mcp::credential_reference`]: scope, name and URL); headers do not
/// separate accounts. Not for a login: it sends the declaration's headers.
fn same_account(a: &Entry, b: &Entry) -> bool {
    match (&a.kind, &b.kind) {
        (format::Kind::Remote { url: left, .. }, format::Kind::Remote { url: right, .. }) => {
            left == right && a.oauth == b.oauth
        }
        _ => same_declaration(a, b),
    }
}

/// `view` with the status its hub gives `name` (`connected`, `pending`, `failed`…),
/// projected with the rest of the payload.
fn with_status(view: &mut Value, controls: Option<&orcharness_kernel_mcp::Controls>, name: &str) {
    if let Some(status) = controls.and_then(|c| c.status(name)) {
        view["status"] = status.view();
    }
}

#[cfg(test)]
mod tests;
