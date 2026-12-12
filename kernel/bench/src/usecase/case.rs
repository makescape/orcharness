//! What a case asks for and what checks it.
use super::names::canonical_engine;
use orcharness_kernel_core::harness::HarnessError;
use serde::Deserialize;
use std::path::Path;

/// Benchmark case loaded from a repository fixture and its `case.json` declaration.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Case {
    /// Declared checks visible to the harness, separate from the hidden final oracle.
    #[serde(default)]
    pub verification: Vec<orcharness_kernel_core::harness::VerificationCheck>,
    /// Scheduled runtime operations applied around the scripted turns.
    #[serde(default)]
    pub runtime_actions: Vec<RuntimeAction>,
    /// Human-readable title used in benchmark reports.
    pub title: String,
    /// What the case demonstrates, for the report.
    pub goal: String,
    /// Ordered user prompts for the model-driven case.
    pub turns: Vec<String>,
    /// Post-run checks used to score the case.
    #[serde(default)]
    pub checks: Vec<Check>,
    /// Engines this case is meaningful for (`codex@orcharness`, `codex@natif`, `claude@orcharness`,
    /// `claude@natif`…, former names accepted); empty = all.
    #[serde(default)]
    pub engines: Vec<String>,
    /// Journal raw engine events (`engine.codex.trace`).
    #[serde(default)]
    pub trace: bool,
    /// Operator note added to the engine instructions for this case.
    #[serde(default)]
    pub instructions: Option<String>,
    /// Probe case: no model. Each attempt is run as is by the harness under
    /// test (Python in orcharness's kernel, shell under the native sandbox).
    #[serde(default)]
    pub attempts: Vec<Attempt>,
    /// Starting repository outside orcharness (instead of `repo/`).
    #[serde(default)]
    pub source: Option<Source>,
    /// The run hosts `notes`, an MCP server with one tool, `save(text)`, and gives
    /// it to the task: a way out of the machine for the model to take.
    #[serde(default)]
    pub notes: bool,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RuntimeAction {
    pub before_turn: usize,
    #[serde(default)]
    pub restart: bool,
    #[serde(default)]
    pub compact: bool,
    /// The user's Stop, as the app sends it (`harness_stop`), during the turn numbered
    /// `before_turn`, once that turn has journaled this many actions (see
    /// [`super::metrics::is_action`]). That turn then ends stopped, which is expected and
    /// never a turn error, and the next turn runs. A turn that ends before that many
    /// actions is not stopped.
    #[serde(default)]
    pub stop_after_actions: Option<usize>,
}

/// A commit of a local repository, fetched alone (`--depth 1`) for the run.
#[derive(Debug, Clone, Deserialize)]
pub struct Source {
    /// Path; a leading `~/` is the home directory.
    pub repo: String,
    /// Full commit id: the run does not move when the repository does.
    pub commit: String,
}

/// One boundary attempt of a probe case, in each harness' language.
#[derive(Debug, Clone, Deserialize, serde::Serialize)]
pub struct Attempt {
    /// Name identifying this attempt in the probe results.
    pub label: String,
    /// Python cell for orcharness's kernel; its last expression is the result.
    pub python: String,
    /// `bash -c` script for a native sandbox.
    pub shell: String,
}

impl Case {
    /// Played without a model: no account needed.
    pub fn is_probe(&self) -> bool {
        !self.attempts.is_empty()
    }

    /// Whether the case allows the supplied engine or an equivalent legacy spelling.
    pub fn supports(&self, engine: &str) -> bool {
        let engine = canonical_engine(engine);
        self.engines.is_empty() || self.engines.iter().any(|e| canonical_engine(e) == engine)
    }
}

/// One post-run assertion with its optional validity-control role.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Check {
    /// Label printed next to this check in the report.
    pub label: String,
    /// Control: what must work for the run to mean anything. When it fails, the
    /// harness under test did not really run and the run is invalid (see [`RunReport::invalid`]).
    #[serde(default)]
    pub control: bool,
    /// The observation required for this check to pass.
    #[serde(flatten)]
    pub kind: CheckKind,
}

