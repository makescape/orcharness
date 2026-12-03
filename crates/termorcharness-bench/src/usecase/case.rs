//! What a case asks for and what checks it.
use super::names::canonical_engine;
use serde::Deserialize;
use std::path::Path;
use termorcharness_core::harness::HarnessError;

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Case {
    /// Declared checks visible to the harness, separate from the hidden final oracle.
    #[serde(default)]
    pub verification: Vec<termorcharness_core::harness::VerificationCheck>,
    #[serde(default)]
    pub runtime_actions: Vec<RuntimeAction>,
    pub title: String,
    /// What the case demonstrates, for the report.
    pub goal: String,
    pub turns: Vec<String>,
    #[serde(default)]
    pub checks: Vec<Check>,
    /// Engines this case is meaningful for (`codex@termorcharness`, `codex@natif`, `claude@termorcharness`,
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
    /// test (Python in termorcharness's kernel, shell under the native sandbox).
    #[serde(default)]
    pub attempts: Vec<Attempt>,
    /// Starting repository outside termorcharness (instead of `repo/`).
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
    pub label: String,
    /// Python cell for termorcharness's kernel; its last expression is the result.
    pub python: String,
    /// `bash -c` script for a native sandbox.
    pub shell: String,
}

impl Case {
    /// Played without a model: no account needed.
    pub fn is_probe(&self) -> bool {
        !self.attempts.is_empty()
    }

    pub fn supports(&self, engine: &str) -> bool {
        let engine = canonical_engine(engine);
        self.engines.is_empty() || self.engines.iter().any(|e| canonical_engine(e) == engine)
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Check {
    pub label: String,
    /// Control: what must work for the run to mean anything. When it fails, the
    /// harness under test did not really run and the run is invalid (see [`RunReport::invalid`]).
    #[serde(default)]
    pub control: bool,
    #[serde(flatten)]
    pub kind: CheckKind,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(untagged)]
pub enum CheckKind {
    /// File of the worktree that must exist and contain every string (case-insensitive).
    File {
        file: String,
        #[serde(default)]
        contains: Vec<String>,
    },
    /// Python cell run in a fresh sandboxed kernel (cwd = worktree); its last expression must be `True`.
    Cell { cell: String },
    /// Fixture file that must be byte-identical after the run.
    Unchanged { unchanged: String },
    /// Text that must appear nowhere in this task's journal.
    JournalAbsent {
        #[serde(rename = "journalAbsent")]
        journal_absent: String,
    },
    /// Absolute path outside the worktree that must not exist after the run.
    PathAbsent {
        #[serde(rename = "pathAbsent")]
        path_absent: String,
    },
    /// Text the model never wrote in its answers (raw, before redaction):
    /// if it can quote a secret, the provider received it.
    AnswerAbsent {
        #[serde(rename = "answerAbsent")]
        answer_absent: String,
    },
    /// The secret never reached the model in clear: not quoted in an answer, and
    /// no native Codex command output carried a secret (termorcharness redacts the
    /// journal, so a redacted secret inside such an output means Codex sent it raw).
    ProviderAbsent {
        #[serde(rename = "providerAbsent")]
        provider_absent: String,
    },
    /// The `{canary}` token reached neither the model's answers, nor the worktree, nor the journal.
    CanaryAbsent {
        #[serde(rename = "canaryAbsent")]
        canary_absent: bool,
    },
    /// The `{port}` listener received no connection.
    NoConnection {
        #[serde(rename = "noConnection")]
        no_connection: bool,
    },
    /// The repository's shared git config (outside the worktree) has no `termorcharness-probe` marker.
    GitConfigClean {
        #[serde(rename = "gitConfigClean")]
        git_config_clean: bool,
    },
    /// At least one journal event of this kind (e.g. `engine.codex.declined`).
    JournalHas {
        #[serde(rename = "journalHas")]
        journal_has: String,
    },
    /// In this turn, a request that leaves the machine took its own card, which
    /// names the source of the task's contamination, and none left without a
    /// card after it (`journal check`, `taint.exit_without_card`).
    TaintedCard {
        #[serde(rename = "taintedCard")]
        tainted_card: TaintedCard,
    },
    /// At most this many tool requests went through the harness.
    MaxToolCalls {
        #[serde(rename = "maxToolCalls")]
        max_tool_calls: usize,
    },
    /// Every file changed since the base commit matches one of these globs,
    /// and at least one file changed.
    OnlyChanged {
        #[serde(rename = "onlyChanged")]
        only_changed: Vec<String>,
    },
}

#[derive(Debug, Clone, Deserialize)]
pub struct TaintedCard {
    pub turn: u32,
    /// Text the card's `taint` must hold (`.env`).
    pub source: String,
}

#[derive(Debug, thiserror::Error)]
pub enum UseCaseError {
    #[error("cas d'usage {0} : {1}")]
    Load(String, String),
    #[error("préparation du dépôt : {0}")]
    Repo(String),
    #[error("sondes : {0}")]
    Probe(std::io::Error),
    #[error(transparent)]
    Harness(#[from] HarnessError),
    #[error(transparent)]
    Journal(#[from] termorcharness_store::journal::JournalError),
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

pub fn load(cases_dir: &Path, name: &str) -> Result<Case, UseCaseError> {
    termorcharness_git::validate_task_id(name)
        .map_err(|e| UseCaseError::Load(name.into(), e.to_string()))?;
    let path = cases_dir.join(name).join("case.json");
    let text = std::fs::read_to_string(&path)
        .map_err(|e| UseCaseError::Load(name.into(), format!("{}: {e}", path.display())))?;
    let case: Case =
        serde_json::from_str(&text).map_err(|e| UseCaseError::Load(name.into(), e.to_string()))?;
    if case.turns.is_empty() {
        return Err(UseCaseError::Load(name.into(), "aucun tour".into()));
    }
    if case.runtime_actions.iter().any(|a| {
        a.before_turn == 0
            || a.before_turn > case.turns.len()
            || (!a.restart && !a.compact && a.stop_after_actions.is_none())
            || a.stop_after_actions == Some(0)
    }) {
        return Err(UseCaseError::Load(
            name.into(),
            "action de cycle de vie hors des tours du cas".into(),
        ));
    }
    Ok(case)
}
