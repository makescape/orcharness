//! Feature flags: new work ships switched off, is turned on per machine or per
//! run, and every task records the values it ran with (`task.created`).
//!
//! A flag never weakens the security floor (sandbox, policy, tool checks):
//! those have no switch. Sources, the last one wins:
//! default < `<data>/flags.json` < `ORCHARNESS_KERNEL_FLAGS` < `--flag`. An unknown name
//! or a malformed value is an error, never ignored; a retired name ([`RETIRED_FLAGS`])
//! in the file or the variable is left out.
use serde::Serialize;
use serde_json::{json, Map, Value};
use std::collections::BTreeMap;
use std::fs::{File, OpenOptions, TryLockError};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// File read from the harness data directory for persisted flag overrides.
pub const FLAGS_FILE: &str = "flags.json";
/// Where the file is changed: its lock, held from its reading to its replacement, and what is about
/// to replace it. A folder every version knows when it erases the data, so that nothing left there
/// refuses it.
const LOCKS: &str = "plan-locks";
const LOCK_FILE: &str = "flags.lock";
const PART_FILE: &str = "flags.part";
/// How long a change waits for another one.
const WAIT: Duration = Duration::from_secs(5);
/// Environment variable containing comma-separated flag overrides.
pub const FLAGS_ENV: &str = "ORCHARNESS_KERNEL_FLAGS";

/// Feature switch with an explicit registry entry and default.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
pub enum Flag {
    /// Use the Claude Agent SDK transport in orcharness mode.
    ClaudeSdk,
    /// Claude Code's Auto classifier for kernel tools in orcharness mode.
    ClaudeAutoClassifier,
    /// Orcharness's own short instructions in place of Claude Code's.
    ClaudeShortPrompt,
    /// Claude Code's own refusal fallback: a refused answer is retried on another model.
    ClaudeRefusalFallback,
    /// Enable harness-managed context, resume and compaction.
    RuntimeContext,
    /// Report context size, token usage, cost and timing with kernel results.
    RuntimeMeter,
    /// Journal diagnostic adapter requests and tool results.
    RuntimeTrace,
    /// Allow supported engines to shorten earlier tool results in rebuilt context.
    RuntimeEditableContext,
    /// Propose a display title after the first finished turn.
    SessionAutoTitle,
    /// Run independent turn verification and bounded corrections.
    RuntimeVerify,
    /// A goal persists across turns until the harness accepts the model's claim.
    RuntimeGoal,
    /// Background commands in the task kernel's profile, with completion notices and wakes.
    KernelJobs,
    /// A cut cell output kept whole in a file of the kernel's scratch, named in the result.
    KernelKeepOutputs,
    /// Use the generic kernel prompt as a comparison baseline.
    KernelGenericPrompt,
    /// Require the model to send chat messages through the explicit kernel helper.
    KernelExplicitMessages,
    /// Engine processes (codex app-server, Claude Code) under their own sandbox profile.
    EngineSandbox,
    /// Windows only: the AppContainer guards the worktree's `.git` as macOS and Linux do,
    /// and the host logs the backend's known preconditions it finds unmet. Never executed.
    SandboxWindowsGuard,
    /// Windows only: the host tries one launch through the AppContainer launcher at its
    /// start and writes the outcome to its log (`appcontainer/probe.rs`). Never run.
    SandboxWindowsTrialLaunch,
    /// Linux only: a protected path absent when a kernel starts gets an empty placeholder,
    /// bound read-only like the others and removed at the end (`linux/absent.rs`).
    SandboxLinuxAbsentGuard,
    /// `orcharness.grep` in the kernel: the harness searches the worktree (phase 1).
    SearchGrep,
    /// `orcharness.grep` answered from a trigram index of the base commit (phase 2).
    SearchIndex,
    /// The kernel runs in orcharness's own Python environment, once prepared (DEV-ESC-83).
    PythonEnv,
    /// `orcharness.service(...)`: HTTPS calls under a declared identity whose credential the
    /// harness adds (`harness::secret_broker`).
    SecretsBroker,
    /// Notes the user approved, given to the next sessions (`harness::memory`).
    MemoryNotes,
    /// Packages of skills, commands and MCP servers the user installs (`harness::extensions`).
    Extensions,
    /// Public web access through host calls from the isolated kernel.
    WebAccess,
    /// Provider instances of `providers.json` on an OpenAI-compatible HTTPS endpoint.
    ProvidersDeclarative,
    /// The user replays a task's change on the project's current commit (`harness::rebase`).
    ChangesRebase,
    /// Import and run declarative orchestration packages.
    OrchestrationSystems,
    /// Operator-reviewed mission plans, held until a process-stop proof backend is available.
    Missions,
    /// A human publishes a task's change as one commit on a new branch pushed to `origin`,
    /// with a draft pull request (`harness::publish`).
    ChangesPublish,
}

/// Maturity of a feature in the flag registry.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Stage {
    /// May change without notice.
    Experimental,
    /// Complete, being validated with real accounts before becoming the default.
    Beta,
}

/// Registry entry for one flag and how it appears in configuration help.
#[derive(Debug, Clone, Copy)]
pub struct FlagSpec {
    /// Typed flag resolved by the harness.
    pub flag: Flag,
    /// Stable name used by the configuration file, environment and CLI.
    pub name: &'static str,
    /// Value used when no override applies.
    pub default: bool,
    /// Maturity classification shown in the flag list.
    pub stage: Stage,
    /// Block of the reference schema the flag belongs to.
    pub block: &'static str,
    /// Short description of the behavior enabled by the flag.
    pub summary: &'static str,
}

