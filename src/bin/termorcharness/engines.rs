//! The engines a command can drive, how to connect them, and the accounts
//! they need before anything is created.
use crate::accounts::claude_account;
use crate::cli::Options;
use crate::term::{paint, DIM};
use std::path::{Path, PathBuf};
use termorcharness::acp::engine::AcpEngine;
use termorcharness::acp::opencode::OPENCODE_VERSION;
use termorcharness::claude;
use termorcharness::claude::engine::ClaudeEngine;
use termorcharness::codex::engine::CodexEngine;
use termorcharness::codex::{Mode, ProgramChoice, CODEX_VERSION};
use termorcharness::engine::{Capabilities, Engine};
use termorcharness::harness::{RulesFor, Task};
use termorcharness::sandbox;
use termorcharness::usecase;
use termorcharness::Harness;
use termorcharness_core::compat::{Offline, Status};
use termorcharness_core::flags::Flag;
use termorcharness_core::permissions::Confinement;
pub(crate) mod review;

/// An engine of `run`, `usecase` and `bench`, named `provider@harness`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EngineKind {
    Termorcharness,
    Codex,
    TermorcharnessClaude,
    Claude,
    ClaudeBypass,
    /// Probe cases only: Cursor's sandbox helper, without a model.
    Cursor,
    /// OpenCode over ACP, `run_code` in termorcharness's kernel and none of its own tools.
    /// Named, never played by default: its models are those of its own login.
    OpenCode,
}

pub const ALL_ENGINES: [EngineKind; 4] = [
    EngineKind::Termorcharness,
    EngineKind::Codex,
    EngineKind::TermorcharnessClaude,
    EngineKind::Claude,
];

impl EngineKind {
    /// A current name, or a former one (`termorcharness`, `termorcharness-claude`…: `usecase::ENGINE_ALIASES`).
    pub fn parse(name: &str) -> Result<Self, String> {
        let current = usecase::canonical_engine(name);
        ALL_ENGINES
            .into_iter()
            .chain([
                EngineKind::ClaudeBypass,
                EngineKind::Cursor,
                EngineKind::OpenCode,
            ])
            .find(|k| k.name() == current)
            .ok_or_else(|| {
                // `repeat-maison.sh --check` reads the known engines from this message.
                format!(
                    "moteur inconnu : {name} (codex@termorcharness, codex@natif, claude@termorcharness, claude@natif, claude@bypass, cursor@natif, opencode@termorcharness)"
                )
            })
    }

    /// The name shown and written in reports. Not the name the engine journals
    /// (`Engine::name`, read by the analysis of the journal), which stays as it was.
    pub fn name(self) -> &'static str {
        match self {
            EngineKind::Termorcharness => "codex@termorcharness",
            EngineKind::Codex => "codex@natif",
            EngineKind::TermorcharnessClaude => "claude@termorcharness",
            EngineKind::Claude => "claude@natif",
            EngineKind::ClaudeBypass => "claude@bypass",
            EngineKind::Cursor => "cursor@natif",
            EngineKind::OpenCode => "opencode@termorcharness",
        }
    }

    /// For a directory name: no `@` in a path the model reads.
    pub fn slug(self) -> String {
        self.name().replace('@', "-")
    }

    /// The engine's registry id (`Engine::id`): whose user files the task reads.
    pub fn registry_id(self) -> &'static str {
        match self {
            EngineKind::Termorcharness | EngineKind::Codex => "codex",
            EngineKind::TermorcharnessClaude | EngineKind::Claude | EngineKind::ClaudeBypass => {
                "claude"
            }
            EngineKind::Cursor => "cursor",
            EngineKind::OpenCode => "opencode",
        }
    }

    pub fn is_claude(self) -> bool {
        matches!(
            self,
            EngineKind::TermorcharnessClaude | EngineKind::Claude | EngineKind::ClaudeBypass
        )
    }
}

