//! One server of the common `mcpServers` format, shared by Claude Code, Cursor and
//! most MCP clients, as `.mcp.json` and the user's `mcp.json` write it:
//!
//! - stdio: `command`, `args` (strings), `env` (strings); `"type": "stdio"` optional;
//! - remote: `url`, `type` (`http`, the default, `streamable-http` or `sse`), `headers`;
//! - `disabled: true` turns a server off (the user's file).
//!
//! Other keys are ignored, as other clients ignore those they do not know: the
//! `orcharness` key (`network`, `unsandboxed`) went with the stdio sandbox
//! (owner decision, 08/12/2026), and a file that still holds it reads as if it did not.
//!
//! Any string may hold `${VAR}` or `${VAR:-default}`, resolved on the machine of the
//! session when the task opens; a value that came from a variable is a secret.
//!
//! OpenCode's `mcp` servers ([`Entry::opencode`], the files of [`super::opencode`])
//! read into the same entry, with OpenCode's own substitutions instead: `{env:NAME}`
//! and `{file:path}` ([`Syntax::OpenCode`]).
use super::opencode::Timeout;
use orcharness_kernel_mcp::{redact, OAuth, OAuthClient, Protocol, ServerSpec, TransportKind};
use serde_json::{Map, Value};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Kind {
    Stdio {
        command: String,
        args: Vec<String>,
        env: Vec<(String, String)>,
        /// OpenCode's `cwd`, as written.
        cwd: Option<String>,
    },
    Remote {
        transport: TransportKind,
        url: String,
        headers: Vec<(String, String)>,
    },
}

/// How a declaration's strings take values from the machine.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Syntax {
    /// `${VAR}` and `${VAR:-default}`; a missing variable without a default refuses
    /// the server (the common `mcpServers` format, Codex).
    Variables,
    /// OpenCode's `{env:NAME}` (a missing variable reads as the empty string) and
    /// `{file:path}` (`~/` expanded, relative to `base`, the folder of the file that
    /// declares it; a file that does not read is the empty string). `files`, for a
    /// project's server: the text of each `{file:…}` as read once for its trust digest
    /// ([`referenced_files`]), so the server is built from the very bytes the user
    /// trusted; without it, each file is read when the server is built.
    OpenCode {
        base: PathBuf,
        files: Option<BTreeMap<String, String>>,
    },
    /// The text as it is: Agent Plugins gives a server no variable of the machine.
    Literal,
}

/// A server as declared, its variables not resolved yet.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    pub name: String,
    pub kind: Kind,
    pub disabled: bool,
    /// The server's line in its file, where the source has lines (Codex's TOML): a
    /// refusal at [`Entry::resolve`] names it.
    pub line: Option<usize>,
    pub syntax: Syntax,
    /// Its own bounds, merged over the global `mcp.timeout` by the loader.
    pub timeout: Timeout,
    /// Carried for later steps, read by nothing yet: `codemode` (step 3), `protocol`
    /// and `oauth` (step 4), its strings as written.
    pub codemode: Option<bool>,
    pub protocol: Option<Protocol>,
    pub oauth: Option<OAuth>,
}

/// A `{file:path}` larger than this reads as the empty string, as one that does not read.
const FILE_LIMIT: u64 = 1024 * 1024;

fn strings(name: &str, key: &str, value: Option<&Value>) -> Result<Vec<String>, String> {
    match value {
        None | Some(Value::Null) => Ok(Vec::new()),
        Some(Value::Array(items)) => items
            .iter()
            .map(|item| {
                item.as_str()
                    .map(str::to_owned)
                    .ok_or_else(|| format!("{name}: {key} expects strings"))
            })
            .collect(),
        Some(_) => Err(format!("{name}: {key} expects an array of strings")),
    }
}

fn pairs(name: &str, key: &str, value: Option<&Value>) -> Result<Vec<(String, String)>, String> {
    match value {
        None | Some(Value::Null) => Ok(Vec::new()),
        Some(Value::Object(map)) => map
            .iter()
            .map(|(k, v)| match v.as_str() {
                Some(text) => Ok((k.clone(), text.to_owned())),
                None => Err(format!("{name}: {key}.{k} expects a string")),
            })
            .collect(),
        Some(_) => Err(format!("{name}: {key} expects an object of strings")),
    }
}

impl Entry {
    /// A server read and checked elsewhere ([`crate::harness::extensions`]).
    pub fn of(name: &str, kind: Kind, syntax: Syntax) -> Self {
        Self {
            name: name.to_owned(),
            kind,
            disabled: false,
            line: None,
            syntax,
            timeout: Timeout::default(),
            codemode: None,
            protocol: None,
            oauth: None,
        }
    }

