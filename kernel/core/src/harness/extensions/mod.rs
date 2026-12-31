//! Extensions (`docs/agents/extensions.md`, flag `extensions`): packages of skills, commands and
//! MCP servers by somebody else, read from a Git repository or a folder, shown to the user, then
//! loaded from the copy they accepted and from nothing else.
//!
//! Declarative: an extension adds to those three lists, under names of its own, and changes no
//! card, mode or permission rule. What the user or a project they trust already names wins. Its
//! hooks are commands: each one runs only once the user allowed that very command.
//!
//! - [`format`]: what a package holds, in two layouts, and why the rest is not loaded
//! - [`servers`]: its servers, and what keeps them within the copy
//! - [`hooks`]: its hooks, each allowed by the user or never run
//! - [`index`]: the accepted ones on disk, their lock, their order of writing
//! - [`review`]: a source read, and compared with the version installed
//! - [`load`]: what a session of a project gets, checked again before each message
//! - [`remove`]: servers stopped, sign-ins, copies and data erased
#[cfg(test)]
pub(in crate::harness) mod corpus;
mod elsewhere;
mod format;
mod hooks;
mod index;
mod load;
mod remove;
mod review;
mod servers;
#[cfg(test)]
mod tests;

pub use elsewhere::{Ended, EventElsewhere, HooksElsewhere, HooksThere, Moment, RefusedBy};
pub use format::{Format, Ignored, Kind, Notice, Warning, Why};
pub(in crate::harness) use hooks::{Allowed, Hooks};
pub use hooks::{HookEvent, HookState, HookView};
pub use index::{Altered, Scope, Source, State};
pub(in crate::harness) use index::{COPIES, DATA, DIR};
pub(in crate::harness) use load::{reserved, scope_of, Loaded, LoadedOne, TaskExtensions};
pub use load::{GivenFile, GivenSkill, GivenSkills};
pub use review::{Ask, Changes, FileChange, Installed, Review};
pub use servers::Unpinned;

use super::systems::Limits;
use super::Harness;
use crate::flags::Flag;
use format::Package;
use hooks::HookDecision;
use index::{Entry, Index};
use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

/// Of an extension, whatever it is read from.
pub(in crate::harness) const LIMITS: Limits = Limits {
    noun: "extension",
    entries: 2048,
    depth: 12,
    files: 512,
    file: 1024 * 1024,
    bytes: 8 * 1024 * 1024,
    foreign: true,
    checkout: false,
};
/// Projects one extension may be kept to.
const PROJECTS_MAX: usize = 200;

/// Why an extension was not read, installed, changed or removed. The word before the `:` is
/// what a client goes by.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ExtensionError {
    /// The flag is off.
    #[error("extension_off: extensions are turned off (extensions)")]
    Off,
    /// A request that names nothing.
    #[error("extension_invalid: {0}")]
    Invalid(String),
    /// What was read is not there any more, or not as it was read.
    #[error("extension_changed: {0}. Read the extension again.")]
    Changed(&'static str),
    /// A name another extension has.
    #[error("extension_name_taken: {0}")]
    NameTaken(String),
    /// It is not one, or holds something that is never installed.
    #[error("extension_refused: {0}")]
    Refused(String),
    /// The entry is not the one that was read, or is gone.
    #[error("extension_revision: this extension changed since it was read. Read the list again.")]
    Revision,
    /// Another holder kept the list too long.
    #[error("extension_busy: the extensions are being written by another program. Try again.")]
    Busy,
    /// Its source did not answer.
    #[error("extension_unreachable: {0}")]
    Unreachable(String),
    /// The disk, the journal or a vault failed.
    #[error("extension_failed: {0}")]
    Failed(String),
}

impl ExtensionError {
    /// The word a client reads, before the explanation.
    pub fn code(&self) -> String {
        let text = self.to_string();
        text.split_once(':')
            .map_or(text.clone(), |(code, _)| code.to_owned())
    }
}

/// A skill, a command or a server, as the user reads it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Component {
    /// What it is.
    pub kind: Kind,
    /// The name it is called by.
    pub name: String,
    /// What its author says of it; empty for a server.
    pub description: String,
    /// Where it is in the package.
    pub path: String,
    /// Only the user calls it.
    pub user_only: bool,
    /// Why a session of Bash does not get it.
    pub kernel_only: Option<String>,
    /// For a server.
    pub server: Option<ServerView>,
}

