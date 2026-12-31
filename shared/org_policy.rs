//! The rules an organization sets on this machine: how their file is read, and the one function
//! that decides whether a turn may start. Compiled into the Kernel, into Orcharness Bash and into
//! orcli, which only checks a file: the three then say the same of the same bytes, as
//! `rpc/policy/cases.json` proves.
//!
//! The file belongs to the administrator, at a place no variable, option or setting moves. It is
//! read once when an engine starts, then compared before every turn: a rule never changes under a
//! running turn, and none is applied half way. What cannot be read closes everything rather than
//! nothing.
use orcharness_rpc::policy::{
    PolicyAudit, PolicyEngine, PolicyMode, PolicyNetwork, PolicyOff, PolicyProblem, PolicyRules,
    PolicyServer, PolicyState, PolicyView,
};
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fmt;
use std::path::{Path, PathBuf};

/// The one version of the file this build reads.
const SCHEMA: u64 = 1;
const MAX_BYTES: u64 = 64 * 1024;
/// Where the administrator puts it.
pub const PATH: &str = if cfg!(target_os = "macos") {
    "/Library/Application Support/Inser/policy.json"
} else {
    "/etc/inser/policy.json"
};
const KEYS: [&str; 10] = [
    "schema",
    "organization",
    "engines",
    "maxMode",
    "network",
    "hostCommands",
    "mcp",
    "remote",
    "updates",
    "audit",
];
/// Days the audit log is kept: by default, at least and at most.
const RETENTION: (u32, u32, u32) = (365, 30, 1095);

/// Where the rules are read, and whose they must be: `root`, from the root of the disk. The tests
/// name their own folder here, by a value and never by the environment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Source {
    path: PathBuf,
    owner: u32,
    /// The highest folder that is checked.
    top: PathBuf,
}

impl Source {
    /// The administrator's file. None on Windows, where no rule is read yet.
    pub fn system() -> Option<Self> {
        cfg!(unix).then(|| Self {
            path: PATH.into(),
            owner: 0,
            top: "/".into(),
        })
    }

    /// `path`, owned by `owner` as every folder from `top` down to it: for the tests, which cannot
    /// give a file to `root`, and for a check of a file that is not installed yet.
    pub fn at(path: PathBuf, top: PathBuf, owner: u32) -> Self {
        Self { path, owner, top }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}

/// An MCP server as the rules describe it, the values of its variables included.
#[derive(Clone, PartialEq, Eq)]
pub struct Server {
    pub reached: Reached,
    pub environment: Vec<(String, String)>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Reached {
    Command(Vec<String>),
    Url(String),
}

impl fmt::Debug for Server {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Server({:?})", self.view())
    }
}

impl Server {
    fn view(&self) -> PolicyServer {
        let (command, url) = match &self.reached {
            Reached::Command(command) => (Some(command.clone()), None),
            Reached::Url(url) => (None, Some(url.clone())),
        };
        PolicyServer {
            command,
            url,
            environment: self
                .environment
                .iter()
                .map(|(name, _)| name.clone())
                .collect(),
        }
    }
}

/// The rules of a usable file. `None`: the file leaves that choice to the user.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rules {
    pub organization: String,
    pub engines: Option<Vec<PolicyEngine>>,
    pub max_mode: Option<PolicyMode>,
    pub network: PolicyNetwork,
    /// Docker, commands outside the sandbox and the user's hooks may run.
    pub host_commands: bool,
    pub mcp: Option<BTreeMap<String, Server>>,
    /// Days the audit log is kept, when there is one.
    pub audit: Option<u32>,
    view: PolicyRules,
}

/// What a file gave.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Read {
    /// There is none.
    None,
    /// `None` of the digest: not even its bytes could be read.
    Invalid(Option<String>, PolicyProblem),
    Applied(String, Box<Rules>),
}

/// How an engine is paid, as the engine itself says it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Connection {
    /// The login of an account.
    Account,
    /// A key of the provider's own API.
    Api,
    Openrouter,
    /// Anything else, or an engine that does not say: no rule allows it.
    Other,
}

impl Connection {
    /// As the audit log writes it.
    pub fn name(self) -> &'static str {
        match self {
            Self::Account => "account",
            Self::Api => "api",
            Self::Openrouter => "openrouter",
            Self::Other => "other",
        }
    }
}

/// What a turn would really run with.
#[derive(Debug, Clone, Copy)]
pub struct Start<'a> {
    /// Its id: `claude`, `codex`…
    pub engine: &'a str,
    pub connection: Connection,
    pub mode: PolicyMode,
    /// What is missing of the sandbox that Plan and Auto promise (`engine.sandbox=off`,
    /// `sandbox=none`…). `None`: it is whole.
    pub unconfined: Option<&'a str>,
}