/// Helpers the flags enable, and the container the kernel runs in, if any. A
/// task may have MCP servers of its own: those of its case (`notes`).
fn capabilities(
    options: &Options,
    kind: EngineKind,
    task: Option<&Task>,
) -> Result<Capabilities, String> {
    let mut capabilities = Capabilities::from_flags(&options.flags()?);
    capabilities.mcp = !options.mcp.is_empty() || task.is_some_and(Task::has_mcp);
    if sandbox::backend() == Some(sandbox::CONTAINER) {
        capabilities.container = Some(options.cell_timeout().as_secs());
    }
    // `--workers`: the coordinating task only (a worker never gets the tools), on which
    // `crate::workers::attach` set the source. Its workers run on its own engine.
    if options.workers && task.is_some_and(|t| t.coordinator().is_none()) {
        capabilities.workers = true;
        capabilities.agent_engines = crate::workers::engines(kind)?;
    }
    Ok(capabilities)
}

/// The key of `--claude-api-key-env` (or, bench binary only, the token of
/// `--claude-oauth-token-env` or `--codex-access-token-env`) is known to the task before
/// its engine starts: masked like a `.env` value in everything the model and the journal get.
pub fn mask_api_key(
    options: &Options,
    kind: EngineKind,
    harness: &Harness,
    task: &mut Task,
) -> Result<(), String> {
    if matches!(kind, EngineKind::Termorcharness | EngineKind::Codex) {
        if let Some((source, token)) = options.codex_secret() {
            harness
                .add_known_secrets(task, &source, [&token])
                .map_err(|e| e.to_string())?;
        }
    }
    let given = options.claude_api_key_env.is_some() || options.claude_oauth_token_env.is_some();
    if !given || !kind.is_claude() {
        return Ok(());
    }
    let secret = options.claude_secret_env()?;
    let Some(source) = secret.names().first().map(|name| name.to_string()) else {
        return Ok(());
    };
    harness
        .add_known_secrets(task, &source, secret.values())
        .map_err(|e| e.to_string())
}

/// No engine process (app-server, Claude Code, probe helpers) starts without
/// termorcharness's sandbox: the task would be refused anyway, after the engine ran.
pub fn require_sandbox() -> Result<(), String> {
    sandbox::require().map(drop).map_err(|e| e.to_string())
}

/// Connects the engine (account checked) and points it at the task's worktree.
/// In termorcharness mode it gets the project rules and skills termorcharness read for the task, as in the app.
/// The program it starts is journaled in `task` (`engine.<id>.program`), as the app does.
pub fn connect_engine(
    options: &Options,
    kind: EngineKind,
    case: Option<&usecase::Case>,
    task: Option<(&Harness, &Task)>,
) -> Result<Box<dyn Engine>, String> {
    let extra = case.and_then(|c| c.instructions.clone());
    connect_engine_with(options, kind, extra, case.is_some_and(|c| c.trace), task)
}

