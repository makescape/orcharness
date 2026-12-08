//! One server of the common `mcpServers` format, shared by Claude Code, Cursor and
//! most MCP clients, as `.mcp.json` and the user's `mcp.json` write it:
//!
//! - stdio: `command`, `args` (strings), `env` (strings); `"type": "stdio"` optional;
//! - remote: `url`, `type` (`http`, the default, `streamable-http` or `sse`), `headers`;
//! - `disabled: true` turns a server off (the user's file);
//! - `"termorcharness": {"network": true}` gives a stdio server outbound network: termorcharness's own
//!   key, which other clients ignore. Without it, a stdio server has none.
//! - `"termorcharness": {"unsandboxed": true}` starts a stdio server outside the sandbox,
//!   with the user's own environment: read from the user's `mcp.json` only
//!   ([`Entry::parse_user`]); any other source declaring it is refused.
//!
//! Any string may hold `${VAR}` or `${VAR:-default}`, resolved on the machine of the
//! session when the task opens; a value that came from a variable is a secret.
use serde_json::{Map, Value};
use std::collections::{BTreeSet, HashMap};
use termorcharness_mcp::{redact, ServerSpec, TransportKind};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Kind {
    Stdio {
        command: String,
        args: Vec<String>,
        env: Vec<(String, String)>,
        network: bool,
        unsandboxed: bool,
    },
    Remote {
        transport: TransportKind,
        url: String,
        headers: Vec<(String, String)>,
    },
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
}

fn strings(name: &str, key: &str, value: Option<&Value>) -> Result<Vec<String>, String> {
    match value {
        None | Some(Value::Null) => Ok(Vec::new()),
        Some(Value::Array(items)) => items
            .iter()
            .map(|item| {
                item.as_str()
                    .map(str::to_owned)
                    .ok_or_else(|| format!("{name} : {key} attend des chaînes"))
            })
            .collect(),
        Some(_) => Err(format!("{name} : {key} attend un tableau de chaînes")),
    }
}

fn pairs(name: &str, key: &str, value: Option<&Value>) -> Result<Vec<(String, String)>, String> {
    match value {
        None | Some(Value::Null) => Ok(Vec::new()),
        Some(Value::Object(map)) => map
            .iter()
            .map(|(k, v)| match v.as_str() {
                Some(text) => Ok((k.clone(), text.to_owned())),
                None => Err(format!("{name} : {key}.{k} attend une chaîne")),
            })
            .collect(),
        Some(_) => Err(format!("{name} : {key} attend un objet de chaînes")),
    }
}

impl Entry {
    /// `server`, one value of `mcpServers`, checked; nothing resolved, nothing run.
    /// A server asking to run outside the sandbox is refused: only the user's own
    /// file grants it ([`Entry::parse_user`]).
    pub fn parse(name: &str, server: &Value) -> Result<Self, String> {
        Self::read(name, server, false)
    }

    /// A server of the user's `mcp.json`, the one source that may start it outside the
    /// sandbox (`"termorcharness": {"unsandboxed": true}`).
    pub fn parse_user(name: &str, server: &Value) -> Result<Self, String> {
        Self::read(name, server, true)
    }

    fn read(name: &str, server: &Value, user: bool) -> Result<Self, String> {
        if !termorcharness_mcp::valid_name(name) {
            return Err("nom de serveur invalide (lettres, chiffres, - et _, 64 au plus)".into());
        }
        let object = server
            .as_object()
            .ok_or_else(|| format!("{name} : un objet est attendu"))?;
        let text = |key: &str| object.get(key).and_then(Value::as_str);
        let unsandboxed = object
            .get("termorcharness")
            .and_then(|e| e.get("unsandboxed"))
            .and_then(Value::as_bool)
            == Some(true);
        if unsandboxed && !user {
            return Err(format!(
                "{name} : termorcharness.unsandboxed (hors bac à sable) ne s'accorde que dans le mcp.json de l'utilisateur, écrit par lui-même"
            ));
        }
        let disabled = object.get("disabled").and_then(Value::as_bool) == Some(true);
        let declared_type = text("type");
        let kind = if let Some(command) = text("command") {
            if declared_type.is_some_and(|t| t != "stdio") {
                return Err(format!("{name} : une commande va avec le type stdio"));
            }
            if command.trim().is_empty() {
                return Err(format!("{name} : commande vide"));
            }
            let network = object
                .get("termorcharness")
                .and_then(|e| e.get("network"))
                .and_then(Value::as_bool)
                == Some(true);
            Kind::Stdio {
                command: command.to_owned(),
                args: strings(name, "args", object.get("args"))?,
                env: pairs(name, "env", object.get("env"))?,
                network,
                unsandboxed,
            }
        } else if let Some(url) = text("url") {
            let transport = match declared_type.unwrap_or("http") {
                "http" | "streamable-http" | "streamableHttp" => TransportKind::StreamableHttp,
                "sse" => TransportKind::Sse,
                _ => return Err(format!("{name} : type inconnu")),
            };
            Kind::Remote {
                transport,
                url: url.to_owned(),
                headers: pairs(name, "headers", object.get("headers"))?,
            }
        } else {
            return Err(format!(
                "{name} : command (stdio) ou url (http, sse) attendu"
            ));
        };
        Ok(Self {
            name: name.to_owned(),
            kind,
            disabled,
            line: None,
        })
    }

