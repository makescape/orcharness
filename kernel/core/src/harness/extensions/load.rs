//! What the sessions of a project get of the extensions. Read again before every message, each
//! copy against the fingerprint the user accepted: one that differs is suspended, the thread
//! says so and the session goes on without it. Read once more before a server starts.
use super::format::{Package, Text, ROOTS, SKILL_FOLDER};
use super::hooks::{lapsed, running, HookDecision, Lapsed};
use super::index::{copy_of, step, verified, Altered, Entry, Index, State};
use super::servers::Places;
use super::{failed, ExtensionError};
use crate::harness::mcp_servers::Entry as Server;
use crate::harness::trust::DeclarationKind;
use crate::harness::{Harness, HarnessError, HarnessState, Task};
use orcharness_kernel_mcp::{Launch, ServerSpec};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::fs::File;
use std::path::{Path, PathBuf};
use std::sync::Weak;

const SUSPENDED: &str = "extension.suspended";
/// The list could not be read for this message: no extension is loaded for it.
const UNREAD: &str = "extension.unread";
/// Hooks the user had allowed changed with the extension: none of them runs until allowed again.
pub(super) const LAPSED: &str = "extension.hooks";
const SCOPE: &str = "extension:";

/// Who declared the servers of the extension `id`, for their sign-ins
/// ([`ServerSpec::credential_scope`]) and to find them again.
pub(in crate::harness) fn scope_of(id: &str) -> String {
    format!("{SCOPE}{id}")
}

/// One extension, its copy just checked.
pub(in crate::harness) struct LoadedOne {
    pub id: String,
    pub digest: String,
    pub package: Package,
    /// Its copy.
    pub root: PathBuf,
    /// What its servers keep, whether it is there yet or not.
    pub data: PathBuf,
    /// What the user decided of its hooks, in this version or before.
    pub(super) decided: Vec<HookDecision>,
    /// The project it was read for, as [`orcharness_kernel_mcp::Package::session`].
    session: Option<Option<PathBuf>>,
}

/// The extensions of one project, now.
#[derive(Default)]
pub(in crate::harness) struct Loaded {
    pub each: Vec<LoadedOne>,
    /// Those of the project that are not loaded, something having changed them.
    pub suspended: Vec<(Entry, Altered)>,
}

/// What a session was already told.
#[derive(Default, Clone)]
pub(in crate::harness) struct TaskExtensions {
    told: BTreeSet<String>,
    /// The hooks of each extension that ran in it ([`Lapsed::missing`]).
    had: BTreeMap<String, BTreeSet<String>>,
}

impl TaskExtensions {
    /// The hooks that ran in it since, by extension and fingerprint ([`Runtime::take_ran`]).
    pub(super) fn ran(&mut self, loaded: &Loaded, ran: BTreeSet<(String, String)>) {
        for one in &loaded.each {
            let ran = |kept: &&HookDecision| ran.contains(&(one.id.clone(), kept.digest.clone()));
            let said = one.decided.iter().filter(ran).map(|kept| kept.said.clone());
            self.had.entry(one.id.clone()).or_default().extend(said);
        }
    }

    /// `next` was not received: its news is still to tell, and what ran since is known all the same.
    pub(super) fn unheard(&mut self, next: Self) {
        for (id, hooks) in next.had {
            self.had.entry(id).or_default().extend(hooks);
        }
    }

    /// What a session is told of the hooks the user had allowed and that no longer run, once for
    /// a version. A hook may be a guard its user counts on; one they never allowed is theirs to
    /// look at.
    pub(super) fn lapsed(&mut self, loaded: &Loaded) -> Vec<Value> {
        let mut told = Vec::new();
        for one in &loaded.each {
            let hooks = &one.package.hooks;
            let Lapsed { again, missing } = lapsed(hooks, &one.digest, &one.decided);
            let had = self.had.entry(one.id.clone()).or_default();
            // Nothing is left to decide of those that are gone: it is news for a session that had
            // them, once, not for each one to come.
            let lost = missing.iter().filter(|said| had.remove(*said)).count();
            let gone = lost.min(missing.len().saturating_sub(again.replaced));
            had.extend(running(hooks, &one.digest, &one.decided));
            // One notice for a version, however many are decided since.
            let news = format!("{} {}", one.id, one.digest);
            if again.all() + gone > 0 && self.told.insert(news) {
                let (name, count) = (&one.package.name, again.all());
                let mut said = json!({ "id": one.id, "name": name, "count": count });
                if gone > 0 {
                    said["gone"] = json!(gone);
                }
                told.push(said);
            }
        }
        told
    }
}

