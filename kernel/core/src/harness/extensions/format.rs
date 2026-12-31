//! What an extension holds, read from its snapshot and from nothing else: no program starts,
//! no address is asked. Two layouts are read. Agent Plugins 1.x
//! (https://agent-plugins.org/specification): `plugin.json`, `skills/`, `mcp.json`. Claude
//! Code's defaults: `.claude-plugin/plugin.json` or no manifest, `skills/`, `commands/*.md`,
//! `.mcp.json`. A package may hold both manifests: the first gives its name, and its commands
//! count.
//!
//! Skills, commands and MCP servers are loaded, and a hook once the user allowed it
//! ([`super::hooks`]). Everything else a package holds is listed with the reason it is not
//! ([`Why`]), so that the user never believes it runs.
use super::hooks::{self, Hook};
use super::servers::{self, Server};
use crate::harness::shown;
use crate::harness::skills::frontmatter;
use crate::harness::systems::Snapshot;
use crate::harness::trust::declare::{listing_digest, sha256};
use serde_json::{Map, Value};
use std::collections::{BTreeMap, BTreeSet};

const AGENT_PLUGINS: &str = "plugin.json";
const CLAUDE_CODE: &str = ".claude-plugin/plugin.json";
pub(super) const CATALOGUE: &str = ".claude-plugin/marketplace.json";
const SCHEMAS: &str = "https://agent-plugins.org/schemas/";
/// The versions of Agent Plugins read here: 1.1.0 adds fields to 1.0.0 and changes none.
const VERSIONS: [&str; 2] = ["1.0.0", "1.1.0"];
/// The only fields its manifest may hold.
const FIELDS: [&str; 13] = [
    "$schema",
    "name",
    "displayName",
    "version",
    "description",
    "author",
    "homepage",
    "repository",
    "license",
    "privacyPolicyUrl",
    "termsOfServiceUrl",
    "keywords",
    "extensions",
];
/// Longest final name of a skill, a command or a server.
pub(super) const NAME_LIMIT: usize = 64;
/// Of what an author says of a package or a component, what is kept.
const TEXT_LIMIT: usize = 1024;
const LINE_LIMIT: usize = 200;

/// The layout a package follows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Format {
    /// Agent Plugins: `plugin.json` at the root.
    AgentPlugins,
    /// Claude Code: `.claude-plugin/plugin.json`.
    ClaudeCode,
    /// Claude Code's folders without a manifest.
    Folders,
}

/// What a component is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Kind {
    /// An MCP server.
    Server,
    /// A skill the model or the user calls.
    Skill,
    /// A prompt the user alone calls.
    Command,
}

/// Why something a package holds is not loaded, or not everywhere.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Why {
    /// Agents an extension declares are not loaded.
    Agents,
    /// Hooks that do not run: the user did not allow them, or their file holds none.
    Hooks,
    /// A hook whose matcher names nothing that happens here, or is a regular expression.
    Matcher,
    /// The programs of `bin/` are not put on anybody's path.
    Programs,
    /// Orcharness has nothing of this kind.
    Unsupported,
    /// The manifest puts it elsewhere than in its default place.
    Moved,
    /// Its name cannot be used, or is too long once prefixed.
    Name,
    /// Another component of this package has its final name.
    Taken,
    /// Its text or its header cannot be read.
    Header,
    /// A command that takes its arguments one by one, or runs a program as it is written.
    Arguments,
    /// A command in a folder of `commands/`.
    Subfolder,
    /// It needs a value Claude Code asks its user for (`userConfig`).
    UserConfig,
    /// It reads a value only Claude Code gives, such as the folder of the project.
    ClientValue,
    /// A path that leaves the package.
    Outside,
    /// Its declaration does not read.
    Declaration,
    /// Its layout does not have this kind of component.
    Layout,
}

/// What the user should know of a component that is loaded.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Notice {
    /// A field its manifest may not have, ignored.
    UnknownField,
    /// A `plugin.json` that is not one of Agent Plugins, ignored.
    OtherManifest,
    /// It says it needs other packages.
    Dependencies,
    /// A server reads packages (npm, Python) that are not in the extension.
    Packages,
    /// The name written in a skill cannot be used: its folder's is.
    SkillName,
    /// A text that reads a value only Claude Code gives: left as written.
    ClientValue,
    /// A text that sends its reader to the data folder, which only a server reaches.
    DataFolder,
    /// A skill whose text runs a command when Claude Code loads it: it is not run.
    Unrun,
    /// Hooks the user allowed: commands that run by themselves.
    Hooks,
}

/// Something a package holds that is not loaded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ignored {
    /// What it is, in the words of its layout: `agents`, `hooks`, `bin`, `skill`…
    pub kind: &'static str,
    /// Where it is in the package.
    pub path: String,
    /// The reason, as a word.
    pub why: Why,
    /// The reason, in English.
    pub reason: String,
}

/// A remark on the package or one of its files.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Warning {
    /// What it is about, as a word.
    pub notice: Notice,
    /// The file or the server it is about.
    pub path: String,
    /// The remark, in English.
    pub text: String,
}

/// A skill or a command, its text ready to be read but for the place it is read from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::harness) struct Text {
    /// The final name: `{extension}-{own}`.
    pub name: String,
    pub description: String,
    pub command: bool,
    /// Only the user calls it.
    pub user_only: bool,
    /// Its folder in the package; the file itself for a command.
    pub folder: String,
    /// What follows its header.
    pub body: String,
    /// `(path within the folder, sha256)`, sorted; the one file of a command.
    pub files: Vec<(String, String)>,
    pub sha256: String,
    /// Why it is not loaded in a session of Bash, which gets a copy of its folder alone.
    pub kernel_only: Option<String>,
}

/// An extension as its snapshot describes it.
pub(in crate::harness) struct Package {
    /// Its name in every folder, setting and component: `name` with `-` for each `.`.
    pub id: String,
    pub name: String,
    pub title: Option<String>,
    pub version: Option<String>,
    pub description: Option<String>,
    pub author: Option<String>,
    pub format: Format,
    pub texts: Vec<Text>,
    pub servers: Vec<Server>,
    /// Those that may run, each once the user allowed it.
    pub hooks: Vec<Hook>,
    pub ignored: Vec<Ignored>,
    pub warnings: Vec<Warning>,
}

