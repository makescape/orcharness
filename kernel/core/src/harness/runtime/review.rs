//! Caller-owned review policy, persisted independently of the model conversation.
use super::super::{Harness, HarnessError, Task};
use super::VerificationCheck;
use crate::engine::EngineError;
use orcharness_kernel_store::journal::Event;
use serde::{Deserialize, Serialize};
use serde_json::json;

/// When the reviewer runs. `OnFailure` by default: a review on every candidate cost more
/// than the native path for the same measured success (`docs/agents/task-runtime.md`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReviewTrigger {
    /// Request review for every candidate the verification loop considers.
    Always,
    /// Request review when a verification check fails.
    #[default]
    OnFailure,
    /// Leave review to an explicit request.
    Manual,
}

/// Selection of the independent reviewer that evaluates the candidate.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Reviewer {
    /// Use the task's own engine and model in an auxiliary session.
    #[default]
    Inherit,
    /// Use a specific engine, with optional model and effort overrides.
    Engine {
        /// Engine registry ID to use for review.
        engine: String,
        /// Optional model for this reviewer.
        #[serde(default)]
        model: Option<String>,
        /// Optional reasoning effort for this reviewer.
        #[serde(default)]
        effort: Option<String>,
    },
    /// Use a named agent declaration as the reviewer.
    Agent {
        /// Declared agent name, resolved in the task context.
        name: String,
    },
}

/// Settings controlling when to ask for review and how much work it may do.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase", deny_unknown_fields)]
pub struct ReviewConfig {
    /// Condition under which the verification loop asks for review.
    pub trigger: ReviewTrigger,
    /// Source of the reviewer's engine and instructions.
    pub reviewer: Reviewer,
    /// Additional instructions sent to the reviewer.
    pub instructions: String,
    /// Maximum number of correction attempts for one turn.
    pub max_corrections: u8,
    /// Kernel cells of one review (default 24). With 8, on Terminal-Bench (21/11/2026) most
    /// reviewers were stopped before running the work and approved it from reading alone.
    pub max_cells: u8,
    /// None preserves separately declared checks; Some([]) explicitly clears them.
    pub checks: Option<Vec<VerificationCheck>>,
}

impl Default for ReviewConfig {
    fn default() -> Self {
        Self {
            trigger: ReviewTrigger::OnFailure,
            reviewer: Reviewer::Inherit,
            instructions: String::new(),
            max_corrections: 2,
            max_cells: 24,
            checks: None,
        }
    }
}

impl ReviewConfig {
    /// Checks reviewer selectors and the configured bounds before the runtime uses them.
    pub fn validate(&self) -> Result<(), EngineError> {
        let text = |s: &str| !s.trim().is_empty() && s.len() <= 256;
        let reviewer_valid = match &self.reviewer {
            Reviewer::Inherit => true,
            Reviewer::Agent { name } => text(name),
            Reviewer::Engine {
                engine,
                model,
                effort,
            } => {
                text(engine)
                    && model.as_deref().is_none_or(text)
                    && effort.as_deref().is_none_or(text)
            }
        };
        if !reviewer_valid
            || self.instructions.len() > 16_000
            || self.max_corrections > 2
            || self.max_cells > 32
        {
            return Err(EngineError(
                "invalid review configuration (2 fixes and 32 cells at most)".into(),
            ));
        }
        if let Some(checks) = &self.checks {
            super::verification::validate_checks(checks)?;
        }
        Ok(())
    }
}

pub(super) fn configured(
    events: &[Event],
) -> Result<(ReviewConfig, Vec<VerificationCheck>), EngineError> {
    let event = events
        .iter()
        .rev()
        .find(|e| e.kind == "verification.configured");
    let config: ReviewConfig = event
        .map(|e| serde_json::from_value(e.payload.clone()))
        .transpose()
        .map_err(|e| EngineError(format!("unreadable review configuration: {e}")))?
        .unwrap_or_default();
    config.validate()?;
    let criteria = events
        .iter()
        .rev()
        .find(|e| e.kind == "verification.criteria");
    let checks = if let Some(criteria) =
        criteria.filter(|c| event.is_none_or(|e| c.seq > e.seq) || config.checks.is_none())
    {
        serde_json::from_value(criteria.payload["checks"].clone())
            .map_err(|e| EngineError(format!("unreadable criteria: {e}")))?
    } else {
        config.checks.clone().unwrap_or_default()
    };
    super::verification::validate_checks(&checks)?;
    Ok((config, checks))
}