/// A skill or a command, for a harness that copies it itself.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GivenSkill {
    /// The name it is called by, whatever its own header says.
    pub name: String,
    /// What the model reads before it chooses it.
    pub description: String,
    /// The extension it comes from; `None` for a skill of the project the user trusts.
    pub extension: Option<String>,
    /// Its folder; that of the one file for a command.
    pub folder: PathBuf,
    /// A prompt of one file, which only the user calls.
    pub command: bool,
    /// Only the user calls it.
    pub user_only: bool,
    /// Its files, relative to `folder`: the first is the text to read.
    pub files: Vec<GivenFile>,
}

/// A file of a skill.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GivenFile {
    /// Relative to the folder, with `/`.
    pub path: String,
    /// What it holds: another content is not copied.
    pub sha256: String,
    /// Its owner may run it.
    pub executable: bool,
}

/// What another harness of this machine loads beside the user's own skills.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GivenSkills {
    /// The project's, then those of the extensions.
    pub skills: Vec<GivenSkill>,
    /// `(id, name, copy or index)` of the extensions that changed on the disk.
    pub suspended: Vec<(String, String, Altered)>,
    /// The project declares skills and the user has not trusted what it declares.
    pub untrusted: bool,
}

/// `text` with the folders of the copy where it names them.
fn placed(text: &str, root: &Path, folder: &Path) -> String {
    let put = |text: String, name: &str, folder: &Path| {
        text.replace(&format!("${{{name}}}"), &folder.to_string_lossy())
    };
    let text = ROOTS
        .iter()
        .fold(text.to_owned(), |text, name| put(text, name, root));
    put(text, SKILL_FOLDER, folder)
}

impl LoadedOne {
    pub fn texts(&self) -> &[Text] {
        &self.package.texts
    }

    /// What the model reads of `text`, and where its files are: for a session that reads the
    /// copy itself.
    pub fn read(&self, text: &Text) -> (String, PathBuf) {
        let path = self.root.join(&text.folder);
        let folder = match text.command {
            true => path.parent().unwrap_or(&self.root),
            false => &path,
        };
        (placed(&text.body, &self.root, folder), path)
    }

    /// Its servers, each from its copy, or why one cannot start.
    pub fn servers(&self) -> Vec<(String, Result<Server, String>)> {
        let places = Places {
            root: &self.root,
            data: &self.data,
        };
        let servers = self.package.servers.iter();
        servers
            .map(|server| (server.name.clone(), server.entry(places)))
            .collect()
    }
}

impl Package {
    /// Its services, `(final name, address as written)`.
    pub(super) fn services(&self) -> Vec<(String, String)> {
        let address = |server: &super::servers::Server| match &server.kind {
            super::servers::Kind::Remote { url, .. } => Some((server.name.clone(), url.clone())),
            super::servers::Kind::Stdio { .. } => None,
        };
        self.servers.iter().filter_map(address).collect()
    }
}

impl Harness {
    /// The extensions of `project` (those of every session alone without one), each copy read
    /// whole and checked.
    pub(in crate::harness) fn extensions_of(
        &self,
        project: Option<&Path>,
    ) -> Result<Loaded, ExtensionError> {
        let mut loaded = Loaded::default();
        if !self.extensions_enabled() {
            return Ok(loaded);
        }
        let Some(index) = self.extension_index()? else {
            return Ok(loaded);
        };
        let root = index.root.clone();
        let entries: Vec<Entry> = index
            .entries
            .iter()
            .filter(|entry| entry.scope.holds(project))
            .cloned()
            .collect();
        drop(index);
        let data = root.parent().unwrap_or(&root).join(super::DATA);
        for entry in entries {
            match entry.state {
                State::Off | State::Removing => {}
                State::Suspended(why) => loaded.suspended.push((entry, why)),
                State::Active => {
                    let copy = copy_of(&root, &entry.id, &entry.digest);
                    let package = verified(&copy, &entry.digest)
                        .ok()
                        .and_then(|snapshot| Package::read(&snapshot, &entry.id).ok());
                    match package {
                        Some(package) => loaded.each.push(LoadedOne {
                            data: data.join(&entry.id),
                            id: entry.id,
                            digest: entry.digest,
                            package,
                            root: copy,
                            decided: entry.hooks,
                            session: Some(project.map(Path::to_path_buf)),
                        }),
                        None => {
                            if let Some(entry) = self.suspend_extension(&entry) {
                                loaded.suspended.push((entry, Altered::Copy));
                            }
                        }
                    }
                }
            }
        }
        Ok(loaded)
    }