/// The author's words on one line, bounded, with whatever hides in them shown.
fn line(text: &str, limit: usize) -> String {
    let joined = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let cut = joined
        .char_indices()
        .nth(limit)
        .map_or(joined.len(), |(end, _)| end);
    shown::text(&joined[..cut])
}

/// `a-z`, `0-9` and single `-` or `.`, as Agent Plugins writes a name.
fn check_package_name(name: &str) -> Result<(), String> {
    let allowed = |c: char| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '-' | '.');
    let edge = |c: Option<char>| c.is_some_and(|c| c.is_ascii_alphanumeric());
    let fine = name.len() <= NAME_LIMIT
        && name.chars().all(allowed)
        && edge(name.chars().next())
        && edge(name.chars().last())
        && !["--", "..", "-.", ".-"]
            .iter()
            .any(|pair| name.contains(pair));
    match fine {
        true => Ok(()),
        false => Err(format!(
            "the name \"{}\" cannot be used: 1 to {NAME_LIMIT} characters among a-z, 0-9, - and ., none of the last two at an end or doubled",
            line(name, LINE_LIMIT)
        )),
    }
}

/// `text` as a name of a skill can be written: lowercase, `-` for everything else.
fn slug(text: &str) -> String {
    let mut slug = String::new();
    for c in text.chars() {
        match c.to_ascii_lowercase() {
            c if c.is_ascii_lowercase() || c.is_ascii_digit() => slug.push(c),
            _ if slug.ends_with('-') || slug.is_empty() => {}
            _ => slug.push('-'),
        }
    }
    slug.trim_end_matches('-').to_owned()
}

fn text_of(fields: &Map<String, Value>, key: &str, limit: usize) -> Option<String> {
    let text = fields.get(key)?.as_str()?;
    Some(line(text, limit)).filter(|text| !text.is_empty())
}

fn json(snapshot: &Snapshot, path: &str) -> Result<Map<String, Value>, String> {
    let text = snapshot.text(path)?;
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    match serde_json::from_str::<Value>(text) {
        Ok(Value::Object(fields)) => Ok(fields),
        Ok(_) => Err(format!("{path}: an object is expected")),
        Err(error) => Err(format!(
            "{path}: unreadable JSON at line {}, column {}",
            error.line(),
            error.column()
        )),
    }
}

/// Reads the manifests of a package, then what it holds.
struct Reader<'a> {
    snapshot: &'a Snapshot,
    package: Package,
    /// The fields of `.claude-plugin/plugin.json`.
    claude: Map<String, Value>,
    taken: BTreeSet<String>,
}

impl Package {
    /// `fallback`: the name of the repository or of the folder, for a package without a manifest.
    /// Refused as a whole when its manifest does not read.
    pub fn read(snapshot: &Snapshot, fallback: &str) -> Result<Self, String> {
        let mut warnings = Vec::new();
        let agent = match snapshot.contains(AGENT_PLUGINS) {
            true => agent_plugins(json(snapshot, AGENT_PLUGINS)?, snapshot, &mut warnings)?,
            false => None,
        };
        let claude = match snapshot.contains(CLAUDE_CODE) {
            true => Some(json(snapshot, CLAUDE_CODE)?),
            false => None,
        };
        let (format, fields, manifest) = match (&agent, &claude) {
            (Some(fields), _) => (Format::AgentPlugins, fields.clone(), AGENT_PLUGINS),
            (None, Some(fields)) => (Format::ClaudeCode, fields.clone(), CLAUDE_CODE),
            (None, None) => (Format::Folders, Map::new(), ""),
        };
        let name = match format {
            Format::Folders => slug(fallback),
            _ => match fields.get("name").and_then(Value::as_str) {
                Some(name) => name.to_owned(),
                None => return Err(format!("{manifest}: name is missing")),
            },
        };
        check_package_name(&name)?;
        let author = match fields.get("author") {
            Some(Value::Object(author)) => text_of(author, "name", LINE_LIMIT),
            _ => text_of(&fields, "author", LINE_LIMIT),
        };
        let package = Package {
            id: name.replace('.', "-"),
            title: text_of(&fields, "displayName", LINE_LIMIT),
            version: text_of(&fields, "version", LINE_LIMIT),
            description: text_of(&fields, "description", TEXT_LIMIT),
            name,
            author,
            format,
            texts: Vec::new(),
            servers: Vec::new(),
            hooks: Vec::new(),
            ignored: Vec::new(),
            warnings,
        };
        let mut reader = Reader {
            snapshot,
            package,
            claude: claude.unwrap_or_default(),
            taken: BTreeSet::new(),
        };
        reader.skills();
        reader.commands();
        reader.servers();
        reader.hooks();
        reader.others();
        reader
            .package
            .ignored
            .sort_by(|a, b| (a.kind, &a.path).cmp(&(b.kind, &b.path)));
        Ok(reader.package)
    }

    /// Every final name it takes.
    pub fn names(&self) -> Vec<String> {
        let texts = self.texts.iter().map(|text| text.name.clone());
        texts
            .chain(self.servers.iter().map(|server| server.name.clone()))
            .collect()
    }

    pub fn is_empty(&self) -> bool {
        self.texts.is_empty() && self.servers.is_empty() && self.hooks.is_empty()
    }
}

/// The manifest at the root, once it says it is one of Agent Plugins; `None` for another
/// product's file of that name.
fn agent_plugins(
    fields: Map<String, Value>,
    snapshot: &Snapshot,
    warnings: &mut Vec<Warning>,
) -> Result<Option<Map<String, Value>>, String> {
    let schema = fields
        .get("$schema")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let version = schema
        .strip_prefix(SCHEMAS)
        .and_then(|rest| rest.strip_suffix("/plugin.schema.json"));
    let Some(version) = version else {
        if snapshot.contains(CLAUDE_CODE) {
            warnings.push(Warning {
                notice: Notice::OtherManifest,
                path: AGENT_PLUGINS.into(),
                text: format!("not a manifest of Agent Plugins, so {CLAUDE_CODE} is read instead"),
            });
            return Ok(None);
        }
        return Err(format!(
            "{AGENT_PLUGINS}: $schema does not name a version of Agent Plugins"
        ));
    };
    if !VERSIONS.contains(&version) {
        return Err(format!(
            "{AGENT_PLUGINS}: version {} of Agent Plugins is not read here, only {}",
            line(version, 40),
            VERSIONS.join(" and ")
        ));
    }
    for field in fields
        .keys()
        .filter(|field| !FIELDS.contains(&field.as_str()))
    {
        warnings.push(Warning {
            notice: Notice::UnknownField,
            path: AGENT_PLUGINS.into(),
            text: format!(
                "the field \"{}\" is not one of Agent Plugins: ignored",
                line(field, 80)
            ),
        });
    }
    Ok(Some(fields))
}

