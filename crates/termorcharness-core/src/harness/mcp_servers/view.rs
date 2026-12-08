//! What the window reads of the servers, and where `${VAR}` takes its values.
use super::super::trust::TrustState;
use super::format::Entry;
use super::DESCRIPTION_LIMIT;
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
    /// Values of `names`: the environment of termorcharness, then for the others the
    /// user's login shell (an app opened from the Finder inherits none of it).
    pub(super) fn lookup(&self, names: &[String]) -> HashMap<String, String> {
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
            found.extend(termorcharness_platform::shell_path::login_variables(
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
    pub name: String,
    /// `user` (the user's `mcp.json`), or the project's file that declares it.
    pub source: String,
    /// `stdio`, `http` or `sse`; empty when the declaration does not read.
    pub transport: String,
    /// The command or the URL, as written, anything like a secret masked.
    pub target: String,
    /// A stdio server with outbound network (`"termorcharness": {"network": true}`).
    pub network: bool,
    /// A stdio server the user starts outside the sandbox, with their own environment
    /// (`"termorcharness": {"unsandboxed": true}`, their `mcp.json` only).
    pub unsandboxed: bool,
    /// Turned off in the user's file.
    pub disabled: bool,
    pub headers: Vec<String>,
    pub env: Vec<String>,
    /// Variables it reads, and those this machine lacks (without a default).
    pub variables: Vec<String>,
    pub missing: Vec<String>,
    /// A declaration that does not read: never reached.
    pub error: Option<String>,
}

/// What a project declares, as the window shows it: read only, with its trust.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProjectMcpServers {
    pub project: String,
    pub state: TrustState,
    pub present: bool,
    pub servers: Vec<ProjectMcpServer>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProjectMcpServer {
    #[serde(flatten)]
    pub server: McpServerView,
    /// The user trusted this declaration as it is now.
    pub trusted: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct McpSettings {
    /// The user's file, where the window writes.
    pub file: String,
    pub servers: Vec<McpServerView>,
    /// The file does not read: nothing of it is loaded, nothing is written over it.
    pub error: Option<String>,
    pub projects: Vec<ProjectMcpServers>,
}

#[derive(Debug, Clone, Serialize)]
pub struct McpTool {
    pub name: String,
    pub description: String,
}

/// A user's server reached from the window, outside any task.
#[derive(Debug, Clone, Serialize)]
pub struct McpProbe {
    pub name: String,
    /// Reached outside the sandbox, as the user's file asks.
    pub unsandboxed: bool,
    pub tools: Vec<McpTool>,
    pub error: Option<String>,
}

pub(super) fn view(
    name: &str,
    source: &str,
    server: &Value,
    found: &HashMap<String, String>,
) -> McpServerView {
    let mut view = McpServerView {
        name: name.to_owned(),
        source: source.to_owned(),
        transport: String::new(),
        target: String::new(),
        network: false,
        unsandboxed: false,
        disabled: server.get("disabled").and_then(Value::as_bool) == Some(true),
        headers: Vec::new(),
        env: Vec::new(),
        variables: Vec::new(),
        missing: Vec::new(),
        error: None,
    };
    // Only the user's own file may unsandbox a server; any other source is refused.
    let entry = match source {
        "user" => Entry::parse_user(name, server),
        _ => Entry::parse(name, server),
    };
    match entry {
        Ok(entry) => {
            let (transport, target) = entry.view();
            view.transport = transport.to_owned();
            view.target = target;
            view.network = entry.network();
            view.unsandboxed = entry.unsandboxed();
            view.headers = entry.header_names();
            view.env = entry.env_names();
            view.variables = entry.variables();
            view.missing = entry.missing(found);
        }
        Err(error) => view.error = Some(error),
    }
    view
}

pub(super) fn variables_of<'a>(
    servers: impl Iterator<Item = (&'a String, &'a Value)>,
) -> Vec<String> {
    let mut names: Vec<String> = servers
        // Names of variables only, granting nothing: every source reads as the user's.
        .filter_map(|(name, server)| Entry::parse_user(name, server).ok())
        .flat_map(|entry| entry.variables())
        .collect();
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
    McpTool {
        name: text("name").to_owned(),
        description,
    }
}