    /// Marks `entry`, whose copy is not the one accepted, until it is installed again. `None` when
    /// it is another entry by now: its copy was being replaced or removed.
    pub(super) fn suspend_extension(&self, entry: &Entry) -> Option<Entry> {
        let suspended = || -> Result<Option<Entry>, ExtensionError> {
            let Some(mut index) = self.extension_index()? else {
                return Ok(None);
            };
            let Some(current) = index
                .find(&entry.id)
                .filter(|one| one.revision == entry.revision)
            else {
                return Ok(None);
            };
            // Read again with nobody writing.
            if verified(&index.copy(&entry.id, &entry.digest), &entry.digest).is_ok() {
                return Ok(None);
            }
            let mut current = current.clone();
            current.state = State::Suspended(Altered::Copy);
            current.updated = super::now_ms();
            let current = index.put(current);
            index.write()?;
            Ok(Some(current))
        };
        // Kept or not, it is not loaded.
        suspended().unwrap_or_else(|_| {
            let mut entry = entry.clone();
            entry.state = State::Suspended(Altered::Copy);
            Some(entry)
        })
    }

    /// [`Harness::extensions_of`] a session, which is told once of each one that changed on the
    /// disk, and of a list that could not be read.
    pub(in crate::harness) fn extensions_of_task(
        &self,
        task: &mut Task,
    ) -> Result<Loaded, HarnessError> {
        if !self.extensions_enabled() {
            return Ok(Loaded::default());
        }
        let project = self.memory_project_of_task(task);
        let loaded = match self.extensions_of(project.as_deref()) {
            Ok(loaded) => loaded,
            Err(error) => {
                let said = json!({ "reason": error.code() });
                self.record(&task.id, None, UNREAD, said)?;
                return Ok(Loaded::default());
            }
        };
        for (entry, why) in &loaded.suspended {
            let news = format!("{} {}", entry.id, entry.revision);
            if task.extensions.told.insert(news) {
                let said = json!({ "id": entry.id, "name": entry.name, "why": why });
                self.record(&task.id, None, SUSPENDED, said)?;
            }
        }
        if self.config.declared_mcp && !task.offline {
            let ran = self.extensions.take_ran(&task.id);
            task.extensions.ran(&loaded, ran);
            for said in task.extensions.lapsed(&loaded) {
                self.record(&task.id, None, LAPSED, said)?;
            }
        }
        Ok(loaded)
    }

    /// The skills another harness loads for a session in `folder` (none without a project), beside
    /// the user's own: those the project declares, once the user trusts it as it is, and those of
    /// the extensions.
    pub fn skills_given(&self, folder: Option<&Path>) -> Result<GivenSkills, HarnessError> {
        let mut given = GivenSkills::default();
        if let Some(folder) = folder {
            self.project_skills_given(folder, &mut given)?;
        }
        let project = match folder.map(|folder| self.memory_project(folder)) {
            Some(Ok(project)) => project,
            Some(Err(error)) => return Err(error.into()),
            None => None,
        };
        let loaded = self
            .extensions_of(project.as_deref())
            .map_err(HarnessError::Extension)?;
        given.suspended = loaded
            .suspended
            .iter()
            .map(|(entry, why)| (entry.id.clone(), entry.name.clone(), *why))
            .collect();
        for one in &loaded.each {
            for text in one.texts().iter().filter(|text| text.kernel_only.is_none()) {
                given.skills.push(one.given(text));
            }
        }
        Ok(given)
    }