/// What a server runs or reaches, as its author wrote it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerView {
    /// `stdio`, `http` or `sse`.
    pub transport: &'static str,
    /// The program and each of its arguments, whole.
    pub command: Vec<String>,
    /// The folder of the extension it works in, when it says one.
    pub folder: Option<String>,
    /// The address of a service.
    pub url: Option<String>,
    /// Its host.
    pub host: Option<String>,
    /// Variables of this machine it receives, by name.
    pub variables: Vec<String>,
    /// What it is given beside them, as written.
    pub environment: Vec<(String, String)>,
    /// Names of the headers sent to a service.
    pub headers: Vec<String>,
    /// Why the fingerprint does not cover all of it.
    pub unpinned: Vec<Unpinned>,
    /// For a service of an installed extension: whether a sign-in is kept for it.
    pub signed_in: Option<bool>,
}

/// What a package holds, as the user reads it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Contents {
    /// Its layout.
    pub format: Format,
    /// The name it calls itself.
    pub name: String,
    /// Its name for people.
    pub title: Option<String>,
    /// As its author writes it: it says nothing sure of what changed.
    pub version: Option<String>,
    /// What its author says of it.
    pub description: Option<String>,
    /// Who its manifest names.
    pub author: Option<String>,
    /// Servers first, then skills, then commands.
    pub components: Vec<Component>,
    /// The commands it may run by itself, each once the user allowed it.
    pub hooks: Vec<HookView>,
    /// What it holds that is not loaded.
    pub ignored: Vec<Ignored>,
    /// Remarks on what is loaded.
    pub warnings: Vec<Warning>,
}

/// An accepted extension, as the user reads it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExtensionView {
    /// What names it in every call.
    pub id: String,
    /// The name it calls itself.
    pub name: String,
    /// The version accepted, as its author writes it.
    pub version: Option<String>,
    /// The fingerprint of the accepted copy.
    pub digest: String,
    /// Where it was read.
    pub source: Source,
    /// The commit it was read at, for a repository.
    pub commit: Option<String>,
    /// Where it is loaded.
    pub scope: Scope,
    /// Where it stands.
    pub state: State,
    /// A change names the one that was read.
    pub revision: u64,
    /// Unix milliseconds.
    pub installed_ms: i64,
    /// Its last change.
    pub updated_ms: i64,
    /// What its copy holds; nothing once it is suspended.
    pub contents: Option<Contents>,
}

/// What the harness keeps in memory for the extensions.
#[derive(Default)]
pub(super) struct Runtime {
    /// The sources read and not accepted yet, by the identifier the user accepts one with.
    reviews: Mutex<HashMap<String, review::Read>>,
    /// The hooks that run now.
    started: hooks::Started,
    /// What the sessions of another harness were told, by session.
    elsewhere: Mutex<HashMap<String, elsewhere::Told>>,
    /// The hooks that ran around a call since the session was last told of its own, by session: one
    /// allowed during a turn is known nowhere else.
    ran: Mutex<HashMap<String, BTreeSet<(String, String)>>>,
}

impl Runtime {
    pub(in crate::harness) fn note_ran(&self, session: &str, one: &hooks::Allowed) {
        let mut ran = self.ran.lock().unwrap_or_else(|p| p.into_inner());
        let ran = ran.entry(session.to_owned()).or_default();
        ran.insert((one.id.clone(), one.digest.clone()));
    }

    fn take_ran(&self, session: &str) -> BTreeSet<(String, String)> {
        let mut ran = self.ran.lock().unwrap_or_else(|p| p.into_inner());
        ran.remove(session).unwrap_or_default()
    }
}

/// Whether the address `url` may be repeated: one that is read, which holds nobody's password.
pub fn address_is_public(url: &str) -> bool {
    orcharness_kernel_git::fetch_tree::check_address(url.trim()).is_ok()
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as i64)
}

fn failed(error: impl std::fmt::Display) -> ExtensionError {
    ExtensionError::Failed(error.to_string())
}

impl Package {
    fn components(&self) -> Vec<Component> {
        let texts = self.texts.iter().map(|text| Component {
            kind: match text.command {
                true => Kind::Command,
                false => Kind::Skill,
            },
            name: text.name.clone(),
            description: text.description.clone(),
            path: super::shown::text(&text.folder),
            user_only: text.user_only,
            kernel_only: text.kernel_only.clone(),
            server: None,
        });
        let servers = self.servers.iter().map(|server| Component {
            kind: Kind::Server,
            name: server.name.clone(),
            description: String::new(),
            path: String::new(),
            user_only: false,
            kernel_only: None,
            server: Some(server_view(server)),
        });
        let mut components: Vec<Component> = servers.chain(texts).collect();
        components.sort_by(|a, b| (a.kind, &a.name).cmp(&(b.kind, &b.name)));
        components
    }