/// Why something is refused. Its text is what the client gets: `policy:{key}: ` and one sentence.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Refusal {
    pub key: &'static str,
    pub reason: String,
}

impl fmt::Display for Refusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "policy:{}: {}", self.key, self.reason)
    }
}

impl std::error::Error for Refusal {}

impl Refusal {
    /// The rules are no longer those this process, or the one that started it, read.
    pub fn changed() -> Self {
        Self {
            key: "changed",
            reason: "the organization's rules changed since this engine started. Restart the \
                     engine."
                .into(),
        }
    }

    /// The audit log takes no line, for `why`.
    pub fn audit(why: &str) -> Self {
        Self {
            key: "audit",
            reason: format!("the audit log cannot be written ({why}). No turn can start."),
        }
    }
}

impl From<Refusal> for String {
    fn from(refusal: Refusal) -> Self {
        refusal.to_string()
    }
}

/// `sha256` in lowercase hexadecimal, written by hand: the crates that share this file do not
/// have the same version of `sha2`.
pub fn sha256(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// Why a file or a folder cannot be trusted.
enum Fault {
    Missing,
    Untrusted(String),
}

/// Checks `path` without following a link: a regular file of `source.owner`, nobody else able to
/// write in it, nor in any folder from `source.top` down to it.
#[cfg(unix)]
fn trusted(path: &Path, source: &Source) -> Result<std::fs::Metadata, Fault> {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    let shown = |at: &Path| at.display().to_string();
    let mut folders: Vec<&Path> = path
        .ancestors()
        .skip(1)
        .take_while(|folder| folder.starts_with(&source.top))
        .collect();
    folders.reverse();
    if folders.is_empty() {
        return Err(Fault::Untrusted(format!("{} is out of place", shown(path))));
    }
    let look = |at: &Path, folder: bool| {
        let info = match std::fs::symlink_metadata(at) {
            Ok(info) => info,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Err(Fault::Missing);
            }
            Err(error) => {
                let why = format!("{} cannot be read ({})", shown(at), error.kind());
                return Err(Fault::Untrusted(why));
            }
        };
        let expected = match folder {
            true => info.is_dir(),
            false => info.is_file(),
        };
        let why = if info.file_type().is_symlink() {
            "is a link"
        } else if !expected {
            match folder {
                true => "is not a folder",
                false => "is not a regular file",
            }
        } else if info.uid() != source.owner {
            "does not belong to the administrator"
        } else if info.permissions().mode() & 0o022 != 0 {
            "can be changed by another account"
        } else {
            return Ok(info);
        };
        Err(Fault::Untrusted(format!("{} {why}", shown(at))))
    };
    for folder in folders {
        look(folder, true)?;
    }
    look(path, false)
}

/// The bytes of the file, `None` when there is no file.
#[cfg(unix)]
fn bytes(source: &Source) -> Result<Option<Vec<u8>>, String> {
    use std::io::Read as _;
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
    let seen = match trusted(&source.path, source) {
        Ok(seen) => seen,
        Err(Fault::Missing) => return Ok(None),
        Err(Fault::Untrusted(why)) => return Err(why),
    };
    let failed = |error: std::io::Error| {
        format!(
            "{} cannot be read ({})",
            source.path.display(),
            error.kind()
        )
    };
    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(&source.path)
        .map_err(failed)?;
    let open = file.metadata().map_err(failed)?;
    if (open.dev(), open.ino()) != (seen.dev(), seen.ino()) {
        return Err(format!("{} is being replaced", source.path.display()));
    }
    let mut read = Vec::new();
    file.take(MAX_BYTES + 1)
        .read_to_end(&mut read)
        .map_err(failed)?;
    if read.len() as u64 > MAX_BYTES {
        return Err(format!("{} is over 64 KiB", source.path.display()));
    }
    Ok(Some(read))
}

#[cfg(not(unix))]
fn bytes(_: &Source) -> Result<Option<Vec<u8>>, String> {
    Ok(None)
}

/// Whether the program `path` is the administrator's: what the rules name could otherwise be
/// replaced by the user it is meant to hold.
#[cfg(unix)]
pub fn trusted_program(path: &Path, source: &Source) -> Result<(), String> {
    match trusted(path, source) {
        Ok(_) => Ok(()),
        Err(Fault::Missing) => Err(format!("{} is not there", path.display())),
        Err(Fault::Untrusted(why)) => Err(why),
    }
}

