//! The MCP servers of an extension: read from its declaration, shown to the user as written,
//! then started from the accepted copy and from nowhere else. A cloned project may hold a file
//! of the same name as the one a server runs: its folder is never where the server works, and a
//! path that would leave the copy starts nothing.
use super::format::{Why, DATAS, ROOTS};
use crate::harness::mcp_servers::{Entry, Kind as Reached, Syntax};
use crate::harness::shown;
use crate::harness::systems::Snapshot;
use orcharness_kernel_mcp::{redact, TransportKind};
use serde_json::{Map, Value};
use std::collections::BTreeSet;
use std::path::{Component, Path, PathBuf};

const SCHEMAS: &str = "https://agent-plugins.org/schemas/";
/// Programs that fetch code when they start, from a registry or an address: the fingerprint of
/// the extension says nothing of it.
const FETCHERS: [&str; 13] = [
    "npx", "bunx", "pnpx", "pnpm", "npm", "yarn", "bun", "deno", "uvx", "uv", "pipx", "go", "cargo",
];
const CONTAINERS: [&str; 3] = ["docker", "podman", "nerdctl"];

/// Why a server may run code, or reach a service, that the fingerprint does not cover.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Unpinned {
    /// Its program fetches packages when it starts.
    Fetched,
    /// A container image.
    Container,
    /// It runs elsewhere.
    Remote,
    /// It uses what is in the data folder, which it can write.
    Data,
}

/// A server as an extension declares it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::harness) struct Server {
    /// The final name: `ext_{extension}_{own}`.
    pub name: String,
    pub kind: Kind,
    /// Its variables are those of the machine (`${NAME}`), as in Claude Code. Agent Plugins
    /// leaves such a text as it is.
    pub reads_variables: bool,
}

/// What it runs or reaches, as written.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::harness) enum Kind {
    Stdio {
        command: String,
        args: Vec<String>,
        env: Vec<(String, String)>,
        cwd: Option<String>,
    },
    Remote {
        transport: TransportKind,
        url: String,
        headers: Vec<(String, String)>,
    },
}

/// Where a server is started from, all absolute and resolved.
#[derive(Debug, Clone, Copy)]
pub(super) struct Places<'a> {
    pub root: &'a Path,
    pub data: &'a Path,
}

type Declared = Vec<(String, Value)>;
type Refused = (Why, String);

/// `mcpServers` of `.mcp.json`, or the whole file where it has no such field.
pub(super) fn claude_code(fields: &Map<String, Value>) -> Result<Declared, String> {
    let servers = match fields.get("mcpServers") {
        Some(Value::Object(servers)) => servers,
        Some(_) => return Err("mcpServers is not an object".into()),
        None => fields,
    };
    Ok(servers
        .iter()
        .map(|(name, server)| (name.clone(), server.clone()))
        .collect())
}

/// `mcp.json` of the version `plugin.json` names.
pub(super) fn agent_plugins(
    fields: &Map<String, Value>,
    version: &str,
) -> Result<Declared, String> {
    let expected = format!("{SCHEMAS}{version}/mcp.schema.json");
    if fields.get("$schema").and_then(Value::as_str) != Some(expected.as_str()) {
        return Err(format!(
            "its $schema is not that of its manifest, {expected}"
        ));
    }
    if let Some(other) = fields
        .keys()
        .find(|key| !["$schema", "mcpServers"].contains(&key.as_str()))
    {
        return Err(format!(
            "the field \"{}\" is not one of Agent Plugins",
            shown::text(other)
        ));
    }
    match fields.get("mcpServers") {
        Some(Value::Object(servers)) => Ok(servers
            .iter()
            .map(|(name, server)| (name.clone(), server.clone()))
            .collect()),
        _ => Err("mcpServers is not an object".into()),
    }
}

fn bad(reason: impl Into<String>) -> Refused {
    (Why::Declaration, reason.into())
}

fn outside(what: &str) -> Refused {
    (Why::Outside, format!("{what} leaves the extension"))
}

fn words(text: &str) -> impl Iterator<Item = &str> {
    text.split(|c: char| c.is_whitespace() || "\"'`;&|=(),<>".contains(c))
        .filter(|word| !word.is_empty())
}

fn base_name(word: &str) -> &str {
    let name = word.rsplit('/').next().unwrap_or(word);
    name.strip_suffix(".exe").unwrap_or(name)
}