    /// Every string of the server that may hold a variable.
    fn texts(&self) -> Vec<&str> {
        match &self.kind {
            Kind::Stdio {
                command, args, env, ..
            } => std::iter::once(command.as_str())
                .chain(args.iter().map(String::as_str))
                .chain(env.iter().map(|(_, v)| v.as_str()))
                .collect(),
            Kind::Remote { url, headers, .. } => std::iter::once(url.as_str())
                .chain(headers.iter().map(|(_, v)| v.as_str()))
                .collect(),
        }
    }

    /// The variables it reads, each once; those with a default are included.
    pub fn variables(&self) -> Vec<String> {
        let mut names = BTreeSet::new();
        for text in self.texts() {
            for reference in references(text) {
                names.insert(reference.name.to_owned());
            }
        }
        names.into_iter().collect()
    }

    /// Variables it needs that `found` lacks, and that have no default.
    pub fn missing(&self, found: &HashMap<String, String>) -> Vec<String> {
        let mut names = BTreeSet::new();
        for text in self.texts() {
            for reference in references(text) {
                if reference.default.is_none() && !found.contains_key(reference.name) {
                    names.insert(reference.name.to_owned());
                }
            }
        }
        names.into_iter().collect()
    }

    /// The server as `termorcharness-mcp` reaches it, its variables taken from `found`.
    pub fn resolve(&self, found: &HashMap<String, String>) -> Result<ServerSpec, String> {
        self.spec(found).map_err(|e| match self.line {
            Some(line) => format!("ligne {line} : {e}"),
            None => e,
        })
    }

    fn spec(&self, found: &HashMap<String, String>) -> Result<ServerSpec, String> {
        let mut secrets = Vec::new();
        let mut expand =
            |field: &str, text: &str| expand(&self.name, field, text, found, &mut secrets);
        let mut spec = match &self.kind {
            Kind::Stdio {
                command,
                args,
                env,
                network,
                unsandboxed,
            } => {
                let mut argv = vec![expand("command", command)?];
                for arg in args {
                    argv.push(expand("args", arg)?);
                }
                let env = env
                    .iter()
                    .map(|(k, v)| Ok((k.clone(), expand("env", v)?)))
                    .collect::<Result<Vec<_>, String>>()?;
                let mut spec = ServerSpec::stdio(&self.name, argv, *network)?.with_env(env)?;
                spec.unsandboxed = *unsandboxed;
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
        let given = spec.headers.iter().chain(&spec.env).map(|(_, value)| value);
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

    pub fn network(&self) -> bool {
        matches!(self.kind, Kind::Stdio { network: true, .. })
    }

    pub fn unsandboxed(&self) -> bool {
        matches!(
            self.kind,
            Kind::Stdio {
                unsandboxed: true,
                ..
            }
        )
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
        "JSON illisible ligne {}, colonne {}",
        error.line(),
        error.column()
    )
}

/// The JSON of a server added from the window: `config` checked as a declaration,
/// with `disabled` dropped (an added server is on).
pub fn added(name: &str, config: &Value) -> Result<Value, String> {
    Entry::parse(name, config)?;
    let mut object: Map<String, Value> = config.as_object().cloned().unwrap_or_default();
    object.remove("disabled");
    Ok(Value::Object(object))
}

struct Reference<'a> {
    name: &'a str,
    default: Option<&'a str>,
    /// Byte range of `${…}` in the text.
    start: usize,
    end: usize,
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
                    "{server} : {field}, variable absente sur cette machine"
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
        assert!(!stdio.network());
        let net = Entry::parse(
            "fetch",
            &json!({ "type": "stdio", "command": "uvx", "termorcharness": { "network": true } }),
        )
        .unwrap();
        assert!(net.network());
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
            reason.contains("identifiants") && !reason.contains("hunter2pass"),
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
            error == "api : headers, variable absente sur cette machine",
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