/// See the other one: no rule is read here yet.
#[cfg(not(unix))]
pub fn trusted_program(_: &Path, _: &Source) -> Result<(), String> {
    Err("no program can be checked on this system".into())
}

/// Reads the file of `source`: its state, its rules and the digest of its bytes.
pub fn read(source: &Source) -> Read {
    match bytes(source) {
        Ok(None) => Read::None,
        Ok(Some(bytes)) => {
            let digest = sha256(&bytes);
            match parse(&bytes) {
                Ok(rules) => Read::Applied(digest, Box::new(rules)),
                Err(problem) => Read::Invalid(Some(digest), problem),
            }
        }
        Err(reason) => Read::Invalid(None, problem("file", reason)),
    }
}

fn problem(key: impl Into<String>, reason: impl Into<String>) -> PolicyProblem {
    PolicyProblem {
        key: key.into(),
        reason: reason.into(),
    }
}

/// The value of `key`, which `take` understands, or `expected` said.
fn field<T>(
    file: &Map<String, Value>,
    key: &str,
    expected: &str,
    take: impl FnOnce(&Value) -> Option<T>,
) -> Result<Option<T>, PolicyProblem> {
    match file.get(key) {
        None => Ok(None),
        Some(value) => match take(value) {
            Some(value) => Ok(Some(value)),
            None => Err(problem(key, format!("expected {expected}"))),
        },
    }
}

/// The rules `bytes` hold, or the first key at fault. Nothing is guessed: an unknown key is a
/// rule this version would leave unapplied.
pub fn parse(bytes: &[u8]) -> Result<Rules, PolicyProblem> {
    let read = orcharness_rpc::policy::strict_json(bytes)
        .map_err(|error| problem("file", format!("not JSON: {error}")))?;
    let file = read
        .as_object()
        .ok_or_else(|| problem("file", "expected a JSON object"))?;
    if file.get("schema").and_then(Value::as_u64) != Some(SCHEMA) {
        return Err(problem(
            "schema",
            "expected 1, the version this engine reads",
        ));
    }
    let mut unknown: Vec<&String> = file
        .keys()
        .filter(|key| !KEYS.contains(&key.as_str()))
        .collect();
    unknown.sort();
    if let Some(key) = unknown.first() {
        let shown: String = key.chars().take(64).collect();
        return Err(problem(shown, "this engine does not know this key"));
    }
    let organization = field(
        file,
        "organization",
        "a name of 1 to 100 characters",
        |value| {
            let name = value.as_str()?;
            let fine = !name.trim().is_empty()
                && name.chars().count() <= 100
                && !name.chars().any(char::is_control);
            fine.then(|| name.to_owned())
        },
    )?
    .ok_or_else(|| problem("organization", "expected a name of 1 to 100 characters"))?;
    let known = PolicyEngine::ALL.map(PolicyEngine::name).join(", ");
    let engines = field(file, "engines", &format!("a list among {known}"), |value| {
        let names = value.as_array()?.iter();
        names
            .map(|name| PolicyEngine::parse(name.as_str()?))
            .collect::<Option<Vec<_>>>()
    })?;
    let max_mode = field(file, "maxMode", "plan, auto or full", |value| {
        PolicyMode::parse(value.as_str()?)
    })?;
    let network = field(
        file,
        "network",
        "cards, registries or none",
        |value| match value.as_str()? {
            "cards" => Some(PolicyNetwork::Cards),
            "registries" => Some(PolicyNetwork::Registries),
            "none" => Some(PolicyNetwork::None),
            _ => None,
        },
    )?;
    let host_commands = field(file, "hostCommands", "true or false", Value::as_bool)?;
    let mcp = servers(file)?;
    let off = |key| {
        field(file, key, "off", |value| {
            (value.as_str() == Some("off")).then_some(PolicyOff::Off)
        })
    };
    let (remote, updates) = (off("remote")?, off("updates")?);
    let audit = audit(file)?;
    let rules = Rules {
        view: PolicyRules {
            engines: engines.clone(),
            max_mode,
            network,
            host_commands,
            mcp: mcp.as_ref().map(|servers| {
                let view = |(name, server): (&String, &Server)| (name.clone(), server.view());
                servers.iter().map(view).collect()
            }),
            remote,
            updates,
            audit: audit.map(|retention_days| PolicyAudit { retention_days }),
        },
        organization,
        engines,
        max_mode,
        network: network.unwrap_or(PolicyNetwork::Cards),
        host_commands: host_commands.unwrap_or(true),
        mcp,
        audit,
    };
    contradictions(&rules)?;
    Ok(rules)
}

