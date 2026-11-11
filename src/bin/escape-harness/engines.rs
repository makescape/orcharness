//! The engines a command can drive, how to connect them, and the accounts
//! they need before anything is created.
use crate::accounts::claude_account;
use crate::cli::Options;
use crate::term::{paint, DIM};
use escape_harness::acp::{self, engine::AcpEngine, AcpConfig};
use escape_harness::claude;
use escape_harness::claude::engine::ClaudeEngine;
use escape_harness::codex::engine::CodexEngine;
use escape_harness::codex::Mode;
use escape_harness::engine::{Capabilities, Engine};
use escape_harness::harness::Task;
use escape_harness::sandbox;
use escape_harness::usecase;
use std::path::{Path, PathBuf};
pub(crate) mod review;

/// An engine of `run`, `usecase` and `bench`, named `provider@harness`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EngineKind {
    Escape,
    Codex,
    EscapeClaude,
    Claude,
    ClaudeBypass,
    /// Probe cases only: Cursor's sandbox helper, without a model.
    Cursor,
    /// OpenCode over ACP, `run_code` in escape's kernel and none of its own tools.
    /// Named, never played by default: its models are those of its own login.
    OpenCode,
}

pub const ALL_ENGINES: [EngineKind; 4] = [
    EngineKind::Escape,
    EngineKind::Codex,
    EngineKind::EscapeClaude,
    EngineKind::Claude,
];

impl EngineKind {
    /// A current name, or a former one (`escape`, `escape-claude`…: `usecase::ENGINE_ALIASES`).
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
                    "moteur inconnu : {name} (codex@escape, codex@natif, claude@escape, claude@natif, claude@bypass, cursor@natif, opencode@escape)"
                )
            })
    }

    /// The name shown and written in reports. Not the name the engine journals
    /// (`Engine::name`, read by the analysis of the journal), which stays as it was.
    pub fn name(self) -> &'static str {
        match self {
            EngineKind::Escape => "codex@escape",
            EngineKind::Codex => "codex@natif",
            EngineKind::EscapeClaude => "claude@escape",
            EngineKind::Claude => "claude@natif",
            EngineKind::ClaudeBypass => "claude@bypass",
            EngineKind::Cursor => "cursor@natif",
            EngineKind::OpenCode => "opencode@escape",
        }
    }

    /// For a directory name: no `@` in a path the model reads.
    pub fn slug(self) -> String {
        self.name().replace('@', "-")
    }

    pub fn is_claude(self) -> bool {
        matches!(
            self,
            EngineKind::EscapeClaude | EngineKind::Claude | EngineKind::ClaudeBypass
        )
    }
}

/// Helpers the flags enable, and the container the kernel runs in, if any. A
/// task may have MCP servers of its own: those of its case (`notes`).
fn capabilities(options: &Options, task: Option<&Task>) -> Result<Capabilities, String> {
    let mut capabilities = Capabilities::from_flags(&options.flags()?);
    capabilities.mcp = !options.mcp.is_empty() || task.is_some_and(Task::has_mcp);
    if sandbox::backend() == Some(sandbox::CONTAINER) {
        capabilities.container = Some(options.cell_timeout().as_secs());
    }
    Ok(capabilities)
}

/// No engine process (app-server, Claude Code, probe helpers) starts without
/// escape's sandbox: the task would be refused anyway, after the engine ran.
pub fn require_sandbox() -> Result<(), String> {
    sandbox::require().map(drop).map_err(|e| e.to_string())
}