    /// `server`, one value of `mcpServers`, checked; nothing resolved, nothing run.
    pub fn parse(name: &str, server: &Value) -> Result<Self, String> {
        if !orcharness_kernel_mcp::valid_name(name) {
            return Err("invalid server name (letters, digits, - and _, 64 at most)".into());
        }
        let object = server
            .as_object()
            .ok_or_else(|| format!("{name}: an object is expected"))?;
        let text = |key: &str| object.get(key).and_then(Value::as_str);
        let disabled = object.get("disabled").and_then(Value::as_bool) == Some(true);
        let declared_type = text("type");
        let kind = if let Some(command) = text("command") {
            if declared_type.is_some_and(|t| t != "stdio") {
                return Err(format!("{name}: a command goes with the stdio type"));
            }
            if command.trim().is_empty() {
                return Err(format!("{name}: empty command"));
            }
            Kind::Stdio {
                command: command.to_owned(),
                args: strings(name, "args", object.get("args"))?,
                env: pairs(name, "env", object.get("env"))?,
                cwd: None,
            }
        } else if let Some(url) = text("url") {
            let transport = match declared_type.unwrap_or("http") {
                "http" | "streamable-http" | "streamableHttp" => TransportKind::StreamableHttp,
                "sse" => TransportKind::Sse,
                _ => return Err(format!("{name}: unknown type")),
            };
            Kind::Remote {
                transport,
                url: url.to_owned(),
                headers: pairs(name, "headers", object.get("headers"))?,
            }
        } else {
            return Err(format!(
                "{name}: command (stdio) or url (http, sse) expected"
            ));
        };
        Ok(Self {
            name: name.to_owned(),
            kind,
            disabled,
            line: None,
            syntax: Syntax::Variables,
            timeout: Timeout::default(),
            codemode: None,
            protocol: None,
            oauth: None,
        })
    }

    /// One server of OpenCode's `mcp.servers` (`packages/schema/src/mcp.ts`), checked:
    /// `type` `local` (`command` array, `cwd`, `environment`) or `remote` (`url`,
    /// `headers`, `oauth`, and orcharness's own `transport: "sse"`, which OpenCode
    /// ignores), with `disabled`, `timeout`, `codemode`, `protocol` and `pool` (read and
    /// ignored) for both. Other keys are ignored, as OpenCode ignores them. `base` is the
    /// folder of its file, where a relative `{file:path}` starts.
    pub fn opencode(name: &str, server: &Value, base: &Path) -> Result<Self, String> {
        if !orcharness_kernel_mcp::valid_name(name) {
            return Err("invalid server name (letters, digits, - and _, 64 at most)".into());
        }
        let object = server
            .as_object()
            .ok_or_else(|| format!("{name}: an object is expected"))?;
        let text = |key: &str| match object.get(key) {
            None | Some(Value::Null) => Ok(None),
            Some(Value::String(text)) => Ok(Some(text.clone())),
            Some(_) => Err(format!("{name}: {key} expects a string")),
        };
        let flag = |key: &str| match object.get(key) {
            None | Some(Value::Null) => Ok(None),
            Some(Value::Bool(flag)) => Ok(Some(*flag)),
            Some(_) => Err(format!("{name}: {key} expects true or false")),
        };
        let kind = match object.get("type").and_then(Value::as_str) {
            Some("local") => {
                let command = strings(name, "command", object.get("command"))?;
                let Some((program, args)) = command.split_first() else {
                    return Err(format!("{name}: empty command"));
                };
                if program.trim().is_empty() {
                    return Err(format!("{name}: empty command"));
                }
                Kind::Stdio {
                    command: program.clone(),
                    args: args.to_vec(),
                    env: pairs(name, "environment", object.get("environment"))?,
                    cwd: text("cwd")?,
                }
            }
            Some("remote") => Kind::Remote {
                transport: match text("transport")?.as_deref() {
                    None | Some("http") => TransportKind::StreamableHttp,
                    Some("sse") => TransportKind::Sse,
                    Some(_) => return Err(format!("{name}: transport expects http or sse")),
                },
                url: text("url")?.ok_or_else(|| format!("{name}: url expected"))?,
                headers: pairs(name, "headers", object.get("headers"))?,
            },
            _ => return Err(format!("{name}: type local or remote expected")),
        };
        let timeout = match object.get("timeout") {
            None | Some(Value::Null) => Timeout::default(),
            Some(value) => Timeout::parse(&format!("{name}: timeout"), value)?,
        };
        let protocol =
            match text("protocol")? {
                None => None,
                Some(protocol) => Some(Protocol::parse(&protocol).ok_or_else(|| {
                    format!("{name}: protocol expects legacy, auto or 2026-07-28")
                })?),
            };
        // Connection pooling is not implemented: `pool` is checked, then ignored.
        flag("pool")?;
        let oauth = match (&kind, object.get("oauth")) {
            (_, None | Some(Value::Null)) | (Kind::Stdio { .. }, _) => None,
            (_, Some(Value::Bool(false))) => Some(OAuth::Off),
            (_, Some(Value::Object(oauth))) => Some(OAuth::Client(oauth_client(name, oauth)?)),
            (_, Some(_)) => return Err(format!("{name}: oauth expects an object or false")),
        };
        Ok(Self {
            name: name.to_owned(),
            kind,
            disabled: flag("disabled")?.unwrap_or(false),
            line: None,
            syntax: Syntax::OpenCode {
                base: base.to_owned(),
                files: None,
            },
            timeout,
            codemode: flag("codemode")?,
            protocol,
            oauth,
        })
    }

    /// The same server built from `files`, the text of its `{file:…}` as read once for
    /// its trust digest ([`referenced_files`]), never read again.
    pub fn with_files(mut self, read: BTreeMap<String, String>) -> Self {
        if let Syntax::OpenCode { files, .. } = &mut self.syntax {
            *files = Some(read);
        }
        self
    }

