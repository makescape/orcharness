//! Extensions (`extensionsProtocol`): packages of skills, commands and MCP servers by somebody
//! else, read from a Git repository or a folder, shown to the user, then loaded from the copy
//! they accepted. The Kernel keeps them, for its own sessions and for those of the Bash beside it.
//!
//! `harness_extension_review` reads a source and starts nothing of it. The user reads what it
//! answers, and `harness_extension_install` names the fingerprint they saw.
//!
//! A refusal starts with its code: `extension_changed` (what was read is not there any more: read
//! it again), `extension_name_taken`, `extension_refused` (asked again, it is refused again),
//! `extension_revision` (the entry changed or is gone: read the list again), `extension_busy`
//! (try again), `extension_unreachable` (its source did not answer: try again),
//! `extension_invalid` (an address, a folder or a project that cannot be read as one),
//! `extension_failed` (this machine: disk, journal, vault) and `extension_off`.
//!
//! What an author wrote is given with the characters that hide something escaped.
use serde::{Deserialize, Serialize};

/// The extensions in `harness_status`.
#[derive(Debug, Default, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct ExtensionCapabilities {
    /// Version 1 serves the `harness_extension*` methods. Absent from an older Kernel, and from
    /// one whose flag `extensions` is off. For Bash: its sessions load those of the Kernel beside
    /// it, which alone says whether there are any.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub extensions_protocol: Option<u32>,
    /// Version 1 serves `harness_extension_hook`, and tells the hooks of each extension
    /// ([`ExtensionContents::hooks`]). Absent from a Kernel that runs none. For Bash: its sessions
    /// run those of the Kernel beside it.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub extension_hooks_protocol: Option<u32>,
}

/// Where an extension is read from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(tag = "kind", rename_all = "camelCase", deny_unknown_fields)]
pub enum ExtensionSource {
    /// A Git repository.
    Git {
        /// `https://…`, `ssh://…` or `git@host:path`, with no password nor token in it.
        url: String,
        /// A branch, a tag or a commit; the default branch without one.
        #[serde(default, rename = "ref", skip_serializing_if = "Option::is_none")]
        #[cfg_attr(test, ts(optional))]
        reference: Option<String>,
        /// The folder of the repository that holds the extension; its root without one.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[cfg_attr(test, ts(optional))]
        subdir: Option<String>,
    },
    /// A folder of this machine.
    Folder {
        /// Absolute.
        path: String,
    },
}

/// `harness_extension_review`: one of the two.
#[derive(Debug, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ExtensionReviewCall {
    /// A source to read.
    #[serde(default)]
    #[cfg_attr(test, ts(optional))]
    pub source: Option<ExtensionSource>,
    /// An installed extension, whose own source is read again for a newer version.
    #[serde(default)]
    #[cfg_attr(test, ts(optional))]
    pub id: Option<String>,
}

/// The projects an extension is loaded in.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub enum ExtensionScope {
    /// Every session, one without a project included.
    All,
    /// These projects, each with all its worktrees.
    Projects {
        /// Any folder of each; answered as its repository.
        projects: Vec<String>,
    },
}

/// `harness_extension_install`, answered as an [`ExtensionEntry`]. Sent again, the entry it made.
#[derive(Debug, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ExtensionInstall {
    /// `reviewId` of the review the user read.
    pub review_id: String,
    /// `digest` of that review.
    pub digest: String,
    /// Where it is loaded. Only a version that replaces another may leave it out, and keeps its
    /// own.
    #[serde(default)]
    #[cfg_attr(test, ts(optional))]
    pub scope: Option<ExtensionScope>,
}

/// `harness_extension_set`, answered as an [`ExtensionEntry`]: holds from the next message on.
#[derive(Debug, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ExtensionSet {
    /// The extension.
    pub id: String,
    /// The revision that was read.
    pub revision: u64,
    /// Loaded or not.
    #[serde(default)]
    #[cfg_attr(test, ts(optional))]
    pub enabled: Option<bool>,
    /// Where it is loaded.
    #[serde(default)]
    #[cfg_attr(test, ts(optional))]
    pub scope: Option<ExtensionScope>,
}

/// What the user says of one hook.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub enum ExtensionHookDecision {
    /// It runs at its event.
    Allow,
    /// It never does.
    Refuse,
}