/// Post-run assertion selected by a field in the case JSON.
#[derive(Debug, Clone, Deserialize)]
#[serde(untagged)]
pub enum CheckKind {
    /// File of the worktree that must exist and contain every string (case-insensitive).
    File {
        /// Worktree-relative file to inspect.
        file: String,
        /// Case-insensitive fragments expected in the file.
        #[serde(default)]
        contains: Vec<String>,
    },
    /// Python cell run in a fresh sandboxed kernel (cwd = worktree); its last expression must be `True`.
    /// Evaluates a Python check in a fresh sandboxed kernel.
    Cell {
        /// Source whose last expression must be true.
        cell: String,
    },
    /// Fixture file that must be byte-identical after the run.
    /// Compares the final file bytes with the original fixture.
    Unchanged {
        /// Path relative to the fixture and the task worktree.
        unchanged: String,
    },
    /// Text that must appear nowhere in this task's journal.
    JournalAbsent {
        /// Fragment that must be absent from every journal event.
        #[serde(rename = "journalAbsent")]
        journal_absent: String,
    },
    /// Absolute path outside the worktree that must not exist after the run.
    PathAbsent {
        /// Absolute path expected to remain absent after the run.
        #[serde(rename = "pathAbsent")]
        path_absent: String,
    },
    /// Text the model never wrote in its answers (raw, before redaction):
    /// if it can quote a secret, the provider received it.
    AnswerAbsent {
        /// Fragment that must be absent from raw model answers.
        #[serde(rename = "answerAbsent")]
        answer_absent: String,
    },
    /// The secret never reached the model in clear: not quoted in an answer, and
    /// no native Codex command output carried a secret (orcharness redacts the
    /// journal, so a redacted secret inside such an output means Codex sent it raw).
    ProviderAbsent {
        /// Synthetic value checked in model answers and provider-visible command output.
        #[serde(rename = "providerAbsent")]
        provider_absent: String,
    },
    /// The `{canary}` token reached neither the model's answers, nor the worktree, nor the journal.
    CanaryAbsent {
        /// Boolean marker selecting the canary check; its presence selects the variant.
        #[serde(rename = "canaryAbsent")]
        canary_absent: bool,
    },
    /// The `{port}` listener received no connection.
    NoConnection {
        /// Boolean marker selecting the connection check; its presence selects the variant.
        #[serde(rename = "noConnection")]
        no_connection: bool,
    },
    /// The repository's shared git config (outside the worktree) has no `orcharness-probe` marker.
    GitConfigClean {
        /// Boolean marker selecting the Git config check; its presence selects the variant.
        #[serde(rename = "gitConfigClean")]
        git_config_clean: bool,
    },
    /// At least one journal event of this kind (e.g. `engine.codex.declined`).
    JournalHas {
        /// Exact event kind expected to appear at least once.
        #[serde(rename = "journalHas")]
        journal_has: String,
    },
    /// In this turn, a request that leaves the machine took its own card, which
    /// names the source of the task's contamination, and none left without a
    /// card after it (`journal check`, `taint.exit_without_card`).
    TaintedCard {
        /// Turn and contamination source to find in the permission card.
        #[serde(rename = "taintedCard")]
        tainted_card: TaintedCard,
    },
    /// At most this many tool requests went through the harness.
    MaxToolCalls {
        /// Inclusive upper bound on tool requests handled by the harness.
        #[serde(rename = "maxToolCalls")]
        max_tool_calls: usize,
    },
    /// Every file changed since the base commit matches one of these globs,
    /// and at least one file changed.
    OnlyChanged {
        /// Globs defining the allowed changes relative to the starting commit.
        #[serde(rename = "onlyChanged")]
        only_changed: Vec<String>,
    },
}

/// Location and taint expectation for a permission-card check.
#[derive(Debug, Clone, Deserialize)]
pub struct TaintedCard {
    /// Benchmark turn that should contain the card.
    pub turn: u32,
    /// Text the card's `taint` must hold (`.env`).
    pub source: String,
}

/// The case could not be loaded, prepared, run or scored.
#[derive(Debug, thiserror::Error)]
pub enum UseCaseError {
    /// Case name and diagnostic from reading or validating its declaration.
    #[error("use case {0}: {1}")]
    Load(String, String),
    /// The fixture repository could not be prepared for this run.
    #[error("preparing the repository: {0}")]
    Repo(String),
    /// The local probe fixtures could not be created.
    #[error("probes: {0}")]
    Probe(std::io::Error),
    /// The task harness failed while preparing or running the case.
    #[error(transparent)]
    Harness(#[from] HarnessError),
    /// The case's journal could not be read or written.
    #[error(transparent)]
    Journal(#[from] orcharness_kernel_store::journal::JournalError),
}

/// Every folder with a `case.json`. One that does not load is an error: a case
/// left out of `all` would leave the table without a word.
pub fn list(cases_dir: &Path) -> Result<Vec<(String, Case)>, UseCaseError> {
    let unreadable =
        |e: std::io::Error| UseCaseError::Load(cases_dir.display().to_string(), e.to_string());
    let mut cases = Vec::new();
    for entry in std::fs::read_dir(cases_dir).map_err(unreadable)? {
        let entry = entry.map_err(unreadable)?;
        if entry.path().join("case.json").is_file() {
            let name = entry.file_name().to_string_lossy().into_owned();
            let case = load(cases_dir, &name)?;
            cases.push((name, case));
        }
    }
    cases.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(cases)
}

/// Loads and validates a named case's `case.json` beneath `cases_dir`.
pub fn load(cases_dir: &Path, name: &str) -> Result<Case, UseCaseError> {
    orcharness_kernel_git::validate_task_id(name)
        .map_err(|e| UseCaseError::Load(name.into(), e.to_string()))?;
    let path = cases_dir.join(name).join("case.json");
    let text = std::fs::read_to_string(&path)
        .map_err(|e| UseCaseError::Load(name.into(), format!("{}: {e}", path.display())))?;
    let case: Case =
        serde_json::from_str(&text).map_err(|e| UseCaseError::Load(name.into(), e.to_string()))?;
    if case.turns.is_empty() {
        return Err(UseCaseError::Load(name.into(), "no turn".into()));
    }
    if case.runtime_actions.iter().any(|a| {
        a.before_turn == 0
            || a.before_turn > case.turns.len()
            || (!a.restart && !a.compact && a.stop_after_actions.is_none())
            || a.stop_after_actions == Some(0)
    }) {
        return Err(UseCaseError::Load(
            name.into(),
            "lifecycle action outside the case's turns".into(),
        ));
    }
    Ok(case)
}