pub(super) fn request(events: &[Event]) -> Option<i64> {
    let consumed = events
        .iter()
        .rev()
        .find(|e| e.kind == "verification.request_consumed")
        .and_then(|e| e.payload["requestSeq"].as_i64())
        .unwrap_or(0);
    events
        .iter()
        .rev()
        .find(|e| e.kind == "verification.requested" && e.seq > consumed)
        .map(|e| e.seq)
}

impl Harness {
    /// No kernel tool can change the review policy.
    pub fn configure_review(&self, task: &Task, config: &ReviewConfig) -> Result<(), HarnessError> {
        config.validate()?;
        let payload = serde_json::to_value(config).expect("review configuration serializes");
        let events = self.journal.task_events(&task.id)?;
        if events
            .iter()
            .rev()
            .find(|e| e.kind == "verification.configured")
            .is_none_or(|e| e.payload != payload)
        {
            self.record(&task.id, None, "verification.configured", payload)?;
        }
        Ok(())
    }

    /// Consumed at most once at the next review boundary, including after a restart.
    pub fn request_review(&self, task: &Task) -> Result<(), HarnessError> {
        if !task.runtime.verify {
            return Err(
                EngineError("turn on runtime.verify before asking for a review".into()).into(),
            );
        }
        self.record(
            &task.id,
            None,
            "verification.requested",
            json!({"afterTurn":task.turn}),
        )?;
        Ok(())
    }
}

#[cfg(feature = "orchestration")]
pub(super) fn connect(
    task: &Task,
    parent: &dyn crate::engine::Engine,
    config: &ReviewConfig,
    instructions: &str,
    skills_of: &dyn Fn(&str) -> Result<crate::harness::Skills, EngineError>,
) -> Result<
    (
        Box<dyn crate::engine::Engine>,
        serde_json::Value,
        crate::harness::Skills,
    ),
    EngineError,
> {
    use crate::engine::ModelChoice;
    if matches!(config.reviewer, Reviewer::Inherit) {
        return Ok((
            parent.auxiliary(instructions)?,
            json!({"kind":"inherit","engine":parent.id()}),
            task.skills.clone(),
        ));
    }
    let source = task
        .agents
        .as_deref()
        .ok_or_else(|| EngineError("no engine source for the requested reviewer".into()))?;
    // The reviewer's catalog: what its instructions list is what its kernel loads.
    let (engine_id, choice, notes, context, profile, skills) = match &config.reviewer {
        Reviewer::Agent { name } => {
            let agent = task
                .declared_agents
                .find(name)
                .ok_or_else(|| EngineError(format!("declared reviewer not found: {name}")))?;
            let skills = skills_of(&agent.runs_on.engine)?;
            let skills = match &agent.skills {
                Some(names) => skills.subset(names),
                None => skills,
            };
            (
                agent.runs_on.engine.clone(),
                ModelChoice {
                    model_context: Default::default(),
                    model: agent.runs_on.model.clone(),
                    effort: agent.runs_on.effort.clone(),
                    fast: None,
                },
                format!("{}\n\n{instructions}", agent.instructions),
                task.agent_context(&skills, &agent.runs_on.engine),
                json!({"kind":"agent","name":name,"sha256":agent.sha256,"engine":agent.runs_on.engine}),
                skills,
            )
        }
        Reviewer::Engine {
            engine,
            model,
            effort,
        } => {
            let skills = skills_of(engine)?;
            (
                engine.clone(),
                ModelChoice {
                    model_context: Default::default(),
                    model: model.clone(),
                    effort: effort.clone(),
                    fast: None,
                },
                instructions.to_owned(),
                task.agent_context(&skills, engine),
                json!({"kind":"engine","engine":engine}),
                skills,
            )
        }
        Reviewer::Inherit => unreachable!(),
    };
    // As `delegate` does: a reviewer whose own user rules file does not read gets its
    // error, never another file in its place.
    task.rules
        .check(crate::harness::RulesFor::of(&engine_id))
        .map_err(|error| EngineError(format!("reviewer: {error}")))?;
    let mut engine = source
        .connect(&engine_id, &task.worktree.path, &notes, context.as_deref())
        .map_err(EngineError)?;
    engine.set_model(&choice)?;
    let mut profile = profile;
    profile["model"] = json!(choice.model);
    profile["effort"] = json!(choice.effort);
    Ok((engine, profile, skills))
}