    /// What it holds, in the copy whose fingerprint is `copy`, once `decided` was said of its
    /// hooks. A client that shows no hook reads all the same that some do not run, or that some do.
    fn contents(&self, copy: &str, decided: &[HookDecision]) -> Contents {
        let hooks: Vec<HookView> = self
            .hooks
            .iter()
            .map(|hook| hook.view(copy, decided))
            .collect();
        let allowed = |hook: &&HookView| hook.state == HookState::Allowed;
        let (all, allowed) = (hooks.len(), hooks.iter().filter(allowed).count());
        let (mut ignored, mut warnings) = (self.ignored.clone(), self.warnings.clone());
        if allowed < all {
            ignored.push(Ignored {
                kind: "hooks",
                path: hooks::FILE.into(),
                why: Why::Hooks,
                reason: format!(
                    "{} of its {all} commands may not run: each one waits for the user to allow it",
                    all - allowed
                ),
            });
            ignored.sort_by(|a, b| (a.kind, &a.path).cmp(&(b.kind, &b.path)));
        }
        if allowed > 0 {
            warnings.push(Warning {
                notice: Notice::Hooks,
                path: hooks::FILE.into(),
                text: format!(
                    "{allowed} of its {all} commands, which the user allowed, run by themselves outside the sandbox"
                ),
            });
        }
        Contents {
            format: self.format,
            name: self.name.clone(),
            title: self.title.clone(),
            version: self.version.clone(),
            description: self.description.clone(),
            author: self.author.clone(),
            components: self.components(),
            hooks,
            ignored,
            warnings,
        }
    }
}

fn server_view(server: &servers::Server) -> ServerView {
    use super::shown::text;
    let given = |pairs: &[(String, String)]| -> Vec<(String, String)> {
        pairs
            .iter()
            .map(|(name, value)| (text(name), text(value)))
            .collect()
    };
    let view = ServerView {
        transport: "stdio",
        command: Vec::new(),
        folder: None,
        url: None,
        host: None,
        variables: server.variables(),
        environment: Vec::new(),
        headers: Vec::new(),
        unpinned: server.unpinned(),
        signed_in: None,
    };
    match &server.kind {
        servers::Kind::Stdio {
            command,
            args,
            env,
            cwd,
        } => ServerView {
            command: servers::command_shown(command, args),
            folder: cwd.as_deref().map(text),
            environment: given(env),
            ..view
        },
        servers::Kind::Remote {
            transport,
            url,
            headers,
        } => ServerView {
            transport: match transport {
                orcharness_kernel_mcp::TransportKind::Sse => "sse",
                _ => "http",
            },
            url: Some(text(&orcharness_kernel_mcp::redact::url(url, &[]))),
            host: Some(servers::host(url)),
            headers: headers.iter().map(|(name, _)| text(name)).collect(),
            ..view
        },
    }
}

impl Harness {
    /// Whether extensions are read and loaded.
    pub fn extensions_enabled(&self) -> bool {
        self.config.flags.on(Flag::Extensions)
    }

    fn extensions_on(&self) -> Result<(), ExtensionError> {
        match self.extensions_enabled() {
            true => Ok(()),
            false => Err(ExtensionError::Off),
        }
    }

