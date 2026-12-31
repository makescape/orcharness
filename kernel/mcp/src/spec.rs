//! A server as given on the command line (`--mcp`) or declared in a file, checked
//! before anything runs.
use crate::http::Url;
use crate::redact;
use crate::Timeouts;
use serde::Serialize;
use serde_json::{json, Value};
use std::path::PathBuf;
use std::time::Duration;

/// Transport used to exchange MCP protocol messages.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum TransportKind {
    /// Legacy HTTP event stream with a separate endpoint for requests.
    Sse,
    /// HTTP transport sending protocol requests over POST and accepting streamed replies.
    StreamableHttp,
    /// Local child process exchanging one JSON-RPC message per line.
    Stdio,
    /// The client of the harness answers itself, over its own connection ([`crate::ClientServers`]).
    Client,
}

/// A server given on the command line: `name=sse:URL`, `name=http:URL` (URL in
/// `http://` or `https://`), or `name=stdio:["command","arg"…]`, its command as
/// a JSON array of strings, started as a plain process with the user's rights.
/// A declared server (`mcp.json`) may also carry headers and variables, whose
/// values may be secrets: they are never serialized, and [`ServerSpec::journal`]
/// is what the journal and the window read.
#[derive(Clone, PartialEq, Eq)]
pub struct ServerSpec {
    /// Configured server name used for tool qualification and lookup.
    pub name: String,
    /// Transport selected by the declaration.
    pub transport: TransportKind,
    /// SSE and streamable HTTP.
    pub url: Option<String>,
    /// Stdio: the program and its arguments, as given (not run through a shell).
    pub command: Option<Vec<String>>,
    /// SSE and streamable HTTP: sent with every request (`Authorization`…).
    pub headers: Vec<(String, String)>,
    /// Stdio: variables given to the server, on top of the daemon's environment.
    pub env: Vec<(String, String)>,
    /// Values that came from a variable (`${TOKEN}`): masked wherever the spec
    /// or an error about it is shown.
    pub secrets: Vec<String>,
    /// Stdio: where the server works, relative to the task's folder or absolute
    /// (OpenCode's `cwd`); `None` works in the task's folder.
    pub cwd: Option<PathBuf>,
    /// This server's own bounds, over the hub's ([`PhaseTimeouts::over`]).
    pub timeouts: PhaseTimeouts,
    /// OpenCode's `codemode`: `false` gives the server's tools to the engine as native tools.
    pub codemode: Option<bool>,
    /// OpenCode's `protocol`: the revision negotiated with the server (`crate::protocol`);
    /// `None` is `auto`.
    pub protocol: Option<Protocol>,
    /// OpenCode's `oauth` of a remote server (`crate::oauth`): `None` logs in with the
    /// discovered defaults, `Off` never sends or asks for a credential.
    pub oauth: Option<OAuth>,
    /// Who declared it, for its OAuth credential: the vault reference covers it, so a
    /// project's server never reads the credential of a user's server of the same name
    /// and URL, nor the reverse ([`crate::credential_reference`]). `user` for the
    /// user's own files, `project:<path>` for a trusted project's, `system` for a
    /// package's; `cli` until the harness says (`--mcp`, a driver).
    pub credential_scope: String,
    /// The installed package it comes from, for a server that is nobody's of this machine: it
    /// starts from that copy, with the few variables it is given and no other.
    pub package: Option<Package>,
    /// It is described by the rules of this machine's organization: it starts with the variables
    /// they give and no other, whoever declared a server of that name.
    pub imposed: bool,
}

/// An installed package of a server: where it is started from and what it may keep.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Package {
    /// What names it among the installed ones.
    pub id: String,
    /// The fingerprint of the copy the user accepted.
    pub digest: String,
    /// That copy.
    pub root: PathBuf,
    /// Its own folder, kept from one version to the next.
    pub data: PathBuf,
    /// The project of the session it was given to (`Some(None)`: a session without one). `None`:
    /// no session, the user asked for this server.
    pub session: Option<Option<PathBuf>>,
}

/// Bounds a server sets for itself, each phase on its own (OpenCode's `timeout`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PhaseTimeouts {
    /// Optional override for connecting and negotiating the protocol.
    pub startup: Option<Duration>,
    /// Optional override for each tool catalog page.
    pub catalog: Option<Duration>,
    /// Optional override for each tool invocation.
    pub execution: Option<Duration>,
}