/// `path` without `.` nor `..`, by its text alone.
fn plain(path: &Path) -> PathBuf {
    let mut plain = PathBuf::new();
    for part in path.components() {
        match part {
            Component::ParentDir => {
                plain.pop();
            }
            Component::CurDir => {}
            part => plain.push(part),
        }
    }
    plain
}

impl Server {
    /// The server `own` of a declaration, checked against the files of the package: what it
    /// runs of them is there, and nothing it names is outside. `agent`: Agent Plugins, whose
    /// entries are closed.
    pub fn read(
        own: &str,
        server: &Value,
        agent: bool,
        snapshot: &Snapshot,
    ) -> Result<Self, Refused> {
        let object = server
            .as_object()
            .ok_or_else(|| bad("an object is expected"))?;
        let text = |key: &str| match object.get(key) {
            None | Some(Value::Null) => Ok(None),
            Some(Value::String(text)) => Ok(Some(text.clone())),
            Some(_) => Err(bad(format!("{key} expects a string"))),
        };
        let pairs = |key: &str| match object.get(key) {
            None | Some(Value::Null) => Ok(Vec::new()),
            Some(Value::Object(map)) => map
                .iter()
                .map(|(name, value)| {
                    let value = value
                        .as_str()
                        .ok_or_else(|| bad(format!("{key} expects strings")))?;
                    Ok((name.clone(), value.to_owned()))
                })
                .collect(),
            Some(_) => Err(bad(format!("{key} expects an object of strings"))),
        };
        let kind = text("type")?;
        if agent {
            let fields: &[&str] = match kind.as_deref() {
                Some("stdio") => &["type", "command", "args", "env", "cwd", "extensions"],
                Some("streamable-http" | "sse") => &["type", "url", "headers", "extensions"],
                _ => return Err(bad("type is stdio, streamable-http or sse")),
            };
            if let Some(other) = object.keys().find(|key| !fields.contains(&key.as_str())) {
                return Err(bad(format!(
                    "the field \"{}\" does not go with its type",
                    shown::text(other)
                )));
            }
        }
        if object.contains_key("headersHelper") {
            return Err(bad(
                "its headers come from a program (headersHelper), which is not run",
            ));
        }
        let read = match (text("command")?, text("url")?) {
            (Some(command), None) if matches!(kind.as_deref(), None | Some("stdio")) => {
                let args = match object.get("args") {
                    None | Some(Value::Null) => Vec::new(),
                    Some(Value::Array(items)) => items
                        .iter()
                        .map(|item| item.as_str().map(str::to_owned))
                        .collect::<Option<_>>()
                        .ok_or_else(|| bad("args expects strings"))?,
                    Some(_) => return Err(bad("args expects an array of strings")),
                };
                Kind::Stdio {
                    command,
                    args,
                    env: pairs("env")?,
                    cwd: text("cwd")?,
                }
            }
            (None, Some(url)) => Kind::Remote {
                transport: match kind.as_deref() {
                    None | Some("http" | "streamable-http" | "streamableHttp") => {
                        TransportKind::StreamableHttp
                    }
                    Some("sse") => TransportKind::Sse,
                    Some(_) => return Err(bad("its type does not go with an address")),
                },
                url,
                headers: pairs("headers")?,
            },
            _ => {
                return Err(bad(
                    "command, for a program, or url, for a service, is expected",
                ))
            }
        };
        let server = Self {
            name: own.to_owned(),
            kind: read,
            reads_variables: !agent,
        };
        server.check(agent, snapshot)?;
        Ok(server)
    }

    fn texts(&self) -> Vec<&str> {
        match &self.kind {
            Kind::Stdio {
                command,
                args,
                env,
                cwd,
            } => std::iter::once(command)
                .chain(args)
                .chain(env.iter().map(|(_, value)| value))
                .chain(cwd)
                .map(String::as_str)
                .collect(),
            Kind::Remote { url, headers, .. } => std::iter::once(url)
                .chain(headers.iter().map(|(_, value)| value))
                .map(String::as_str)
                .collect(),
        }
    }