/// Registry of the flags accepted by this build.
pub const FLAGS: &[FlagSpec] = &[
    FlagSpec {
        flag: Flag::Missions,
        name: "missions",
        default: false,
        stage: Stage::Experimental,
        block: "Workers and plans",
        summary: "Review mission revisions and their budget. Worker admission remains held until the host can prove process termination.",
    },
    FlagSpec {
        flag: Flag::ClaudeSdk,
        name: "claude.sdk",
        // On since 12/11/2026, as T3 Code, Synara and OpenCode drive Claude Code: measured the
        // same day as neither better nor worse than `claude -p` on macOS
        // (docs/agents/task-runtime.md#claude-agent-sdk), not yet run on Windows, desktop Linux
        // or an SSH machine. Off only by choice (`flags.json`, `ORCHARNESS_KERNEL_FLAGS`, `--flag`),
        // which returns to `claude -p`; a missing bridge is an
        // error, never a silent return to it.
        default: true,
        stage: Stage::Beta,
        block: "Task loop",
        summary: "In orcharness mode, Claude goes through the public SDK (the orcharness-kernel-claude-sdk bridge) with the \
                  official binary and its own login. On by default; off, orcharness drives \
                  `claude -p` directly.",
    },
    FlagSpec {
        flag: Flag::ClaudeAutoClassifier,
        name: "claude.auto_classifier",
        default: false,
        stage: Stage::Experimental,
        block: "Engines and accounts",
        // On by default in a session served to an app (`Flags::attended`, owner decision of
        // 21/12/2026: Docker in Auto as in T3 Code); off in the CLI, the bench and `orcli -p`.
        summary: "In Auto mode with the SDK bridge and an isolated kernel, Claude Code's classifier \
                  checks each run_code call: it may ask you or refuse a cell, and what it lets \
                  through uses Docker, with your account's rights, and reaches any public HTTPS \
                  host without a card. On by default \
                  in the app; off, the harness and the sandbox alone check these calls. Without \
                  kernel isolation, Claude Code always checks them.",
    },
    // On by default in a session served to an app (`Flags::attended`, owner request of
    // 22/12/2026: Claude Code's result for less); off in the CLI and the bench, whose frozen
    // prompt their scores were measured with.
    FlagSpec {
        flag: Flag::ClaudeShortPrompt,
        name: "claude.short_prompt",
        default: false,
        stage: Stage::Experimental,
        block: "Engines and accounts",
        summary: "Claude reads orcharness's own short instructions in place of Claude Code's system \
                  prompt; rare rules (images, MCP, sub-agents) are read when they come up \
                  (`orcharness.guide`). On by default in the app; off, Claude Code's prompt \
                  followed by the full instructions.",
    },
    // Off by default so that a run is answered by the model under test and a refusal stays
    // visible. On, Claude Code retries a refused answer on another model and keeps it for the
    // session (`claude.refusal` with `fallback: true`); Harbor's Claude Code agent leaves it on,
    // and Unharnessed's published Terminal-Bench run shows "Opus 5.5 → Opus 5" on tasks Opus 5.5
    // refused (21/11/2026). A run that turns it on must say so. Claude Code routes a refusal by
    // category and only `bio`, `cyber` and `frontier_llm` have a route for Opus 5.5; on, the flag
    // also opens its catch-all route (`CLAUDE_CODE_REFUSAL_FALLBACK_CATCH_ALL=1`), without which a
    // `reasoning_extraction` refusal still ended the turn (harness v2 bench, 03/12/2026).
    FlagSpec {
        flag: Flag::ClaudeRefusalFallback,
        name: "claude.refusal_fallback",
        default: false,
        stage: Stage::Experimental,
        block: "Engines and accounts",
        summary: "When the model refuses to answer, whatever the refusal category, Claude Code \
                  retries on another model and keeps it for the session. Each switch is \
                  journaled (claude.refusal). If both models refuse, the harness starts a \
                  fresh session at most twice per turn, then stops. Off, a refusal ends the turn.",
    },
    FlagSpec {
        flag: Flag::WebAccess,
        name: "web.access",
        default: true,
        stage: Stage::Beta,
        block: "Kernel",
        summary: "Public web access, on by default, through orcharness.fetch and orcharness.web_search. \
                  In Auto and Plan, a tainted web call requires an approval card. \
                  Routine web calls follow the policy.",
    },
    FlagSpec { flag: Flag::RuntimeEditableContext, name: "runtime.editable_context", default: false, stage: Stage::Experimental,
        block: "Runtime", summary: "Lets a compatible engine shorten tool outputs in the context rebuilt for the next turn." },
    FlagSpec { flag: Flag::RuntimeTrace, name: "runtime.trace", default: false, stage: Stage::Experimental,
        block: "Runtime", summary: "Journals the changes of direct API requests and the tool results passed to the engine adapters." },
    FlagSpec { flag: Flag::RuntimeMeter, name: "runtime.meter", default: false, stage: Stage::Experimental,
        block: "Runtime", summary: "Attaches to kernel results the last measured context, the cumulative tokens, the estimated cost and the turn's duration." },
    FlagSpec { flag: Flag::RuntimeContext, name: "runtime.context", default: false, stage: Stage::Experimental,
        block: "Task loop", summary: "Durable context, resume and compaction driven by the harness." },
    FlagSpec { flag: Flag::SessionAutoTitle, name: "session.auto_title", default: false, stage: Stage::Experimental,
        block: "Task loop", summary: "Suggests a title for the first turn. Claude Code uses Haiku in the background, on by default for app sessions." },
    FlagSpec { flag: Flag::RuntimeVerify, name: "runtime.verify", default: false, stage: Stage::Experimental,
        block: "Task loop", summary: "Independent verification and at most two fixes per turn." },
    // Designed on 21/11/2026 from Unharnessed's goal mode (`docs/agents/goal-loop.md`). Off: a
    // score measured with it on says so.
    FlagSpec { flag: Flag::RuntimeGoal, name: "runtime.goal", default: false, stage: Stage::Experimental,
        block: "Task loop", summary: "A goal persists from one turn to the next: the harness restarts the model until it declares the goal reached and the declared checks pass, or a safeguard stops it." },
    FlagSpec { flag: Flag::KernelExplicitMessages, name: "kernel.explicit_messages", default: false, stage: Stage::Experimental,
        block: "Kernel", summary: "The model's messages in the chat go through orcharness.say in orcharness mode." },
    FlagSpec {
        flag: Flag::KernelJobs,
        name: "kernel.jobs",
        // On since 21/11/2026, at the owner's request: a cell stops at 60 s, so builds, test
        // suites and servers need a way to run without holding the model (Terminal-Bench,
        // Unharnessed's `bash()`). The command gets the kernel's own profile, so it can do
        // nothing a cell could not; off only by choice.
        default: true,
        stage: Stage::Beta,
        block: "Kernel",
        summary: "orcharness.run(command) starts a command in the background with the rights of the task's \
                  kernel and returns at once; the model is told when it ends, and an idle \
                  session wakes up to go on.",
    },
    FlagSpec {
        flag: Flag::KernelKeepOutputs,
        name: "kernel.keep_outputs",
        default: false,
        stage: Stage::Experimental,
        block: "Kernel",
        summary: "When a cell's output is cut, the harness keeps stdout and stderr \
                  in the task's private folder after the secret check. The result gives the available path.",
    },
    FlagSpec { flag: Flag::KernelGenericPrompt, name: "kernel.generic_prompt", default: false, stage: Stage::Experimental,
        block: "Kernel", summary: "Uses the kernel's generic prompt for experimental comparisons." },
    FlagSpec {
        flag: Flag::EngineSandbox,
        name: "engine.sandbox",
        // On wherever a backend confines (DEV-ESC-85, 08/11/2026): the engine keeps to
        // orcharness's tools by its configuration, and the sandbox holds it there too. Off
        // only by choice (`flags.json`, `ORCHARNESS_KERNEL_FLAGS`, `--flag`), journaled with its source.
        default: true,
        stage: Stage::Beta,
        block: "Other child processes · orcharness-kernel-sandbox",
        summary: "In orcharness mode, Codex (app-server) and Claude Code run under the engine profile of the \
                  platform sandbox (Seatbelt, AppContainer, Landlock); docs/agents/permission-modes.md \
                  points to the exact rules of each platform. On by default; no effect under \
                  the host backend (SSH machine without a sandbox) nor in a bench container. Outside the \
                  sandbox: native ACP agents, with the user's rights.",
    },
    // Written on 29/11/2026 from macOS, without a Windows machine: compiled for the Windows
    // target, never executed. Off until the procedure of docs/agents/windows.md has run on a
    // Windows 11 machine; turned on only to run it.
    FlagSpec {
        flag: Flag::SandboxWindowsGuard,
        name: "sandbox.windows_guard",
        default: false,
        stage: Stage::Experimental,
        block: "Other child processes · orcharness-kernel-sandbox",
        summary: "Windows only. A task's kernel can no longer change the worktree's .git: \
                  the .git file of a linked worktree, or config, config.worktree, \
                  commondir and hooks of a .git folder, through ACL denials set at launch on \
                  what exists then. The type of each entry is checked by its name, without following \
                  a link, just before the ACL is written by name, as for the other protected \
                  paths. At startup, the host also writes in its log the known AppContainer \
                  preconditions the machine does not meet (launcher missing, data \
                  under C:\\Users), read-only and refusing nothing. Written without a \
                  Windows machine and never run: turn it on only to verify it (procedure in \
                  docs/agents/windows.md). The denials set stay on the files when the flag \
                  is off. Known defects, leave it off: listed in docs/agents/windows.md \
                  (DACL saved and restored by name, a deny entry already present without \
                  inheritance accepted, ACL lock held during the whole walk of the .git).",

    },
    // Written on 29/11/2026 from macOS, without a Windows machine, reviewed twice and
    // withdrawn, then merged off with the findings it still has (docs/agents/windows.md,
    // "Behind `sandbox.windows_trial_launch` (never run)"). Compiled for the Windows target,
    // never executed; independent of sandbox.windows_guard.
    FlagSpec {
        flag: Flag::SandboxWindowsTrialLaunch,
        name: "sandbox.windows_trial_launch",
        default: false,
        stage: Stage::Experimental,
        block: "Other child processes · orcharness-kernel-sandbox",
        summary: "Windows only. At startup, the host makes a trial launch through the \
                  AppContainer launcher (hostname.exe, environment emptied except the Windows \
                  essentials, disposable folder under the data, 30 s at most) and writes the \
                  result only in its log: nothing is refused or decided from it. Written \
                  without a Windows machine and never run. Known defects, leave it off \
                  (docs/agents/windows.md): the existing parent folder is trusted by its name, and \
                  a junction in its place would make the host rewrite ACLs elsewhere; a timeout \
                  that kills the launcher can leave a created child suspended, not yet in \
                  the job that would kill it; reading the error output of a failed launcher \
                  has no timeout.",
    },
    // Tried and withdrawn on 29/11/2026, then merged off with its defects written down
    // (docs/agents/linux.md, "Behind `sandbox.linux_absent_guard` (off)"): measured in a
    // container, it leaves visible files in the user's worktree that any `rm` defeats.
    FlagSpec {
        flag: Flag::SandboxLinuxAbsentGuard,
        name: "sandbox.linux_absent_guard",
        default: false,
        stage: Stage::Experimental,
        block: "Other child processes · orcharness-kernel-sandbox",
        summary: "Linux only. A protected path missing when the kernel starts (.env, \
                  Cargo.lock, .github…) can no longer be created by the cell: the launcher creates in its \
                  place an empty file, always a file, mounted read-only like the \
                  other protected paths, and removes it at the end if it is still empty and the same. \
                  A registry in the data folder lets the next launch remove what \
                  a killed kernel left. On, it can remove or create an empty file outside \
                  the worktree; its empty files show in git status and become part of the \
                  task's change. Known defects, leave it off: docs/agents/linux.md.",
    },
    FlagSpec {
        flag: Flag::SearchGrep,
        name: "search.grep",
        default: true,
        stage: Stage::Beta,
        block: "Files and tools under harness control · orcharness-kernel-search (approved gap)",
        summary: "orcharness.grep(pattern, …) in the kernel: the harness searches the worktree (files \
                  git sees), read-only, bounded results, journaled as a summary; announced \
                  to the model in its instructions.",
    },
    FlagSpec {
        flag: Flag::SearchIndex,
        name: "search.index",
        default: false,
        stage: Stage::Experimental,
        block: "Files and tools under harness control · orcharness-kernel-search (approved gap)",
        summary: "orcharness.grep answers from a trigram index of the base commit (built in the \
                  background, shared per repository), plus the changed files tracked by FSEvents; \
                  includes search.grep.",
    },
    FlagSpec {
        flag: Flag::PythonEnv,
        name: "kernel.python_env",
        default: true,
        stage: Stage::Beta,
        block: "Python kernel · orcharness-kernel-python",
        summary: "The kernel runs in orcharness's Python environment (a venv of the machine's Python, \
                  pandas, numpy, matplotlib, pillow, python-dotenv pinned by sha256), prepared outside \
                  a turn when the app opens or by orcharness-kernel python-env prepare; otherwise the \
                  machine's Python, as before. Off: neither preparation nor use.",
    },
    FlagSpec {
        flag: Flag::SecretsBroker,
        name: "secrets.broker",
        default: false,
        stage: Stage::Experimental,
        block: "Files and tools under harness control · secret broker",
        summary: "orcharness.service(identity, url, …) in the kernel: the harness calls an HTTPS service \
                  under an identity declared in secret-identities.json and adds its secret itself \
                  (keychain, else a private file); the kernel never sees it. Declared hosts only, \
                  no redirect followed, one card per call in every mode.",
    },
    FlagSpec {
        flag: Flag::ProvidersDeclarative,
        name: "providers.declarative",
        default: false,
        stage: Stage::Experimental,
        block: "Providers · orcharness-kernel-host",
        summary: "A providers.json instance can target an OpenAI-compatible HTTPS endpoint \
                  (baseUrl, protocol, declared or discovered models, key in the machine's \
                  vault) with no extra code. Off: these instances stay listed as unavailable.",
    },
    FlagSpec {
        flag: Flag::ChangesRebase,
        name: "changes.rebase",
        default: false,
        stage: Stage::Experimental,
        block: "Changes · replay on the project",
        summary: "When the project's commit moved on since a task started, the user can \
                  replay its changes onto it (three-way merge without a working copy, \
                  orcharness-kernel task rebase): a backup checkpoint first, undone by \
                  restoring it; a conflict changes nothing and names its files. Off: refused.",
    },
    FlagSpec {
        flag: Flag::OrchestrationSystems, name: "orchestration.systems", default: false,
        stage: Stage::Experimental, block: "Workers and plans",
        summary: "Imports and uses declarative orchestration systems.",
    },
    // On since 31/12/2026: the gate fixed before any run passed with Claude and with Codex
    // (docs/agents/memory.md#the-gate). Bash has no default of its own: it asks the Kernel beside
    // it. A benchmark keeps the prompt its scores were measured with, and leaves it off
    // (`Options::flags` of the CLI).
    FlagSpec {
        flag: Flag::MemoryNotes,
        name: "memory.notes",
        default: true,
        stage: Stage::Beta,
        block: "Project and changes",
        summary: "Notes the user wrote or approved, for a project or for all, given as facts to \
                  every new session, whatever its engine. No note is kept without the user's \
                  approval of its exact text. Off: none is given or added; those kept can \
                  still be read and forgotten.",
    },
    FlagSpec {
        flag: Flag::Extensions,
        name: "extensions",
        default: false,
        stage: Stage::Experimental,
        block: "Project and changes",
        summary: "Packages of skills, commands and MCP servers from a Git repository or a folder, \
                  installed for some projects or for all once the user has read what each one \
                  holds. Only the accepted copy is loaded, checked before every message. A hook of \
                  one runs only once the user allowed that very command. Off: none is read, \
                  installed or loaded; those installed stay on the disk.",
    },
    FlagSpec {
        flag: Flag::ChangesPublish,
        name: "changes.publish",
        default: false,
        stage: Stage::Experimental,
        block: "Project and changes",
        summary: "Publish a task: a single commit (last checkpoint on the task's base) on \
                  a new branch orcharness/<name> pushed to origin with the user's git \
                  credentials, never forced, then a draft pull request (gh) or its address. \
                  Working copy, index and existing branches untouched. Off: refused.",
    },
];