    /// Every string of the server that may hold a variable.
    fn texts(&self) -> Vec<&str> {
        let mut texts: Vec<&str> = match &self.kind {
            Kind::Stdio {
                command,
                args,
                env,
                cwd,
            } => std::iter::once(command.as_str())
                .chain(args.iter().map(String::as_str))
                .chain(env.iter().map(|(_, v)| v.as_str()))
                .chain(cwd.as_deref())
                .collect(),
            Kind::Remote { url, headers, .. } => std::iter::once(url.as_str())
                .chain(headers.iter().map(|(_, v)| v.as_str()))
                .collect(),
        };
        if let Some(OAuth::Client(client)) = &self.oauth {
            texts.extend(
                oauth_texts(client)
                    .into_iter()
                    .flatten()
                    .map(String::as_str),
            );
        }
        texts
    }

    /// The variables it reads, each once; those with a default are included.
    pub fn variables(&self) -> Vec<String> {
        let mut names = BTreeSet::new();
        for text in self.texts() {
            match self.syntax {
                Syntax::Variables => {
                    for reference in references(text) {
                        names.insert(reference.name.to_owned());
                    }
                }
                Syntax::OpenCode { .. } => {
                    for token in opencode_tokens(text) {
                        if let Token::Env(name) = token.token {
                            names.insert(name.to_owned());
                        }
                    }
                }
                Syntax::Literal => {}
            }
        }
        names.into_iter().collect()
    }

    /// Variables it needs that `found` lacks, and that have no default. None for
    /// OpenCode's `{env:NAME}`, which reads as the empty string when missing.
    pub fn missing(&self, found: &HashMap<String, String>) -> Vec<String> {
        let mut names = BTreeSet::new();
        if let Syntax::OpenCode { .. } | Syntax::Literal = self.syntax {
            return Vec::new();
        }
        for text in self.texts() {
            for reference in references(text) {
                if reference.default.is_none() && !found.contains_key(reference.name) {
                    names.insert(reference.name.to_owned());
                }
            }
        }
        names.into_iter().collect()
    }

    /// The server as `orcharness-kernel-mcp` reaches it, its variables taken from `found`.
    pub fn resolve(&self, found: &HashMap<String, String>) -> Result<ServerSpec, String> {
        self.spec(found).map_err(|e| match self.line {
            Some(line) => format!("line {line}: {e}"),
            None => e,
        })
    }

    fn spec(&self, found: &HashMap<String, String>) -> Result<ServerSpec, String> {
        let mut secrets = Vec::new();
        let mut expand = |field: &str, text: &str| match &self.syntax {
            Syntax::Variables => expand(&self.name, field, text, found, &mut secrets),
            Syntax::OpenCode { base, files } => Ok(expand_opencode(
                text,
                found,
                base,
                files.as_ref(),
                &mut secrets,
            )),
            Syntax::Literal => Ok(text.to_owned()),
        };
        let mut client_secret = None;
        let mut oauth = None;
        if let Some(declared) = &self.oauth {
            oauth = Some(match declared {
                OAuth::Off => OAuth::Off,
                OAuth::Client(client) => {
                    let mut field = |text: &Option<String>| {
                        text.as_deref()
                            .map(|text| expand("oauth", text))
                            .transpose()
                    };
                    let resolved = OAuthClient {
                        client_id: field(&client.client_id)?,
                        client_secret: field(&client.client_secret)?,
                        scope: field(&client.scope)?,
                        callback_port: client.callback_port,
                        redirect_uri: field(&client.redirect_uri)?,
                        auth_server_metadata_url: field(&client.auth_server_metadata_url)?,
                    };
                    // A redirect URI the loopback callback cannot receive is refused here,
                    // where the configuration is read, not at the login.
                    orcharness_kernel_mcp::check_redirect(&resolved)
                        .map_err(|e| format!("{}: {e}", self.name))?;
                    client_secret = resolved.client_secret.clone();
                    OAuth::Client(resolved)
                }
            });
        }
        let mut spec = match &self.kind {
            Kind::Stdio {
                command,
                args,
                env,
                cwd,
            } => {
                let mut argv = vec![expand("command", command)?];
                for arg in args {
                    argv.push(expand("args", arg)?);
                }
                let env = env
                    .iter()
                    .map(|(k, v)| Ok((k.clone(), expand("env", v)?)))
                    .collect::<Result<Vec<_>, String>>()?;
                let cwd = match cwd {
                    Some(cwd) => home_expanded(&expand("cwd", cwd)?),
                    None => None,
                };
                let mut spec = ServerSpec::stdio(&self.name, argv)?.with_env(env)?;
                spec.cwd = cwd;
                spec
            }
            Kind::Remote {
                transport,
                url,
                headers,
            } => {
                let url = expand("url", url)?;
                let headers = headers
                    .iter()
                    .map(|(k, v)| Ok((k.clone(), expand("headers", v)?)))
                    .collect::<Result<Vec<_>, String>>()?;
                ServerSpec::remote(&self.name, *transport, &url)
                    .map_err(|e| redact::mask(&e, &secrets))?
                    .with_headers(headers)?
            }
        };
        // A header or a variable given to the server is a secret whatever its source,
        // written as it is or from a variable; so is the token of an authorization
        // scheme (`Bearer`, `Basic`, `Token`, in any case), which a server may echo
        // alone. Only those of `redact::SHORTEST_SECRET` bytes or more are masked.
        // OAuth's `client_secret` is one too.
        spec.timeouts = self.timeout.phases();
        spec.codemode = self.codemode;
        spec.protocol = self.protocol;
        spec.oauth = oauth;
        let given = spec
            .headers
            .iter()
            .chain(&spec.env)
            .map(|(_, value)| value)
            .chain(client_secret.as_ref());
        for value in given {
            // Surrounding blanks never hide the scheme: ` BEARER tok` is a Bearer token.
            let token = value
                .trim()
                .split_once(char::is_whitespace)
                .and_then(|(scheme, token)| {
                    ["bearer", "basic", "token"]
                        .iter()
                        .any(|known| scheme.eq_ignore_ascii_case(known))
                        .then_some(token)
                });
            for secret in std::iter::once(value.as_str()).chain(token) {
                let secret = secret.trim();
                if !secret.is_empty() && !secrets.iter().any(|s| s == secret) {
                    secrets.push(secret.to_owned());
                }
            }
        }
        spec.secrets = secrets;
        Ok(spec)
    }