/// Rules that promise together what no engine could hold.
fn contradictions(rules: &Rules) -> Result<(), PolicyProblem> {
    let restricted = rules.network != PolicyNetwork::Cards;
    let confined = rules.max_mode.is_some_and(|mode| mode < PolicyMode::Full);
    if !confined && (restricted || !rules.host_commands) {
        // Full access has no sandbox, in which alone a rule on commands or network holds.
        return Err(problem(
            "maxMode",
            "must be plan or auto when hostCommands is false or network is registries or none",
        ));
    }
    if !restricted {
        return Ok(());
    }
    if rules.host_commands {
        return Err(problem(
            "hostCommands",
            "must be false when network is registries or none: such a command has its own network",
        ));
    }
    if rules.mcp.is_none() {
        return Err(problem(
            "mcp",
            "must list the servers, even as {}, when network is registries or none: each has its own network",
        ));
    }
    let agent =
        |engine: &PolicyEngine| matches!(engine, PolicyEngine::Grok | PolicyEngine::Opencode);
    match &rules.engines {
        Some(engines) if !engines.iter().any(agent) => Ok(()),
        _ => Err(problem(
            "engines",
            "must list engines without grok nor opencode when network is registries or none: they have their own network",
        )),
    }
}

fn servers(file: &Map<String, Value>) -> Result<Option<BTreeMap<String, Server>>, PolicyProblem> {
    let Some(listed) = file.get("mcp") else {
        return Ok(None);
    };
    let listed = listed
        .as_object()
        .ok_or_else(|| problem("mcp", "expected the servers by name"))?;
    let named = |name: &str| {
        let word = |c: char| c.is_ascii_alphanumeric() || c == '-' || c == '_';
        (1..=64).contains(&name.len()) && name.chars().all(word)
    };
    let mut servers = BTreeMap::new();
    for (name, server) in listed {
        if !named(name) {
            return Err(problem(
                "mcp",
                "a server's name has 1 to 64 letters, digits, - or _",
            ));
        }
        servers.insert(name.clone(), described(&format!("mcp.{name}"), server)?);
    }
    Ok(Some(servers))
}

/// One server of the rules, under the key `at`.
fn described(at: &str, server: &Value) -> Result<Server, PolicyProblem> {
    let server = server
        .as_object()
        .ok_or_else(|| problem(at, "expected command or url"))?;
    let mut unknown: Vec<&String> = server
        .keys()
        .filter(|key| !["command", "url", "environment"].contains(&key.as_str()))
        .collect();
    unknown.sort();
    if let Some(key) = unknown.first() {
        let shown: String = key.chars().take(64).collect();
        let key = format!("{at}.{shown}");
        return Err(problem(key, "this engine does not know this key"));
    }
    let plain = |text: &str| !text.contains('\0');
    let reached = match (server.get("command"), server.get("url")) {
        (Some(command), None) => {
            let words = command.as_array().and_then(|words| {
                let word =
                    |word: &Value| word.as_str().filter(|word| plain(word)).map(str::to_owned);
                words.iter().map(word).collect::<Option<Vec<_>>>()
            });
            // Looked up nowhere: a name alone would be whatever the user's PATH says.
            let whole = |program: &String| {
                let path = Path::new(program);
                program.starts_with('/')
                    && path.file_name().is_some()
                    && !path.components().any(|part| part.as_os_str() == "..")
            };
            words
                .filter(|words| words.first().is_some_and(whole))
                .map(Reached::Command)
                .ok_or_else(|| {
                    problem(
                        format!("{at}.command"),
                        "expected a list that starts with the program's absolute path",
                    )
                })?
        }
        (None, Some(url)) => {
            let address = url.as_str().filter(|url| {
                let host = url
                    .strip_prefix("https://")
                    .or_else(|| url.strip_prefix("http://"));
                host.is_some_and(|host| !host.is_empty() && !host.starts_with('/'))
                    && !url.chars().any(|c| c.is_control() || c == ' ')
            });
            let address = address.ok_or_else(|| {
                problem(
                    format!("{at}.url"),
                    "expected an http:// or https:// address",
                )
            })?;
            Reached::Url(address.to_owned())
        }
        _ => return Err(problem(at, "expected either command or url")),
    };
    let key = format!("{at}.environment");
    let mut environment = Vec::new();
    if let Some(given) = server.get("environment") {
        let name = |name: &str| {
            !name.is_empty()
                && !name.starts_with(|c: char| c.is_ascii_digit())
                && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
        };
        for (variable, value) in given
            .as_object()
            .ok_or_else(|| problem(&*key, "expected variables by name"))?
        {
            match value
                .as_str()
                .filter(|value| name(variable) && plain(value))
            {
                Some(value) => environment.push((variable.clone(), value.to_owned())),
                None => {
                    return Err(problem(
                        key,
                        "expected names of variables, each with a text",
                    ));
                }
            }
        }
    }
    if matches!(reached, Reached::Url(_)) && !environment.is_empty() {
        return Err(problem(key, "a remote server gets no variable"));
    }
    environment.sort();
    Ok(Server {
        reached,
        environment,
    })
}