    fn project_skills_given(
        &self,
        folder: &Path,
        given: &mut GivenSkills,
    ) -> Result<(), HarnessError> {
        use crate::harness::trust::{declare, Declarations};
        let (root, dir) = self.task_root(folder)?;
        let found = Declarations::read_down(&root, &dir);
        let declares = found
            .items
            .iter()
            .any(|one| one.kind == DeclarationKind::Skill);
        if !declares {
            return Ok(());
        }
        let trusted = self.trusted_of(found, || self.project_of_folder(folder))?;
        given.untrusted = trusted.is_empty();
        let mut skills: Vec<_> = trusted
            .iter()
            .filter(|one| one.kind == DeclarationKind::Skill)
            .filter_map(|one| Some((one.source.strip_suffix("/SKILL.md")?, one)))
            .collect();
        // The deepest folder first, as a session of the Kernel finds them.
        skills.sort_by_key(|(folder, _)| {
            (
                std::cmp::Reverse(folder.split('/').count()),
                folder.to_owned(),
            )
        });
        for (skill, declared) in skills {
            let Ok(files) = declare::skill_listing(&root, skill) else {
                continue;
            };
            if declare::listing_digest(&files) != declared.sha256 {
                continue;
            }
            let folder = root.join(skill);
            let Ok(text) = std::fs::read_to_string(folder.join("SKILL.md")) else {
                continue;
            };
            let front = crate::harness::skills::frontmatter::parse_lenient(&text, &declared.name);
            let Ok(front) = front else {
                continue;
            };
            if given.skills.iter().any(|one| one.name == front.name) {
                continue;
            }
            given.skills.push(GivenSkill {
                name: front.name,
                description: front.description,
                extension: None,
                command: false,
                user_only: front.disable_model_invocation,
                files: given_files(&files, |path| runs(&folder.join(path))),
                folder,
            });
        }
        Ok(())
    }

    /// Before a server of an extension starts: its extension is still active, and its copy is
    /// still the one accepted. Its data folder is made. The list is held by what is returned: kept
    /// until the process is there, nothing takes the extension away in between, as for a hook
    /// ([`Harness::start_hook`]).
    fn check_extension_start(&self, spec: &ServerSpec) -> Result<Option<File>, String> {
        let Some(package) = &spec.package else {
            return Ok(None);
        };
        let refused = |why: &str| format!("MCP server {}: not started, {why}", spec.name);
        let index = self
            .extension_index()
            .map_err(|error| refused(&error.to_string()))?;
        let entry = index
            .as_ref()
            .and_then(|index| index.find(&package.id))
            .filter(|entry| entry.state == State::Active && entry.digest == package.digest)
            .filter(|entry| {
                let session = package.session.as_ref();
                session.is_none_or(|project| entry.scope.holds(project.as_deref()))
            })
            .cloned()
            .ok_or_else(|| refused("its extension is no longer installed as it was"))?;
        if verified(&package.root, &package.digest).is_err() {
            drop(index);
            self.suspend_extension(&entry);
            return Err(refused(
                "its extension changed on the disk: install it again",
            ));
        }
        orcharness_kernel_platform::private_dir(&package.data)
            .map_err(failed)
            .map_err(|error| refused(&error.to_string()))?;
        let Some(cwd) = &spec.cwd else {
            return Err(refused("it has no folder to work in"));
        };
        // One in the data folder is made on its first start, and the server may have made it a
        // link since.
        let resolved = |path: &Path| orcharness_kernel_platform::canonicalize(path).ok();
        if cwd.starts_with(&package.data) && !cwd.exists() {
            orcharness_kernel_platform::private_dir(cwd)
                .map_err(|error| refused(&error.to_string()))?;
        }
        let inside = resolved(cwd).is_some_and(|cwd| {
            [&package.root, &package.data]
                .iter()
                .filter_map(|folder| resolved(folder))
                .any(|folder| cwd.starts_with(folder))
        });
        match inside {
            true => Ok(index.map(Index::into_lock)),
            false => Err(refused("its working folder leaves the extension")),
        }
    }