impl PhaseTimeouts {
    /// `base` with each phase this one sets replaced.
    pub fn over(self, base: Timeouts) -> Timeouts {
        Timeouts {
            startup: self.startup.unwrap_or(base.startup),
            catalog: self.catalog.unwrap_or(base.catalog),
            execution: self.execution.unwrap_or(base.execution),
        }
    }

    /// Whether the declaration inherits all timeout phases from the hub.
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }
}

/// OpenCode's MCP protocol negotiation (`packages/schema/src/mcp.ts`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum Protocol {
    /// Use the legacy initialize handshake without probing for the newer revision.
    #[serde(rename = "legacy")]
    Legacy,
    /// Probe for the stateless revision first and fall back to the legacy handshake.
    #[serde(rename = "auto")]
    Auto,
    /// Require the stateless 2026-07-28 revision.
    #[serde(rename = "2026-07-28")]
    Revision20260728,
}

impl Protocol {
    /// Parses one of the protocol spellings accepted in server declarations.
    pub fn parse(text: &str) -> Option<Self> {
        match text {
            "legacy" => Some(Self::Legacy),
            "auto" => Some(Self::Auto),
            "2026-07-28" => Some(Self::Revision20260728),
            _ => None,
        }
    }
}

/// OpenCode's `oauth` of a remote server: `false` turns its detection off.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OAuth {
    /// Disable OAuth discovery and credential handling for this server.
    Off,
    /// Per-server OAuth configuration, with unspecified values discovered when possible.
    Client(OAuthClient),
}

/// `client_secret` is a secret: it joins [`ServerSpec::secrets`] and is never shown.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct OAuthClient {
    /// Explicit client ID to use instead of dynamic registration.
    pub client_id: Option<String>,
    /// Optional confidential client's secret, kept out of views and logs.
    pub client_secret: Option<String>,
    /// Space-separated scopes requested at authorization.
    pub scope: Option<String>,
    /// Port to use for the loopback callback listener, if declared.
    pub callback_port: Option<u16>,
    /// Explicit redirect URI registered for the client.
    pub redirect_uri: Option<String>,
    /// Authorization-server metadata endpoint overriding discovery.
    pub auth_server_metadata_url: Option<String>,
}

impl std::fmt::Debug for ServerSpec {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "ServerSpec({})", self.journal())
    }
}

const SYNTAX: &str = "name=sse:URL, name=http:URL or name=stdio:[\"command\",\"argument\"]";

/// Header names the client sets itself: a declaration may not replace them. `Host`
/// is not one: a declared one names the virtual host behind a proxy, as in OpenCode.
const RESERVED_HEADERS: [&str; 8] = [
    "content-length",
    "connection",
    "transfer-encoding",
    "content-type",
    "mcp-session-id",
    "mcp-protocol-version",
    "mcp-method",
    "mcp-name",
];

/// A `Host` value: a name or IPv4 address, or a bracketed IPv6 one, then an optional
/// `:port`.
fn host_and_port(value: &str) -> bool {
    let (host, port, bracketed) = match value.strip_prefix('[') {
        Some(rest) => match rest.split_once(']') {
            Some((host, "")) => (host, None, true),
            Some((host, after)) => match after.strip_prefix(':') {
                Some(port) => (host, Some(port), true),
                None => return false,
            },
            None => return false,
        },
        None => match value.split_once(':') {
            Some((host, port)) => (host, Some(port), false),
            None => (value, None, false),
        },
    };
    let allowed: &[u8] = if bracketed { b":." } else { b"-._" };
    !host.is_empty()
        && host
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || allowed.contains(&b))
        && port.is_none_or(|p| p.bytes().all(|b| b.is_ascii_digit()) && p.parse::<u16>().is_ok())
}

/// A server's name: what `tools.<server>` and the journal call it.
pub fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