fn audit(file: &Map<String, Value>) -> Result<Option<u32>, PolicyProblem> {
    let Some(audit) = file.get("audit") else {
        return Ok(None);
    };
    let audit = audit
        .as_object()
        .ok_or_else(|| problem("audit", "expected retentionDays"))?;
    if audit.keys().any(|key| key != "retentionDays") {
        return Err(problem("audit", "expected retentionDays alone"));
    }
    let (usual, least, most) = RETENTION;
    match audit.get("retentionDays") {
        None => Ok(Some(usual)),
        Some(days) => days
            .as_u64()
            .and_then(|days| u32::try_from(days).ok())
            .filter(|days| (least..=most).contains(days))
            .map(Some)
            .ok_or_else(|| {
                problem(
                    "audit.retentionDays",
                    format!("expected {least} to {most} days"),
                )
            }),
    }
}

impl Rules {
    /// The rules as the file says them, the values of the variables aside.
    pub fn view(&self) -> &PolicyRules {
        &self.view
    }

    fn refuse(&self, key: &'static str, value: &str) -> Refusal {
        Refusal {
            key,
            reason: format!("{} does not allow {value}.", self.organization),
        }
    }

    /// Whether a turn may start on `start`. The one decision of every engine: an unknown engine or
    /// connection is refused as soon as `engines` is there.
    pub fn check(&self, start: &Start<'_>) -> Result<(), Refusal> {
        self.check_engine(start.engine, start.connection)?;
        self.check_mode(start.mode)?;
        self.check_confined(start.unconfined)
    }

    /// Whether a session may be in `mode`.
    pub fn check_mode(&self, mode: PolicyMode) -> Result<(), Refusal> {
        match self.max_mode {
            Some(most) if mode > most => Err(self.refuse("maxMode", mode.name())),
            _ => Ok(()),
        }
    }

    /// Whether anything may run with `unconfined` missing of its sandbox: never under a rule that
    /// stops at Plan or Auto, which are nothing without it.
    pub fn check_confined(&self, unconfined: Option<&str>) -> Result<(), Refusal> {
        match (self.max_mode, unconfined) {
            (Some(most), Some(missing)) if most < PolicyMode::Full => {
                Err(self.refuse("maxMode", missing))
            }
            _ => Ok(()),
        }
    }

    /// Whether `engine` may be asked anything at all.
    pub fn check_engine(&self, engine: &str, connection: Connection) -> Result<(), Refusal> {
        let named = match connection {
            Connection::Account => engine.to_owned(),
            Connection::Api => format!("{engine}:api"),
            Connection::Openrouter => format!("{engine}:openrouter"),
            Connection::Other => format!("{engine}:other"),
        };
        match &self.engines {
            Some(engines) if !engines.iter().any(|allowed| allowed.name() == named) => {
                Err(self.refuse("engines", &named))
            }
            _ => Ok(()),
        }
    }

    /// Whether some connection of `engine` is allowed: what can be said before it is known.
    pub fn may_run(&self, engine: &str) -> bool {
        let of = |allowed: &PolicyEngine| allowed.name().split(':').next() == Some(engine);
        self.engines
            .as_ref()
            .is_none_or(|engines| engines.iter().any(of))
    }

    /// Whether a command may reach `host`; `registry`: it is a public package registry.
    pub fn check_host(&self, host: &str, registry: bool) -> Result<(), Refusal> {
        match self.network {
            PolicyNetwork::Cards => Ok(()),
            PolicyNetwork::Registries if registry => Ok(()),
            _ => Err(self.refuse("network", host)),
        }
    }

    /// Whether `what` may go to the web: a page, a search, a request with a credential.
    pub fn check_web(&self, what: &str) -> Result<(), Refusal> {
        match self.network {
            PolicyNetwork::Cards => Ok(()),
            _ => Err(self.refuse("network", what)),
        }
    }