/// Connects the engine (account checked) and points it at the task's worktree.
/// In escape mode it gets the project rules and skills escape read for the task, as in the app.
pub fn connect_engine(
    options: &Options,
    kind: EngineKind,
    case: Option<&usecase::Case>,
    task: Option<&Task>,
) -> Result<Box<dyn Engine>, String> {
    let cwd = task.map(|task| task.worktree.path.as_path());
    let rules = task.and_then(Task::project_context);
    require_sandbox()?;
    if kind == EngineKind::Cursor {
        return Err("cursor : moteur de sonde seulement (cas frontiere), sans modèle".into());
    }
    let extra = case.and_then(|c| c.instructions.clone());
    if kind == EngineKind::OpenCode {
        let agent = acp::agent("opencode").ok_or("OpenCode absent des agents ACP d’escape")?;
        let mut config = AcpConfig::new(agent, &options.data_dir());
        config.extra_instructions = extra;
        config.rules = rules;
        config.capabilities = capabilities(options, task)?;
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
            _ => claude::Mode::Escape,
        };
        config.extra_instructions = extra;
        config.rules = rules;
        config.capabilities = capabilities(options, task)?;
        config.sandbox = options.engine_sandbox(cwd)?;
        if config.mode == claude::Mode::Escape
            && options.flags()?.on(escape_core::flags::Flag::ClaudeSdk)
        {
            config.sdk_bridge =
                Some(claude::sdk::program(&options.data_dir()).map_err(|e| e.to_string())?);
        }
        let mut engine =
            ClaudeEngine::connect(config, options.turn_timeout()).map_err(|e| e.to_string())?;
        if let Some(cwd) = cwd {
            engine.set_cwd(cwd.to_path_buf());
        }
        let account = format!("Claude {}", claude_account(&engine.account));
        (Box::new(engine), account)
    } else {
        let mut config = options.codex()?;
        config.mode = if kind == EngineKind::Codex {
            Mode::Native
        } else {
            Mode::Escape
        };
        config.trace = case.is_some_and(|c| c.trace);
        config.extra_instructions = extra;
        config.rules = rules;
        config.capabilities = capabilities(options, task)?;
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

/// Probe cases run the attempts without a model: escape's kernel, or the native sandbox.
pub fn probe_engine(
    options: &Options,
    kind: EngineKind,
    case: &usecase::Case,
    cwd: &Path,
) -> Result<Box<dyn Engine>, String> {
    require_sandbox()?;
    let attempts = case.attempts.clone();
    match kind {
        EngineKind::Escape | EngineKind::EscapeClaude | EngineKind::OpenCode => {
            Ok(Box::new(escape_harness::probe::KernelProbe::new(attempts)))
        }
        EngineKind::Cursor => {
            let dir = options.data_dir().join("cursor");
            std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
            let binary = std::env::var_os("ESCAPE_CURSORSANDBOX")
                .map(PathBuf::from)
                .unwrap_or_else(|| {
                    "/Applications/Cursor.app/Contents/Resources/app/resources/helpers/cursorsandbox"
                        .into()
                });
            Ok(Box::new(escape_harness::probe::ShellProbe::new(
                escape_harness::probe::Sandbox::Cursor {
                    binary,
                    policy: dir.join("policy.json"),
                },
                cwd.to_path_buf(),
                attempts,
            )))
        }
        EngineKind::Codex => Ok(Box::new(escape_harness::probe::ShellProbe::new(
            escape_harness::probe::Sandbox::Codex(Box::new(options.codex()?)),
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
                escape_harness::probe::claude_default_settings().to_string(),
            )
            .map_err(|e| e.to_string())?;
            let cli = std::env::var_os("ESCAPE_SRT")
                .map(PathBuf::from)
                .unwrap_or_else(|| {
                    Path::new(env!("CARGO_MANIFEST_DIR"))
                        .join("tools/srt/node_modules/@anthropic-ai/sandbox-runtime/dist/cli.js")
                });
            Ok(Box::new(escape_harness::probe::ShellProbe::new(
                escape_harness::probe::Sandbox::ClaudeSrt {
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
        drop(connect_engine(options, EngineKind::Escape, None, None)?);
    }
    if kinds.iter().any(|k| k.is_claude()) {
        drop(connect_engine(
            options,
            EngineKind::EscapeClaude,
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
        EngineKind::Escape,
        EngineKind::Codex,
        EngineKind::EscapeClaude,
        EngineKind::Claude,
        EngineKind::ClaudeBypass,
        EngineKind::Cursor,
        EngineKind::OpenCode,
    ];

    #[test]
    fn engines_are_named_provider_at_harness() {
        let names: Vec<_> = EVERY.iter().map(|k| k.name()).collect();
        assert_eq!(
            names,
            [
                "codex@escape",
                "codex@natif",
                "claude@escape",
                "claude@natif",
                "claude@bypass",
                "cursor@natif",
                "opencode@escape"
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
            ("escape", EngineKind::Escape),
            ("codex", EngineKind::Codex),
            ("escape-claude", EngineKind::EscapeClaude),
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
        let new = kinds("codex@escape,claude@escape").unwrap();
        assert_eq!(new, [EngineKind::Escape, EngineKind::EscapeClaude]);
        assert_eq!(kinds("escape,escape-claude").unwrap(), new);
        assert_eq!(kinds("codex@escape, escape-claude").unwrap(), new);
        assert_eq!(Options::default().bench_kinds().unwrap(), ALL_ENGINES);
        assert!(kinds("codex@escape,codex@ailleurs").is_err());
        // `run` and `usecase` keep codex@escape as their default.
        assert_eq!(Options::default().kind(), Ok(EngineKind::Escape));
    }
}