    fn check(&self, agent: bool, snapshot: &Snapshot) -> Result<(), Refused> {
        if self
            .texts()
            .iter()
            .any(|text| text.contains("${user_config."))
        {
            let reason = "it needs a value Claude Code asks its user for (userConfig)";
            return Err((Why::UserConfig, reason.into()));
        }
        if let Some(value) = self
            .variables()
            .iter()
            .find(|name| name.starts_with("CLAUDE_"))
        {
            let reason = format!("it reads {value}, which only Claude Code gives");
            return Err((Why::ClientValue, reason));
        }
        match &self.kind {
            Kind::Remote { url, .. } => check_address(url),
            Kind::Stdio { command, env, .. } => {
                if command.trim().is_empty() {
                    return Err(bad("an empty command"));
                }
                let relative = command.contains('/') && !command.starts_with("./");
                if agent && (relative || command.contains(char::is_whitespace)) {
                    return Err(bad(
                        "the command is one name, or a path that starts with ./",
                    ));
                }
                let reserved = |name: &String| {
                    ROOTS.contains(&name.as_str()) || DATAS.contains(&name.as_str())
                };
                if env.iter().any(|(name, _)| reserved(name)) {
                    return Err(bad(
                        "its variables may not hold those of the extension's folders",
                    ));
                }
                // Any two folders tell whether a path leaves them; the real ones do at each start.
                let places = Places {
                    root: Path::new("/extension/root"),
                    data: Path::new("/extension/data"),
                };
                let started = self.stdio(places)?;
                let file = |path: &Path| {
                    let path = path.strip_prefix(places.root).ok()?;
                    Some(path.to_string_lossy().replace('\\', "/"))
                };
                if let Some(program) = file(Path::new(&started.command)) {
                    if !snapshot.contains(&program) {
                        let reason = format!(
                            "its program {} is not in the extension",
                            shown::text(&program)
                        );
                        return Err((Why::Outside, reason));
                    }
                    if cfg!(unix) && !snapshot.executable(&program) {
                        let reason = format!(
                            "its program {} is not marked executable",
                            shown::text(&program)
                        );
                        return Err(bad(reason));
                    }
                }
                if let Some(folder) = file(&started.cwd).filter(|folder| !folder.is_empty()) {
                    let prefix = format!("{folder}/");
                    if !snapshot.files().any(|(path, _)| path.starts_with(&prefix)) {
                        let reason = format!(
                            "its folder {} is not in the extension",
                            shown::text(&folder)
                        );
                        return Err((Why::Outside, reason));
                    }
                }
                Ok(())
            }
        }
    }

    /// The variables of the machine it reads, by name.
    pub fn variables(&self) -> Vec<String> {
        if !self.reads_variables {
            return Vec::new();
        }
        let own = |name: &String| ROOTS.contains(&name.as_str()) || DATAS.contains(&name.as_str());
        let names: BTreeSet<String> = self
            .texts()
            .into_iter()
            .flat_map(crate::harness::mcp_servers::variable_names)
            .filter(|name| !own(name))
            .collect();
        names.into_iter().collect()
    }

    /// Why the fingerprint does not cover all it runs or reaches.
    pub fn unpinned(&self) -> Vec<Unpinned> {
        let mut found = BTreeSet::new();
        match &self.kind {
            Kind::Remote { .. } => {
                found.insert(Unpinned::Remote);
            }
            Kind::Stdio { command, args, .. } => {
                let named: Vec<&str> = std::iter::once(command.as_str())
                    .chain(args.iter().map(String::as_str))
                    .flat_map(words)
                    .collect();
                // Beside a shell, whose text is a command too, only the program itself counts.
                let shell =
                    ["sh", "bash", "zsh", "dash", "fish", "env"].contains(&base_name(command));
                let programs = if shell {
                    &named[..]
                } else {
                    &named[..named.len().min(1)]
                };
                let runs =
                    |known: &[&str]| programs.iter().any(|word| known.contains(&base_name(word)));
                if runs(&FETCHERS) || named.iter().any(|word| word.contains("://")) {
                    found.insert(Unpinned::Fetched);
                }
                if runs(&CONTAINERS) {
                    found.insert(Unpinned::Container);
                }
                if self.texts().iter().any(|text| {
                    DATAS
                        .iter()
                        .any(|name| text.contains(&format!("${{{name}}}")))
                }) {
                    found.insert(Unpinned::Data);
                }
            }
        }
        found.into_iter().collect()
    }