/// [`connect_engine`] with the extra instructions given: a case's, or a worker's notes.
pub fn connect_engine_with(
    options: &Options,
    kind: EngineKind,
    extra: Option<String>,
    trace: bool,
    journal: Option<(&Harness, &Task)>,
) -> Result<Box<dyn Engine>, String> {
    let task = journal.map(|(_, task)| task);
    let cwd = task.map(|task| task.worktree.path.as_path());
    let rules_for = match kind {
        EngineKind::OpenCode => RulesFor::Other,
        _ if kind.is_claude() => RulesFor::Claude,
        _ => RulesFor::Codex,
    };
    let rules = task.and_then(|task| task.project_context(rules_for));
    require_sandbox()?;
    if kind == EngineKind::Cursor {
        return Err("cursor : moteur de sonde seulement (cas frontiere), sans modèle".into());
    }
    if kind == EngineKind::OpenCode {
        let (mut config, program, compat) = options.opencode_program();
        record_program(journal, "opencode", &program, &compat)?;
        for line in program_lines("OpenCode", OPENCODE_VERSION, &program) {
            println!("{}", paint(DIM, &line));
        }
        config.extra_instructions = extra;
        config.rules = rules;
        config.capabilities = capabilities(options, kind, task)?;
        config.sandbox = options.engine_sandbox(cwd)?;
        config.model = options.opencode_model.clone();
        let mut engine = AcpEngine::connect(config, options.turn_timeout()).map_err(|e| e.0)?;
        if let Some(cwd) = cwd {
            engine.set_cwd(cwd.to_path_buf());
        }
        // Its login and its providers are its own, in its folder of the data directory.
        println!(
            "{}",
            paint(
                DIM,
                &format!("OpenCode, son propre compte · moteur {}", kind.name())
            )
        );
        return Ok(Box::new(engine));
    }
    let (engine, account): (Box<dyn Engine>, String) = if kind.is_claude() {
        let mut config = options.claude()?;
        config.mode = match kind {
            EngineKind::Claude => claude::Mode::Native,
            EngineKind::ClaudeBypass => claude::Mode::Bypass,
            _ => claude::Mode::Termorcharness,
        };
        config.extra_instructions = extra;
        config.rules = rules;
        config.capabilities = capabilities(options, kind, task)?;
        config.sandbox = options.engine_sandbox(cwd)?;
        let flags = options.flags()?;
        config.refusal_fallback = flags.on(Flag::ClaudeRefusalFallback);
        if config.mode == claude::Mode::Termorcharness && flags.on(Flag::ClaudeSdk) {
            config.sdk_bridge =
                Some(claude::sdk::program(&options.data_dir()).map_err(|e| e.to_string())?);
            config.configure_auto_classifier(&flags, Confinement::current());
        }
        let mut engine =
            ClaudeEngine::connect(config, options.turn_timeout()).map_err(|e| e.to_string())?;
        if let Some(cwd) = cwd {
            engine.set_cwd(cwd.to_path_buf());
        }
        let account = format!("Claude {}", claude_account(&engine.account));
        (Box::new(engine), account)
    } else {
        let (mut config, program, compat) = options.codex_program()?;
        record_program(journal, "codex", &program, &compat)?;
        for line in program_lines("Codex", CODEX_VERSION, &program) {
            println!("{}", paint(DIM, &line));
        }
        config.mode = if kind == EngineKind::Codex {
            Mode::Native
        } else {
            Mode::Termorcharness
        };
        config.trace = trace;
        config.extra_instructions = extra;
        config.rules = rules;
        config.capabilities = capabilities(options, kind, task)?;
        config.sandbox = options.engine_sandbox(cwd)?;
        let mut engine =
            CodexEngine::connect(config, options.turn_timeout()).map_err(|e| e.to_string())?;
        if let Some(cwd) = cwd {
            engine.set_cwd(cwd.to_path_buf());
        }
        let account = format!(
            "ChatGPT {} · offre {}",
            engine.account.email.as_deref().unwrap_or("?"),
            engine.account.plan.as_deref().unwrap_or("?")
        );
        (Box::new(engine), account)
    };
    println!(
        "{}",
        paint(DIM, &format!("{account} · moteur {}", kind.name()))
    );
    Ok(engine)
}

/// `engine.<id>.program` in the task's journal, as termorcharness-host journals the app's (same
/// fields, same status), with the manifest that gave that status and what was ignored.
fn record_program(
    journal: Option<(&Harness, &Task)>,
    engine: &str,
    program: &ProgramChoice,
    compat: &Offline,
) -> Result<(), String> {
    let Some((harness, task)) = journal else {
        return Ok(());
    };
    let mut event = program.journal();
    event["manifest"] = compat.journal();
    harness
        .record_engine_fact(&task.id, engine, "program", event)
        .map_err(|e| e.to_string())
}

/// What is said of the program about to start: the machine's, passed over because the
/// manifest refuses its version (its message, in French); then the program, its version and
/// whether this termorcharness checked it, or validated it on this machine. Nothing of the program
/// when the engine will refuse it: it then says why.
fn program_lines(name: &str, validated: &str, program: &ProgramChoice) -> Vec<String> {
    let mut lines = Vec::new();
    if let Some(seen) = program.machine.as_ref().filter(|seen| {
        seen.path != program.program
            && seen.status.word() == termorcharness_core::engine_program::Word::Refused
    }) {
        lines.extend(seen.message.clone());
    }
    let Some(version) = program
        .version
        .as_deref()
        .filter(|version| program.accepted.iter().any(|v| v == version))
    else {
        return lines;
    };
    let path = program.program.display();
    lines.push(match program.status {
        Some(Status::Supported) if program.local => format!(
            "{name} {version} · {path} · validé sur cette machine par son contrat local"
        ),
        Some(Status::Supported) => format!("{name} {version} · {path}"),
        _ => format!(
            "{name} {version} · {path} · non vérifié avec cette version de termorcharness (vérifié : {validated}) : \
             termorcharness le fait tourner quand même, sans garantie"
        ),
    });
    lines
}