impl ServerSpec {
    /// Parses and validates the server name, transport and target from `--mcp`.
    pub fn parse(text: &str) -> Result<Self, String> {
        let (name, rest) = text
            .split_once('=')
            .ok_or_else(|| format!("--mcp expects {SYNTAX}, not {text}"))?;
        if !valid_name(name) {
            return Err(format!("--mcp: invalid server name \"{name}\""));
        }
        let (kind, target) = rest
            .split_once(':')
            .ok_or_else(|| format!("--mcp {name}: transport expected (sse:, http:, stdio:)"))?;
        let transport = match kind {
            "sse" => TransportKind::Sse,
            "http" | "streamable-http" => TransportKind::StreamableHttp,
            "stdio" => {
                let command: Vec<String> = serde_json::from_str(target).map_err(|_| {
                    format!(
                        "--mcp {name}: stdio expects its command as a JSON array of strings, for example stdio:[\"npx\",\"-y\",\"@modelcontextprotocol/server-everything\"], not {target}"
                    )
                })?;
                return Self::stdio(name, command).map_err(|e| format!("--mcp {e}"));
            }
            other => return Err(format!("--mcp {name}: unknown transport \"{other}\"")),
        };
        Self::remote(name, transport, target).map_err(|e| format!("--mcp {e}"))
    }

    /// An SSE or streamable HTTP server at `url` (`http://` or `https://`).
    pub fn remote(name: &str, transport: TransportKind, url: &str) -> Result<Self, String> {
        if !valid_name(name) {
            return Err(format!("invalid server name \"{name}\""));
        }
        if transport == TransportKind::Stdio {
            return Err(format!("{name}: a stdio server has no URL"));
        }
        Url::parse(url).map_err(|e| format!("{name}: {e}"))?;
        Ok(Self {
            name: name.into(),
            transport,
            url: Some(url.into()),
            command: None,
            headers: Vec::new(),
            env: Vec::new(),
            secrets: Vec::new(),
            cwd: None,
            timeouts: PhaseTimeouts::default(),
            codemode: None,
            protocol: None,
            oauth: None,
            credential_scope: "cli".into(),
            package: None,
            imposed: false,
        })
    }

    /// A server the client of the harness holds: never declared in a file, never signed in to.
    pub fn client(name: &str) -> Result<Self, String> {
        if !valid_name(name) {
            return Err(format!("invalid server name \"{name}\""));
        }
        Ok(Self {
            name: name.into(),
            transport: TransportKind::Client,
            url: None,
            command: None,
            headers: Vec::new(),
            env: Vec::new(),
            secrets: Vec::new(),
            cwd: None,
            timeouts: PhaseTimeouts {
                // A page may take its time; nothing of it outlives a turn's patience.
                execution: Some(Duration::from_secs(90)),
                ..PhaseTimeouts::default()
            },
            codemode: None,
            protocol: Some(Protocol::Legacy),
            oauth: Some(OAuth::Off),
            credential_scope: "client".into(),
            package: None,
            imposed: false,
        })
    }

    /// A stdio server, started by the harness as a plain process (owner decision,
    /// 08/12/2026). Refused on Windows: stopping it does not stop what it started
    /// there (no process group; a `npx` server leaves its `node` behind).
    pub fn stdio(name: &str, command: Vec<String>) -> Result<Self, String> {
        if !valid_name(name) {
            return Err(format!("invalid server name \"{name}\""));
        }
        if cfg!(windows) {
            return Err(format!(
                "{name}: stdio servers are not supported on Windows yet (stopping their subprocesses is not handled there); use sse: or http:"
            ));
        }
        match command.first() {
            None => return Err(format!("{name}: empty stdio command")),
            Some(program) if program.is_empty() => {
                return Err(format!("{name}: empty stdio program"))
            }
            Some(_) if command.iter().any(|a| a.contains('\0')) => {
                return Err(format!("{name}: null character in the command"))
            }
            Some(_) => {}
        }
        Ok(Self {
            name: name.into(),
            transport: TransportKind::Stdio,
            url: None,
            command: Some(command),
            headers: Vec::new(),
            env: Vec::new(),
            secrets: Vec::new(),
            cwd: None,
            timeouts: PhaseTimeouts::default(),
            codemode: None,
            protocol: None,
            oauth: None,
            credential_scope: "cli".into(),
            package: None,
            imposed: false,
        })
    }