/// Names of flags whose feature was deleted. Read from `flags.json` or `ORCHARNESS_KERNEL_FLAGS`,
/// they are ignored with one log line, and [`write_file`] drops them: a machine that had
/// one set still opens. `--flag` and a systems package that requires one are refused.
pub const RETIRED_FLAGS: &[&str] = &[
    "claude.native_memory",
    "runtime.self_check",
    "kernel.rlm",
    "kernel.rlm_state",
    "kernel.rlm_variables",
    "quota.fallback",
    "quota.wait",
    "schedules",
    "plan.combine",
    "plan.auto-advance",
    "plan.revision",
    "orchestration.mail",
    "orchestration.wake",
    "orchestration.pool",
    "orchestration.cross-project",
    "orchestration.schedule-proposals",
    "review.loop",
];

impl Flag {
    /// Returns this flag's entry in the registry.
    pub fn spec(self) -> &'static FlagSpec {
        FLAGS
            .iter()
            .find(|s| s.flag == self)
            .expect("every flag has a spec")
    }

    /// Returns the stable spelling accepted in an override.
    pub fn name(self) -> &'static str {
        self.spec().name
    }

    /// Resolves a registered flag name, identifying retired names separately.
    pub fn parse(name: &str) -> Result<Self, FlagError> {
        if RETIRED_FLAGS.contains(&name) {
            return Err(FlagError::Retired(name.into()));
        }
        FLAGS
            .iter()
            .find(|s| s.name == name)
            .map(|s| s.flag)
            .ok_or_else(|| FlagError::Unknown(name.into()))
    }
}