/// The paths a manifest field gives, relative to the root without `./`; `None` when it holds
/// anything else (a component written in the manifest itself, a map).
fn paths(value: &Value) -> Option<Vec<String>> {
    let one = |value: &Value| {
        let path = value.as_str()?.trim_end_matches('/');
        Some(path.strip_prefix("./").unwrap_or(path).to_owned())
    };
    match value {
        Value::Array(items) => items.iter().map(one).collect(),
        value => one(value).map(|path| vec![path]),
    }
}

/// `${NAME}`, or `$NAME` where nothing goes on the name.
fn cites(text: &str, name: &str) -> bool {
    text.contains(&format!("${{{name}}}"))
        || text.match_indices(&format!("${name}")).any(|(at, found)| {
            !text[at + found.len()..].starts_with(|c: char| c.is_ascii_alphanumeric() || c == '_')
        })
}

/// `$NAME`, without its braces.
fn cites_bare(text: &str, name: &str) -> bool {
    cites(&text.replace(&format!("${{{name}}}"), ""), name)
}

/// What a text writes as a path, or as a word.
fn paths_in(text: &str) -> impl Iterator<Item = &str> {
    let part = |c: char| c.is_ascii_alphanumeric() || matches!(c, '.' | '/' | '_' | '-');
    text.split(move |c| !part(c))
        .filter(|word| !word.is_empty())
}

/// `path` from the folder `base` of the package, without `.` nor `..`; `None` when it leaves it.
fn joined(base: &str, path: &str) -> Option<String> {
    let mut parts: Vec<&str> = base.split('/').filter(|part| !part.is_empty()).collect();
    for part in path.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop()?;
            }
            part => parts.push(part),
        }
    }
    Some(parts.join("/").trim_end_matches('.').to_owned())
}

pub(super) const ROOTS: [&str; 2] = ["CLAUDE_PLUGIN_ROOT", "PLUGIN_ROOT"];
pub(super) const DATAS: [&str; 2] = ["CLAUDE_PLUGIN_DATA", "PLUGIN_DATA"];
pub(in crate::harness) const SKILL_FOLDER: &str = "CLAUDE_SKILL_DIR";
/// What Claude Code alone puts in a text.
pub(super) const CLIENT_VALUES: [&str; 3] =
    ["CLAUDE_PROJECT_DIR", "CLAUDE_SESSION_ID", "CLAUDE_EFFORT"];