    /// Whether `what` may run outside the sandbox: Docker, a command of the host, a hook.
    pub fn check_host_command(&self, what: &str) -> Result<(), Refusal> {
        match self.host_commands {
            true => Ok(()),
            false => Err(self.refuse("hostCommands", what)),
        }
    }

    /// The server the rules describe under `name`. `Ok(None)`: they say nothing of MCP servers.
    pub fn server(&self, name: &str) -> Result<Option<&Server>, Refusal> {
        match &self.mcp {
            None => Ok(None),
            Some(servers) => match servers.get(name) {
                Some(server) => Ok(Some(server)),
                None => Err(self.refuse("mcp", name)),
            },
        }
    }
}

/// The rules of an engine that runs: those it read when it started, held against the file.
#[derive(Debug)]
pub struct Guard {
    source: Option<Source>,
    loaded: Read,
}

impl Guard {
    /// Reads the rules once, for the life of this process.
    pub fn open(source: Option<Source>) -> Self {
        let loaded = source.as_ref().map_or(Read::None, read);
        Self { source, loaded }
    }

    /// `rules` as if a file held them.
    #[cfg(test)]
    pub fn holding(text: &str) -> Self {
        let rules = parse(text.as_bytes()).unwrap();
        Self {
            source: None,
            loaded: Read::Applied(sha256(text.as_bytes()), Box::new(rules)),
        }
    }

    pub fn source(&self) -> Option<&Source> {
        self.source.as_ref()
    }

    /// The rules read at the start. None without a file, and with one that cannot be used:
    /// [`Self::ready`] then refuses everything.
    pub fn rules(&self) -> Option<&Rules> {
        match &self.loaded {
            Read::Applied(_, rules) => Some(rules),
            _ => None,
        }
    }

    pub fn digest(&self) -> Option<&str> {
        match &self.loaded {
            Read::Applied(digest, _) => Some(digest),
            Read::Invalid(digest, _) => digest.as_deref(),
            Read::None => None,
        }
    }

    /// Where the rules stand now, the file read again.
    pub fn state(&self) -> PolicyState {
        let now = self.source.as_ref().map_or(Read::None, read);
        if now != self.loaded {
            return PolicyState::Changed;
        }
        match now {
            Read::None => PolicyState::None,
            Read::Applied(..) => PolicyState::Applied,
            Read::Invalid(..) => PolicyState::Invalid,
        }
    }

    /// Refuses while the rules cannot be used, or are no longer those of the file.
    pub fn ready(&self) -> Result<(), Refusal> {
        match (self.state(), &self.loaded) {
            (PolicyState::Changed, _) => Err(Refusal::changed()),
            (_, Read::Invalid(_, problem)) => Err(Refusal {
                key: "invalid",
                reason: format!(
                    "{}: {}. The organization's rules cannot be read, so no turn can start. \
                     Contact your administrator.",
                    problem.key, problem.reason
                ),
            }),
            _ => Ok(()),
        }
    }

    /// Whether a turn may start on `start`: before anything of it is written, and again just
    /// before its message goes to the model.
    pub fn check(&self, start: &Start<'_>) -> Result<(), Refusal> {
        self.ready()?;
        self.rules().map_or(Ok(()), |rules| rules.check(start))
    }

    /// `harness_policy`, the audit log aside.
    pub fn view(&self) -> PolicyView {
        PolicyView {
            state: self.state(),
            organization: self.rules().map(|rules| rules.organization.clone()),
            digest: self.digest().map(str::to_owned),
            rules: self.rules().map(|rules| rules.view.clone()),
            problem: match &self.loaded {
                Read::Invalid(_, problem) => Some(problem.clone()),
                _ => None,
            },
            audit: None,
        }
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::{MetadataExt, PermissionsExt};

    const CASES: &str = include_str!("../rpc/policy/cases.json");

    struct Place {
        _dir: tempfile::TempDir,
        source: Source,
    }

    /// A folder of its own for the file, checked from there: a test gives no file to `root`.
    fn place(text: Option<&str>) -> Place {
        let dir = tempfile::tempdir().unwrap();
        let top = dir.path().canonicalize().unwrap();
        std::fs::set_permissions(&top, std::fs::Permissions::from_mode(0o755)).unwrap();
        let owner = std::fs::metadata(&top).unwrap().uid();
        let folder = top.join("Inser");
        std::fs::create_dir(&folder).unwrap();
        std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(0o755)).unwrap();
        let path = folder.join("policy.json");
        if let Some(text) = text {
            std::fs::write(&path, text).unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
        }
        Place {
            _dir: dir,
            source: Source::at(path, top, owner),
        }
    }