    /// Headers of a remote server: names as HTTP tokens, values on one line, none
    /// the client sets itself. At most one `Host`, a host with an optional port: it
    /// replaces the one derived from the URL (`http::request`).
    pub fn with_headers(mut self, headers: Vec<(String, String)>) -> Result<Self, String> {
        let name = &self.name;
        if self.transport == TransportKind::Stdio && !headers.is_empty() {
            return Err(format!("{name}: a stdio server has no headers"));
        }
        let hosts: Vec<&str> = headers
            .iter()
            .filter(|(header, _)| header.eq_ignore_ascii_case("host"))
            .map(|(_, value)| value.as_str())
            .collect();
        if hosts.len() > 1 {
            return Err(format!("{name}: only one Host header"));
        }
        if hosts.first().is_some_and(|value| !host_and_port(value)) {
            return Err(format!(
                "{name}: the Host header expects a host with an optional port (no space, path or control character)"
            ));
        }
        for (header, value) in &headers {
            let token = !header.is_empty()
                && header
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&b));
            if !token || RESERVED_HEADERS.contains(&header.to_ascii_lowercase().as_str()) {
                return Err(format!("{name}: header refused \"{header}\""));
            }
            if value.contains(['\r', '\n', '\0']) {
                return Err(format!(
                    "{name}: the value of header {header} must fit on one line"
                ));
            }
        }
        self.headers = headers;
        Ok(self)
    }

    /// Variables of a stdio server: plain names, values without a nul character.
    pub fn with_env(mut self, env: Vec<(String, String)>) -> Result<Self, String> {
        let name = &self.name;
        if self.transport != TransportKind::Stdio && !env.is_empty() {
            return Err(format!("{name}: only a stdio server gets variables (env)"));
        }
        for (variable, value) in &env {
            if !redact::variable_name(variable) {
                return Err(format!("{name}: invalid variable name \"{variable}\""));
            }
            if value.contains('\0') {
                return Err(format!("{name}: null character in variable {variable}"));
            }
        }
        self.env = env;
        Ok(self)
    }

    /// `text` with the values that came from a variable replaced by `***`.
    pub fn mask(&self, text: &str) -> String {
        redact::mask(text, &self.secrets)
    }

    /// What the journal and the window keep of the server: its URL and command
    /// with secrets masked, the names of its headers and variables, never their values.
    pub fn journal(&self) -> Value {
        let mut value = json!({ "name": self.name, "transport": self.transport });
        if let Some(url) = &self.url {
            value["url"] = json!(redact::url(url, &self.secrets));
        }
        if let Some(command) = &self.command {
            value["command"] = json!(redact::command(command, &self.secrets));
        }
        if !self.headers.is_empty() {
            let names: Vec<&str> = self.headers.iter().map(|(n, _)| n.as_str()).collect();
            value["headers"] = json!(names);
        }
        if !self.env.is_empty() {
            let names: Vec<&str> = self.env.iter().map(|(n, _)| n.as_str()).collect();
            value["env"] = json!(names);
        }
        if let Some(cwd) = &self.cwd {
            value["cwd"] = json!(self.mask(&cwd.to_string_lossy()));
        }
        if !self.timeouts.is_empty() {
            let mut timeout = serde_json::Map::new();
            for (phase, bound) in [
                ("startup", self.timeouts.startup),
                ("catalog", self.timeouts.catalog),
                ("execution", self.timeouts.execution),
            ] {
                if let Some(bound) = bound {
                    timeout.insert(phase.into(), json!(bound.as_millis() as u64));
                }
            }
            value["timeout"] = Value::Object(timeout);
        }
        if let Some(codemode) = self.codemode {
            value["codemode"] = json!(codemode);
        }
        if let Some(protocol) = self.protocol {
            value["protocol"] = json!(protocol);
        }
        if let Some(oauth) = &self.oauth {
            value["oauth"] = oauth_view(oauth, &self.secrets);
        }
        value
    }
}

/// What may be shown of `oauth`: `client_secret` as `***` whatever its value, the
/// other strings with `secrets` masked, URLs as [`redact::url`] shows them.
pub fn oauth_view(oauth: &OAuth, secrets: &[String]) -> Value {
    let OAuth::Client(client) = oauth else {
        return json!(false);
    };
    let text = |text: &Option<String>| text.as_ref().map(|t| json!(redact::mask(t, secrets)));
    let url = |text: &Option<String>| text.as_ref().map(|t| json!(redact::url(t, secrets)));
    let fields = [
        ("client_id", text(&client.client_id)),
        (
            "client_secret",
            client.client_secret.as_ref().map(|_| json!("***")),
        ),
        ("scope", text(&client.scope)),
        ("callback_port", client.callback_port.map(|p| json!(p))),
        ("redirect_uri", url(&client.redirect_uri)),
        (
            "auth_server_metadata_url",
            url(&client.auth_server_metadata_url),
        ),
    ];
    Value::Object(
        fields
            .into_iter()
            .filter_map(|(key, shown)| Some((key.to_owned(), shown?)))
            .collect(),
    )
}
