//! CLI reviewer connections reuse the same engine configurations and accounts.
use super::*;
use std::sync::Arc;
use termorcharness::engine::Capabilities;
use termorcharness::harness::AgentSource;

struct ReviewAgents {
    claude: Option<claude::ClaudeConfig>,
    codex: termorcharness::codex::CodexConfig,
    timeout: std::time::Duration,
    home: &'static str,
}

impl AgentSource for ReviewAgents {
    fn home_engine(&self) -> &str {
        self.home
    }
    fn supports_rlm(&self, engine: &str) -> bool {
        engine == "codex" && self.codex.sandbox.is_some()
    }

    fn connect_rlm(
        &self,
        engine: &str,
        worktree: &Path,
        notes: &str,
        rules: Option<&str>,
        deadline: termorcharness::harness::AgentDeadline,
    ) -> Result<Box<dyn Engine>, String> {
        if !self.supports_rlm(engine) {
            return Err("ce moteur ne prend pas en charge les sous-appels RLM bornés".into());
        }
        let mut config = self.codex.clone();
        config.mode = Mode::Termorcharness;
        config.capabilities = Capabilities::default();
        config.extra_instructions = Some(notes.into());
        config.rules = rules.map(str::to_owned);
        let timeout = deadline.remaining()?;
        let mut engine = CodexEngine::connect_until(config, timeout, Some(deadline))
            .map_err(|e| e.to_string())?;
        engine.set_cwd(worktree.into());
        Ok(Box::new(engine))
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
                    .ok_or("Claude n’est pas configuré comme relecteur")?;
                config.mode = claude::Mode::Termorcharness;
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
                config.mode = Mode::Termorcharness;
                config.capabilities = Capabilities::default();
                config.extra_instructions = Some(notes.into());
                config.rules = rules.map(str::to_owned);
                let mut engine =
                    CodexEngine::connect(config, self.timeout).map_err(|e| e.to_string())?;
                engine.set_cwd(worktree.to_owned());
                Ok(Box::new(engine))
            }
            _ => Err(format!("relecteur CLI inconnu : {engine} (codex, claude)")),
        }
    }
}

pub(crate) fn configure(
    options: &Options,
    harness: &termorcharness::Harness,
    task: &mut Task,
) -> Result<(), String> {
    let review = options.review_config.is_some() || options.request_review;
    if !review && !harness.rlm_enabled() {
        return Ok(());
    }
    if review
        && !options
            .flags()?
            .on(termorcharness_core::flags::Flag::RuntimeVerify)
    {
        return Err("--review-config et --request-review exigent --flag runtime.verify=on".into());
    }
    let mut claude = review.then(|| options.claude()).transpose()?;
    if let Some(config) = claude.as_mut() {
        config.refusal_fallback = options
            .flags()?
            .on(termorcharness_core::flags::Flag::ClaudeRefusalFallback);
        if options
            .flags()?
            .on(termorcharness_core::flags::Flag::ClaudeSdk)
        {
            config.sdk_bridge =
                Some(claude::sdk::program(&options.data_dir()).map_err(|e| e.to_string())?);
        }
    }
    let mut codex = options.codex()?;
    if harness.rlm_enabled() {
        codex.sandbox = options.engine_sandbox(Some(&task.worktree.path))?;
        if !options.kind()?.is_claude() {
            task.set_model(&termorcharness::engine::ModelChoice {
                model: codex.model.clone(),
                effort: codex.reasoning_effort.clone(),
                fast: None,
            });
        }
    }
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
            .map_err(|e| format!("{} : {e}", path.display()))?;
        if bytes.len() > 512 * 1024 {
            return Err("configuration de revue au-delà de 512 Kio".into());
        }
        let config: termorcharness::harness::ReviewConfig =
            serde_json::from_slice(&bytes).map_err(|e| format!("configuration de revue : {e}"))?;
        harness
            .configure_review(task, &config)
            .map_err(|e| e.to_string())?;
    }
    if options.request_review {
        harness.request_review(task).map_err(|e| e.to_string())?;
    }
    Ok(())
}