/// Configuration layer that supplied the effective flag value.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Source {
    /// Value came from the built-in flag registry.
    Default,
    /// Value came from the data directory's flag file.
    File,
    /// Value came from the flag environment variable.
    Env,
    /// Value came from an explicit CLI override.
    Cli,
    /// Value came from persisted or selected session options.
    Session,
}

/// Invalid flag name, value or configuration source.
#[derive(Debug, thiserror::Error)]
pub enum FlagError {
    /// No current flag has the supplied name.
    #[error("unknown flag: {0} (orcharness-kernel flags lists them)")]
    Unknown(String),
    /// The name belongs to an explicitly retired feature.
    #[error("retired flag: {0} (its feature was removed)")]
    Retired(String),
    /// The supplied override does not represent a boolean.
    #[error("flag {name}: invalid value {value} (on, off, true, false, 1, 0)")]
    Value {
        /// Name of the flag being set.
        name: String,
        /// Override value rejected by the parser.
        value: String,
    },
    /// A flags file could not be read or parsed.
    #[error("{}: {}", .0.display(), .1)]
    File(PathBuf, String),
    /// An environment override could not be parsed.
    #[error("{FLAGS_ENV}: {0}")]
    Env(String),
}

/// Resolved settings with the source of each effective value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Flags(BTreeMap<Flag, (bool, Source)>);

impl Default for Flags {
    fn default() -> Self {
        Self(
            FLAGS
                .iter()
                .map(|s| (s.flag, (s.default, Source::Default)))
                .collect(),
        )
    }
}

/// On by default in a session served to an app, off elsewhere ([`Flags::attended`]).
const ATTENDED: [Flag; 3] = [
    Flag::ClaudeAutoClassifier,
    Flag::ClaudeShortPrompt,
    Flag::SessionAutoTitle,
];