impl Reader<'_> {
    fn ignore(&mut self, kind: &'static str, path: &str, why: Why, reason: impl Into<String>) {
        self.package.ignored.push(Ignored {
            kind,
            path: shown::text(path),
            why,
            reason: reason.into(),
        });
    }

    fn warn(&mut self, notice: Notice, path: &str, text: impl Into<String>) {
        self.package.warnings.push(Warning {
            notice,
            path: shown::text(path),
            text: text.into(),
        });
    }

    fn holds(&self, folder: &str) -> bool {
        let prefix = format!("{folder}/");
        self.snapshot
            .files()
            .any(|(path, _)| path.starts_with(&prefix))
    }

    /// Whether the manifest gives the field `key` places of its own, listed as moved. Those
    /// beneath `default`, or the same, move nothing.
    fn moved(&mut self, key: &'static str, kind: &'static str, default: &str) -> bool {
        let Some(value) = self.claude.get(key).filter(|value| !value.is_null()) else {
            return false;
        };
        let inside = |path: &String| {
            path == default
                || path
                    .strip_prefix(default)
                    .is_some_and(|rest| rest.starts_with('/'))
        };
        let elsewhere = match paths(value) {
            Some(paths) => paths.into_iter().filter(|path| !inside(path)).collect(),
            None => vec![CLAUDE_CODE.to_owned()],
        };
        for path in &elsewhere {
            let path = match path.is_empty() {
                true => "./",
                false => path.as_str(),
            };
            self.ignore(
                kind,
                path,
                Why::Moved,
                format!("the manifest gives it a place of its own ({key}): only {default} is read"),
            );
        }
        !elsewhere.is_empty()
    }

    /// The final name of the component `own`, once nothing else has it.
    fn named(&mut self, kind: &'static str, path: &str, own: &str) -> Option<String> {
        let id = &self.package.id;
        let (name, usable) = match kind {
            "server" => (
                format!("ext_{id}_{own}"),
                orcharness_kernel_mcp::valid_name(own),
            ),
            _ => (format!("{id}-{own}"), !own.is_empty()),
        };
        if !usable {
            self.ignore(
                kind,
                path,
                Why::Name,
                "its name holds nothing that can be used",
            );
            return None;
        }
        if name.len() > NAME_LIMIT {
            let reason = format!("its name would be {name}: more than {NAME_LIMIT} characters");
            self.ignore(kind, path, Why::Name, reason);
            return None;
        }
        if !self.taken.insert(name.clone()) {
            let reason = format!("another component of this extension is named {name}");
            self.ignore(kind, path, Why::Taken, reason);
            return None;
        }
        Some(name)
    }

    fn skills(&mut self) {
        self.moved("skills", "skill", "skills");
        let folders: BTreeSet<String> = self
            .snapshot
            .files()
            .filter_map(|(path, _)| {
                let (folder, file) = path.strip_prefix("skills/")?.split_once('/')?;
                (file == "SKILL.md").then(|| folder.to_owned())
            })
            .collect();
        for own in folders {
            let folder = format!("skills/{own}");
            if let Some(text) = self.text(&folder, &format!("{folder}/SKILL.md"), &own, false) {
                self.package.texts.push(text);
            }
        }
        if self.snapshot.contains("SKILL.md") && !self.holds("skills") {
            self.ignore(
                "skill",
                "SKILL.md",
                Why::Layout,
                "a skill at the root of the package: only those of skills/ are read",
            );
        }
    }

    fn commands(&mut self) {
        let only = self.claude.get("commands").and_then(paths);
        let moved = self.moved("commands", "command", "commands");
        let files: Vec<String> = self
            .snapshot
            .files()
            .filter(|(path, _)| path.starts_with("commands/") && path.ends_with(".md"))
            .map(|(path, _)| path.to_owned())
            .collect();
        if files.is_empty() {
            return;
        }
        if self.package.format == Format::AgentPlugins && self.claude.is_empty() {
            let reason =
                "Agent Plugins has no commands, and this package has no manifest of Claude Code";
            return self.ignore("command", "commands/", Why::Layout, reason);
        }
        for path in files {
            // Where the manifest names files, it reads those alone.
            let named = only.as_ref().is_none_or(|only| {
                only.iter().any(|given| {
                    path == *given
                        || path
                            .strip_prefix(given.as_str())
                            .is_some_and(|rest| rest.starts_with('/'))
                })
            });
            if !named {
                if !moved {
                    self.ignore(
                        "command",
                        &path,
                        Why::Moved,
                        "the manifest does not name this command",
                    );
                }
                continue;
            }
            let own = path["commands/".len()..path.len() - ".md".len()].to_owned();
            if own.contains('/') {
                let reason =
                    "a command in a folder of commands/: only those directly in it are read";
                self.ignore("command", &path, Why::Subfolder, reason);
                continue;
            }
            if let Some(text) = self.text(&path, &path, &own, true) {
                self.package.texts.push(text);
            }
        }
    }

    /// The skill of `folder`, or the command it is, whose text is `file`.
    fn text(&mut self, folder: &str, file: &str, own: &str, command: bool) -> Option<Text> {
        let kind = if command { "command" } else { "skill" };
        let (fields, body) = match self.snapshot.text(file).map(header) {
            Ok(Ok(read)) => read,
            Ok(Err(reason)) | Err(reason) => {
                self.ignore(kind, file, Why::Header, reason);
                return None;
            }
        };
        let field = |key: &str| {
            fields
                .iter()
                .find(|(name, _)| name == key)
                .map(|(_, value)| value.trim())
                .filter(|value| !value.is_empty())
        };
        // A command is named after its file. A skill may give itself another name than its folder.
        let mut chosen = slug(own);
        if let Some(name) = field("name").filter(|_| !command) {
            match frontmatter::check_name_format(name) {
                Ok(()) => chosen = name.to_owned(),
                Err(_) => {
                    let text = format!(
                        "it names itself \"{}\", which cannot be used: its folder's name is",
                        line(name, 80)
                    );
                    self.warn(Notice::SkillName, file, text);
                }
            }
        }
        let refused = unusable(&body, command, field("arguments").is_some());
        if let Some((why, reason)) = refused {
            self.ignore(kind, file, why, reason);
            return None;
        }
        if !command && runs_a_command(&body) {
            let text =
                "it runs a command when Claude Code loads it (!`…`): here the text goes as written";
            self.warn(Notice::Unrun, file, text);
        }
        for value in CLIENT_VALUES.iter().filter(|value| cites(&body, value)) {
            let text = format!("it reads {value}, which only Claude Code gives: left as written");
            self.warn(Notice::ClientValue, file, text);
        }
        if DATAS.iter().any(|data| cites(&body, data)) {
            let text = "it names the extension's data folder, which only its servers reach";
            self.warn(Notice::DataFolder, file, text);
        }
        let description = match field("description") {
            Some(said) => line(said, TEXT_LIMIT),
            None => line(first_words(&body), LINE_LIMIT),
        };
        let files = match command {
            true => vec![(file.to_owned(), self.digest(file))],
            false => {
                let prefix = format!("{folder}/");
                self.snapshot
                    .files()
                    .filter_map(|(path, bytes)| {
                        Some((path.strip_prefix(&prefix)?.to_owned(), sha256(bytes)))
                    })
                    .collect()
            }
        };
        let kernel_only = self.outside(folder, &body, command);
        let user_only = command || field("disable-model-invocation") == Some("true");
        let name = self.named(kind, file, &chosen)?;
        Some(Text {
            name,
            description,
            command,
            user_only,
            folder: folder.to_owned(),
            body,
            sha256: listing_digest(&files),
            files,
            kernel_only,
        })
    }

    fn digest(&self, file: &str) -> String {
        self.snapshot
            .files()
            .find(|(path, _)| *path == file)
            .map(|(_, bytes)| sha256(bytes))
            .unwrap_or_default()
    }

    /// Why the text of `folder` cannot be read in a session that gets a copy of that folder and
    /// nothing else of the extension: it names a file of the extension that is not in it. A path
    /// that leads to none of them is an example, or one of the project.
    fn outside(&self, folder: &str, body: &str, command: bool) -> Option<String> {
        const REASON: &str = "it uses a file of the extension outside its own folder";
        let prefix = format!("{folder}/");
        let above = folder.rsplit_once('/').map_or("", |(above, _)| above);
        let base = if command { above } else { folder };
        let own = |path: &str| !command && (path == folder || path.starts_with(&prefix));
        let there = |path: &str| {
            let within = format!("{path}/");
            self.snapshot
                .files()
                .any(|(file, _)| file == path || file.starts_with(&within))
        };
        // What a text names, from the folder it is in: the path in the extension, when it is one.
        let leaves = |text: &str, base: &str| {
            let climbs = paths_in(text)
                .filter(|path| path.contains("../"))
                .filter_map(|path| joined(base, path));
            climbs.into_iter().any(|path| !own(&path) && there(&path))
        };
        let from_root = |text: &str| {
            ROOTS.iter().any(|root| {
                text.match_indices(&format!("${{{root}}}"))
                    .any(|(at, found)| {
                        let rest = text[at + found.len()..].trim_start_matches('/');
                        let path = paths_in(rest).next().filter(|path| rest.starts_with(path));
                        !own(&joined("", path.unwrap_or_default()).unwrap_or_default())
                    })
                    || cites_bare(text, root)
            })
        };
        if leaves(body, base) || from_root(body) {
            return Some(REASON.into());
        }
        if command {
            return None;
        }
        // A program or a page of its folder is copied as it is: nothing is put in place of a name.
        self.snapshot
            .files()
            .filter_map(|(path, bytes)| Some((path, std::str::from_utf8(bytes).ok()?)))
            .filter(|(path, _)| path.starts_with(&prefix) && !path.ends_with("/SKILL.md"))
            .find(|(path, text)| {
                let base = path.rsplit_once('/').map_or("", |(base, _)| base);
                leaves(text, base) || ROOTS.iter().any(|root| cites(text, root))
            })
            .map(|(path, _)| format!("{REASON} ({})", shown::text(&path[prefix.len()..])))
    }

    fn servers(&mut self) {
        // The file of the layout, else that of the other manifest.
        let agent =
            self.package.format == Format::AgentPlugins && self.snapshot.contains("mcp.json");
        if !agent {
            self.moved("mcpServers", "server", ".mcp.json");
        }
        let file = if agent { "mcp.json" } else { ".mcp.json" };
        if !agent && self.snapshot.contains("mcp.json") && !self.snapshot.contains(file) {
            let reason = "this layout reads .mcp.json";
            self.ignore("server", "mcp.json", Why::Layout, reason);
        }
        if self.package.format == Format::AgentPlugins && !agent && self.claude.is_empty() {
            if self.snapshot.contains(file) {
                let reason = "Agent Plugins reads mcp.json";
                self.ignore("server", file, Why::Layout, reason);
            }
            return;
        }
        if !self.snapshot.contains(file) {
            return;
        }
        let declared = json(self.snapshot, file).and_then(|fields| match agent {
            true => servers::agent_plugins(&fields, self.schema()),
            false => servers::claude_code(&fields),
        });
        let declared = match declared {
            Ok(declared) => declared,
            Err(reason) => return self.ignore("server", file, Why::Declaration, reason),
        };
        let mut found = Vec::new();
        for (own, server) in declared {
            let place = format!("{file} {own}");
            match Server::read(&own, &server, agent, self.snapshot) {
                Err((why, reason)) => self.ignore("server", &place, why, reason),
                Ok(server) => {
                    let own = own.replace(|c: char| !(c.is_ascii_alphanumeric() || c == '_'), "-");
                    let Some(name) = self.named("server", &place, &own) else {
                        continue;
                    };
                    if let Some(needs) = server.packages(self.snapshot) {
                        self.warn(Notice::Packages, &name, needs);
                    }
                    found.push(Server { name, ..server });
                }
            }
        }
        self.package.servers = found;
    }

    /// The `$schema` of the manifest at the root, which that of `mcp.json` must match.
    fn schema(&self) -> &str {
        let text = self.snapshot.text(AGENT_PLUGINS).unwrap_or_default();
        VERSIONS
            .into_iter()
            .find(|version| text.contains(&format!("{SCHEMAS}{version}/")))
            .unwrap_or_default()
    }

    /// The hooks of Claude Code's own file. Those of the root are Agent Plugins': another form.
    fn hooks(&mut self) {
        const ROOT: &str = "hooks.json";
        let moved = self.moved("hooks", "hooks", hooks::FILE);
        let agent = self.package.format == Format::AgentPlugins;
        if self.snapshot.contains(ROOT) {
            let (why, reason) = match agent {
                true => (
                    Why::Hooks,
                    "hooks of Agent Plugins get and answer a form of their own, not read here: none of their commands runs",
                ),
                false => (Why::Layout, "this layout reads hooks/hooks.json"),
            };
            self.ignore("hooks", ROOT, why, reason);
        }
        if !self.snapshot.contains(hooks::FILE) {
            if self.holds("hooks") && !moved {
                let reason = "it holds no hooks.json, the one file of it that is read";
                self.ignore("hooks", "hooks/", Why::Hooks, reason);
            }
            return;
        }
        if agent && self.claude.is_empty() {
            let reason = "Agent Plugins reads hooks.json";
            return self.ignore("hooks", hooks::FILE, Why::Layout, reason);
        }
        let read =
            json(self.snapshot, hooks::FILE).and_then(|fields| hooks::read(&fields, self.snapshot));
        let (found, left) = match read {
            Ok(read) => read,
            Err(reason) => return self.ignore("hooks", hooks::FILE, Why::Declaration, reason),
        };
        if found.is_empty() && left.is_empty() {
            self.ignore("hooks", hooks::FILE, Why::Hooks, "it declares no hook");
        }
        for (place, why, reason) in left {
            self.ignore("hooks", &place, why, reason);
        }
        self.package.hooks = found;
    }

    /// What the package holds beside skills, commands, servers and hooks.
    fn others(&mut self) {
        const AGENTS: &str = "agents of an extension are not loaded";
        const PROGRAMS: &str = "its programs are put on nobody's path";
        const NOTHING: &str = "Orcharness has nothing of this kind";
        const FOLDERS: [(&str, &str, Why, &str); 7] = [
            ("agents", "agents", Why::Agents, AGENTS),
            ("bin", "bin", Why::Programs, PROGRAMS),
            ("outputStyles", "output-styles", Why::Unsupported, NOTHING),
            ("themes", "themes", Why::Unsupported, NOTHING),
            ("workflows", "workflows", Why::Unsupported, NOTHING),
            ("monitors", "monitors", Why::Unsupported, NOTHING),
            ("mods", "mods", Why::Unsupported, NOTHING),
        ];
        const FILES: [(&str, &str, Why, &str); 2] = [
            ("lspServers", ".lsp.json", Why::Unsupported, NOTHING),
            ("settings", "settings.json", Why::Unsupported, NOTHING),
        ];
        for (kind, folder, why, reason) in FOLDERS {
            if self.holds(folder) {
                self.ignore(kind, &format!("{folder}/"), why, reason);
            }
        }
        for (kind, file, why, reason) in FILES {
            if self.snapshot.contains(file) {
                self.ignore(kind, file, why, reason);
            }
        }
        let experimental = self
            .claude
            .get("experimental")
            .and_then(Value::as_object)
            .cloned();
        let mut fields = self.claude.clone();
        fields.extend(experimental.unwrap_or_default());
        const KEYS: [(&str, Why, &str); 8] = [
            ("agents", Why::Agents, AGENTS),
            ("lspServers", Why::Unsupported, NOTHING),
            ("outputStyles", Why::Unsupported, NOTHING),
            ("themes", Why::Unsupported, NOTHING),
            ("workflows", Why::Unsupported, NOTHING),
            ("monitors", Why::Unsupported, NOTHING),
            ("channels", Why::Unsupported, NOTHING),
            (
                "userConfig",
                Why::UserConfig,
                "nobody is asked for these values: what needs one is not loaded",
            ),
        ];
        for (key, why, reason) in KEYS {
            let listed = self.package.ignored.iter().any(|one| one.kind == key);
            let empty = |value: &Value| {
                value.is_null()
                    || value.as_array().is_some_and(Vec::is_empty)
                    || value.as_object().is_some_and(Map::is_empty)
            };
            if !listed && fields.get(key).is_some_and(|value| !empty(value)) {
                self.ignore(key, CLAUDE_CODE, why, reason);
            }
        }
        if let Some(Value::Array(needed)) = self.claude.get("dependencies") {
            let names: Vec<String> = needed
                .iter()
                .filter_map(|one| one.as_str().or_else(|| one.get("name")?.as_str()))
                .map(|name| line(name, 80))
                .collect();
            if !names.is_empty() {
                let text = format!(
                    "it needs other packages, which are not installed with it: {}",
                    names.join(", ")
                );
                self.warn(Notice::Dependencies, CLAUDE_CODE, text);
            }
        }
    }
}