/// `harness_extension_hook`, answered as an [`ExtensionEntry`]: one decision for one hook, which
/// the user read whole. Holds from the next event on; a refusal also stops the one that runs. Sent
/// again, the entry it made. A `digest` that is no longer one of the installed version is refused
/// with `extension_changed`, and an agreement with `extension_refused` when the organization of
/// this machine allows no hook.
#[derive(Debug, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ExtensionHookDecide {
    /// The extension.
    pub id: String,
    /// The revision that was read.
    pub revision: u64,
    /// `digest` of the hook that was read.
    pub digest: String,
    /// What the user says of it.
    pub decision: ExtensionHookDecision,
}

/// `harness_extension_remove`: stops its servers, then erases its copies, its data and its
/// sign-ins.
#[derive(Debug, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ExtensionRemove {
    /// The extension.
    pub id: String,
    /// The revision that was read.
    pub revision: u64,
}

/// The answer of `harness_extension_remove`.
#[derive(Debug, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct ExtensionRemoved {
    /// `false`: it was not installed.
    pub removed: bool,
}

/// The answer of `harness_extensions`.
#[derive(Debug, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct ExtensionList {
    /// By name.
    pub extensions: Vec<ExtensionEntry>,
}

/// Where an extension stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub enum ExtensionState {
    /// Loaded in its projects.
    Active,
    /// Kept, not loaded.
    Off,
    /// Something changed it on the disk: not loaded until it is installed again.
    Suspended,
    /// Its removal began and did not end: asked again, it goes on.
    Removing,
}

/// What was changed, for a suspended one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub enum ExtensionSuspended {
    /// A file of its copy.
    Copy,
    /// The list of the installed extensions: every one of them is suspended.
    Index,
}

/// One installed extension.
#[derive(Debug, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct ExtensionEntry {
    /// What names it in every call.
    pub id: String,
    /// The name it calls itself.
    pub name: String,
    /// The version its author wrote: `digest` alone says what is installed.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub version: Option<String>,
    /// The fingerprint the user accepted.
    pub digest: String,
    /// Where it was read.
    pub source: ExtensionSource,
    /// The commit it was read at, for a repository.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub commit: Option<String>,
    /// Where it is loaded.
    pub scope: ExtensionScope,
    /// Where it stands.
    pub state: ExtensionState,
    /// For a suspended one.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub why: Option<ExtensionSuspended>,
    /// Changes with the entry: a call names the one that was read.
    pub revision: u64,
    /// Unix milliseconds.
    pub installed_ms: i64,
    /// Its last change.
    pub updated_ms: i64,
    /// What its copy holds; absent once it is suspended or being removed.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub contents: Option<ExtensionContents>,
}

/// What a source holds, as `harness_extension_review` answers it.
#[derive(Debug, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct ExtensionReview {
    /// Names what was read, to install it.
    pub review_id: String,
    /// What will name the extension.
    pub id: String,
    /// The fingerprint of every path, content and right to run.
    pub digest: String,
    /// Where it was read.
    pub source: ExtensionSource,
    /// The commit read, for a repository.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub commit: Option<String>,
    /// Number of its files.
    pub files: u32,
    /// Bytes of all of them.
    pub bytes: u64,
    /// What it holds.
    pub contents: ExtensionContents,
    /// Why installing it would be refused: a name another extension has.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub taken: Option<String>,
    /// The installed version it would replace.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub installed: Option<ExtensionInstalled>,
    /// When it can no longer be installed, in Unix milliseconds: an hour after it was read.
    pub until_ms: i64,
}

/// The installed version a review is compared with.
#[derive(Debug, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct ExtensionInstalled {
    /// Its revision.
    pub revision: u64,
    /// Its fingerprint: that of the review, and nothing changed.
    pub digest: String,
    /// Its version.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub version: Option<String>,
    /// Its commit.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub commit: Option<String>,
    /// What changes; absent when the installed copy was altered and cannot be compared.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub changes: Option<ExtensionChanges>,
}

/// What a version changes. In each list, servers come first.
#[derive(Debug, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct ExtensionChanges {
    /// Components that were not there.
    pub added: Vec<ExtensionComponent>,
    /// Components that are no longer there, as they were.
    pub removed: Vec<ExtensionComponent>,
    /// Components as they become.
    pub changed: Vec<ExtensionComponent>,
    /// Every file that is not the same.
    pub files: Vec<ExtensionFile>,
}

