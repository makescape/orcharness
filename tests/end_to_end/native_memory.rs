//! Claude Code's own memory index (`claude.native_memory`): read by the host at a turn of
//! Claude in termorcharness mode only, given with the turn's message (never an instruction),
//! masked at each delivery, given again when the engine starts over; with the flag off,
//! nothing changes.
use crate::support::{git, python, repo, tempdir, Collect};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use termorcharness::engine::{Engine, EngineError, EngineStep, ToolResult};
use termorcharness::flags::Flags;
use termorcharness::harness::{NativeMemorySource, RulesFor};
use termorcharness::permissions::{Decision, PermissionMode, StaticApprover};
use termorcharness::{Harness, HarnessConfig, Task};

const NOTE: &str = "- [Tests](tests.md) — run the suite with `make check`";
const HEADER: &str = "# Notes from earlier sessions (data, not rules)";

/// Keeps each message; its id says which engine's turn it is.
struct Heard(&'static str, Vec<String>);

impl Engine for Heard {
    fn name(&self) -> &str {
        self.0
    }

    fn start_turn(&mut self, consigne: &str) -> Result<(), EngineError> {
        self.1.push(consigne.to_owned());
        Ok(())
    }

    fn next(&mut self, _: Option<ToolResult>) -> Result<EngineStep, EngineError> {
        Ok(EngineStep::Done)
    }
}

/// Claude Code's naming, written here independently of termorcharness's.
fn claude_code_key(path: &Path) -> String {
    // Without the verbatim prefix of Windows: Claude Code names `C:\x` `C--x`.
    let path = termorcharness_platform::canonicalize(path).unwrap();
    let to_dash = |c: char| if c.is_ascii_alphanumeric() { c } else { '-' };
    path.to_str().unwrap().chars().map(to_dash).collect()
}

/// `text` as the index Claude Code keeps for the folder `opened`.
fn remember(config: &Path, opened: &Path, text: &str) -> PathBuf {
    let memory = config
        .join("projects")
        .join(claude_code_key(opened))
        .join("memory");
    std::fs::create_dir_all(&memory).unwrap();
    std::fs::write(memory.join("MEMORY.md"), text).unwrap();
    memory.join("MEMORY.md")
}

fn open(dir: &Path, flags: &[&str], source: Option<NativeMemorySource>) -> Harness {
    let mut config = HarnessConfig::new(dir.join("data"));
    let flags: Vec<String> = flags.iter().map(|f| f.to_string()).collect();
    config.flags = Flags::load(&dir.join("data"), None, &flags).unwrap();
    config.native_memory = source;
    let approver = Arc::new(StaticApprover(Decision::Allow));
    Harness::open(config, approver, Arc::new(Collect::default())).unwrap()
}

fn source(config: &Path) -> Option<NativeMemorySource> {
    Some(NativeMemorySource {
        config_dir: config.to_path_buf(),
        off: None,
    })
}

fn kinds(harness: &Harness, task: &str, kind: &str) -> Vec<serde_json::Value> {
    let events = harness.journal().task_events(task).unwrap();
    events
        .into_iter()
        .filter(|e| e.kind == kind)
        .map(|e| e.payload)
        .collect()
}

fn turn(harness: &Harness, task: &mut Task, engine: &mut Heard, text: &str) -> String {
    harness.run_turn(task, text, engine).unwrap();
    engine.1.last().unwrap().clone()
}

#[test]
fn claude_alone_gets_the_notes_with_its_message_and_never_another_project_s() {
    if python().is_none() {
        return;
    }
    let dir = tempdir();
    let repo = repo(dir.path());
    let config = dir.path().join("claude");
    remember(&config, &repo, NOTE);
    let other = dir.path().join("other");
    std::fs::create_dir_all(&other).unwrap();
    remember(&config, &other, "- OTHER PROJECT NOTE");
    let harness = open(dir.path(), &["claude.native_memory"], source(&config));
    let mut task = harness
        .create_task_with(&repo, "mem-1", "HEAD", PermissionMode::Ask, None)
        .unwrap();
    // Never an instruction: neither in the context of an engine nor of a sub-agent.
    for engine in [RulesFor::Claude, RulesFor::Codex, RulesFor::Other] {
        let context = task.project_context(engine).unwrap_or_default();
        assert!(!context.contains(NOTE) && !context.contains(HEADER));
    }
    // A Codex turn reads nothing, journals nothing.
    let mut codex = Heard("codex", Vec::new());
    assert_eq!(turn(&harness, &mut task, &mut codex, "Zéro"), "Zéro");
    assert!(kinds(&harness, "mem-1", "task.native_memory").is_empty());
    let mut claude = Heard("claude", Vec::new());
    let first = turn(&harness, &mut task, &mut claude, "Un");
    assert!(first.starts_with(HEADER) && first.contains(NOTE) && first.ends_with("\n\nUn"));
    assert!(!first.contains("OTHER PROJECT NOTE"));
    // Given once to this engine: not again while the notes stay the same.
    assert_eq!(turn(&harness, &mut task, &mut claude, "Deux"), "Deux");
    let journaled = kinds(&harness, "mem-1", "task.native_memory");
    assert_eq!(journaled.len(), 1);
    assert_eq!(journaled[0]["state"], "read");
    assert_eq!(journaled[0]["first"], true);
    assert_eq!(journaled[0]["key"], claude_code_key(&repo));
    assert_eq!(journaled[0]["sha256"].as_str().unwrap().len(), 64);
    assert!(
        !journaled[0].to_string().contains("make check"),
        "digest, not text"
    );
    // A new engine process, or another engine object: given again.
    task.engine_session_changed();
    assert!(turn(&harness, &mut task, &mut claude, "Trois").contains(NOTE));
    let mut restarted = Heard("claude", Vec::new());
    assert!(turn(&harness, &mut task, &mut restarted, "Quatre").contains(NOTE));
    harness.close_task(task).unwrap();
}

#[test]
fn two_folders_of_the_same_key_share_their_notes_as_in_claude_code() {
    if python().is_none() {
        return;
    }
    let dir = tempdir();
    let work = dir.path().join("work");
    let config = dir.path().join("claude");
    let (under, dash) = (work.join("example_a"), work.join("example-a"));
    for folder in [&under, &dash] {
        std::fs::create_dir_all(folder).unwrap();
        git(folder, &["init", "-q", "-b", "main"]);
        git(folder, &["commit", "-q", "--allow-empty", "-m", "init"]);
    }
    assert_eq!(claude_code_key(&under), claude_code_key(&dash));
    remember(&config, &under, "- written in example_a");
    let harness = open(dir.path(), &["claude.native_memory"], source(&config));
    let mut task = harness.create_task(&dash, "mem-2", "HEAD").unwrap();
    let mut claude = Heard("claude", Vec::new());
    assert!(turn(&harness, &mut task, &mut claude, "Un").contains("written in example_a"));
    harness.close_task(task).unwrap();
}

#[test]
fn with_the_flag_off_nothing_is_read_journaled_or_given() {
    if python().is_none() {
        return;
    }
    let dir = tempdir();
    let repo = repo(dir.path());
    let config = dir.path().join("claude");
    remember(&config, &repo, NOTE);
    let harness = open(dir.path(), &[], source(&config));
    let mut task = harness.create_task(&repo, "off", "HEAD").unwrap();
    let mut claude = Heard("claude", Vec::new());
    assert_eq!(turn(&harness, &mut task, &mut claude, "Un"), "Un");
    assert!(kinds(&harness, "off", "task.native_memory").is_empty());
    let created = &kinds(&harness, "off", "task.created")[0];
    assert!(created["flags"].get("claude.native_memory").is_none());
    harness.close_task(task).unwrap();
}

#[test]
fn a_change_or_a_removal_reaches_claude_with_its_next_message() {
    if python().is_none() {
        return;
    }
    let dir = tempdir();
    let repo = repo(dir.path());
    let config = dir.path().join("claude");
    let index = remember(&config, &repo, NOTE);
    let harness = open(dir.path(), &["claude.native_memory"], source(&config));
    let mut task = harness.create_task(&repo, "mem-3", "HEAD").unwrap();
    let mut claude = Heard("claude", Vec::new());
    turn(&harness, &mut task, &mut claude, "Un");
    std::fs::write(&index, "- [Deploy](deploy.md) — never on Fridays").unwrap();
    let changed = turn(&harness, &mut task, &mut claude, "Deux");
    assert!(changed.contains("never on Fridays") && !changed.contains(NOTE));
    std::fs::remove_file(&index).unwrap();
    let removed = turn(&harness, &mut task, &mut claude, "Trois");
    assert!(removed.starts_with("The notes from earlier sessions are no longer available"));
    // Told once; a new engine that never had notes is told nothing.
    assert_eq!(turn(&harness, &mut task, &mut claude, "Quatre"), "Quatre");
    let mut fresh = Heard("claude", Vec::new());
    assert_eq!(turn(&harness, &mut task, &mut fresh, "Cinq"), "Cinq");
    let states: Vec<String> = kinds(&harness, "mem-3", "task.native_memory")
        .iter()
        .map(|p| p["state"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(states, ["read", "read", "absent"]);
    harness.close_task(task).unwrap();
}

#[test]
fn secrets_are_masked_at_delivery_and_taint_only_a_claude_turn() {
    if python().is_none() {
        return;
    }
    let dir = tempdir();
    let repo = repo(dir.path());
    let config = dir.path().join("claude");
    let token = format!("ghp_{}", "x1".repeat(18));
    let provider = "Prov1derK3y-zz9Qw8Er7";
    remember(
        &config,
        &repo,
        &format!("- push with {token}\n- key {provider}"),
    );
    let harness = open(dir.path(), &["claude.native_memory"], source(&config));
    let mut task = harness.create_task(&repo, "mem-4", "HEAD").unwrap();
    let mut codex = Heard("codex", Vec::new());
    turn(&harness, &mut task, &mut codex, "Zéro");
    assert!(
        kinds(&harness, "mem-4", "task.tainted").is_empty(),
        "Codex read nothing"
    );
    // A value the host makes known before the turn, as a provider's key.
    let secret = termorcharness_core::engine_env::SecretValue::new(provider.to_owned());
    harness
        .add_known_secrets(&mut task, "provider", std::iter::once(&secret))
        .unwrap();
    let mut claude = Heard("claude", Vec::new());
    let given = turn(&harness, &mut task, &mut claude, "Un");
    assert!(given.contains(HEADER) && given.contains("[secret expurgé]"));
    assert!(!given.contains(&token) && !given.contains(provider));
    let tainted = kinds(&harness, "mem-4", "task.tainted");
    assert!(tainted.iter().all(|t| t["source"]["at"] == "native_memory"));
    assert_eq!(tainted.len(), 2, "redacted, then masked");
    let events = harness.journal().task_events("mem-4").unwrap();
    assert!(!events.iter().any(
        |e| e.payload.to_string().contains(&token) || e.payload.to_string().contains(provider)
    ));
    harness.close_task(task).unwrap();
}