impl Flags {
    /// These flags with `flag` off: what a part of a session that may not use it sees
    /// (a sub-agent never calls a service, `secrets.broker`).
    pub fn without(&self, flag: Flag) -> Self {
        let mut flags = self.clone();
        let source = flags.source(flag);
        flags.0.insert(flag, (false, source));
        flags
    }

    /// The settings of an interactive session served to an app (D3', owner decision of
    /// 21/12/2026): Claude Code's classifier judges its cells (`claude.auto_classifier`), and
    /// Docker goes without a card when it allows it, as in T3 Code; Claude reads the short
    /// instructions (`claude.short_prompt`) and generates a session title (`session.auto_title`).
    /// A value a layer chose (file, variable, command
    /// line, session) holds, an explicit off included.
    pub fn attended(&self) -> Self {
        let mut flags = self.clone();
        for flag in ATTENDED {
            if flags.source(flag) == Source::Default {
                flags.0.insert(flag, (true, Source::Default));
            }
        }
        flags
    }

    /// The settings of a session nobody answers (`orcli -p`): the registry's defaults where
    /// no layer chose, whatever [`Self::attended`] made of them.
    pub fn unattended(&self) -> Self {
        let mut flags = self.clone();
        for flag in ATTENDED {
            if flags.source(flag) == Source::Default {
                flags.0.insert(flag, (flag.spec().default, Source::Default));
            }
        }
        flags
    }

    /// Applies the session's runtime overrides to a copy of the machine settings.
    pub fn with_runtime(&self, options: &crate::harness::RuntimeOptions) -> Self {
        let mut flags = self.clone();
        // A session that does not name the transport keeps the machine's.
        for (flag, on) in [
            (Flag::ClaudeSdk, options.claude_sdk),
            (Flag::RuntimeContext, Some(options.context)),
            (Flag::RuntimeVerify, Some(options.verify)),
        ] {
            if let Some(on) = on {
                flags.0.insert(flag, (on, Source::Session));
            }
        }
        flags
    }
}

fn parse_value(name: &str, value: &str) -> Result<bool, FlagError> {
    match value {
        "on" | "true" | "1" => Ok(true),
        "off" | "false" | "0" => Ok(false),
        _ => Err(FlagError::Value {
            name: name.into(),
            value: value.into(),
        }),
    }
}

/// `name=on`, `name=off`; a bare `name` means on.
fn parse_assignment(text: &str) -> Result<(Flag, bool), FlagError> {
    let (name, value) = text.split_once('=').unwrap_or((text, "on"));
    let (name, value) = (name.trim(), value.trim());
    Ok((Flag::parse(name)?, parse_value(name, value)?))
}

/// The name of an assignment when it names a retired flag.
fn retired_name(text: &str) -> Option<&str> {
    let name = text.split_once('=').map_or(text, |(name, _)| name).trim();
    RETIRED_FLAGS.contains(&name).then_some(name)
}

impl Flags {
    /// File of `data_dir`, then the `ORCHARNESS_KERNEL_FLAGS` value, then `--flag` assignments.
    /// Retired names of the file and the variable are left out, said in one log line.
    pub fn load(data_dir: &Path, env: Option<&str>, cli: &[String]) -> Result<Self, FlagError> {
        let mut flags = Self::default();
        let (values, mut retired) = read_file(&data_dir.join(FLAGS_FILE))?;
        for (flag, on) in values {
            flags.0.insert(flag, (on, Source::File));
        }
        for item in env
            .unwrap_or("")
            .split(',')
            .filter(|s| !s.trim().is_empty())
        {
            if let Some(name) = retired_name(item) {
                retired.push(name.to_owned());
                continue;
            }
            let (flag, on) = parse_assignment(item).map_err(|e| FlagError::Env(e.to_string()))?;
            flags.0.insert(flag, (on, Source::Env));
        }
        if !retired.is_empty() {
            eprintln!(
                "[orcharness] retired flags ignored ({FLAGS_FILE}, {FLAGS_ENV}): {}",
                retired.join(", ")
            );
        }
        for item in cli {
            let (flag, on) = parse_assignment(item)?;
            flags.0.insert(flag, (on, Source::Cli));
        }
        Ok(flags)
    }

    /// Whether the flag is enabled in the resolved settings.
    pub fn on(&self, flag: Flag) -> bool {
        self.0.get(&flag).is_some_and(|(on, _)| *on)
    }

    /// Reports the layer that chose the flag's effective value.
    pub fn source(&self, flag: Flag) -> Source {
        self.0.get(&flag).map_or(Source::Default, |(_, s)| *s)
    }

    /// What `task.created` records: `{ name: { on, source } }`.
    pub fn snapshot(&self) -> Value {
        let map: Map<String, Value> = self
            .0
            .iter()
            .filter(|(flag, (on, source))| {
                !matches!(
                    flag,
                    Flag::OrchestrationSystems
                        | Flag::Missions
                        | Flag::MemoryNotes
                        | Flag::Extensions
                        | Flag::RuntimeMeter
                        | Flag::RuntimeTrace
                        | Flag::RuntimeEditableContext
                        | Flag::KernelKeepOutputs
                        | Flag::KernelGenericPrompt
                        | Flag::SandboxWindowsGuard
                        | Flag::SandboxWindowsTrialLaunch
                        | Flag::SandboxLinuxAbsentGuard
                ) || *on
                    || *source != Source::Default
            })
            .map(|(flag, (on, source))| {
                (
                    flag.name().to_owned(),
                    json!({ "on": on, "source": source }),
                )
            })
            .collect();
        Value::Object(map)
    }
}

/// The values of the file, and the retired names it still holds, left out.
type FileValues = (Vec<(Flag, bool)>, Vec<String>);

fn read_file(path: &Path) -> Result<FileValues, FlagError> {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Default::default()),
        Err(e) => return Err(FlagError::File(path.into(), e.to_string())),
    };
    let value: Value =
        serde_json::from_str(&text).map_err(|e| FlagError::File(path.into(), e.to_string()))?;
    let object = value.as_object().ok_or_else(|| {
        FlagError::File(
            path.into(),
            "expected a JSON object { \"name\": true }".into(),
        )
    })?;
    let mut values = Vec::new();
    let mut retired = Vec::new();
    for (name, on) in object {
        if RETIRED_FLAGS.contains(&name.as_str()) {
            retired.push(name.clone());
            continue;
        }
        let flag = Flag::parse(name).map_err(|e| FlagError::File(path.into(), e.to_string()))?;
        let on = on
            .as_bool()
            .ok_or_else(|| FlagError::File(path.into(), format!("{name}: expected a boolean")))?;
        values.push((flag, on));
    }
    Ok((values, retired))
}