    const FINE: &str = r#"{"schema": 1, "organization": "Example", "engines": ["claude"]}"#;

    fn invalid(source: &Source, says: &str) {
        match read(source) {
            Read::Invalid(_, problem) => {
                assert_eq!(problem.key, "file");
                assert!(problem.reason.contains(says), "{says}: {}", problem.reason);
            }
            other => panic!("{says}: {other:?}"),
        }
        let guard = Guard::open(Some(source.clone()));
        let start = Start {
            engine: "claude",
            connection: Connection::Account,
            mode: PolicyMode::Plan,
            unconfined: None,
        };
        let refusal = guard.check(&start).unwrap_err().to_string();
        assert!(refusal.starts_with("policy:invalid: file: "), "{refusal}");
    }

    #[test]
    fn every_case_gives_its_state_and_refusal() {
        let cases: Value = serde_json::from_str(CASES).unwrap();
        let cases = cases["cases"].as_array().unwrap();
        assert!(cases.len() > 40);
        for case in cases {
            let name = case["name"].as_str().unwrap();
            let place = place(case["file"].as_str());
            let guard = Guard::open(Some(place.source.clone()));
            let view = serde_json::to_value(guard.view()).unwrap();
            assert_eq!(view["state"], case["state"], "{name}: {view}");
            assert_eq!(view["problem"]["key"], case["problem"], "{name}: {view}");
            for asked in case["starts"].as_array().unwrap() {
                let start = Start {
                    engine: asked["engine"].as_str().unwrap(),
                    connection: match asked["connection"].as_str().unwrap() {
                        "account" => Connection::Account,
                        "api" => Connection::Api,
                        "openrouter" => Connection::Openrouter,
                        "other" => Connection::Other,
                        other => panic!("{name}: {other}"),
                    },
                    mode: PolicyMode::parse(asked["mode"].as_str().unwrap()).unwrap(),
                    unconfined: asked["unconfined"].as_str(),
                };
                let refusal = guard.check(&start).err();
                let key = refusal.as_ref().map(|refusal| refusal.key);
                assert_eq!(key, asked["refused"].as_str(), "{name}: {asked}");
                if let Some(text) = asked["text"].as_str() {
                    assert_eq!(refusal.unwrap().to_string(), text, "{name}");
                }
            }
        }
    }

    #[test]
    fn a_file_behind_a_link_or_writable_by_others_is_invalid() {
        let mode = |path: &Path, mode| {
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
        };
        let fine = place(Some(FINE));
        assert!(matches!(read(&fine.source), Read::Applied(..)));
        mode(&fine.source.path, 0o664);
        invalid(&fine.source, "changed by another account");
        mode(&fine.source.path, 0o644);
        let folder = fine.source.path.parent().unwrap();
        mode(folder, 0o777);
        invalid(&fine.source, "changed by another account");
        mode(folder, 0o755);
        assert!(matches!(read(&fine.source), Read::Applied(..)));

        let real = fine.source.path.with_file_name("real.json");
        std::fs::rename(&fine.source.path, &real).unwrap();
        std::os::unix::fs::symlink(&real, &fine.source.path).unwrap();
        invalid(&fine.source, "is a link");
        // A folder of the way too, even one that leads nowhere: it could be made to.
        let other = place(None);
        let folder = other.source.path.parent().unwrap();
        std::fs::remove_dir(folder).unwrap();
        std::os::unix::fs::symlink("/nowhere-at-all", folder).unwrap();
        invalid(&other.source, "is a link");

        let mine = place(Some(FINE));
        let theirs = Source {
            owner: mine.source.owner + 1,
            ..mine.source.clone()
        };
        invalid(&theirs, "does not belong");
    }

    #[test]
    fn a_cut_or_oversized_file_is_invalid() {
        invalid(&place(Some(&FINE[..FINE.len() - 5])).source, "not JSON");
        invalid(&place(Some("")).source, "not JSON");
        let long = format!("{FINE}{}", " ".repeat(MAX_BYTES as usize));
        invalid(&place(Some(&long)).source, "over 64 KiB");
        let most = format!("{FINE}{}", " ".repeat(MAX_BYTES as usize - FINE.len()));
        assert!(matches!(
            read(&place(Some(&most)).source),
            Read::Applied(..)
        ));
    }