    /// What it needs that is not in the package, when a program of the package declares it: no
    /// package manager is run for an extension.
    pub fn packages(&self, snapshot: &Snapshot) -> Option<String> {
        let Kind::Stdio { command, .. } = &self.kind else {
            return None;
        };
        let program = base_name(command);
        if ["node", "tsx", "ts-node"].contains(&program) {
            let needs = snapshot.text("package.json").ok().and_then(|text| {
                let fields: Value = serde_json::from_str(text).ok()?;
                Some(!fields["dependencies"].as_object()?.is_empty())
            });
            let there = snapshot
                .files()
                .any(|(path, _)| path.starts_with("node_modules/"));
            if needs == Some(true) && !there {
                return Some("package.json names npm packages that are not in the extension and are not installed: it may fail to start".into());
            }
        }
        if program.starts_with("python")
            && ["requirements.txt", "pyproject.toml"]
                .iter()
                .any(|file| snapshot.contains(file))
        {
            return Some(
                "it may need Python packages that are not in the extension and are not installed"
                    .into(),
            );
        }
        None
    }

    /// `text` with the folders of the extension in place of their variables.
    fn placed(text: &str, places: Places<'_>) -> String {
        let mut out = String::with_capacity(text.len());
        let mut rest = text;
        while let Some(at) = rest.find("${") {
            out.push_str(&rest[..at]);
            let tail = &rest[at..];
            let known = |names: &[&str]| {
                names
                    .iter()
                    .find_map(|name| tail[2..].strip_prefix(name)?.strip_prefix('}'))
            };
            let (folder, after) = match (known(&ROOTS), known(&DATAS)) {
                (Some(after), _) => (places.root, after),
                (_, Some(after)) => (places.data, after),
                _ => {
                    out.push_str("${");
                    rest = &tail[2..];
                    continue;
                }
            };
            out.push_str(&folder.to_string_lossy());
            rest = after;
        }
        out.push_str(rest);
        out
    }

    /// The command as it starts: absolute wherever it names a file of the extension.
    fn stdio(&self, places: Places<'_>) -> Result<Started, Refused> {
        let Kind::Stdio {
            command,
            args,
            env,
            cwd,
        } = &self.kind
        else {
            return Err(bad("a service has no command"));
        };
        let within = |path: &Path| path.starts_with(places.root) || path.starts_with(places.data);
        let cwd = match cwd.as_deref().filter(|cwd| !cwd.is_empty()) {
            None => places.root.to_path_buf(),
            Some(cwd) => plain(&places.root.join(Self::placed(cwd, places))),
        };
        if !within(&cwd) {
            return Err(outside("its working folder"));
        }
        let mut command = Self::placed(command, places);
        if command.contains('/') || command.contains('\\') {
            let path = plain(&places.root.join(&command));
            // In the data folder, it is a program the server put there itself.
            if !path.starts_with(places.root) {
                return Err(outside("its program"));
            }
            command = path.to_string_lossy().into_owned();
        }
        let args: Vec<String> = args.iter().map(|arg| Self::placed(arg, places)).collect();
        for arg in &args {
            let climbs = |word: &&str| {
                !word.contains("://")
                    && (word.starts_with("./") || word.split('/').any(|part| part == ".."))
            };
            if let Some(word) = words(arg).find(climbs) {
                if !within(&plain(&cwd.join(word))) {
                    return Err(outside("one of its arguments"));
                }
            }
        }
        let env = env
            .iter()
            .map(|(name, value)| (name.clone(), Self::placed(value, places)))
            .collect();
        Ok(Started {
            command,
            args,
            env,
            cwd,
        })
    }

    /// Its program, then each of its arguments, as they start.
    pub(super) fn argv(&self, places: Places<'_>) -> Result<(String, Vec<String>), String> {
        let started = self.stdio(places).map_err(|(_, reason)| reason)?;
        Ok((started.command, started.args))
    }

    /// The entry the servers of a session are made from, its paths those of the copy.
    pub(super) fn entry(&self, places: Places<'_>) -> Result<Entry, String> {
        let kind = match &self.kind {
            Kind::Stdio { .. } => {
                let started = self.stdio(places).map_err(|(_, reason)| reason)?;
                Reached::Stdio {
                    command: started.command,
                    args: started.args,
                    env: started.env,
                    cwd: Some(started.cwd.to_string_lossy().into_owned()),
                }
            }
            Kind::Remote {
                transport,
                url,
                headers,
            } => Reached::Remote {
                transport: *transport,
                url: url.clone(),
                headers: headers.clone(),
            },
        };
        let syntax = match self.reads_variables {
            true => Syntax::Variables,
            false => Syntax::Literal,
        };
        Ok(Entry::of(&self.name, kind, syntax))
    }
}

struct Started {
    command: String,
    args: Vec<String>,
    env: Vec<(String, String)>,
    cwd: PathBuf,
}