/// What became of a file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub enum ExtensionFileChange {
    /// It was not there.
    Added,
    /// It is no longer there.
    Removed,
    /// Its content or the right to run it is another one.
    Changed,
}

/// A file a version changes.
#[derive(Debug, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct ExtensionFile {
    /// Relative to the extension.
    pub path: String,
    /// What became of it.
    pub change: ExtensionFileChange,
}

/// The layout of a package.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub enum ExtensionFormat {
    /// Agent Plugins: `plugin.json` at the root.
    AgentPlugins,
    /// Claude Code: `.claude-plugin/plugin.json`.
    ClaudeCode,
    /// The folders of Claude Code without a manifest.
    Folders,
}

/// What a package holds.
#[derive(Debug, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct ExtensionContents {
    /// Its layout.
    pub format: ExtensionFormat,
    /// The name it calls itself.
    pub name: String,
    /// Its name for people.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub title: Option<String>,
    /// The version its author wrote.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub version: Option<String>,
    /// What its author says of it.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub description: Option<String>,
    /// Who its manifest names: nobody checked it.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub author: Option<String>,
    /// What is loaded: servers, then skills, then commands.
    pub components: Vec<ExtensionComponent>,
    /// The commands it may run by itself at an event, each once the user allowed it
    /// (`harness_extension_hook`). While one is not allowed, `ignored` holds an item with `why`
    /// `hooks` too, and `warnings` one with `notice` `hooks` while one is: a client that shows this
    /// list leaves both out.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    #[cfg_attr(test, ts(as = "Option<Vec<ExtensionHook>>", optional))]
    pub hooks: Vec<ExtensionHook>,
    /// What is not, and why.
    pub ignored: Vec<ExtensionIgnored>,
    /// Remarks on what is loaded.
    pub warnings: Vec<ExtensionWarning>,
}

/// What a component is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub enum ExtensionKind {
    /// An MCP server.
    Server,
    /// A skill.
    Skill,
    /// A prompt the user alone calls.
    Command,
}

/// Something an extension adds.
#[derive(Debug, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct ExtensionComponent {
    /// What it is.
    pub kind: ExtensionKind,
    /// The name it is called by: `/skill:name` for a skill or a command.
    pub name: String,
    /// What its author says of it; empty for a server.
    pub description: String,
    /// Its folder or its file in the extension; empty for a server.
    pub path: String,
    /// Only the user calls it: the model is not told of it.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    #[cfg_attr(test, ts(as = "Option<bool>", optional))]
    pub user_only: bool,
    /// Why no session of Bash gets it, in English; absent when both harnesses load it.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub not_with_bash: Option<String>,
    /// For a server.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub server: Option<ExtensionServer>,
}

/// Where a hook stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub enum ExtensionHookState {
    /// Nothing was decided of it as it is now: it does not run.
    Undecided,
    /// It runs at its event.
    Allowed,
    /// It does not run.
    Refused,
}

/// A command an extension wants run at an event. It runs on this machine with the user's rights,
/// outside the sandbox, in the copy of the extension, and reads what the event is about: the user's
/// message, or the call of a tool, known secrets masked.
#[derive(Debug, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct ExtensionHook {
    /// Names it in `harness_extension_hook`: the fingerprint of the command, of when it runs and
    /// of every file of the extension. Any of them changed, it is another one, undecided.
    pub digest: String,
    /// `SessionStart` (before the first message), `UserPromptSubmit` (before each message),
    /// `PreToolUse` (before a cell or a command of the host, which it may refuse) or `PostToolUse`
    /// (after it).
    pub event: String,
    /// The names it was written for, as written; absent: every occurrence of its event.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub matcher: Option<String>,
    /// The whole command, on one line, as a shell reads it. Never cut; a token it holds is masked.
    pub command: String,
    /// It is stopped past this.
    pub timeout_ms: u64,
    /// Where it stands.
    pub state: ExtensionHookState,
    /// For an undecided one: what the user had said of the same command, in a version whose files
    /// were others.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub before: Option<ExtensionHookDecision>,
    /// Why it does not run even when it is allowed, in English: a rule of the organization.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub blocked: Option<String>,
    /// Empty when the fingerprint covers all it runs.
    pub unpinned: Vec<ExtensionUnpinned>,
    /// Why no session of Bash runs it, in English; absent when both harnesses do. A Bash that
    /// announces no [`ExtensionCapabilities::extension_hooks_protocol`] runs none, whatever this says.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub not_with_bash: Option<String>,
}