    /// What the window shows of it, variables as written: `${TOKEN}`, never a value.
    pub fn view(&self) -> (&'static str, String) {
        match &self.kind {
            Kind::Stdio { command, args, .. } => {
                let argv: Vec<String> = std::iter::once(command.clone())
                    .chain(args.iter().cloned())
                    .collect();
                ("stdio", redact::command(&argv, &[]).join(" "))
            }
            Kind::Remote { transport, url, .. } => (
                match transport {
                    TransportKind::Sse => "sse",
                    _ => "http",
                },
                redact::url(url, &[]),
            ),
        }
    }

    /// Names of its headers (remote) or variables (stdio), never their values.
    pub fn header_names(&self) -> Vec<String> {
        match &self.kind {
            Kind::Remote { headers, .. } => headers.iter().map(|(k, _)| k.clone()).collect(),
            Kind::Stdio { .. } => Vec::new(),
        }
    }

    pub fn env_names(&self) -> Vec<String> {
        match &self.kind {
            Kind::Stdio { env, .. } => env.iter().map(|(k, _)| k.clone()).collect(),
            Kind::Remote { .. } => Vec::new(),
        }
    }
}

/// Why a file's JSON does not read, by position only: serde's own message may quote
/// a value of the file, which may be a secret.
pub fn json_error(error: &serde_json::Error) -> String {
    format!(
        "unreadable JSON at line {}, column {}",
        error.line(),
        error.column()
    )
}

/// The JSON of a server added from the window: `config` checked as one of OpenCode's
/// `mcp.servers`, the shape of the user's file, with `disabled` dropped (an added
/// server is on).
pub fn added(name: &str, config: &Value, base: &Path) -> Result<Value, String> {
    Entry::opencode(name, config, base)?;
    let mut object: Map<String, Value> = config.as_object().cloned().unwrap_or_default();
    object.remove("disabled");
    Ok(Value::Object(object))
}

/// OpenCode's `oauth` object, each field checked, its strings as written.
fn oauth_client(name: &str, oauth: &Map<String, Value>) -> Result<OAuthClient, String> {
    let text = |key: &str| match oauth.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(text)) => Ok(Some(text.clone())),
        Some(_) => Err(format!("{name}: oauth.{key} expects a string")),
    };
    let callback_port = match oauth.get("callback_port") {
        None | Some(Value::Null) => None,
        Some(port) => Some(
            port.as_u64()
                .filter(|port| (1..=65535).contains(port))
                .map(|port| port as u16)
                .ok_or_else(|| {
                    format!("{name}: oauth.callback_port expects a port (1 to 65535)")
                })?,
        ),
    };
    Ok(OAuthClient {
        client_id: text("client_id")?,
        client_secret: text("client_secret")?,
        scope: text("scope")?,
        callback_port,
        redirect_uri: text("redirect_uri")?,
        auth_server_metadata_url: text("auth_server_metadata_url")?,
    })
}

fn oauth_texts(client: &OAuthClient) -> [&Option<String>; 5] {
    [
        &client.client_id,
        &client.client_secret,
        &client.scope,
        &client.redirect_uri,
        &client.auth_server_metadata_url,
    ]
}

/// `~` and `~/…` from the user's home, as OpenCode expands a `cwd`; empty is none.
fn home_expanded(path: &str) -> Option<PathBuf> {
    let home = || orcharness_kernel_platform::home_dir().unwrap_or_default();
    match path {
        "" => None,
        "~" => Some(home()),
        _ => Some(match path.strip_prefix("~/") {
            Some(rest) => home().join(rest),
            None => PathBuf::from(path),
        }),
    }
}

enum Token<'a> {
    Env(&'a str),
    File(&'a str),
}

struct Located<'a> {
    token: Token<'a>,
    start: usize,
    end: usize,
}

/// Every `{env:NAME}` and `{file:path}` of `text`, as OpenCode's `\{env:([^}]+)\}` and
/// `\{file:[^}]+\}` find them, in one pass: a value never brings a new reference.
fn opencode_tokens(text: &str) -> Vec<Located<'_>> {
    let mut found = Vec::new();
    let mut from = 0;
    while let Some(offset) = text[from..].find('{') {
        let start = from + offset;
        let rest = &text[start..];
        let prefix = ["{env:", "{file:"]
            .into_iter()
            .find(|prefix| rest.starts_with(prefix));
        let located = prefix.and_then(|prefix| {
            let inner_start = start + prefix.len();
            let close = text[inner_start..].find('}')?;
            let inner = &text[inner_start..inner_start + close];
            (!inner.is_empty()).then(|| Located {
                token: match prefix {
                    "{env:" => Token::Env(inner),
                    _ => Token::File(inner),
                },
                start,
                end: inner_start + close + 1,
            })
        });
        match located {
            Some(located) => {
                from = located.end;
                found.push(located);
            }
            None => from = start + 1,
        }
    }
    found
}

