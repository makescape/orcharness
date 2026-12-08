//! A server as given on the command line (`--mcp`) or declared in a file, checked
//! before anything runs.
use crate::http::Url;
use crate::redact;
use serde::Serialize;
use serde_json::{json, Value};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum TransportKind {
    Sse,
    StreamableHttp,
    Stdio,
}

/// A server given on the command line: `name=sse:URL`, `name=http:URL` (URL in
/// `http://` or `https://`), or `name=stdio:["command","arg"…]`, its command as
/// a JSON array of strings, without network; `stdio+net:` gives it outbound network.
/// A declared server (`mcp.json`) may also carry headers and variables, whose
/// values may be secrets: they are never serialized, and [`ServerSpec::journal`]
/// is what the journal and the window read.
#[derive(Clone, PartialEq, Eq)]
pub struct ServerSpec {
    pub name: String,
    pub transport: TransportKind,
    /// SSE and streamable HTTP.
    pub url: Option<String>,
    /// Stdio: the program and its arguments, as given (not run through a shell).
    pub command: Option<Vec<String>>,
    /// Stdio: outbound network allowed to the server (`stdio+net:`).
    pub network: bool,
    /// Stdio: started outside the sandbox, with the user's own environment. Only the
    /// user's `mcp.json` grants it (`"termorcharness": {"unsandboxed": true}`); `--mcp`
    /// has no syntax for it.
    pub unsandboxed: bool,
    /// SSE and streamable HTTP: sent with every request (`Authorization`…).
    pub headers: Vec<(String, String)>,
    /// Stdio: variables given to the server, besides `PATH` and the locale.
    pub env: Vec<(String, String)>,
    /// Values that came from a variable (`${TOKEN}`): masked wherever the spec
    /// or an error about it is shown.
    pub secrets: Vec<String>,
}

impl std::fmt::Debug for ServerSpec {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "ServerSpec({})", self.journal())
    }
}

const SYNTAX: &str = "nom=sse:URL, nom=http:URL ou nom=stdio:[\"commande\",\"argument\"]";

/// Header names the client sets itself: a declaration may not replace them.
const RESERVED_HEADERS: [&str; 6] = [
    "host",
    "content-length",
    "connection",
    "transfer-encoding",
    "content-type",
    "mcp-session-id",
];

/// A server's name: what `termorcharness.mcp(server, …)` and the journal call it.
pub fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

impl ServerSpec {
    pub fn parse(text: &str) -> Result<Self, String> {
        let (name, rest) = text
            .split_once('=')
            .ok_or_else(|| format!("--mcp attend {SYNTAX}, pas {text}"))?;
        if !valid_name(name) {
            return Err(format!("--mcp : nom de serveur invalide « {name} »"));
        }
        let (kind, target) = rest
            .split_once(':')
            .ok_or_else(|| format!("--mcp {name} : transport attendu (sse:, http:, stdio:)"))?;
        let transport = match kind {
            "sse" => TransportKind::Sse,
            "http" | "streamable-http" => TransportKind::StreamableHttp,
            "stdio" | "stdio+net" => {
                let command: Vec<String> = serde_json::from_str(target).map_err(|_| {
                    format!(
                        "--mcp {name} : stdio attend sa commande en tableau JSON de chaînes, par exemple stdio:[\"npx\",\"-y\",\"@modelcontextprotocol/server-everything\"], pas {target}"
                    )
                })?;
                return Self::stdio(name, command, kind == "stdio+net")
                    .map_err(|e| format!("--mcp {e}"));
            }
            other => return Err(format!("--mcp {name} : transport inconnu « {other} »")),
        };
        Self::remote(name, transport, target).map_err(|e| format!("--mcp {e}"))
    }

    /// An SSE or streamable HTTP server at `url` (`http://` or `https://`).
    pub fn remote(name: &str, transport: TransportKind, url: &str) -> Result<Self, String> {
        if !valid_name(name) {
            return Err(format!("nom de serveur invalide « {name} »"));
        }
        if transport == TransportKind::Stdio {
            return Err(format!("{name} : un serveur stdio n'a pas d'URL"));
        }
        Url::parse(url).map_err(|e| format!("{name} : {e}"))?;
        Ok(Self {
            name: name.into(),
            transport,
            url: Some(url.into()),
            command: None,
            network: false,
            unsandboxed: false,
            headers: Vec::new(),
            env: Vec::new(),
            secrets: Vec::new(),
        })
    }

    /// A stdio server started by the harness under its sandbox. Refused on Windows:
    /// the AppContainer launcher does not start them yet (a `.cmd` such as `npx`
    /// cannot read its parents there), and a server is unsandboxed only by the user.
    pub fn stdio(name: &str, command: Vec<String>, network: bool) -> Result<Self, String> {
        if !valid_name(name) {
            return Err(format!("nom de serveur invalide « {name} »"));
        }
        if cfg!(windows) {
            return Err(format!(
                "{name} : les serveurs stdio ne sont pas encore pris en charge sous Windows (AppContainer) ; utilise sse: ou http:"
            ));
        }
        match command.first() {
            None => return Err(format!("{name} : commande stdio vide")),
            Some(program) if program.is_empty() => {
                return Err(format!("{name} : programme stdio vide"))
            }
            Some(_) if command.iter().any(|a| a.contains('\0')) => {
                return Err(format!("{name} : caractère nul dans la commande"))
            }
            Some(_) => {}
        }
        Ok(Self {
            name: name.into(),
            transport: TransportKind::Stdio,
            url: None,
            command: Some(command),
            network,
            unsandboxed: false,
            headers: Vec::new(),
            env: Vec::new(),
            secrets: Vec::new(),
        })
    }

    /// Headers of a remote server: names as HTTP tokens, values on one line, none
    /// the client sets itself.
    pub fn with_headers(mut self, headers: Vec<(String, String)>) -> Result<Self, String> {
        let name = &self.name;
        if self.transport == TransportKind::Stdio && !headers.is_empty() {
            return Err(format!("{name} : un serveur stdio n'a pas d'en-têtes"));
        }
        for (header, value) in &headers {
            let token = !header.is_empty()
                && header
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&b));
            if !token || RESERVED_HEADERS.contains(&header.to_ascii_lowercase().as_str()) {
                return Err(format!("{name} : en-tête refusé « {header} »"));
            }
            if value.contains(['\r', '\n', '\0']) {
                return Err(format!(
                    "{name} : la valeur de l'en-tête {header} tient sur une ligne"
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
            return Err(format!(
                "{name} : seul un serveur stdio reçoit des variables (env)"
            ));
        }
        for (variable, value) in &env {
            if !redact::variable_name(variable) {
                return Err(format!("{name} : nom de variable invalide « {variable} »"));
            }
            if value.contains('\0') {
                return Err(format!(
                    "{name} : caractère nul dans la variable {variable}"
                ));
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
        if self.network {
            value["network"] = json!(true);
        }
        if self.unsandboxed {
            value["unsandboxed"] = json!(true);
        }
        if !self.headers.is_empty() {
            let names: Vec<&str> = self.headers.iter().map(|(n, _)| n.as_str()).collect();
            value["headers"] = json!(names);
        }
        if !self.env.is_empty() {
            let names: Vec<&str> = self.env.iter().map(|(n, _)| n.as_str()).collect();
            value["env"] = json!(names);
        }
        value
    }
}
