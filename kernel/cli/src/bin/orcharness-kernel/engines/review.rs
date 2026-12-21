//! CLI reviewer connections reuse the same engine configurations and accounts.
use super::*;
use orcharness_kernel::engine::Capabilities;
use orcharness_kernel::harness::AgentSource;
use std::sync::Arc;

struct ReviewAgents {
    claude: Option<claude::ClaudeConfig>,
    codex: orcharness_kernel::codex::CodexConfig,
    timeout: std::time::Duration,
    home: &'static str,
}

impl AgentSource for ReviewAgents {
    fn home_engine(&self) -> &str {
        self.home
    }

    fn engines(&self) -> Vec<String> {
        if self.claude.is_some() {
            vec!["claude".into(), "codex".into()]
        } else {
            vec!["codex".into()]
        }
    }
    fn connect(
        &self,
        engine: &str,
        worktree: &Path,
        notes: &str,
        rules: Option<&str>,
    ) -> Result<Box<dyn Engine>, String> {
        match engine {
            "claude" => {
                let mut config = self
                    .claude
                    .clone()
                    .ok_or("Claude is not configured as a reviewer")?;
                config.mode = claude::Mode::Orcharness;
                config.capabilities = Capabilities::default();
                config.extra_instructions = Some(notes.into());
                config.rules = rules.map(str::to_owned);
                let mut engine =
                    ClaudeEngine::connect(config, self.timeout).map_err(|e| e.to_string())?;
                engine.set_cwd(worktree.to_owned());
                Ok(Box::new(engine))
            }
            "codex" => {
                let mut config = self.codex.clone();
                config.mode = Mode::Orcharness;
                config.capabilities = Capabilities::default();
                config.extra_instructions = Some(notes.into());
                config.rules = rules.map(str::to_owned);
                let mut engine =
                    CodexEngine::connect(config, self.timeout).map_err(|e| e.to_string())?;
                engine.set_cwd(worktree.to_owned());
                Ok(Box::new(engine))
            }
            _ => Err(format!("unknown CLI reviewer: {engine} (codex, claude)")),
        }
    }
}

pub(crate) fn configure(
    options: &Options,
    harness: &orcharness_kernel::Harness,
    task: &mut Task,
) -> Result<(), String> {
    let review = options.review_config.is_some() || options.request_review;
    if !review {
        return Ok(());
    }
    if review
        && !options
            .flags()?
            .on(orcharness_kernel_core::flags::Flag::RuntimeVerify)
    {
        return Err("--review-config and --request-review need --flag runtime.verify=on".into());
    }
    let mut claude = review.then(|| options.claude()).transpose()?;
    if let Some(config) = claude.as_mut() {
        config.refusal_fallback = options
            .flags()?
            .on(orcharness_kernel_core::flags::Flag::ClaudeRefusalFallback);
        if options
            .flags()?
            .on(orcharness_kernel_core::flags::Flag::ClaudeSdk)
        {
            config.sdk_bridge =
                Some(claude::sdk::program(&options.data_dir()).map_err(|e| e.to_string())?);
        }
    }
    let codex = options.codex()?;
    let source = ReviewAgents {
        claude,
        codex,
        timeout: options.turn_timeout(),
        home: if options.kind()?.is_claude() {
            "claude"
        } else {
            "codex"
        },
    };
    task.set_agents(Arc::new(source));
    harness.load_agents(task).map_err(|e| e.to_string())?;
    if let Some(path) = &options.review_config {
        use std::io::Read;
        let mut bytes = Vec::new();
        std::fs::File::open(path)
            .and_then(|file| file.take(512 * 1024 + 1).read_to_end(&mut bytes))
            .map_err(|e| format!("{}: {e}", path.display()))?;
        if bytes.len() > 512 * 1024 {
            return Err("review configuration beyond 512 KiB".into());
        }
        let config: orcharness_kernel::harness::ReviewConfig =
            serde_json::from_slice(&bytes).map_err(|e| format!("review configuration: {e}"))?;
        harness
            .configure_review(task, &config)
            .map_err(|e| e.to_string())?;
    }
    if options.request_review {
        harness.request_review(task).map_err(|e| e.to_string())?;
    }
    Ok(())
}