/// The file alone, for this change: no other thread or program reads it to change it meanwhile.
fn hold(data_dir: &Path) -> std::io::Result<File> {
    let locks = data_dir.join(LOCKS);
    if std::fs::symlink_metadata(&locks).is_ok_and(|meta| meta.file_type().is_symlink()) {
        return Err(std::io::Error::other("its lock folder is a link"));
    }
    orcharness_kernel_platform::private_dir(&locks)?;
    let mut options = OpenOptions::new();
    options.read(true).write(true).create(true).truncate(false);
    let lock = orcharness_kernel_platform::private_file(&mut options);
    let lock = lock.open(locks.join(LOCK_FILE))?;
    let deadline = Instant::now() + WAIT;
    loop {
        match lock.try_lock() {
            Ok(()) => return Ok(lock),
            Err(TryLockError::WouldBlock) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(TryLockError::WouldBlock) => {
                return Err(std::io::Error::other(
                    "another program is changing it: try again",
                ))
            }
            Err(TryLockError::Error(error)) => return Err(error),
        }
    }
}

/// Sets (`Some`) or removes (`None`) a flag in `<data>/flags.json`, atomically. Two at once are one
/// after the other: neither loses what the other set.
pub fn write_file(data_dir: &Path, flag: Flag, on: Option<bool>) -> Result<(), FlagError> {
    let path = data_dir.join(FLAGS_FILE);
    let io = |e: std::io::Error| FlagError::File(path.clone(), e.to_string());
    std::fs::create_dir_all(data_dir).map_err(io)?;
    let _alone = hold(data_dir).map_err(io)?;
    let mut values: BTreeMap<&'static str, bool> = read_file(&path)?
        .0
        .into_iter()
        .map(|(f, on)| (f.name(), on))
        .collect();
    match on {
        Some(on) => values.insert(flag.name(), on),
        None => values.remove(flag.name()),
    };
    // Alone here: one left by a program that was killed is written over.
    let tmp = data_dir.join(LOCKS).join(PART_FILE);
    let mut file = orcharness_kernel_platform::private_file(
        OpenOptions::new().write(true).create(true).truncate(true),
    )
    .open(&tmp)
    .map_err(io)?;
    let text = serde_json::to_string_pretty(&values).expect("map of bools serializes");
    file.write_all(format!("{text}\n").as_bytes())
        .and_then(|()| file.sync_all())
        .and_then(|()| std::fs::rename(&tmp, &path))
        .map_err(|e| {
            let _ = std::fs::remove_file(&tmp);
            io(e)
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sources_apply_in_order_and_are_recorded() {
        let dir = tempfile::tempdir().unwrap();
        // On by default on every platform (DEV-ESC-85).
        let flags = Flags::load(dir.path(), None, &[]).unwrap();
        assert!(flags.on(Flag::EngineSandbox));
        assert_eq!(flags.source(Flag::EngineSandbox), Source::Default);

        // Turned off by the file, as « Réglages → Sandbox » says.
        write_file(dir.path(), Flag::EngineSandbox, Some(false)).unwrap();
        let flags = Flags::load(dir.path(), None, &[]).unwrap();
        assert!(!flags.on(Flag::EngineSandbox));
        assert_eq!(flags.source(Flag::EngineSandbox), Source::File);

        let flags = Flags::load(dir.path(), Some("engine.sandbox=off"), &[]).unwrap();
        assert!(!flags.on(Flag::EngineSandbox));
        assert_eq!(flags.source(Flag::EngineSandbox), Source::Env);

        let flags = Flags::load(
            dir.path(),
            Some("engine.sandbox=off"),
            &["engine.sandbox".into()],
        )
        .unwrap();
        assert!(flags.on(Flag::EngineSandbox));
        assert_eq!(
            flags.snapshot(),
            json!({
                "engine.sandbox": { "on": true, "source": "cli" },
                "search.grep": { "on": true, "source": "default" },
                "search.index": { "on": false, "source": "default" },
                "kernel.python_env": { "on": true, "source": "default" },
                "claude.sdk": { "on": true, "source": "default" },
                "claude.auto_classifier": { "on": false, "source": "default" },
                "claude.short_prompt": { "on": false, "source": "default" },
                "claude.refusal_fallback": { "on": false, "source": "default" },
                "runtime.context": { "on": false, "source": "default" },
                "session.auto_title": { "on": false, "source": "default" },
                "runtime.goal": { "on": false, "source": "default" },
                "runtime.verify": { "on": false, "source": "default" },
                "kernel.explicit_messages": { "on": false, "source": "default" },
                "kernel.jobs": { "on": true, "source": "default" },
                "secrets.broker": { "on": false, "source": "default" },
                "providers.declarative": { "on": false, "source": "default" },
                "changes.rebase": { "on": false, "source": "default" },
                "memory.notes": { "on": true, "source": "default" },
                "web.access": { "on": true, "source": "default" },
                "changes.publish": { "on": false, "source": "default" },
            })
        );

        write_file(dir.path(), Flag::EngineSandbox, None).unwrap();
        let flags = Flags::load(dir.path(), None, &[]).unwrap();
        assert_eq!(flags.source(Flag::EngineSandbox), Source::Default);
        #[cfg(unix)]
        {
            let mode = std::fs::metadata(dir.path().join(FLAGS_FILE))
                .unwrap()
                .permissions();
            assert_eq!(
                std::os::unix::fs::PermissionsExt::mode(&mode) & 0o777,
                0o600
            );
        }
    }

    #[test]
    fn the_claude_auto_classifier_defaults_off_and_can_be_turned_on() {
        let dir = tempfile::tempdir().unwrap();
        let flag = Flag::parse("claude.auto_classifier").unwrap();
        assert_eq!(flag, Flag::ClaudeAutoClassifier);
        assert_eq!(flag.spec().stage, Stage::Experimental);
        assert!(!Flags::default().on(flag));

        write_file(dir.path(), flag, Some(true)).unwrap();
        let flags = Flags::load(dir.path(), None, &[]).unwrap();
        assert!(flags.on(flag));
        assert_eq!(flags.source(flag), Source::File);

        let flags = Flags::load(dir.path(), Some("claude.auto_classifier=off"), &[]).unwrap();
        assert!(!flags.on(flag));
        assert_eq!(flags.source(flag), Source::Env);
    }

    /// D3': on in a session served to an app; off in the CLI and the bench (the registry's
    /// default, `Flags::load` alone), in an unattended session, and wherever a layer says off.
    #[test]
    fn the_claude_auto_classifier_is_on_only_for_a_session_served_to_an_app() {
        let flag = Flag::ClaudeAutoClassifier;
        let dir = tempfile::tempdir().unwrap();
        let machine = Flags::load(dir.path(), None, &[]).unwrap();
        // The CLI and the bench resolve the flags with `load` alone.
        assert!(!machine.on(flag), "bench and CLI");
        let app = machine.attended();
        assert!(app.on(flag), "an interactive session served to an app");
        assert_eq!(app.source(flag), Source::Default);
        assert!(
            !app.unattended().on(flag),
            "an unattended session (orcli -p)"
        );
        for explicit in [
            Flags::load(dir.path(), Some("claude.auto_classifier=off"), &[]).unwrap(),
            Flags::load(dir.path(), None, &["claude.auto_classifier=off".into()]).unwrap(),
        ] {
            assert!(!explicit.attended().on(flag), "an explicit off stays off");
        }
        write_file(dir.path(), flag, Some(false)).unwrap();
        let file = Flags::load(dir.path(), None, &[]).unwrap();
        assert!(!file.attended().on(flag), "the window's off stays off");
        // And an explicit on holds in an unattended session.
        let on = Flags::load(dir.path(), Some("claude.auto_classifier=on"), &[]).unwrap();
        assert!(on.unattended().on(flag));
        // Claude's short instructions go by the same rule.
        let short = Flag::ClaudeShortPrompt;
        assert!(!machine.on(short) && app.on(short) && !app.unattended().on(short));
        let off = Flags::load(dir.path(), Some("claude.short_prompt=off"), &[]).unwrap();
        assert!(!off.attended().on(short));
        let title = Flag::SessionAutoTitle;
        assert!(!machine.on(title) && app.on(title) && !app.unattended().on(title));
        assert_eq!(app.source(title), Source::Default);
        let off = Flags::load(dir.path(), Some("session.auto_title=off"), &[]).unwrap();
        assert!(!off.attended().on(title));
        // Nothing else changes.
        let others = |flags: &Flags| {
            let mut snapshot = flags.0.clone();
            snapshot.retain(|flag, _| !ATTENDED.contains(flag));
            snapshot
        };
        assert_eq!(others(&machine), others(&app));
    }

    /// Who never chose gets the default; who turned them off keeps them off, whatever version
    /// wrote the file and whatever else is set since.
    #[test]
    fn approved_notes_are_on_unless_somebody_turned_them_off() {
        let flag = Flag::MemoryNotes;
        let dir = tempfile::tempdir().unwrap();
        let load = |env: Option<&str>| Flags::load(dir.path(), env, &[]).unwrap();
        let never = load(None);
        assert_eq!(
            (never.on(flag), never.source(flag)),
            (true, Source::Default)
        );
        assert!(never.attended().on(flag) && never.attended().unattended().on(flag));
        assert_eq!(
            never.snapshot()["memory.notes"],
            json!({ "on": true, "source": "default" })
        );
        assert!(!load(Some("memory.notes=off")).on(flag));
        // As a version where the default was off wrote it.
        std::fs::write(dir.path().join(FLAGS_FILE), r#"{ "memory.notes": false }"#).unwrap();
        write_file(dir.path(), Flag::WebAccess, Some(true)).unwrap();
        let off = load(None);
        assert_eq!((off.on(flag), off.source(flag)), (false, Source::File));
        assert!(!off.attended().on(flag) && !off.unattended().on(flag));
        write_file(dir.path(), flag, None).unwrap();
        assert!(load(None).on(flag), "back to the default");
    }

    /// Two programs change the file at once: the second starts from what the first wrote. Else a
    /// switch turned off comes back on by its default, and nobody asked for it.
    #[test]
    fn a_flag_turned_off_survives_another_set_at_the_same_time() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join(FLAGS_FILE);
        std::fs::write(&file, "{}").unwrap();
        let first = hold(dir.path()).unwrap();
        std::thread::scope(|scope| {
            let second = scope.spawn(|| write_file(dir.path(), Flag::WebAccess, Some(false)));
            std::thread::sleep(Duration::from_millis(200));
            assert!(!second.is_finished(), "it read what was being replaced");
            std::fs::write(&file, r#"{ "memory.notes": false }"#).unwrap();
            drop(first);
            second.join().unwrap().unwrap();
        });
        let flags = Flags::load(dir.path(), None, &[]).unwrap();
        for flag in [Flag::MemoryNotes, Flag::WebAccess] {
            assert_eq!((flags.on(flag), flags.source(flag)), (false, Source::File));
        }
        // As many at once as there are flags, each its own.
        let all: Vec<Flag> = FLAGS.iter().map(|spec| spec.flag).collect();
        std::thread::scope(|scope| {
            for flag in &all {
                scope.spawn(|| write_file(dir.path(), *flag, Some(false)).unwrap());
            }
        });
        let flags = Flags::load(dir.path(), None, &[]).unwrap();
        for flag in all {
            assert_eq!((flags.on(flag), flags.source(flag)), (false, Source::File));
        }
    }

    /// Written without a Windows machine: off, experimental, and absent from what a task
    /// journals unless set, so that a task created with it off journals what it always did.
    #[test]
    fn the_windows_guard_is_off_and_journaled_only_when_set() {
        let flag = Flag::parse("sandbox.windows_guard").unwrap();
        assert_eq!(flag, Flag::SandboxWindowsGuard);
        assert_eq!(flag.spec().stage, Stage::Experimental);
        assert!(!flag.spec().default);
        assert!(!Flags::default().on(flag));
        assert!(Flags::default()
            .snapshot()
            .get("sandbox.windows_guard")
            .is_none());
        let dir = tempfile::tempdir().unwrap();
        let flags = Flags::load(dir.path(), Some("sandbox.windows_guard=on"), &[]).unwrap();
        assert!(flags.on(flag));
        assert_eq!(
            flags.snapshot()["sandbox.windows_guard"],
            json!({ "on": true, "source": "env" })
        );
    }

    /// Never run, and separate from `sandbox.windows_guard`: turning one on leaves the other
    /// off; absent from what a task journals unless set.
    #[test]
    fn the_windows_trial_launch_is_off_its_own_and_journaled_only_when_set() {
        let flag = Flag::parse("sandbox.windows_trial_launch").unwrap();
        assert_eq!(flag, Flag::SandboxWindowsTrialLaunch);
        assert_eq!(flag.spec().stage, Stage::Experimental);
        assert!(!flag.spec().default);
        assert!(!Flags::default().on(flag));
        assert!(Flags::default()
            .snapshot()
            .get("sandbox.windows_trial_launch")
            .is_none());
        let dir = tempfile::tempdir().unwrap();
        let guard = Flags::load(dir.path(), Some("sandbox.windows_guard=on"), &[]).unwrap();
        assert!(guard.on(Flag::SandboxWindowsGuard) && !guard.on(flag));
        let trial = Flags::load(dir.path(), Some("sandbox.windows_trial_launch=on"), &[]).unwrap();
        assert!(trial.on(flag) && !trial.on(Flag::SandboxWindowsGuard));
        assert_eq!(
            trial.snapshot()["sandbox.windows_trial_launch"],
            json!({ "on": true, "source": "env" })
        );
    }

    /// Withdrawn for its defects and merged off: absent from what a task journals unless
    /// set, so that a task created with it off journals what it always did.
    #[test]
    fn the_linux_absent_guard_is_off_and_journaled_only_when_set() {
        let flag = Flag::parse("sandbox.linux_absent_guard").unwrap();
        assert_eq!(flag, Flag::SandboxLinuxAbsentGuard);
        assert_eq!(flag.spec().stage, Stage::Experimental);
        assert!(!flag.spec().default);
        assert!(!Flags::default().on(flag));
        assert!(Flags::default()
            .snapshot()
            .get("sandbox.linux_absent_guard")
            .is_none());
        let dir = tempfile::tempdir().unwrap();
        let flags = Flags::load(dir.path(), Some("sandbox.linux_absent_guard=on"), &[]).unwrap();
        assert!(flags.on(flag));
        assert_eq!(
            flags.snapshot()["sandbox.linux_absent_guard"],
            json!({ "on": true, "source": "env" })
        );
    }

    #[test]
    fn a_session_changes_only_the_transport_it_names() {
        let dir = tempfile::tempdir().unwrap();
        let machine = Flags::load(dir.path(), Some("claude.sdk=off"), &[]).unwrap();
        // What a client sends for the experimental loop alone: no `claudeSdk` key.
        let silent: crate::harness::RuntimeOptions =
            serde_json::from_value(json!({ "context": true })).unwrap();
        let flags = machine.with_runtime(&silent);
        assert!(!flags.on(Flag::ClaudeSdk), "the machine's choice holds");
        assert_ne!(flags.source(Flag::ClaudeSdk), Source::Session);
        assert!(flags.on(Flag::RuntimeContext));
        assert_eq!(flags.source(Flag::RuntimeContext), Source::Session);

        let flags = Flags::default().with_runtime(&silent);
        assert!(flags.on(Flag::ClaudeSdk), "and so does the default");
        assert_eq!(flags.source(Flag::ClaudeSdk), Source::Default);

        let cli: crate::harness::RuntimeOptions =
            serde_json::from_value(json!({ "claudeSdk": false })).unwrap();
        let flags = Flags::default().with_runtime(&cli);
        assert!(!flags.on(Flag::ClaudeSdk));
        assert_eq!(flags.source(Flag::ClaudeSdk), Source::Session);
    }

    #[test]
    fn retired_names_in_the_file_and_the_variable_are_ignored_and_dropped_on_write() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join(FLAGS_FILE),
            r#"{ "orchestration.mail": true, "plan.auto-advance": false, "engine.sandbox": false }"#,
        )
        .unwrap();
        let flags = Flags::load(
            dir.path(),
            Some("review.loop=on,kernel.rlm,search.grep"),
            &[],
        )
        .unwrap();
        assert!(!flags.on(Flag::EngineSandbox));
        assert_eq!(flags.source(Flag::EngineSandbox), Source::File);
        assert!(flags.on(Flag::SearchGrep));
        for name in RETIRED_FLAGS {
            assert!(flags.snapshot().get(*name).is_none(), "{name}");
            assert!(FLAGS.iter().all(|spec| spec.name != *name), "{name}");
        }
        write_file(dir.path(), Flag::SearchIndex, Some(true)).unwrap();
        let written: Value =
            serde_json::from_str(&std::fs::read_to_string(dir.path().join(FLAGS_FILE)).unwrap())
                .unwrap();
        assert_eq!(
            written,
            json!({ "engine.sandbox": false, "search.index": true })
        );
        // Named on purpose (`--flag`, a systems package): refused, saying why.
        let error = Flags::load(dir.path(), None, &["orchestration.pool".into()]).unwrap_err();
        assert!(matches!(error, FlagError::Retired(_)));
        assert!(error.to_string().contains("retired flag"));
    }

    #[test]
    fn unknown_names_and_bad_values_are_errors_from_every_source() {
        let dir = tempfile::tempdir().unwrap();
        assert!(matches!(
            Flags::load(dir.path(), None, &["nope=on".into()]),
            Err(FlagError::Unknown(_))
        ));
        assert!(matches!(
            Flags::load(dir.path(), None, &["engine.sandbox=maybe".into()]),
            Err(FlagError::Value { .. })
        ));
        assert!(matches!(
            Flags::load(dir.path(), Some("nope"), &[]),
            Err(FlagError::Env(_))
        ));
        std::fs::write(dir.path().join(FLAGS_FILE), r#"{ "nope": true }"#).unwrap();
        assert!(matches!(
            Flags::load(dir.path(), None, &[]),
            Err(FlagError::File(..))
        ));
        std::fs::write(dir.path().join(FLAGS_FILE), r#"{ "engine.sandbox": "on" }"#).unwrap();
        assert!(matches!(
            Flags::load(dir.path(), None, &[]),
            Err(FlagError::File(..))
        ));
        std::fs::write(dir.path().join(FLAGS_FILE), "not json").unwrap();
        assert!(Flags::load(dir.path(), None, &[]).is_err());
    }
}