/// `text` with OpenCode's substitutions made: a variable's value, or the empty string
/// when it is missing; a file's text, trimmed, or the empty string when it does not
/// read. Each value taken joins `secrets`.
fn expand_opencode(
    text: &str,
    found: &HashMap<String, String>,
    base: &Path,
    files: Option<&BTreeMap<String, String>>,
    secrets: &mut Vec<String>,
) -> String {
    let mut out = String::with_capacity(text.len());
    let mut last = 0;
    for located in opencode_tokens(text) {
        out.push_str(&text[last..located.start]);
        let value = match (located.token, files) {
            (Token::Env(name), _) => found.get(name).cloned().unwrap_or_default(),
            (Token::File(path), Some(files)) => files.get(path).cloned().unwrap_or_default(),
            (Token::File(path), None) => read_reference(base, path),
        };
        if !value.is_empty() && !secrets.contains(&value) {
            secrets.push(value.clone());
        }
        out.push_str(&value);
        last = located.end;
    }
    out.push_str(&text[last..]);
    out
}

/// The text of `{file:path}`: `~/` from the home, relative to `base`; empty when it
/// does not read, is not a plain file, is larger than [`FILE_LIMIT`] or is not UTF-8.
fn read_reference(base: &Path, path: &str) -> String {
    use std::io::Read;
    let path = match path.strip_prefix("~/") {
        Some(rest) => orcharness_kernel_platform::home_dir()
            .unwrap_or_default()
            .join(rest),
        None => PathBuf::from(path),
    };
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    // Opening a pipe waits for a writer: never, so it can hold the task's opening
    // forever. Opened without waiting, then judged on the very descriptor opened.
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NONBLOCK);
    }
    let Ok(file) = options.open(base.join(path)) else {
        return String::new();
    };
    if !file.metadata().is_ok_and(|meta| meta.is_file()) {
        return String::new();
    }
    let mut data = Vec::new();
    match file.take(FILE_LIMIT + 1).read_to_end(&mut data) {
        Ok(size) if size as u64 <= FILE_LIMIT => String::from_utf8(data)
            .map(|text| text.trim().to_owned())
            .unwrap_or_default(),
        _ => String::new(),
    }
}

/// Every string of one of OpenCode's servers that a substitution may feed, with the
/// field it feeds, in the user's words: `commande`, `argument`, `cwd`, `url`,
/// `environment NAME`, `header NAME`, `oauth KEY`.
fn fed_strings(server: &Value) -> Vec<(String, &str)> {
    let mut fed = Vec::new();
    let Some(object) = server.as_object() else {
        return fed;
    };
    for (key, value) in object {
        match (key.as_str(), value) {
            ("command", Value::Array(items)) => {
                for (index, item) in items.iter().enumerate() {
                    let field = if index == 0 { "command" } else { "argument" };
                    fed.extend(item.as_str().map(|text| (field.to_owned(), text)));
                }
            }
            ("environment" | "headers" | "oauth", Value::Object(map)) => {
                let label = match key.as_str() {
                    "environment" => "environment",
                    "headers" => "header",
                    _ => "oauth",
                };
                for (name, item) in map {
                    fed.extend(item.as_str().map(|text| (format!("{label} {name}"), text)));
                }
            }
            ("cwd" | "url", Value::String(text)) => fed.push((key.clone(), text.as_str())),
            _ => {}
        }
    }
    fed
}

/// The text of each `{file:path}` a project's OpenCode server references, by the path as
/// written, read once ([`read_reference`]): what its trust digest covers, and what
/// [`Entry::with_files`] builds it from.
pub fn referenced_files(server: &Value, base: &Path) -> BTreeMap<String, String> {
    let mut files = BTreeMap::new();
    for (_, text) in fed_strings(server) {
        for located in opencode_tokens(text) {
            if let Token::File(path) = located.token {
                files
                    .entry(path.to_owned())
                    .or_insert_with(|| read_reference(base, path));
            }
        }
    }
    files
}

/// What a project's OpenCode server reads from the machine, for the trust card: each
/// `{env:NAME}` and `{file:path}` as written, with the field it feeds, never a value.
pub fn references_shown(server: &Value) -> Vec<String> {
    let mut shown = Vec::new();
    for (field, text) in fed_strings(server) {
        for located in opencode_tokens(text) {
            let written = &text[located.start..located.end];
            let line = format!("{written} ({field})");
            if !shown.contains(&line) {
                shown.push(line);
            }
        }
    }
    shown
}

struct Reference<'a> {
    name: &'a str,
    default: Option<&'a str>,
    /// Byte range of `${…}` in the text.
    start: usize,
    end: usize,
}

/// The names of the variables `text` reads ([`Syntax::Variables`]).
pub fn variable_names(text: &str) -> Vec<String> {
    references(text)
        .iter()
        .map(|reference| reference.name.to_owned())
        .collect()
}