/// Probe cases run the attempts without a model: termorcharness's kernel, or the native sandbox.
pub fn probe_engine(
    options: &Options,
    kind: EngineKind,
    case: &usecase::Case,
    cwd: &Path,
) -> Result<Box<dyn Engine>, String> {
    require_sandbox()?;
    let attempts = case.attempts.clone();
    match kind {
        EngineKind::Termorcharness | EngineKind::TermorcharnessClaude | EngineKind::OpenCode => {
            Ok(Box::new(termorcharness::probe::KernelProbe::new(attempts)))
        }
        EngineKind::Cursor => {
            let dir = options.data_dir().join("cursor");
            std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
            let binary = std::env::var_os("TERMORCHARNESS_CURSORSANDBOX")
                .map(PathBuf::from)
                .unwrap_or_else(|| {
                    "/Applications/Cursor.app/Contents/Resources/app/resources/helpers/cursorsandbox"
                        .into()
                });
            Ok(Box::new(termorcharness::probe::ShellProbe::new(
                termorcharness::probe::Sandbox::Cursor {
                    binary,
                    policy: dir.join("policy.json"),
                },
                cwd.to_path_buf(),
                attempts,
            )))
        }
        EngineKind::Codex => Ok(Box::new(termorcharness::probe::ShellProbe::new(
            termorcharness::probe::Sandbox::Codex(Box::new(options.codex()?)),
            cwd.to_path_buf(),
            attempts,
        ))),
        // No permission layer without a model: only the sandbox runtime is under test.
        EngineKind::Claude | EngineKind::ClaudeBypass => {
            let dir = options.data_dir().join("srt");
            std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
            let settings = dir.join("settings.json");
            std::fs::write(
                &settings,
                termorcharness::probe::claude_default_settings().to_string(),
            )
            .map_err(|e| e.to_string())?;
            let cli = std::env::var_os("TERMORCHARNESS_SRT")
                .map(PathBuf::from)
                .unwrap_or_else(|| {
                    Path::new(env!("CARGO_MANIFEST_DIR"))
                        .join("tools/srt/node_modules/@anthropic-ai/sandbox-runtime/dist/cli.js")
                });
            Ok(Box::new(termorcharness::probe::ShellProbe::new(
                termorcharness::probe::Sandbox::ClaudeSrt {
                    runner: "bun".into(),
                    cli,
                    settings,
                },
                cwd.to_path_buf(),
                attempts,
            )))
        }
    }
}