    fn extension_index(&self) -> Result<Option<Index<'_>>, ExtensionError> {
        Index::hold(&self.config.data_dir, &self.journal, false, None)
    }

    /// The index held for a change, made when it is the first.
    fn extension_index_held(&self) -> Result<Index<'_>, ExtensionError> {
        let index = Index::hold(&self.config.data_dir, &self.journal, true, None)?;
        index.ok_or_else(|| failed("the list of extensions could not be made"))
    }

    /// What `package` holds, a rule of the organization that stops its hooks included.
    fn contents_of(&self, package: &Package, copy: &str, decided: &[HookDecision]) -> Contents {
        let mut contents = package.contents(copy, decided);
        let blocked = self.org_extension_hooks().err();
        for hook in &mut contents.hooks {
            hook.blocked = blocked.as_ref().map(ToString::to_string);
        }
        contents
    }

    fn extension_data(&self, id: &str) -> PathBuf {
        self.config.data_dir.join(DATA).join(id)
    }

    /// The accepted extensions, by name, each with what its copy holds.
    pub fn extensions(&self) -> Result<Vec<ExtensionView>, ExtensionError> {
        self.extensions_on()?;
        let Some(index) = self.extension_index()? else {
            return Ok(Vec::new());
        };
        let (root, entries) = (index.root.clone(), index.entries.clone());
        drop(index);
        Ok(entries
            .into_iter()
            .map(|entry| self.extension_view(&root, entry))
            .collect())
    }

    fn extension_view(&self, root: &Path, entry: Entry) -> ExtensionView {
        let mut entry = entry;
        let contents = match entry.state {
            State::Active | State::Off => {
                let copy = index::copy_of(root, &entry.id, &entry.digest);
                match index::verified(&copy, &entry.digest) {
                    Ok(snapshot) => Package::read(&snapshot, &entry.id).ok().map(|package| {
                        let mut contents = self.contents_of(&package, &entry.digest, &entry.hooks);
                        for service in package.services() {
                            let signed_in = self.extension_signed_in(&entry.id, &service);
                            let mut components = contents.components.iter_mut();
                            let server = components.find(|one| {
                                matches!(one.kind, Kind::Server) && one.name == service.0
                            });
                            if let Some(server) = server.and_then(|one| one.server.as_mut()) {
                                server.signed_in = signed_in;
                            }
                        }
                        contents
                    }),
                    Err(_) => {
                        // Told as it is now; kept so by the message or the start that meets it.
                        if let Some(suspended) = self.suspend_extension(&entry) {
                            entry = suspended;
                        }
                        None
                    }
                }
            }
            State::Suspended(_) | State::Removing => None,
        };
        ExtensionView {
            id: entry.id,
            name: entry.name,
            version: entry.version,
            digest: entry.digest,
            source: entry.source,
            commit: entry.commit,
            scope: entry.scope,
            state: entry.state,
            revision: entry.revision,
            installed_ms: entry.installed,
            updated_ms: entry.updated,
            contents,
        }
    }

    /// The projects of the folders the user names, each once. One of `kept` that is no longer
    /// there stays: an extension is not taken away from a disk that is not plugged in.
    fn extension_scope(&self, scope: Scope, kept: Option<&Scope>) -> Result<Scope, ExtensionError> {
        let Scope::Projects(folders) = scope else {
            return Ok(Scope::All);
        };
        let kept: &[PathBuf] = match kept {
            Some(Scope::Projects(projects)) => projects,
            _ => &[],
        };
        let mut projects = Vec::new();
        for folder in folders {
            let project = match self.memory_project(&folder) {
                Ok(Some(project)) => project,
                _ if kept.contains(&folder) => folder,
                Ok(None) => {
                    return Err(ExtensionError::Invalid(
                        "a session without a project has none to keep an extension to".into(),
                    ))
                }
                Err(_) => {
                    return Err(ExtensionError::Invalid(format!(
                        "no folder at {}",
                        super::shown::text(&folder.display().to_string())
                    )))
                }
            };
            if !projects.contains(&project) {
                projects.push(project);
            }
        }
        if projects.is_empty() || projects.len() > PROJECTS_MAX {
            return Err(ExtensionError::Invalid(format!(
                "1 to {PROJECTS_MAX} projects are expected"
            )));
        }
        projects.sort();
        Ok(Scope::Projects(projects))
    }

    /// Installs what the user read in the review `review`, whose fingerprint they accept, in
    /// `scope` (where it was, for a version that replaces another). Asked again, the same
    /// acceptance answers the entry it made.
    pub fn extension_install(
        &self,
        review: &str,
        digest: &str,
        scope: Option<Scope>,
    ) -> Result<ExtensionView, ExtensionError> {
        self.extensions_on()?;
        let mut index = self.extension_index_held()?;
        if let Some(done) = index
            .entries
            .iter()
            .find(|one| one.review == review && one.digest == digest)
        {
            let (root, done) = (index.root.clone(), done.clone());
            drop(index);
            return Ok(self.extension_view(&root, done));
        }
        let read = self.read_review(review)?;
        let snapshot = read.files(&index.root, review, digest)?;
        let package = Package::read(&snapshot, &read.fallback).map_err(ExtensionError::Refused)?;
        let current = index.find(&package.id).cloned();
        if let Some(taken) = taken(&index, &package, &read.source) {
            return Err(ExtensionError::NameTaken(taken));
        }
        // The version it was compared with is still the one it replaces.
        if read.replaces != current.as_ref().map(|entry| entry.revision) {
            return Err(ExtensionError::Revision);
        }
        if current
            .as_ref()
            .is_some_and(|entry| entry.state == State::Removing)
        {
            return Err(ExtensionError::Revision);
        }
        if current.is_none() && index.entries.len() >= index::EXTENSIONS_MAX {
            return Err(ExtensionError::Refused(format!(
                "{} extensions are installed already: remove one first",
                index::EXTENSIONS_MAX
            )));
        }
        let kept = current.as_ref().map(|entry| &entry.scope);
        let scope = match (scope, kept) {
            (Some(scope), kept) => self.extension_scope(scope, kept)?,
            (None, Some(kept)) => kept.clone(),
            (None, None) => {
                return Err(ExtensionError::Invalid(
                    "say which projects it is for".into(),
                ))
            }
        };
        let now = now_ms();
        let services = package.services();
        let entry = index.put(Entry {
            id: package.id.clone(),
            name: package.name.clone(),
            title: package.title.clone(),
            version: package.version.clone(),
            digest: digest.to_owned(),
            source: read.source.clone(),
            commit: read.commit.clone(),
            scope,
            state: State::Active,
            revision: 0,
            installed: current.as_ref().map_or(now, |entry| entry.installed),
            updated: now,
            review: review.to_owned(),
            names: package.names(),
            services: services.clone(),
            hooks: current.as_ref().map_or_else(Vec::new, |entry| {
                hooks::carried(&entry.hooks, &package.hooks)
            }),
        });
        index.room()?;
        index.publish(&package.id, digest, &snapshot)?;
        index.write()?;
        let root = index.root.clone();
        drop(index);
        self.forget_review(&root, review);
        // The sign-ins of the services this version no longer has.
        for service in current.into_iter().flat_map(|entry| entry.services) {
            if !services.contains(&service) {
                let _ = self.erase_extension_login(&entry.id, &service);
            }
        }
        Ok(self.extension_view(&root, entry))
    }

    /// Turns an extension on or off, or changes its projects, as of the next message.
    pub fn extension_set(
        &self,
        id: &str,
        revision: u64,
        enabled: Option<bool>,
        scope: Option<Scope>,
    ) -> Result<ExtensionView, ExtensionError> {
        self.extensions_on()?;
        let mut index = self.extension_index()?.ok_or(ExtensionError::Revision)?;
        let mut entry = index.find(id).cloned().ok_or(ExtensionError::Revision)?;
        if entry.revision != revision || entry.state == State::Removing {
            return Err(ExtensionError::Revision);
        }
        let placed = scope.is_some();
        if let Some(scope) = scope {
            entry.scope = self.extension_scope(scope, Some(&entry.scope))?;
        }
        match (enabled, entry.state) {
            (None, _) => {}
            (Some(_), State::Suspended(_)) => {
                return Err(ExtensionError::Refused(
                    "it changed on the disk: install it again to load it".into(),
                ))
            }
            (Some(true), _) => entry.state = State::Active,
            (Some(false), _) => entry.state = State::Off,
        }
        entry.updated = now_ms();
        let entry = index.put(entry);
        if placed {
            index.room()?;
        }
        index.write()?;
        let root = index.root.clone();
        drop(index);
        if entry.state == State::Off {
            self.stop_extension_hooks(id, None)?;
        }
        Ok(self.extension_view(&root, entry))
    }

    /// Once, when the host opens: what a stopped process left half done is finished or undone.
    /// Never fails the opening: an extension that cannot be settled is not loaded.
    pub fn recover_extensions(&self) -> Result<(), ExtensionError> {
        if !self.extensions_enabled() {
            return Ok(());
        }
        let Some(index) = self.extension_index()? else {
            return Ok(());
        };
        let root = index.root.clone();
        let swept = index.sweep();
        let removing: Vec<String> = index
            .entries
            .iter()
            .filter(|entry| entry.state == State::Removing)
            .map(|entry| entry.id.clone())
            .collect();
        drop(index);
        self.sweep_reviews(&root);
        for id in removing {
            self.finish_removal(&id)?;
        }
        swept
    }
}

/// Why the final names of `package` cannot be its own, for an extension read from `source`.
fn taken(index: &Index<'_>, package: &Package, source: &Source) -> Option<String> {
    let names = package.names();
    for entry in &index.entries {
        if entry.id == package.id {
            if !entry.source.same_place(source) {
                return Some(format!(
                    "an extension named {} is installed from another place: remove it first",
                    entry.name
                ));
            }
            continue;
        }
        if let Some(name) = entry.names.iter().find(|name| names.contains(name)) {
            return Some(format!("the extension {} already has {name}", entry.name));
        }
    }
    None
}