/// `https`, or `http` to this very machine, with nobody's name in the address.
fn check_address(url: &str) -> Result<(), Refused> {
    let (scheme, rest) = url.split_once("://").unwrap_or(("", url));
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    if authority.contains('@') {
        return Err(bad("its address holds a user name or a password"));
    }
    let host = match authority.strip_prefix('[') {
        Some(rest) => rest.split(']').next().unwrap_or_default(),
        None => authority.split(':').next().unwrap_or_default(),
    };
    let own = host == "localhost"
        || host
            .parse::<std::net::IpAddr>()
            .is_ok_and(|ip| ip.is_loopback());
    match scheme {
        "https" if !host.is_empty() => Ok(()),
        "http" if own => Ok(()),
        // Wholly a variable: judged once it has a value, by what connects.
        _ if url.starts_with("${") => Ok(()),
        _ => Err(bad("its address is not https")),
    }
}

/// The host of `url` as written, for the user.
pub(super) fn host(url: &str) -> String {
    let rest = url.split_once("://").map_or(url, |(_, rest)| rest);
    shown::text(rest.split(['/', '?', '#']).next().unwrap_or(rest))
}

/// `argv` as the user reads it: whole, on one line each, a token it holds masked.
pub(super) fn command_shown(command: &str, args: &[String]) -> Vec<String> {
    let argv: Vec<String> = std::iter::once(command.to_owned())
        .chain(args.iter().cloned())
        .collect();
    redact::command(&argv, &[])
        .iter()
        .map(|word| shown::text(word))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::super::corpus;
    use super::*;
    use serde_json::json;

    fn snapshot() -> Snapshot {
        corpus::snapshot(&[
            ("server.js", ""),
            ("sub/x.js", ""),
            ("+bin/server", "#!/bin/sh\n"),
            ("bin/plain", ""),
        ])
    }

    fn read(server: Value) -> Result<Server, Why> {
        Server::read("s", &server, false, &snapshot()).map_err(|(why, _)| why)
    }

    fn started(server: Value) -> Started {
        let places = Places {
            root: Path::new("/copy"),
            data: Path::new("/data"),
        };
        read(server)
            .unwrap()
            .stdio(places)
            .map_err(|(_, reason)| reason)
            .unwrap()
    }

    #[test]
    fn a_server_starts_in_the_copy_with_its_own_paths() {
        let run = started(json!({"command": "node", "args": ["./server.js"]}));
        assert_eq!(
            (run.command.as_str(), run.cwd.as_path()),
            ("node", Path::new("/copy"))
        );
        assert_eq!(run.args, ["./server.js"]);
        for command in [
            "./bin/server",
            "bin/server",
            "${CLAUDE_PLUGIN_ROOT}/bin/server",
            "./sub/../bin/server",
        ] {
            assert_eq!(
                started(json!({ "command": command })).command,
                "/copy/bin/server",
                "{command}"
            );
        }
        let run = started(json!({
            "command": "node",
            "args": ["${PLUGIN_ROOT}/server.js", "--dir=../", "${OTHER}", "https://a/../b"],
            "env": {"NODE_PATH": "${CLAUDE_PLUGIN_DATA}/node_modules:${HOME}"},
            "cwd": "./sub",
        }));
        assert_eq!(run.args[0], "/copy/server.js");
        assert_eq!(run.args[2], "${OTHER}");
        assert_eq!(run.env[0].1, "/data/node_modules:${HOME}");
        assert_eq!(run.cwd, Path::new("/copy/sub"));
        assert_eq!(
            started(json!({"command": "x", "cwd": "${PLUGIN_DATA}/a"})).cwd,
            Path::new("/data/a")
        );
    }

    #[test]
    fn a_path_that_leaves_the_copy_is_refused_when_it_is_read() {
        for server in [
            json!({"command": "../server"}),
            json!({"command": "/usr/bin/env", "args": ["node"]}),
            json!({"command": "${PLUGIN_ROOT}/../server"}),
            json!({"command": "${PLUGIN_DATA}/server"}),
            json!({"command": "./missing"}),
            json!({"command": "node", "args": ["../server.js"]}),
            json!({"command": "node", "args": ["--require=./../../x.js"]}),
            json!({"command": "node", "args": ["${PLUGIN_ROOT}/../x.js"]}),
            json!({"command": "sh", "args": ["-c", "cd .. && node server.js"]}),
            json!({"command": "node", "cwd": "../"}),
            json!({"command": "node", "cwd": "/tmp"}),
            json!({"command": "node", "cwd": "./missing"}),
            json!({"command": "node", "cwd": "~/x"}),
        ] {
            assert_eq!(read(server.clone()), Err(Why::Outside), "{server}");
        }
        #[cfg(unix)]
        assert_eq!(
            read(json!({"command": "./bin/plain"})),
            Err(Why::Declaration)
        );
    }

    #[test]
    fn what_only_claude_code_gives_leaves_a_server_out() {
        for (server, why) in [
            (
                json!({"command": "node", "args": ["${CLAUDE_PROJECT_DIR}/x"]}),
                Why::ClientValue,
            ),
            (
                json!({"command": "node", "env": {"T": "${user_config.token}"}}),
                Why::UserConfig,
            ),
            (
                json!({"url": "https://a.test", "headersHelper": "./x"}),
                Why::Declaration,
            ),
            (json!({"url": "http://a.test/mcp"}), Why::Declaration),
            (
                json!({"url": "https://user:pass@a.test/mcp"}),
                Why::Declaration,
            ),
            (
                json!({"command": "node", "env": {"PLUGIN_ROOT": "/x"}}),
                Why::Declaration,
            ),
            (json!({"command": "node", "args": "x"}), Why::Declaration),
            (json!({"command": ""}), Why::Declaration),
            (
                json!({"command": "x", "url": "https://a.test"}),
                Why::Declaration,
            ),
            (json!("x"), Why::Declaration),
        ] {
            assert_eq!(read(server.clone()), Err(why), "{server}");
        }
        for url in [
            "https://a.test/mcp",
            "http://localhost:3000/mcp",
            "http://[::1]:3000/",
            "${API}/mcp",
        ] {
            read(json!({ "url": url })).unwrap();
        }
    }

    #[test]
    fn an_entry_of_agent_plugins_is_closed_and_reads_no_variable() {
        let read = |server: Value| Server::read("s", &server, true, &snapshot());
        let literal =
            read(json!({"type": "stdio", "command": "node", "args": ["${TOKEN}"]})).unwrap();
        assert!(literal.variables().is_empty());
        for server in [
            json!({"command": "node"}),
            json!({"type": "stdio", "command": "node", "disabled": true}),
            json!({"type": "stdio", "command": "bin/server"}),
            json!({"type": "stdio", "command": "${PLUGIN_ROOT}/bin/server"}),
            json!({"type": "http", "url": "https://a.test"}),
        ] {
            assert!(read(server.clone()).is_err(), "{server}");
        }
    }

    #[test]
    fn code_outside_the_fingerprint_is_told() {
        let told = |server: Value| read(server).unwrap().unpinned();
        assert_eq!(
            told(json!({"command": "node", "args": ["./server.js"]})),
            []
        );
        assert_eq!(
            told(json!({"command": "npx", "args": ["-y", "pack"]})),
            [Unpinned::Fetched]
        );
        assert_eq!(
            told(json!({"command": "sh", "args": ["-c", "exec npx pack"]})),
            [Unpinned::Fetched]
        );
        assert_eq!(
            told(json!({"command": "docker", "args": ["run", "image"]})),
            [Unpinned::Container]
        );
        assert_eq!(told(json!({"url": "https://a.test"})), [Unpinned::Remote]);
        let data =
            json!({"command": "node", "env": {"NODE_PATH": "${CLAUDE_PLUGIN_DATA}/node_modules"}});
        assert_eq!(told(data), [Unpinned::Data]);
        // A word that is only data to its program is not a program.
        assert_eq!(
            told(json!({"command": "node", "args": ["./server.js", "docker"]})),
            []
        );
    }

    #[test]
    fn missing_packages_are_told_before_the_server_fails() {
        let node = json!({"command": "node", "args": ["./server.js"]});
        let package = r#"{"dependencies":{"@modelcontextprotocol/sdk":"1"}}"#;
        let bare = corpus::snapshot(&[("server.js", ""), ("package.json", package)]);
        let server = Server::read("s", &node, false, &bare).ok().unwrap();
        assert!(server.packages(&bare).unwrap().contains("npm packages"));
        let whole = corpus::snapshot(&[
            ("server.js", ""),
            ("package.json", package),
            ("node_modules/a/x.js", ""),
        ]);
        assert_eq!(server.packages(&whole), None);
    }
}