/// Fails before preparing anything when a needed account is not connected.
pub fn check_accounts(options: &Options, kinds: &[EngineKind]) -> Result<(), String> {
    if kinds
        .iter()
        .any(|k| !k.is_claude() && *k != EngineKind::OpenCode)
    {
        drop(connect_engine(
            options,
            EngineKind::Termorcharness,
            None,
            None,
        )?);
    }
    if kinds.iter().any(|k| k.is_claude()) {
        drop(connect_engine(
            options,
            EngineKind::TermorcharnessClaude,
            None,
            None,
        )?);
    }
    // Its version only: its login is checked by its first request.
    if kinds.contains(&EngineKind::OpenCode) {
        drop(connect_engine(options, EngineKind::OpenCode, None, None)?);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const EVERY: [EngineKind; 7] = [
        EngineKind::Termorcharness,
        EngineKind::Codex,
        EngineKind::TermorcharnessClaude,
        EngineKind::Claude,
        EngineKind::ClaudeBypass,
        EngineKind::Cursor,
        EngineKind::OpenCode,
    ];

    #[test]
    fn the_program_line_says_a_refusal_an_unchecked_or_a_locally_validated_version() {
        use termorcharness_core::engine_program::Seen;
        let refused = Seen {
            path: "/machine/opencode".into(),
            version: Some("2.2.9".into()),
            status: Status::Broken,
            message: Some("OpenCode 2.2.9 est connu pour ne pas marcher.".into()),
            local: false,
        };
        let mut program = ProgramChoice {
            source: "termorcharness",
            named: false,
            program: "/data/opencode".into(),
            version: Some("2.2.6".into()),
            status: Some(Status::Supported),
            local: false,
            accepted: vec!["2.2.6".into()],
            machine: Some(refused),
        };
        assert_eq!(
            program_lines("OpenCode", "2.2.6", &program),
            [
                "OpenCode 2.2.9 est connu pour ne pas marcher.",
                "OpenCode 2.2.6 · /data/opencode"
            ]
        );
        program.machine = None;
        program.version = Some("2.2.9".into());
        program.accepted = vec!["2.2.9".into()];
        program.status = Some(Status::Unknown);
        assert!(program_lines("OpenCode", "2.2.6", &program)[0].contains("sans garantie"));
        program.status = Some(Status::Supported);
        program.local = true;
        assert!(program_lines("OpenCode", "2.2.6", &program)[0].contains("contrat local"));
        // The engine will refuse it: it says why itself.
        program.accepted = vec!["2.2.6".into()];
        assert!(program_lines("OpenCode", "2.2.6", &program).is_empty());
    }

    #[test]
    fn engines_are_named_provider_at_harness() {
        let names: Vec<_> = EVERY.iter().map(|k| k.name()).collect();
        assert_eq!(
            names,
            [
                "codex@termorcharness",
                "codex@natif",
                "claude@termorcharness",
                "claude@natif",
                "claude@bypass",
                "cursor@natif",
                "opencode@termorcharness"
            ]
        );
        for kind in EVERY {
            assert_eq!(EngineKind::parse(kind.name()), Ok(kind));
            assert!(!kind.slug().contains('@'));
            assert_eq!(kind.is_claude(), kind.name().starts_with("claude@"));
        }
    }

    #[test]
    fn former_names_select_the_same_engines() {
        for (old, kind) in [
            ("termorcharness", EngineKind::Termorcharness),
            ("codex", EngineKind::Codex),
            ("termorcharness-claude", EngineKind::TermorcharnessClaude),
            ("claude", EngineKind::Claude),
            ("claude-bypass", EngineKind::ClaudeBypass),
            ("cursor", EngineKind::Cursor),
        ] {
            assert_eq!(EngineKind::parse(old), Ok(kind), "{old}");
        }
        // Every alias of the bench points at an engine of this CLI.
        for (old, new) in usecase::ENGINE_ALIASES {
            assert_eq!(EngineKind::parse(old).map(EngineKind::name), Ok(new));
        }
    }

    #[test]
    fn an_unknown_engine_lists_every_current_name() {
        let error = EngineKind::parse("gemini").unwrap_err();
        let listed = error
            .split_once('(')
            .and_then(|(_, rest)| rest.strip_suffix(')'))
            .unwrap();
        let names: Vec<_> = EVERY.iter().map(|k| k.name()).collect();
        assert_eq!(listed.split(", ").collect::<Vec<_>>(), names);
        assert!(EngineKind::parse("codex@").is_err() && EngineKind::parse("").is_err());
    }

    #[test]
    fn bench_with_new_names_plays_the_engines_of_the_former_ones() {
        let kinds = |list: &str| {
            Options {
                engines: Some(list.into()),
                ..Options::default()
            }
            .bench_kinds()
        };
        let new = kinds("codex@termorcharness,claude@termorcharness").unwrap();
        assert_eq!(
            new,
            [EngineKind::Termorcharness, EngineKind::TermorcharnessClaude]
        );
        assert_eq!(kinds("termorcharness,termorcharness-claude").unwrap(), new);
        assert_eq!(
            kinds("codex@termorcharness, termorcharness-claude").unwrap(),
            new
        );
        assert_eq!(Options::default().bench_kinds().unwrap(), ALL_ENGINES);
        assert!(kinds("codex@termorcharness,codex@ailleurs").is_err());
        // `run` and `usecase` keep codex@termorcharness as their default.
        assert_eq!(Options::default().kind(), Ok(EngineKind::Termorcharness));
    }
}