/// The fields of a header and what follows it. A text without a header is all body, as Claude
/// Code reads it.
fn header(text: &str) -> Result<(Vec<(String, String)>, String), String> {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    match text.lines().next().map(str::trim_end) {
        Some("---") => frontmatter::split(text),
        _ => Ok((Vec::new(), text.to_owned())),
    }
}

/// Its first line that says something: what stands for a missing description.
fn first_words(body: &str) -> &str {
    let said = |line: &&str| !line.is_empty() && !line.starts_with(['#', '`', '<', '-', '|']);
    body.lines().map(str::trim).find(said).unwrap_or_default()
}

/// `` !`command` ``, which Claude Code replaces by what the command prints.
fn runs_a_command(body: &str) -> bool {
    body.lines().any(|line| {
        line.match_indices("!`").any(|(at, _)| {
            let before = line[..at].chars().next_back();
            before.is_none_or(char::is_whitespace) && line[at + 2..].contains('`')
        })
    })
}

/// `$0`, `$1`… and `$ARGUMENTS[0]`, unless a backslash says they are text.
fn numbered(body: &str) -> Option<String> {
    let bytes = body.as_bytes();
    body.match_indices('$').find_map(|(at, _)| {
        if at > 0 && bytes[at - 1] == b'\\' {
            return None;
        }
        let rest = &body[at + 1..];
        let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
        match digits {
            0 => rest
                .starts_with("ARGUMENTS[")
                .then(|| "$ARGUMENTS[N]".to_owned()),
            digits => Some(format!("${}", &rest[..digits])),
        }
    })
}

