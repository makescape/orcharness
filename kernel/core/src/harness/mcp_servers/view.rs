//! What the window reads of the servers, and where `${VAR}` takes its values.
use super::super::trust::TrustState;
use super::format::{Entry, Kind};
use super::opencode::Timeout;
use super::DESCRIPTION_LIMIT;
use crate::harness::shown;
use orcharness_kernel_mcp::{Protocol, Status};
use serde::Serialize;
use serde_json::Value;
use std::collections::{BTreeMap, HashMap};

/// Values for `${VAR}`: the machine's, or fixed ones (tests). Never printed.
#[derive(Clone, Default)]
pub struct McpVariables(pub Option<BTreeMap<String, String>>);

impl std::fmt::Debug for McpVariables {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match &self.0 {
            None => f.write_str("McpVariables(machine)"),
            Some(map) => write!(f, "McpVariables({:?})", map.keys().collect::<Vec<_>>()),
        }
    }
}

impl McpVariables {
    /// Values of `names`: the environment of orcharness, then for the others the
    /// user's login shell (an app opened from the Finder inherits none of it).
    pub(in crate::harness) fn lookup(&self, names: &[String]) -> HashMap<String, String> {
        if let Some(fixed) = &self.0 {
            return names
                .iter()
                .filter_map(|n| fixed.get(n).map(|v| (n.clone(), v.clone())))
                .collect();
        }
        let mut found = HashMap::new();
        let mut missing = Vec::new();
        for name in names {
            match std::env::var(name) {
                Ok(value) if !value.is_empty() => {
                    found.insert(name.clone(), value);
                }
                _ => missing.push(name.as_str()),
            }
        }
        if !missing.is_empty() {
            found.extend(orcharness_kernel_platform::shell_path::login_variables(
                &missing,
            ));
        }
        found
    }
}

/// A server as the window lists it: never a value of a header or a variable.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct McpServerView {
    /// Stable identifier accepted by management calls and carried in status events.
    pub id: String,
    /// Display name, with any known secret values masked.
    pub name: String,
    /// `user` (the user's `mcp.json`), `opencode` (OpenCode's own file), `claude` or
    /// `codex` (that agent's own file, for a task of that engine only), or the project's
    /// file that declares it.
    pub source: String,
    /// The file of a user's server, whole; a project's is its `source`.
    pub file: Option<String>,
    /// `stdio`, `http` or `sse`; empty when the declaration does not read.
    pub transport: String,
    /// The command or the URL, as written, anything like a secret masked.
    pub target: String,
    /// Turned off in its file.
    pub disabled: bool,
    /// Declared HTTP header names, without values.
    pub headers: Vec<String>,
    /// Declared environment variable names, without values.
    pub env: Vec<String>,
    /// Variables it reads, and those this machine lacks (without a default).
    pub variables: Vec<String>,
    /// Referenced variables lacking a value and a fallback.
    pub missing: Vec<String>,
    /// A local server's `cwd`, as written.
    pub cwd: Option<String>,
    /// Its bounds in milliseconds: its own over the global `mcp.timeout` over the defaults.
    pub timeout: Option<McpTimeoutView>,
    /// Carried for later steps, as declared; `oauth` with `client_secret` as `***`.
    pub codemode: Option<bool>,
    /// Explicit protocol selection, when the declaration overrides automatic negotiation.
    pub protocol: Option<Protocol>,
    /// OAuth settings safe to display, with the client secret masked.
    pub oauth: Option<Value>,
    /// A declaration that does not read: never reached.
    pub error: Option<String>,
    /// Outside a task nothing is connected: `disabled` when off, `failed` when it does
    /// not read, else `pending`. A task's own are `harness_mcp_statuses`.
    pub status: Status,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct McpTimeoutView {
    pub startup: u64,
    pub catalog: u64,
    pub execution: u64,
}

impl McpTimeoutView {
    pub(super) fn of(timeout: Timeout) -> Self {
        let bounds = timeout
            .phases()
            .over(orcharness_kernel_mcp::Timeouts::default());
        let ms = |bound: std::time::Duration| bound.as_millis() as u64;
        Self {
            startup: ms(bounds.startup),
            catalog: ms(bounds.catalog),
            execution: ms(bounds.execution),
        }
    }
}

/// One of OpenCode's global files, as read for the window.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct McpFileView {
    /// Path searched for an OpenCode MCP declaration file.
    pub file: String,
    /// Whether a declaration file exists at that path.
    pub present: bool,
    /// It does not read: none of its servers is loaded.
    pub error: Option<String>,
}

/// What a project declares, as the window shows it: read only, with its trust.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProjectMcpServers {
    /// Canonical scope path of the project declaring these servers.
    pub project: String,
    /// Trust decision currently recorded for this project's MCP declarations.
    pub state: TrustState,
    /// Whether the project supplies an MCP declaration file.
    pub present: bool,
    /// Project server declarations paired with their individual trust decisions.
    pub servers: Vec<ProjectMcpServer>,
}

/// One project server's declaration and trust decision.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProjectMcpServer {
    /// Display-safe configuration of this project server.
    #[serde(flatten)]
    pub server: McpServerView,
    /// The user trusted this declaration as it is now.
    pub trusted: bool,
}

