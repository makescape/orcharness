//! MCP servers declared once (DEV-ESC-64): by the user in `mcp.json` of the data
//! directory, by a project in its `.mcp.json` (or `mcpServers` of
//! `.claude/settings.json`), the latter only once the user trusted it as it is
//! ([`Harness::trusted_declarations`], each file read again and its digest checked).
//! A project's server replaces the user's of the same name. The session's agent's own
//! servers come too (Claude Code's `mcpServers` of `.claude.json`, Codex's
//! `[mcp_servers]` of `config.toml`, [`user::native_servers`]), for that engine only,
//! after termorcharness's own of the same name.
//!
//! - [`format`]: one server of the common `mcpServers` format, and its `${VAR}`
//! - [`user`]: the user's file, changed one server at a time from the window
//! - [`view`]: what the window reads, and the values of `${VAR}`
//!
//! Nothing here reaches the engine: the task's [`termorcharness_mcp::Hub`] holds the
//! servers, and the model calls them from the kernel by `termorcharness.mcp`, each call
//! checked by the policy (a card by default) and journaled. Values of variables
//! are secrets: neither the journal nor the window ever gets one.
mod codex;
mod format;
mod user;
mod view;

use super::fs::read_beneath;
use super::trust::{mcp_server_digest, DeclarationKind};
use super::{Harness, HarnessError, RulesFor, Task};
use format::Entry;
use serde_json::{json, Value};
use std::path::Path;
use std::sync::Mutex;
use std::time::Duration;
use termorcharness_mcp::{Hub, ServerSpec};
pub use user::{native_mcp_files, NativeMcp};
use view::{tool, variables_of, view};
pub use view::{
    McpProbe, McpServerView, McpSettings, McpTool, McpVariables, ProjectMcpServer,
    ProjectMcpServers,
};

/// Files of a project read for their servers, in the common format. A server of
/// `.codex/config.toml` takes the user's trust too, but termorcharness does not load it.
const PROJECT_FILES: [&str; 2] = [".mcp.json", ".claude/settings.json"];
const PROJECT_LIMIT: u64 = 256 * 1024;
/// Longest wait of a check from the window, handshake and `tools/list` each.
const PROBE_TIMEOUT: Duration = Duration::from_secs(20);
/// Of a tool's description, what the window shows.
pub(super) const DESCRIPTION_LIMIT: usize = 300;

/// One change of the user's file at a time, from any window or machine client.
static USER_FILE: Mutex<()> = Mutex::new(());

/// A server of a task and where it was declared, before it reaches the hub.
struct Found {
    source: String,
    spec: ServerSpec,
}
/// `mcpServers[name]` of a project's file read beneath `root`, without following a link.
fn project_server(root: &Path, source: &str, name: &str) -> Result<Value, String> {
    let (data, cut) =
        read_beneath(root, source, PROJECT_LIMIT).map_err(|e| format!("{source} non lu : {e}"))?;
    if cut {
        return Err(format!("{source} : plus de {} Kio", PROJECT_LIMIT / 1024));
    }
    let value: Value =
        serde_json::from_slice(&data).map_err(|e| format!("{source} : JSON illisible : {e}"))?;
    value
        .get("mcpServers")
        .and_then(|servers| servers.get(name))
        .cloned()
        .ok_or_else(|| format!("{source} ne déclare plus {name}"))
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
    let document: serde_json::Map<String, Value> =
        serde_json::from_str(text).map_err(|error| format!("mcp.json : {error}"))?;
    let Some(servers) = document.get("mcpServers") else {
        return Ok(Default::default());
    };
    servers
        .as_object()
        .ok_or("mcp.json : mcpServers doit être un objet")?
        .iter()
        .map(|(name, spec)| {
            let entry = Entry::parse(name, spec)?;
            // Trust in a package does not grant access to the machine's
            // environment. Credential bindings belong to the user's MCP setup.
            if !entry.variables().is_empty() {
                return Err(format!(
                    "mcp.json : configure « {name} » dans les réglages MCP pour utiliser des variables de la machine"
                ));
            }
            Ok((name.clone(), entry))
        })
        .collect()
}

impl Harness {
    fn user_servers(&self) -> Result<Vec<(String, Value)>, String> {
        user::read(&self.config.data_dir).map(|file| user::servers(&file))
    }