/// Why a text cannot be given as Claude Code gives it.
fn unusable(body: &str, command: bool, named: bool) -> Option<(Why, String)> {
    if body.contains("${user_config.") {
        return Some((
            Why::UserConfig,
            "it needs a value Claude Code asks its user for (userConfig)".into(),
        ));
    }
    if !command {
        return None;
    }
    if let Some(argument) = numbered(body) {
        return Some((
            Why::Arguments,
            format!("it takes its arguments one by one ({argument})"),
        ));
    }
    if named {
        return Some((Why::Arguments, "it names its arguments (arguments)".into()));
    }
    runs_a_command(body).then(|| {
        (
            Why::Arguments,
            "it runs a command before the model reads it (!`…`)".into(),
        )
    })
}

/// The folders of the extensions a catalogue lists, for a repository that is one.
pub(super) fn catalogued(text: &str) -> Vec<String> {
    let Ok(Value::Object(fields)) = serde_json::from_str::<Value>(text) else {
        return Vec::new();
    };
    let listed = fields.get("plugins").and_then(Value::as_array);
    let mut folders: BTreeMap<String, ()> = BTreeMap::new();
    for source in listed
        .into_iter()
        .flatten()
        .filter_map(|plugin| plugin["source"].as_str())
    {
        let folder = source.trim_start_matches("./").trim_end_matches('/');
        if !folder.is_empty() && !folder.contains("..") && !folder.contains(':') {
            folders.insert(shown::text(folder), ());
        }
    }
    folders.into_keys().collect()
}

#[cfg(test)]
pub(super) mod tests {
    use super::super::corpus::{self, Corpus};
    use super::*;

    fn read(files: &[(&str, &str)]) -> Result<Package, String> {
        Package::read(&corpus::snapshot(files), "folder")
    }

    fn whys(package: &Package) -> Vec<(&'static str, &str, Why)> {
        let one = |one: &Ignored| (one.kind, one.path.clone(), one.why);
        let listed: Vec<_> = package.ignored.iter().map(one).collect();
        listed
            .into_iter()
            .map(|(kind, path, why)| (kind, &*Box::leak(path.into_boxed_str()), why))
            .collect()
    }

    #[test]
    fn both_formats_give_the_same_components() {
        let corpus = Corpus::new();
        let packages =
            [corpus.agent_plugins(), corpus.claude_code(), corpus.both()].map(|folder| {
                let snapshot = Snapshot::capture_within(&folder, super::super::LIMITS).unwrap();
                Package::read(&snapshot, "ignored").unwrap()
            });
        let [agent, claude, both] = &packages;
        assert_eq!(
            (agent.format, claude.format, both.format),
            (
                Format::AgentPlugins,
                Format::ClaudeCode,
                Format::AgentPlugins
            )
        );
        let common = |package: &Package| {
            let skills: Vec<_> = package
                .texts
                .iter()
                .filter(|text| !text.command)
                .cloned()
                .collect();
            let servers: Vec<_> = package
                .servers
                .iter()
                .map(|s| (s.name.clone(), s.kind.clone()))
                .collect();
            (package.id.clone(), package.version.clone(), skills, servers)
        };
        assert_eq!(common(agent), common(claude));
        assert_eq!(common(agent), common(both));
        assert_eq!(agent.id, "acme-tools");
        assert_eq!(agent.texts[0].name, "acme-tools-review");
        assert_eq!(agent.servers[0].name, "ext_acme-tools_files");
        // Commands are Claude Code's.
        let commands = |package: &Package| package.texts.iter().filter(|text| text.command).count();
        assert_eq!(
            (commands(agent), commands(claude), commands(both)),
            (0, 1, 1)
        );
        // Whatever the layout, what is not loaded is named with its reason.
        for package in &packages {
            let ignored: Vec<_> = package
                .ignored
                .iter()
                .map(|one| (one.kind, one.why))
                .collect();
            assert!(ignored.contains(&("hooks", Why::Hooks)), "{ignored:?}");
            assert!(ignored.contains(&("bin", Why::Programs)), "{ignored:?}");
            assert!(ignored.contains(&("agents", Why::Agents)), "{ignored:?}");
        }
    }