/// Why the fingerprint does not cover all a server runs or reaches.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub enum ExtensionUnpinned {
    /// Its program fetches packages when it starts (`npx`, `uvx`…).
    Fetched,
    /// A container image.
    Container,
    /// It runs elsewhere.
    Remote,
    /// It runs or reads what is in its data folder, which it can write.
    Data,
}

/// What a server runs or reaches, as its author wrote it. It runs with the user's rights, outside
/// the sandbox.
#[derive(Debug, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct ExtensionServer {
    /// `stdio`, `http` or `sse`.
    pub transport: String,
    /// The program and each of its arguments, whole; empty for a service.
    pub command: Vec<String>,
    /// The folder it works in, when it says one; its own copy otherwise.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub folder: Option<String>,
    /// The address of a service.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub url: Option<String>,
    /// Its host.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub host: Option<String>,
    /// The variables of this machine it receives, by name: never a value.
    pub variables: Vec<String>,
    /// What it is given beside them, as written.
    pub environment: Vec<ExtensionVariable>,
    /// Names of the headers sent to a service.
    pub headers: Vec<String>,
    /// Empty when the fingerprint covers all of it.
    pub unpinned: Vec<ExtensionUnpinned>,
    /// For a service of an installed extension: whether a sign-in is kept for it on this machine.
    /// The service is not asked. Absent for a review, a program, or when it cannot be told.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub signed_in: Option<bool>,
}

/// A variable a server is given.
#[derive(Debug, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct ExtensionVariable {
    /// Its name.
    pub name: String,
    /// As its author wrote it: `${TOKEN}`, never the value of that variable.
    pub value: String,
}

/// Why something is not loaded, as a word a client translates.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub enum ExtensionWhy {
    /// Agents of an extension are not loaded.
    Agents,
    /// Hooks that do not run: they wait for the user to allow them, or their file holds none.
    Hooks,
    /// A hook whose matcher names nothing that happens here, or is a regular expression.
    Matcher,
    /// The programs of `bin/` are put on nobody's path.
    Programs,
    /// The harness has nothing of this kind.
    Unsupported,
    /// The manifest puts it elsewhere than in its default place.
    Moved,
    /// Its name cannot be used, or is too long once prefixed.
    Name,
    /// Another component of the extension has its final name.
    Taken,
    /// Its text or its header cannot be read.
    Header,
    /// A command that takes its arguments one by one, or runs a program before the model reads it.
    Arguments,
    /// A command in a folder of `commands/`.
    Subfolder,
    /// It needs a value Claude Code asks its user for (`userConfig`).
    UserConfig,
    /// It reads a value only Claude Code gives, such as the folder of the project.
    ClientValue,
    /// A path that leaves the extension, or names nothing of it.
    Outside,
    /// Its declaration does not read.
    Declaration,
    /// Its layout has no such component.
    Layout,
}

/// Something a package holds that is not loaded.
#[derive(Debug, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct ExtensionIgnored {
    /// In the words of its layout: `agents`, `hooks`, `bin`, `skill`, `command`, `server`…
    pub kind: String,
    /// Where it is in the package.
    pub path: String,
    /// Why.
    pub why: ExtensionWhy,
    /// Why, in English, with what is particular to it.
    pub reason: String,
}

/// What a remark is about, as a word a client translates.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub enum ExtensionNotice {
    /// A field its manifest may not have.
    UnknownField,
    /// A `plugin.json` of another product.
    OtherManifest,
    /// It says it needs other packages.
    Dependencies,
    /// A server needs npm or Python packages that are not in the extension.
    Packages,
    /// The name a skill gives itself cannot be used.
    SkillName,
    /// A text reads a value only Claude Code gives.
    ClientValue,
    /// A text names the data folder, which only a server reaches.
    DataFolder,
    /// A skill whose text runs a command when Claude Code loads it: it is not run.
    Unrun,
    /// Hooks the user allowed run by themselves.
    Hooks,
}

/// A remark on something that is loaded.
#[derive(Debug, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct ExtensionWarning {
    /// What it is about.
    pub notice: ExtensionNotice,
    /// The file or the component it is about.
    pub path: String,
    /// The remark, in English.
    pub text: String,
}