    /// « Réglages → MCP »: the user's servers, then those of `folders`' projects and of
    /// every project with a trust decision, each with its trust.
    pub fn mcp_settings(&self, folders: &[&Path]) -> Result<McpSettings, HarnessError> {
        let (servers, error) = match self.user_servers() {
            Ok(servers) => (servers, None),
            Err(error) => (Vec::new(), Some(error)),
        };
        let mut projects = Vec::new();
        let mut seen = Vec::new();
        let decided = self.trusted_projects()?;
        let listed = folders
            .iter()
            .filter_map(|folder| self.project_trust(folder).ok())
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
            let read: Vec<(String, String, Result<Value, String>, bool)> = declared
                .iter()
                .map(|d| {
                    let server = match PROJECT_FILES.contains(&d.source.as_str()) {
                        true => project_server(root, &d.source, &d.name),
                        false => Err(format!(
                            "{} : soumis à ta confiance, mais termorcharness ne charge pas ce format (Codex)",
                            d.source
                        )),
                    };
                    let trusted = trust.trusted.iter().any(|t| t.same(d));
                    (d.name.clone(), d.source.clone(), server, trusted)
                })
                .collect();
            projects.push((trust, read));
        }
        let mut names = variables_of(servers.iter().map(|(n, v)| (n, v)));
        for (_, read) in &projects {
            names.extend(variables_of(
                read.iter()
                    .filter_map(|(n, _, v, _)| v.as_ref().ok().map(|v| (n, v))),
            ));
        }
        names.sort();
        names.dedup();
        let found = self.config.mcp_variables.lookup(&names);
        Ok(McpSettings {
            file: user::path(&self.config.data_dir).display().to_string(),
            servers: servers
                .iter()
                .map(|(name, server)| view(name, "user", server, &found))
                .collect(),
            error,
            projects: projects
                .into_iter()
                .map(|(trust, read)| ProjectMcpServers {
                    project: trust.project,
                    state: trust.state,
                    present: trust.present,
                    servers: read
                        .into_iter()
                        .map(|(name, source, server, trusted)| ProjectMcpServer {
                            server: match server {
                                Ok(server) => view(&name, &source, &server, &found),
                                Err(error) => {
                                    let mut shown = view(&name, &source, &Value::Null, &found);
                                    shown.error = Some(error);
                                    shown
                                }
                            },
                            trusted,
                        })
                        .collect(),
                })
                .collect(),
        })
    }

    /// Adds a server to the user's file; one of the same name is refused, not replaced.
    pub fn add_mcp_server(&self, name: &str, config: &Value) -> Result<(), HarnessError> {
        let server = format::added(name, config).map_err(HarnessError::Mcp)?;
        self.change_user_file("added", name, |servers| {
            if servers.contains_key(name) {
                return Err(format!("un serveur {name} existe déjà"));
            }
            servers.insert(name.to_owned(), server);
            Ok(())
        })
    }

    pub fn remove_mcp_server(&self, name: &str) -> Result<(), HarnessError> {
        self.change_user_file("removed", name, |servers| {
            servers
                .remove(name)
                .map(drop)
                .ok_or_else(|| format!("pas de serveur {name}"))
        })
    }

    /// Turns a user's server on or off (`disabled` in the file) for the next sessions.
    pub fn enable_mcp_server(&self, name: &str, enabled: bool) -> Result<(), HarnessError> {
        let kind = if enabled { "enabled" } else { "disabled" };
        self.change_user_file(kind, name, |servers| {
            let server = servers
                .get_mut(name)
                .and_then(Value::as_object_mut)
                .ok_or_else(|| format!("pas de serveur {name}"))?;
            match enabled {
                true => server.remove("disabled"),
                false => server.insert("disabled".into(), Value::Bool(true)),
            };
            Ok(())
        })
    }

    fn change_user_file(
        &self,
        what: &str,
        name: &str,
        change: impl FnOnce(&mut serde_json::Map<String, Value>) -> Result<(), String>,
    ) -> Result<(), HarnessError> {
        let _one = USER_FILE.lock().unwrap_or_else(|p| p.into_inner());
        user::update(&self.config.data_dir, change).map_err(HarnessError::Mcp)?;
        let payload = json!({ "server": name, "change": what });
        self.journal.append("", None, "mcp.user_file", payload)?;
        Ok(())
    }

    /// Reaches one of the user's servers outside any task, as a session would (its
    /// sandbox, its variables), and lists its tools.
    pub fn probe_mcp_server(&self, name: &str) -> Result<McpProbe, HarnessError> {
        let servers = self.user_servers().map_err(HarnessError::Mcp)?;
        let (_, server) = servers
            .iter()
            .find(|(n, _)| n == name)
            .ok_or_else(|| HarnessError::Mcp(format!("pas de serveur {name}")))?;
        let entry = Entry::parse(name, server).map_err(HarnessError::Mcp)?;
        let failed = |error: String| McpProbe {
            name: name.to_owned(),
            tools: Vec::new(),
            error: Some(error),
        };
        if entry.disabled {
            return Ok(failed("serveur coupé".into()));
        }
        let found = self.config.mcp_variables.lookup(&entry.variables());
        let spec = match entry.resolve(&found) {
            Ok(spec) => spec,
            Err(error) => return Ok(failed(error)),
        };
        let mut hub = self.hub(vec![spec], PROBE_TIMEOUT);
        Ok(match hub.tools(Some(name)) {
            Ok(listing) => McpProbe {
                name: name.to_owned(),
                tools: listing[name]
                    .as_array()
                    .map(|tools| tools.iter().map(tool).collect())
                    .unwrap_or_default(),
                error: None,
            },
            Err(error) => failed(error),
        })
    }

    pub(super) fn hub(&self, servers: Vec<ServerSpec>, timeout: Duration) -> Hub {
        Hub::new(servers, timeout)
            .with_tls(self.config.mcp_tls.clone())
            .with_launcher(crate::mcp::stdio_launcher(self.config.data_dir.clone()))
    }

    /// The servers `task` may reach now: those given to the harness (`--mcp`), the
    /// user's, then the trusted project's, which replace the user's of the same name.
    /// A server that cannot be built is left out, with its reason.
    fn declared_servers(&self, task: &Task) -> Result<(Vec<Found>, Vec<Value>), HarnessError> {
        let mut entries: Vec<(String, Entry)> = Vec::new();
        let mut skipped = Vec::new();
        let mut skip = |name: &str, source: &str, reason: String| {
            skipped.push(json!({ "name": name, "source": source, "reason": reason }));
        };
        match self.user_servers() {
            Ok(servers) => {
                for (name, server) in servers {
                    match Entry::parse(&name, &server) {
                        Ok(entry) => entries.push(("user".into(), entry)),
                        Err(reason) => skip(&name, "user", reason),
                    }
                }
            }
            Err(reason) => skip("", "user", reason),
        }
        // The servers the session's agent has itself, termorcharness's own winning on a name.
        for native in &self.config.native_mcp {
            if native.engine != task.engine {
                continue;
            }
            let source = native_source(native.engine);
            match user::native_servers(native) {
                Ok(servers) => {
                    for (name, server) in servers {
                        if entries.iter().any(|(_, entry)| entry.name == name) {
                            continue;
                        }
                        match server.and_then(|server| Entry::parse(&name, &server)) {
                            Ok(entry) => entries.push((source.into(), entry)),
                            Err(reason) => skip(&name, source, reason),
                        }
                    }
                }
                Err(reason) => skip("", source, reason),
            }
        }
        for declared in self.trusted_declarations(task)? {
            if declared.kind != DeclarationKind::Mcp {
                continue;
            }
            let (name, source) = (declared.name.as_str(), declared.source.as_str());
            let read = match PROJECT_FILES.contains(&source) {
                false => Err("format Codex : termorcharness ne le charge pas".to_owned()),
                true => project_server(&task.worktree.path, source, name).and_then(|server| {
                    match mcp_server_digest(&server) == declared.sha256 {
                        true => Entry::parse(name, &server),
                        false => Err("changé depuis la confiance de l'utilisateur".into()),
                    }
                }),
            };
            // The project's declaration replaces the user's, even when it does not read.
            entries.retain(|(_, entry)| entry.name != name);
            match read {
                Ok(entry) => entries.push((source.to_owned(), entry)),
                Err(reason) => skip(name, source, reason),
            }
        }
        if let Some(system) = task.system.as_ref().filter(|_| task.system_ready) {
            if system.snapshot.contains("mcp.json") {
                let text = system
                    .snapshot
                    .text("mcp.json")
                    .map_err(HarnessError::System)?;
                for (name, entry) in parse_system(text).map_err(HarnessError::System)? {
                    if entries.iter().any(|(_, existing)| existing.name == name)
                        || self
                            .config
                            .mcp_servers
                            .iter()
                            .any(|existing| existing.name == name)
                    {
                        skip(
                            &name,
                            "system",
                            "un serveur de ce nom est déjà déclaré".into(),
                        );
                        continue;
                    }
                    entries.push(("system".into(), entry));
                }
            }
        }
        entries.retain(|(_, entry)| !entry.disabled);
        let mut names: Vec<String> = entries.iter().flat_map(|(_, e)| e.variables()).collect();
        names.sort();
        names.dedup();
        let values = self.config.mcp_variables.lookup(&names);
        let mut servers: Vec<Found> = Vec::new();
        for (source, entry) in entries {
            match entry.resolve(&values) {
                Ok(mut spec) => {
                    // An agent's file writes its tokens as they are: each header and
                    // variable value is a secret, masked wherever the server is named.
                    if source == native_source(RulesFor::Claude)
                        || source == native_source(RulesFor::Codex)
                    {
                        let literal = spec.headers.iter().chain(&spec.env).map(|(_, v)| v);
                        let literal: Vec<String> =
                            literal.filter(|v| !v.is_empty()).cloned().collect();
                        spec.secrets.extend(literal);
                    }
                    servers.push(Found { source, spec })
                }
                Err(reason) => skip(&entry.name, &source, reason),
            }
        }
        for spec in &self.config.mcp_servers {
            servers.retain(|found| found.spec.name != spec.name);
            servers.push(Found {
                source: "cli".into(),
                spec: spec.clone(),
            });
        }
        Ok((servers, skipped))
    }

    /// Servers a driver gives this one task, on top of the harness's, before its
    /// engine starts: a case of the bench brings its own. A name already there is
    /// replaced. Journaled in `mcp.servers`, with the source `driver`.
    pub fn add_task_mcp(
        &self,
        task: &mut Task,
        servers: Vec<ServerSpec>,
    ) -> Result<(), HarnessError> {
        if servers.is_empty() {
            return Ok(());
        }
        let mut all: Vec<ServerSpec> = task.mcp.as_ref().map_or(&[][..], Hub::servers).to_vec();
        all.retain(|kept| !servers.iter().any(|added| added.name == kept.name));
        let shown: Vec<Value> = servers
            .iter()
            .map(|spec| {
                let mut view = spec.journal();
                view["source"] = json!("driver");
                view
            })
            .collect();
        all.extend(servers);
        task.mcp = Some(self.hub(all, super::task::mcp_timeout(&self.config)));
        self.record(
            &task.id,
            None,
            "mcp.servers",
            json!({ "servers": shown, "skipped": [] }),
        )?;
        Ok(())
    }

    /// Gives `task` the servers declared now, before its engine starts: whether it
    /// has any, which the engine's instructions say. Journaled (`mcp.servers`) when
    /// the list changes; the servers already reached are kept if it does not.
    pub fn attach_mcp(&self, task: &mut Task) -> Result<bool, HarnessError> {
        self.sync_mcp(task, false)
    }

    /// Before each turn: a server declared, trusted or turned off since reaches the
    /// task from the next message. The engine hears of servers that were not there
    /// when it started, by a note ahead of the message.
    pub fn refresh_mcp(&self, task: &mut Task) -> Result<bool, HarnessError> {
        self.sync_mcp(task, true)
    }

    fn sync_mcp(&self, task: &mut Task, started: bool) -> Result<bool, HarnessError> {
        if !self.config.declared_mcp && !task.system_ready {
            return Ok(task.mcp.is_some());
        }
        let (found, skipped) = self.declared_servers(task)?;
        let servers: Vec<ServerSpec> = found.iter().map(|f| f.spec.clone()).collect();
        let current = task.mcp.as_ref().map_or(&[][..], Hub::servers);
        if current != servers.as_slice() {
            let had = task.mcp.is_some();
            task.mcp = (!servers.is_empty())
                .then(|| self.hub(servers, super::task::mcp_timeout(&self.config)));
            if started && !had && task.mcp.is_some() {
                let note = crate::engine::MCP_INSTRUCTIONS;
                task.note = Some(match task.note.take() {
                    Some(earlier) => format!("{earlier}\n\n{note}"),
                    None => note.to_owned(),
                });
            }
        }
        let shown: Vec<Value> = found
            .iter()
            .map(|f| {
                let mut view = f.spec.journal();
                view["source"] = json!(f.source);
                view
            })
            .collect();
        let payload = json!({ "servers": shown, "skipped": skipped });
        let empty = shown.is_empty() && skipped.is_empty() && task.mcp_journaled.is_none();
        if !empty && task.mcp_journaled.as_ref() != Some(&payload) {
            self.record(&task.id, None, "mcp.servers", payload.clone())?;
            task.mcp_journaled = Some(payload);
        }
        Ok(task.mcp.is_some())
    }
}

#[cfg(test)]
mod tests;