    #[test]
    fn a_skill_without_a_name_takes_its_folder() {
        let package = read(&[
            (
                "skills/first/SKILL.md",
                "---\ndescription: One.\n---\nDo one.\n",
            ),
            (
                "skills/second/SKILL.md",
                "# Second\n\nDo the second thing.\n",
            ),
            (
                "skills/third/SKILL.md",
                "---\nname: other\ndescription: Three.\n---\n",
            ),
            (
                "skills/fourth/SKILL.md",
                "---\nname: Not A Name\ndescription: Four.\n---\n",
            ),
            ("skills/deep/er/SKILL.md", "---\nname: deeper\n---\n"),
        ])
        .unwrap();
        let named: Vec<_> = package
            .texts
            .iter()
            .map(|text| (text.name.as_str(), text.description.as_str()))
            .collect();
        assert_eq!(
            named,
            [
                ("folder-first", "One."),
                ("folder-fourth", "Four."),
                ("folder-second", "Do the second thing."),
                ("folder-other", "Three."),
            ]
        );
        assert_eq!(package.format, Format::Folders);
        assert_eq!(package.warnings[0].notice, Notice::SkillName);
    }

    #[test]
    fn a_command_with_an_indexed_argument_is_left_out() {
        let package = read(&[
            (
                "commands/all.md",
                "---\ndescription: All.\n---\nReview $ARGUMENTS, for \\$1.00.\n",
            ),
            ("commands/none.md", "Review the change.\n"),
            ("commands/one.md", "Review $1.\n"),
            ("commands/zero.md", "Review $0.\n"),
            ("commands/index.md", "Review $ARGUMENTS[0].\n"),
            (
                "commands/named.md",
                "---\narguments: [issue]\n---\nFix $issue.\n",
            ),
            ("commands/run.md", "State: !`git status`\n"),
            ("commands/asked.md", "Use ${user_config.token}.\n"),
            ("commands/db/migrate.md", "Migrate.\n"),
            ("commands/notes.txt", "Not a command.\n"),
        ])
        .unwrap();
        let loaded: Vec<_> = package
            .texts
            .iter()
            .map(|text| text.name.as_str())
            .collect();
        assert_eq!(loaded, ["folder-all", "folder-none"]);
        assert!(package
            .texts
            .iter()
            .all(|text| text.command && text.user_only));
        assert_eq!(
            whys(&package),
            [
                ("command", "commands/asked.md", Why::UserConfig),
                ("command", "commands/db/migrate.md", Why::Subfolder),
                ("command", "commands/index.md", Why::Arguments),
                ("command", "commands/named.md", Why::Arguments),
                ("command", "commands/one.md", Why::Arguments),
                ("command", "commands/run.md", Why::Arguments),
                ("command", "commands/zero.md", Why::Arguments),
            ]
        );
        let one = package
            .ignored
            .iter()
            .find(|one| one.path == "commands/one.md");
        assert!(one.unwrap().reason.contains("$1"));
    }