    #[test]
    fn a_missing_file_is_none_but_an_unreadable_one_is_invalid() {
        let none = place(None);
        assert_eq!(read(&none.source), Read::None);
        std::fs::remove_dir(none.source.path.parent().unwrap()).unwrap();
        assert_eq!(read(&none.source), Read::None);
        let folder = place(None);
        std::fs::create_dir(&folder.source.path).unwrap();
        invalid(&folder.source, "not a regular file");
        // `root` reads everything: it cannot see what follows.
        if folder.source.owner != 0 {
            let closed = place(Some(FINE));
            std::fs::set_permissions(&closed.source.path, std::fs::Permissions::from_mode(0o000))
                .unwrap();
            invalid(&closed.source, "cannot be read");
        }
    }

    #[test]
    fn a_file_that_changes_appears_or_goes_closes_the_next_turn() {
        let start = Start {
            engine: "claude",
            connection: Connection::Account,
            mode: PolicyMode::Auto,
            unconfined: None,
        };
        let changed = |guard: &Guard| {
            assert_eq!(guard.state(), PolicyState::Changed);
            let refusal = guard.check(&start).unwrap_err().to_string();
            assert!(refusal.starts_with("policy:changed: "), "{refusal}");
        };
        let place = place(None);
        let guard = Guard::open(Some(place.source.clone()));
        assert!(guard.check(&start).is_ok());
        std::fs::write(&place.source.path, FINE).unwrap();
        changed(&guard);
        let guard = Guard::open(Some(place.source.clone()));
        assert!(guard.check(&start).is_ok());
        // The same rules in other bytes are other rules: the log names a file by its digest.
        std::fs::write(&place.source.path, format!("{FINE}\n")).unwrap();
        changed(&guard);
        std::fs::write(&place.source.path, "{").unwrap();
        changed(&guard);
        let guard = Guard::open(Some(place.source.clone()));
        assert_eq!(guard.state(), PolicyState::Invalid);
        std::fs::remove_file(&place.source.path).unwrap();
        changed(&guard);
        // Nothing to read at all: nothing is imposed, and nothing is looked at.
        assert!(Guard::open(None).check(&start).is_ok());
    }

    /// Only its names are told, in a view as in a trace.
    #[test]
    fn the_value_of_a_variable_is_never_told() {
        let text = r#"{"schema": 1, "organization": "Example", "mcp": {"tool":
            {"command": ["/opt/tool", "-v"], "environment": {"TOKEN": "hidden-value"}}}}"#;
        let guard = Guard::open(Some(place(Some(text)).source));
        let rules = guard.rules();
        assert!(rules.is_none() || !format!("{rules:?}").contains("hidden-value"));
        let rules = parse(text.as_bytes()).unwrap();
        assert!(!format!("{rules:?}").contains("hidden-value"));
        let view = serde_json::to_string(&rules.view).unwrap();
        assert!(
            view.contains("TOKEN") && !view.contains("hidden-value"),
            "{view}"
        );
        let server = rules.server("tool").unwrap().unwrap();
        assert_eq!(server.environment[0].1, "hidden-value");
        assert!(rules.server("other").is_err());
    }

    /// What each start of a turn costs, without a file and with one. Run it alone: `cargo test
    /// --release -p orcharness-kernel-core --lib -- --ignored --nocapture org_policy::tests`.
    #[test]
    #[ignore = "a measure"]
    fn a_check_is_measured() {
        let start = Start {
            engine: "claude",
            connection: Connection::Account,
            mode: PolicyMode::Auto,
            unconfined: None,
        };
        for (name, text) in [("no file", None), ("a file", Some(FINE))] {
            let place = place(text);
            let guard = Guard::open(Some(place.source.clone()));
            let mut times: Vec<std::time::Duration> = (0..10_000)
                .map(|_| {
                    let started = std::time::Instant::now();
                    let _ = guard.check(&start);
                    started.elapsed()
                })
                .collect();
            times.sort_unstable();
            println!("{name}: median {:?}, 99th {:?}", times[5000], times[9900]);
        }
    }

    #[test]
    fn a_program_is_the_administrators_or_is_refused() {
        let place = place(Some(FINE));
        let program = place.source.path.with_file_name("tool");
        let absent = trusted_program(&program, &place.source).unwrap_err();
        assert!(absent.contains("not there"), "{absent}");
        std::fs::write(&program, "#!/bin/sh\n").unwrap();
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(trusted_program(&program, &place.source).is_ok());
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o775)).unwrap();
        assert!(trusted_program(&program, &place.source).is_err());
        let root = Source::system().unwrap();
        assert!(trusted_program(&program, &root).is_err());
    }
}