    /// How the stdio servers of a hub start: any other server as it always did, one of an
    /// extension once [`Harness::check_extension_start`] agrees. It never keeps the harness open.
    pub(in crate::harness) fn stdio_launcher(
        &self,
        folder: Option<PathBuf>,
    ) -> orcharness_kernel_mcp::Launcher {
        let start = crate::mcp::stdio_launcher(folder);
        let harness: Weak<HarnessState> = std::sync::Arc::downgrade(&self.0);
        std::sync::Arc::new(move |spec: &ServerSpec| {
            if spec.package.is_none() {
                return start(spec);
            }
            let harness = harness.upgrade().map(Harness);
            let harness = harness.ok_or("the harness is closing")?;
            let held = harness.check_extension_start(spec)?;
            step("server-starts");
            let command = start(spec)?.command;
            Ok(Launch { command, held })
        })
    }

    /// The server `name` of an installed extension, for a sign-in outside any session.
    pub(in crate::harness) fn extension_server(
        &self,
        name: &str,
    ) -> Option<Result<ServerSpec, String>> {
        if !self.extensions_enabled() {
            return None;
        }
        let index = self.extension_index().ok()??;
        let named = |entry: &&Entry| {
            entry.state == State::Active && entry.names.iter().any(|one| one == name)
        };
        let entry = index.entries.iter().find(named)?.clone();
        let copy = index.copy(&entry.id, &entry.digest);
        drop(index);
        let snapshot = verified(&copy, &entry.digest).ok()?;
        let package = Package::read(&snapshot, &entry.id).ok()?;
        let one = LoadedOne {
            data: self.extension_data(&entry.id),
            id: entry.id,
            digest: entry.digest,
            package,
            root: copy,
            decided: entry.hooks,
            session: None,
        };
        let (_, server) = one
            .servers()
            .into_iter()
            .find(|(server, _)| server == name)?;
        Some(server.and_then(|server| {
            let found = self.config.mcp_variables.lookup(&server.variables());
            let mut spec = server.resolve(&found)?;
            one.bind(&mut spec);
            Ok(spec)
        }))
    }
}

impl LoadedOne {
    /// Ties `spec`, one of its servers, to its copy and to sign-ins of its own.
    pub fn bind(&self, spec: &mut ServerSpec) {
        spec.credential_scope = scope_of(&self.id);
        spec.package = Some(orcharness_kernel_mcp::Package {
            id: self.id.clone(),
            digest: self.digest.clone(),
            root: self.root.clone(),
            data: self.data.clone(),
            session: self.session.clone(),
        });
    }

    fn given(&self, text: &Text) -> GivenSkill {
        let path = self.root.join(&text.folder);
        let (folder, files) = match text.command {
            false => (path, text.files.clone()),
            true => {
                let name = text.folder.rsplit('/').next().unwrap_or(&text.folder);
                let digest = text
                    .files
                    .first()
                    .map(|(_, digest)| digest.clone())
                    .unwrap_or_default();
                let folder = path.parent().unwrap_or(&self.root).to_path_buf();
                (folder, vec![(name.to_owned(), digest)])
            }
        };
        GivenSkill {
            name: text.name.clone(),
            description: text.description.clone(),
            extension: Some(self.id.clone()),
            command: text.command,
            user_only: text.user_only,
            files: given_files(&files, |file| runs(&folder.join(file))),
            folder,
        }
    }
}

/// `files` with the text to read first.
fn given_files(files: &[(String, String)], runs: impl Fn(&str) -> bool) -> Vec<GivenFile> {
    let mut given: Vec<GivenFile> = files
        .iter()
        .map(|(path, sha256)| GivenFile {
            path: path.clone(),
            sha256: sha256.clone(),
            executable: runs(path),
        })
        .collect();
    given.sort_by_key(|file| file.path != "SKILL.md");
    given
}

fn runs(file: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        file.symlink_metadata()
            .is_ok_and(|meta| meta.is_file() && meta.permissions().mode() & 0o100 != 0)
    }
    #[cfg(not(unix))]
    {
        let _ = file;
        false
    }
}

/// Whether `name` is one only an extension gives a server: a project cannot take its place.
pub(in crate::harness) fn reserved(name: &str) -> bool {
    name.starts_with("ext_")
}