    #[test]
    fn a_manifest_that_moves_a_component_leaves_it_out_and_says_so() {
        let manifest = r#"{"name":"pack","commands":["./commands/kept.md","./more/x.md"],"skills":"./skills/",
            "mcpServers":{"db":{"command":"db"}},"hooks":"./hooks.json","userConfig":{"token":{}},
            "dependencies":["other"],"agents":[]}"#;
        let package = read(&[
            (CLAUDE_CODE, manifest),
            ("commands/kept.md", "Kept.\n"),
            ("commands/other.md", "Other.\n"),
            ("more/x.md", "More.\n"),
            ("skills/a/SKILL.md", "---\ndescription: A.\n---\n"),
        ])
        .unwrap();
        let loaded: Vec<_> = package
            .texts
            .iter()
            .map(|text| text.name.as_str())
            .collect();
        assert_eq!(loaded, ["pack-a", "pack-kept"]);
        assert_eq!(
            whys(&package),
            [
                ("command", "more/x.md", Why::Moved),
                ("hooks", "hooks.json", Why::Moved),
                ("server", CLAUDE_CODE, Why::Moved),
                ("userConfig", CLAUDE_CODE, Why::UserConfig),
            ]
        );
        assert_eq!(package.warnings[0].notice, Notice::Dependencies);
    }

    /// Claude Code's own file, where its manifest or no manifest says so. What is not read is said.
    #[cfg(unix)]
    #[test]
    fn hooks_are_those_of_claude_code_in_their_own_place() {
        let hooks = r#"{"hooks":{"PreToolUse":[{"hooks":[{"type":"command","command":"true"}]}]}}"#;
        let agent = format!(r#"{{"$schema":"{SCHEMAS}1.1.0/plugin.schema.json","name":"pack"}}"#);
        let (agent, claude) = (
            (AGENT_PLUGINS, &*agent),
            (CLAUDE_CODE, r#"{"name":"pack"}"#),
        );
        let elsewhere = r#"{"name":"pack","hooks":"./hooks/more.json"}"#;
        let (theirs, root) = (("hooks/hooks.json", hooks), ("hooks.json", hooks));
        for (files, count, left) in [
            (vec![theirs], 1, vec![]),
            (vec![claude, theirs], 1, vec![]),
            (
                vec![claude, theirs, root],
                1,
                vec![("hooks.json", Why::Layout)],
            ),
            (
                vec![agent, theirs],
                0,
                vec![("hooks/hooks.json", Why::Layout)],
            ),
            (vec![agent, root], 0, vec![("hooks.json", Why::Hooks)]),
            (
                vec![agent, claude, theirs, root],
                1,
                vec![("hooks.json", Why::Hooks)],
            ),
            (
                vec![claude, ("hooks/run.sh", "")],
                0,
                vec![("hooks/", Why::Hooks)],
            ),
            (
                vec![claude, ("hooks/hooks.json", "{}")],
                0,
                vec![("hooks/hooks.json", Why::Hooks)],
            ),
            (
                vec![claude, ("hooks/hooks.json", "[")],
                0,
                vec![("hooks/hooks.json", Why::Declaration)],
            ),
            (
                vec![(CLAUDE_CODE, elsewhere), ("hooks/more.json", hooks)],
                0,
                vec![("hooks/more.json", Why::Moved)],
            ),
        ] {
            let package = read(&files).unwrap();
            assert_eq!(package.hooks.len(), count, "{files:?}");
            assert_eq!(package.is_empty(), count == 0);
            let told: Vec<_> = package
                .ignored
                .iter()
                .map(|one| (&*one.path, one.why))
                .collect();
            assert_eq!(told, left, "{files:?}");
        }
    }

    #[test]
    fn a_name_that_cannot_be_used_is_refused_with_its_reason() {
        for name in ["My-Plugin", "a--b", "-a", "a.", "", "a_b", "a b"] {
            let manifest = format!(r#"{{"name":"{name}"}}"#);
            let error = read(&[(CLAUDE_CODE, &manifest)]).err().unwrap();
            assert!(error.contains("cannot be used"), "{name}: {error}");
        }
        assert!(read(&[(CLAUDE_CODE, "{}")])
            .err()
            .unwrap()
            .contains("name is missing"));
        // A name no manifest gives is made usable; the final one still fits.
        let long = "x".repeat(60);
        let package = Package::read(
            &corpus::snapshot(&[
                (&format!("skills/{long}/SKILL.md"), "A.\n"),
                ("skills/My Skill/SKILL.md", "B.\n"),
                ("commands/my_skill.md", "C.\n"),
            ]),
            "My_Repo",
        )
        .unwrap();
        assert_eq!(package.id, "my-repo");
        assert_eq!(package.texts[0].name, "my-repo-my-skill");
        assert_eq!(
            whys(&package),
            [
                ("command", "commands/my_skill.md", Why::Taken),
                ("skill", &*format!("skills/{long}/SKILL.md"), Why::Name),
            ]
        );
    }

    #[test]
    fn another_plugin_json_is_told_from_one_of_agent_plugins() {
        let schema = |version: &str| format!("{SCHEMAS}{version}/plugin.schema.json");
        let manifest = |version: &str| {
            format!(
                r#"{{"$schema":"{}","name":"pack","mcp":1}}"#,
                schema(version)
            )
        };
        let package = read(&[(AGENT_PLUGINS, &manifest("1.0.0"))]).unwrap();
        assert_eq!(package.warnings[0].notice, Notice::UnknownField);
        let error = read(&[(AGENT_PLUGINS, &manifest("2.0.0"))]).err().unwrap();
        assert!(error.contains("version 2.0.0"), "{error}");
        let error = read(&[(AGENT_PLUGINS, r#"{"name":"pack"}"#)])
            .err()
            .unwrap();
        assert!(error.contains("$schema"), "{error}");
        let package = read(&[
            (AGENT_PLUGINS, r#"{"name":"pack"}"#),
            (CLAUDE_CODE, r#"{"name":"own"}"#),
        ])
        .unwrap();
        assert_eq!(
            (package.id.as_str(), package.warnings[0].notice),
            ("own", Notice::OtherManifest)
        );
        assert!(read(&[(CLAUDE_CODE, "[]")])
            .err()
            .unwrap()
            .contains("object"));
    }

    #[test]
    fn a_text_says_what_it_reads_outside_its_folder() {
        let package = read(&[
            (
                "skills/alone/SKILL.md",
                "Read notes.md in ${CLAUDE_SKILL_DIR}.\n",
            ),
            ("skills/alone/notes.md", "See ../alone/x.\n"),
            (
                "skills/root/SKILL.md",
                "Run ${CLAUDE_PLUGIN_ROOT}/scripts/x.sh.\n",
            ),
            ("skills/script/SKILL.md", "Run run.sh.\n"),
            ("skills/script/run.sh", "cat \"$PLUGIN_ROOT/a\"\n"),
            ("skills/up/SKILL.md", "Read ../alone/notes.md.\n"),
            // An example, a path of the project, its own folder named from the root.
            (
                "skills/code/SKILL.md",
                "Write `import x from '../lib/x'`, then run ${CLAUDE_PLUGIN_ROOT}/skills/code/run.sh.\n",
            ),
            ("skills/code/run.sh", "cd ../.. && cat ../../../etc/hosts\n"),
            ("skills/bare/SKILL.md", "Run \"$CLAUDE_PLUGIN_ROOT/skills/bare/x\".\n"),
            ("skills/data/SKILL.md", "Read ${CLAUDE_PLUGIN_DATA}/x.\n"),
            (
                "skills/value/SKILL.md",
                "In $CLAUDE_PROJECT_DIR, then !`date`.\n",
            ),
        ])
        .unwrap();
        let only: Vec<_> = package
            .texts
            .iter()
            .filter(|text| text.kernel_only.is_some())
            .map(|text| text.name.as_str())
            .collect();
        assert_eq!(
            only,
            ["folder-bare", "folder-root", "folder-script", "folder-up"]
        );
        assert!(package.ignored.is_empty());
        let notices: Vec<_> = package.warnings.iter().map(|one| one.notice).collect();
        assert_eq!(
            notices,
            [Notice::DataFolder, Notice::Unrun, Notice::ClientValue]
        );
    }

    #[test]
    fn a_catalogue_names_its_folders() {
        let text = r#"{"plugins":[{"name":"a","source":"./plugins/a"},{"name":"b","source":{"source":"github"}},
            {"name":"c","source":"./"},{"name":"d","source":"./plugins/a"},{"source":"../up"}]}"#;
        assert_eq!(catalogued(text), ["plugins/a"]);
        assert!(catalogued("{").is_empty());
    }
}