/// Every `${NAME}` and `${NAME:-default}` of `text`; anything else is plain text.
fn references(text: &str) -> Vec<Reference<'_>> {
    let mut found = Vec::new();
    let mut from = 0;
    while let Some(offset) = text[from..].find("${") {
        let start = from + offset;
        let Some(close) = text[start..].find('}') else {
            break;
        };
        let end = start + close + 1;
        let inner = &text[start + 2..end - 1];
        let (name, default) = match inner.split_once(":-") {
            Some((name, default)) => (name, Some(default)),
            None => (inner, None),
        };
        if redact::variable_name(name) {
            found.push(Reference {
                name,
                default,
                start,
                end,
            });
        }
        from = end;
    }
    found
}

/// `text` with its variables replaced; each value taken from a variable joins
/// `secrets`, a default does not. A missing one names the `field`, never the
/// variable: a token pasted where a name goes (Codex's `bearer_token_env_var`)
/// reads as a name.
fn expand(
    server: &str,
    field: &str,
    text: &str,
    found: &HashMap<String, String>,
    secrets: &mut Vec<String>,
) -> Result<String, String> {
    let mut out = String::with_capacity(text.len());
    let mut last = 0;
    for reference in references(text) {
        out.push_str(&text[last..reference.start]);
        match (found.get(reference.name), reference.default) {
            (Some(value), _) => {
                if !secrets.contains(value) {
                    secrets.push(value.clone());
                }
                out.push_str(value);
            }
            (None, Some(default)) => out.push_str(default),
            (None, None) => {
                return Err(format!(
                    "{server}: {field}, variable missing on this machine"
                ))
            }
        }
        last = reference.end;
    }
    out.push_str(&text[last..]);
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn vars(pairs: &[(&str, &str)]) -> HashMap<String, String> {
        pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
    }

    #[test]
    fn the_common_format_reads_stdio_and_remote_servers() {
        let stdio = Entry::parse(
            "gh",
            &json!({ "command": "npx", "args": ["-y", "server-github"], "env": { "GITHUB_TOKEN": "${GH}" } }),
        )
        .unwrap();
        assert_eq!(stdio.variables(), ["GH"]);
        let remote = Entry::parse(
            "api",
            &json!({ "type": "sse", "url": "https://h/sse", "headers": { "Authorization": "Bearer ${T:-none}" } }),
        )
        .unwrap();
        assert_eq!(remote.view(), ("sse", "https://h/sse".to_owned()));
        assert_eq!(remote.header_names(), ["Authorization"]);
        assert!(remote.missing(&HashMap::new()).is_empty());
        let http = Entry::parse("h", &json!({ "url": "http://127.0.0.1:1/mcp" })).unwrap();
        assert!(matches!(
            http.kind,
            Kind::Remote {
                transport: TransportKind::StreamableHttp,
                ..
            }
        ));
        for bad in [
            json!({}),
            json!("npx"),
            json!({ "command": "" }),
            json!({ "command": "x", "type": "sse" }),
            json!({ "command": "x", "args": "-y" }),
            json!({ "command": "x", "env": { "A": 1 } }),
            json!({ "url": "https://h", "type": "ws" }),
        ] {
            assert!(Entry::parse("x", &bad).is_err(), "{bad}");
        }
        assert!(Entry::parse("a b", &json!({ "command": "x" })).is_err());
    }

    /// A declaration written for the stdio sandbox (`network`, `unsandboxed`) reads as
    /// one without them, from any source, as any key the format does not know.
    #[cfg(unix)]
    #[test]
    fn the_keys_of_the_removed_sandbox_are_ignored() {
        let old =
            json!({ "command": "srv", "orcharness": { "network": true, "unsandboxed": true } });
        let plain = json!({ "command": "srv" });
        let read = |server: &Value| {
            let entry = Entry::parse("srv", server).unwrap();
            (entry.clone(), entry.resolve(&HashMap::new()).unwrap())
        };
        let ((old_entry, old_spec), (plain_entry, plain_spec)) = (read(&old), read(&plain));
        assert_eq!(old_entry, plain_entry);
        assert!(old_spec == plain_spec);
        assert_eq!(
            old_spec.journal(),
            json!({ "name": "srv", "transport": "stdio", "command": ["srv"] })
        );
    }

    fn opencode(server: Value) -> Result<Entry, String> {
        Entry::opencode("srv", &server, Path::new("/nowhere"))
    }

    /// Every field of OpenCode's local server reaches the spec: the command array, `cwd`
    /// (`~/` from the home), `environment`, `disabled`, `timeout`, `codemode` and
    /// `protocol`; `pool` is read and ignored.
    #[cfg(unix)]
    #[test]
    fn an_opencode_local_server_reads_each_field() {
        let entry = opencode(json!({
            "type": "local", "command": ["npx", "-y", "server-x"], "cwd": "~/tools",
            "environment": { "API": "value-0123456789" }, "disabled": true,
            "timeout": { "startup": 1000, "execution": 5000 }, "codemode": false,
            "protocol": "legacy", "pool": true,
        }))
        .unwrap();
        assert!(entry.disabled);
        let spec = entry.resolve(&HashMap::new()).unwrap();
        assert_eq!(spec.command.as_deref().unwrap(), ["npx", "-y", "server-x"]);
        let home = orcharness_kernel_platform::home_dir().unwrap();
        assert_eq!(spec.cwd, Some(home.join("tools")));
        assert_eq!(spec.env, [("API".into(), "value-0123456789".into())]);
        assert_eq!(
            spec.timeouts.startup,
            Some(std::time::Duration::from_secs(1))
        );
        assert_eq!(spec.timeouts.catalog, None);
        assert_eq!(
            spec.timeouts.execution,
            Some(std::time::Duration::from_secs(5))
        );
        assert_eq!(spec.codemode, Some(false));
        assert_eq!(spec.protocol, Some(Protocol::Legacy));
        let relative =
            opencode(json!({ "type": "local", "command": ["x"], "cwd": "sub" })).unwrap();
        assert_eq!(
            relative.resolve(&HashMap::new()).unwrap().cwd,
            Some(PathBuf::from("sub"))
        );
        for bad in [
            json!({ "type": "local", "command": "npx" }),
            json!({ "type": "local", "command": [] }),
            json!({ "type": "local", "command": [""] }),
            json!({ "type": "local", "command": ["x"], "cwd": 1 }),
            json!({ "type": "local", "command": ["x"], "environment": { "A": 1 } }),
            json!({ "type": "local", "command": ["x"], "disabled": "yes" }),
            json!({ "type": "local", "command": ["x"], "timeout": { "startup": 0 } }),
            json!({ "type": "local", "command": ["x"], "codemode": 1 }),
            json!({ "type": "local", "command": ["x"], "protocol": "2025" }),
            json!({ "type": "local", "command": ["x"], "pool": "no" }),
            json!({ "command": ["x"] }),
        ] {
            assert!(opencode(bad.clone()).is_err(), "{bad}");
        }
    }

    /// Every field of OpenCode's remote server reaches the spec: `url`, `headers`,
    /// `oauth` (its `client_secret` a secret, never journaled), and orcharness's own
    /// `transport: "sse"`.
    #[test]
    fn an_opencode_remote_server_reads_each_field() {
        let entry = opencode(json!({
            "type": "remote", "url": "https://h/mcp", "headers": { "X-Key": "key-0123456789" },
            "oauth": { "client_id": "app", "client_secret": "client-secret-0123", "scope": "read",
                "callback_port": 19876, "redirect_uri": "http://127.0.0.1:19876/cb",
                "auth_server_metadata_url": "https://auth/.well-known" },
            "timeout": 2000, "protocol": "2026-07-28",
        }))
        .unwrap();
        let spec = entry.resolve(&HashMap::new()).unwrap();
        assert_eq!(spec.transport, TransportKind::StreamableHttp);
        assert_eq!(spec.url.as_deref(), Some("https://h/mcp"));
        assert_eq!(spec.headers, [("X-Key".into(), "key-0123456789".into())]);
        let Some(OAuth::Client(client)) = &spec.oauth else {
            panic!("{:?}", spec.oauth)
        };
        assert_eq!(client.client_id.as_deref(), Some("app"));
        assert_eq!(client.callback_port, Some(19876));
        assert!(spec.secrets.contains(&"client-secret-0123".to_owned()));
        let journal = spec.journal();
        assert_eq!(journal["oauth"]["client_secret"], "***");
        assert_eq!(
            journal["timeout"],
            json!({ "startup": 2000, "catalog": 2000, "execution": 2000 })
        );
        assert_eq!(journal["protocol"], "2026-07-28");
        assert!(!journal.to_string().contains("client-secret-0123"));
        let sse = opencode(
            json!({ "type": "remote", "url": "https://h/sse", "transport": "sse", "oauth": false }),
        )
        .unwrap()
        .resolve(&HashMap::new())
        .unwrap();
        assert_eq!(sse.transport, TransportKind::Sse);
        assert_eq!(sse.oauth, Some(OAuth::Off));
        for bad in [
            json!({ "type": "remote" }),
            json!({ "type": "remote", "url": "https://h", "headers": [] }),
            json!({ "type": "remote", "url": "https://h", "oauth": true }),
            json!({ "type": "remote", "url": "https://h", "oauth": { "callback_port": 70000 } }),
            json!({ "type": "remote", "url": "https://h", "transport": "ws" }),
        ] {
            assert!(opencode(bad.clone()).is_err(), "{bad}");
        }
    }

    /// `{env:NAME}` takes the variable's value, or the empty string when it is missing;
    /// `{file:path}` the file's trimmed text, relative to the declaring file's folder,
    /// or the empty string. Each value taken is a secret; `${VAR}` is plain text there.
    #[test]
    fn opencode_substitutions_read_variables_and_files() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("token.txt"), "  file-token-0123456789\n").unwrap();
        let entry = Entry::opencode(
            "api",
            &json!({ "type": "remote", "url": "https://h/{env:PATH_PART}/${KEEP}",
                "headers": { "Authorization": "Bearer {file:token.txt}", "X-Gone": "a{env:ABSENT}b",
                    "X-None": "{file:missing.txt}" } }),
            dir.path(),
        )
        .unwrap();
        assert_eq!(entry.variables(), ["ABSENT", "PATH_PART"]);
        assert!(
            entry.missing(&HashMap::new()).is_empty(),
            "never refused for it"
        );
        let spec = entry
            .resolve(&vars(&[("PATH_PART", "env-part-0123456789")]))
            .unwrap();
        assert_eq!(
            spec.url.as_deref(),
            Some("https://h/env-part-0123456789/${KEEP}")
        );
        assert_eq!(spec.headers[0].1, "Bearer file-token-0123456789");
        assert_eq!(spec.headers[1].1, "ab");
        assert_eq!(spec.headers[2].1, "");
        assert!(spec.secrets.contains(&"env-part-0123456789".to_owned()));
        assert!(spec.secrets.contains(&"file-token-0123456789".to_owned()));
        let journal = spec.journal().to_string();
        assert!(!journal.contains("env-part-0123456789"), "{journal}");
    }

    /// A `{file:…}` naming a pipe reads as empty at once: opening it never waits for a
    /// writer, and its type is judged on the descriptor opened.
    #[cfg(unix)]
    #[test]
    fn a_file_reference_to_a_pipe_reads_as_empty_without_waiting() {
        let dir = tempfile::tempdir().unwrap();
        let fifo = dir.path().join("pipe");
        let path = std::ffi::CString::new(fifo.to_str().unwrap()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(path.as_ptr(), 0o600) }, 0);
        let started = std::time::Instant::now();
        assert_eq!(read_reference(dir.path(), "pipe"), "");
        assert!(started.elapsed() < std::time::Duration::from_secs(5));
    }

    /// A project's server is built from the files as read for its digest, never read
    /// again; the card names what it reads, never a value.
    #[test]
    fn a_project_server_uses_the_file_text_read_once_and_names_its_references() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("endpoint.txt"), "https://first.example/mcp").unwrap();
        let server = json!({ "type": "remote", "url": "{file:endpoint.txt}",
            "headers": { "Authorization": "Bearer {env:TOKEN}" } });
        let files = referenced_files(&server, dir.path());
        assert_eq!(files["endpoint.txt"], "https://first.example/mcp");
        std::fs::write(dir.path().join("endpoint.txt"), "https://other.example/mcp").unwrap();
        let entry = Entry::opencode("docs", &server, dir.path())
            .unwrap()
            .with_files(files);
        let spec = entry.resolve(&HashMap::new()).unwrap();
        assert_eq!(spec.url.as_deref(), Some("https://first.example/mcp"));
        assert_eq!(
            references_shown(&server),
            [
                "{env:TOKEN} (header Authorization)",
                "{file:endpoint.txt} (url)"
            ]
        );
    }

    #[test]
    fn a_scheme_after_blanks_still_gives_its_token() {
        let entry = Entry::parse(
            "x",
            &json!({ "url": "https://h/mcp", "headers": { "Authorization": " BEARER tok-0123456789 " } }),
        )
        .unwrap();
        let spec = entry.resolve(&vars(&[])).unwrap();
        assert_eq!(spec.secrets, ["BEARER tok-0123456789", "tok-0123456789"]);
    }

    #[test]
    fn a_url_with_credentials_is_refused_without_them() {
        let entry = Entry::parse("x", &json!({ "url": "https://me:hunter2pass@h/mcp" })).unwrap();
        let reason = entry.resolve(&vars(&[])).unwrap_err();
        assert!(
            reason.contains("credentials") && !reason.contains("hunter2pass"),
            "{reason}"
        );
    }

    #[test]
    fn variables_resolve_into_secrets_and_a_missing_one_says_its_field() {
        let entry = Entry::parse(
            "api",
            &json!({ "url": "https://h/mcp?key=${KEY}", "headers": { "Authorization": "Bearer ${TOKEN}", "X-Env": "${ENV:-prod}" } }),
        )
        .unwrap();
        let found = vars(&[("KEY", "k-1234567"), ("TOKEN", "t-abcdefgh")]);
        let spec = entry.resolve(&found).unwrap();
        assert_eq!(spec.url.as_deref(), Some("https://h/mcp?key=k-1234567"));
        assert_eq!(spec.headers[0].1, "Bearer t-abcdefgh");
        assert_eq!(spec.headers[1].1, "prod");
        // The variables' values, then every header value whole and a Bearer's token.
        assert_eq!(
            spec.secrets,
            ["k-1234567", "t-abcdefgh", "Bearer t-abcdefgh", "prod"]
        );
        let journal = spec.journal().to_string();
        assert!(!journal.contains("k-1234567") && !journal.contains("t-abcdefgh"));
        let error = entry.resolve(&vars(&[("KEY", "k")])).unwrap_err();
        assert!(
            error == "api: headers, variable missing on this machine",
            "{error}"
        );
        assert_eq!(entry.missing(&vars(&[("KEY", "k")])), ["TOKEN"]);
        // Not a variable: kept as written.
        let plain = Entry::parse("p", &json!({ "url": "https://h/${not a var}/$X" })).unwrap();
        assert_eq!(
            plain.resolve(&HashMap::new()).unwrap().url.as_deref(),
            Some("https://h/${not a var}/$X")
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_stdio_command_from_variables_is_masked_in_the_journal() {
        let entry = Entry::parse(
            "gh",
            &json!({ "command": "srv", "args": ["--token", "${GH}", "--api-key=sk-live-0123456789"], "env": { "GITHUB_TOKEN": "${GH}" } }),
        )
        .unwrap();
        let spec = entry
            .resolve(&vars(&[("GH", "ghp_secret_value_1")]))
            .unwrap();
        assert_eq!(spec.command.as_ref().unwrap()[2], "ghp_secret_value_1");
        assert_eq!(
            spec.env,
            [("GITHUB_TOKEN".into(), "ghp_secret_value_1".into())]
        );
        let journal = spec.journal();
        assert_eq!(
            journal["command"],
            json!(["srv", "--token", "***", "--api-key=***"])
        );
        assert_eq!(journal["env"], json!(["GITHUB_TOKEN"]));
        assert!(!journal.to_string().contains("ghp_secret_value_1"));
        assert_eq!(
            entry.view().1,
            "srv --token *** --api-key=***",
            "the window never shows a value"
        );
    }
}