/// User, native and project MCP configuration visible to a client.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct McpSettings {
    /// The user's file, where the window writes.
    pub file: String,
    /// OpenCode's global servers, then the user's file's, one per name: the one a task
    /// and the probe reach, a shadowed one left out; then the agents' own under a name
    /// none of those holds, one per agent.
    pub servers: Vec<McpServerView>,
    /// The file does not read: nothing of it is loaded, nothing is written over it.
    pub error: Option<String>,
    /// OpenCode's global files, read for their servers, never written.
    pub opencode: Vec<McpFileView>,
    /// The global bounds (`mcp.timeout` of those files merged) over the defaults.
    pub timeout: McpTimeoutView,
    /// Project declarations and trust states for the requested folders.
    pub projects: Vec<ProjectMcpServers>,
}

/// Display metadata for a tool announced by a probed server.
#[derive(Debug, Clone, Serialize)]
pub struct McpTool {
    /// Redacted tool name.
    pub name: String,
    /// Redacted description, empty if the server provided none.
    pub description: String,
}

/// A user's server reached from the window, outside any task.
#[derive(Debug, Clone, Serialize)]
pub struct McpProbe {
    /// Stable identifier of the probed declaration.
    pub id: String,
    /// Display name of the probed server.
    pub name: String,
    /// `user`, `opencode`, `claude` or `codex`, and its file.
    pub source: String,
    /// Declaration path when the probe resolved a server from a file.
    pub file: Option<String>,
    /// Tools announced by the server during the probe.
    pub tools: Vec<McpTool>,
    /// Where the probe left it: `connected`, `failed`, `needs_auth`, `disabled`.
    pub status: Status,
    /// Redacted error from resolving the configuration or running the probe.
    pub error: Option<String>,
}

/// `read`, a server as declared in `source` (`file`) or why it does not read; `global`
/// the bounds its own go over.
pub(super) fn view(
    name: &str,
    source: &str,
    file: Option<&str>,
    read: Result<&Entry, &str>,
    found: &HashMap<String, String>,
    global: Timeout,
) -> McpServerView {
    let mut view = McpServerView {
        id: super::server_id(name),
        name: name.to_owned(),
        source: source.to_owned(),
        file: file.map(str::to_owned),
        transport: String::new(),
        target: String::new(),
        disabled: false,
        headers: Vec::new(),
        env: Vec::new(),
        variables: Vec::new(),
        missing: Vec::new(),
        cwd: None,
        timeout: None,
        codemode: None,
        protocol: None,
        oauth: None,
        error: None,
        status: Status::Pending,
    };
    match read {
        Ok(entry) => {
            let (transport, target) = entry.view();
            view.transport = transport.to_owned();
            view.target = target;
            view.disabled = entry.disabled;
            view.headers = entry.header_names();
            view.env = entry.env_names();
            view.variables = entry.variables();
            view.missing = entry.missing(found);
            if let Kind::Stdio { cwd, .. } = &entry.kind {
                view.cwd = cwd.clone();
            }
            view.timeout = Some(McpTimeoutView::of(global.then(entry.timeout)));
            view.codemode = entry.codemode;
            view.protocol = entry.protocol;
            view.oauth = entry
                .oauth
                .as_ref()
                .map(|oauth| orcharness_kernel_mcp::oauth_view(oauth, &[]));
        }
        Err(error) => view.error = Some(error.to_owned()),
    }
    view.status = match (&view.error, view.disabled) {
        (Some(error), _) => Status::Failed {
            error: error.clone(),
        },
        (None, true) => Status::Disabled,
        (None, false) => Status::Pending,
    };
    view.shown()
}

impl McpServerView {
    /// Every string a file wrote masked then escaped, once ([`shown::text`]): one line
    /// each, nothing hidden.
    fn shown(mut self) -> Self {
        let all = |texts: &mut Vec<String>| texts.iter_mut().for_each(|t| *t = shown::text(t));
        self.name = shown::text(&self.name);
        for text in [&mut self.source, &mut self.target] {
            *text = shown::text(text);
        }
        for text in [&mut self.file, &mut self.cwd, &mut self.error]
            .into_iter()
            .flatten()
        {
            *text = shown::text(text);
        }
        if let Status::Failed { error } = &mut self.status {
            *error = shown::text(error);
        }
        all(&mut self.headers);
        all(&mut self.env);
        all(&mut self.variables);
        all(&mut self.missing);
        if let Some(oauth) = &mut self.oauth {
            shown::value(oauth, None);
        }
        self
    }
}

pub(super) fn variables_of<'a>(entries: impl Iterator<Item = &'a Entry>) -> Vec<String> {
    let mut names: Vec<String> = entries.flat_map(Entry::variables).collect();
    names.sort();
    names.dedup();
    names
}

pub(super) fn tool(tool: &Value) -> McpTool {
    let text = |key: &str| tool.get(key).and_then(Value::as_str).unwrap_or_default();
    let description = text("description");
    let description = match description.char_indices().nth(DESCRIPTION_LIMIT) {
        Some((end, _)) => format!("{}…", &description[..end]),
        None => description.to_owned(),
    };
    // A server wrote both: shown on one line, nothing hidden.
    McpTool {
        name: shown::text(text("name")),
        description: shown::text(&description),
    }
}
