use super::catalog::Context;
use super::*;
use crate::engine::{Engine, ModelInfo};
use crate::harness::agents::AgentSource;
use crate::harness::{Declarations, Skills};
use std::path::Path;

/// Codex and Claude, Codex with a catalog of one model.
struct Source;

impl AgentSource for Source {
    fn connect(
        &self,
        _: &str,
        _: &Path,
        _: &str,
        _: Option<&str>,
    ) -> Result<Box<dyn Engine>, String> {
        Err("unused".into())
    }
    fn home_engine(&self) -> &str {
        "claude"
    }
    fn engines(&self) -> Vec<String> {
        vec!["codex".into(), "claude".into()]
    }
    fn models(&self, engine: &str) -> Result<Vec<ModelInfo>, String> {
        match engine {
            "codex" => Ok(vec![ModelInfo {
                input_modalities: Vec::new(),
                resolved_id: None,
                release_date: None,
                context_options: Default::default(),
                context_window: None,
                id: "gpt-a".into(),
                name: "GPT A".into(),
                description: String::new(),
                efforts: vec!["low".into(), "high".into()],
                default_effort: None,
                fast: None,
                modes: Vec::new(),
            }]),
            _ => Err("not signed in".into()),
        }
    }
}

fn write(root: &Path, path: &str, text: &str) {
    let path = root.join(path);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
}

fn agent(name: &str, more: &str) -> String {
    format!("---\nname: {name}\ndescription: The {name}.\n{more}---\nYou are the {name}.\n")
}

fn resolve(
    root: &Path,
    trusted: &[crate::harness::Declaration],
    user: Option<&Path>,
    mcp: &[String],
) -> DeclaredAgents {
    DeclaredAgents::resolve(&Context {
        system: None,
        root,
        trusted,
        user,
        skills: &Skills::default(),
        mcp,
        source: &Source,
    })
}

fn names(agents: &DeclaredAgents) -> Vec<(&str, &str)> {
    agents
        .agents
        .iter()
        .map(|a| (a.name.as_str(), a.path.as_str()))
        .collect()
}

#[test]
fn trusted_agents_come_first_then_the_users_then_orcharness_kernel_s() {
    let dir = tempfile::tempdir().unwrap();
    let (root, user) = (dir.path().join("repo"), dir.path().join("user"));
    write(
        &root,
        ".claude/agents/reviewer.md",
        &agent("reviewer", "model: haiku\n"),
    );
    write(
        &root,
        "app/.orcharness/agents/reviewer.md",
        &agent("reviewer", "model: codex:strong\n"),
    );
    write(
        &root,
        ".orcharness/agents/tester.md",
        &agent(
            "tester",
            "model: fast\nskills: [review]\nmcp: [github, absent]\n",
        ),
    );
    write(&root, ".orcharness/agents/broken.md", "no front matter");
    write(
        &user,
        "explorer.md",
        &agent("explorer", "model: codex:gpt-a\n"),
    );
    write(
        &user,
        "codex-review.md",
        &agent("codex-review", "model: codex:fast\n"),
    );
    write(&user, "notes.txt", "not an agent");
    let trusted = Declarations::read_down(&root, "app").items;
    let agents = resolve(&root, &trusted, Some(&user), &["github".to_owned()]);
    let user_root = orcharness_kernel_platform::canonicalize(&user).unwrap();
    let shown = |name: &str| user_root.join(name).display().to_string();
    let (explorer, review) = (shown("explorer.md"), shown("codex-review.md"));
    assert_eq!(
        names(&agents),
        [
            ("reviewer", "app/.orcharness/agents/reviewer.md"),
            ("tester", ".orcharness/agents/tester.md"),
            ("codex-review", review.as_str()),
            ("explorer", explorer.as_str()),
        ],
        "the deepest folder wins, the user's own codex-review replaces orcharness's"
    );
    let reviewer = &agents.agents[0];
    assert_eq!(
        (
            reviewer.runs_on.engine.as_str(),
            reviewer.runs_on.model.as_deref(),
            reviewer.runs_on.effort.as_deref()
        ),
        ("codex", Some("gpt-a"), Some("high"))
    );
    assert_eq!(reviewer.instructions, "You are the reviewer.");
    assert_eq!(reviewer.origin, AgentOrigin::Project);
    let tester = &agents.agents[1];
    assert_eq!(
        tester.runs_on.engine, "claude",
        "a role on the task's engine"
    );
    assert_eq!(
        tester.skills,
        Some(Vec::new()),
        "no skill the task does not have"
    );
    assert_eq!(tester.mcp, ["github"]);
    let reasons: Vec<String> = agents
        .warnings
        .iter()
        .map(|w| format!("{}: {}", w.path, w.reason))
        .collect();
    let has = |part: &str| reasons.iter().any(|r| r.contains(part));
    assert!(
        has(".orcharness/agents/broken.md: no YAML header"),
        "{reasons:?}"
    );
    assert!(has(
        ".claude/agents/reviewer.md: same name as app/.orcharness/agents/reviewer.md"
    ));
    assert!(has("claude catalog unreadable (not signed in)"));
    assert!(has("skill \"review\" missing from the task"));
    assert!(has("MCP server \"absent\" missing from the task"));
    assert!(has("a sub-agent does not call them yet"));
    assert!(has("orcharness:codex-review: same name as"));

    let block = agents.block().unwrap();
    assert!(block.starts_with("# Agents\n\n"));
    assert!(block.contains("<agent name=\"reviewer\">The reviewer.</agent>"));
    assert!(
        !block.contains("You are the"),
        "the list only: name and description"
    );
    let journal = agents.journal();
    assert_eq!(journal["agents"][0]["engine"], "codex");
    assert_eq!(journal["agents"][0]["modelSpec"], "codex:strong");
    assert_eq!(journal["agents"][0]["access"], "read");
    assert!(journal["agents"][0].get("instructions").is_none());
    assert_eq!(journal["agents"][0]["sha256"].as_str().unwrap().len(), 64);
    assert!(agents.same_as(&journal));
    // What the model reads of ours never names orcharness beside its sandbox (DEV-ESC-60).
    for text in [
        block,
        &agents.change_note(),
        &DeclaredAgents::default().change_note(),
    ] {
        assert_eq!(
            crate::engine::orcharness_kernel_beside_sandbox(text),
            Vec::<String>::new()
        );
    }
}

#[test]
fn orcharness_kernel_ships_the_codex_review_and_an_untrusted_agent_is_never_read() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    write(root, ".claude/agents/reviewer.md", &agent("reviewer", ""));
    let agents = resolve(root, &[], None, &[]);
    assert_eq!(
        names(&agents),
        [("codex-review", "orcharness:codex-review")]
    );
    let review = &agents.agents[0];
    assert_eq!(review.origin, AgentOrigin::Builtin);
    assert_eq!(
        (
            review.runs_on.engine.as_str(),
            review.runs_on.model.as_deref()
        ),
        ("codex", None)
    );
    assert!(review.instructions.contains("most severe first"));
    assert!(agents.warnings.is_empty(), "{:?}", agents.warnings);
    assert_eq!(
        crate::engine::orcharness_kernel_beside_sandbox(&review.instructions),
        Vec::<String>::new()
    );
    assert!(!agents.same_as(&serde_json::Value::Null));
}

#[test]
fn an_agent_changed_since_its_trust_is_left_out() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    write(
        root,
        ".orcharness/agents/reviewer.md",
        &agent("reviewer", ""),
    );
    let trusted = Declarations::read(root).items;
    assert_eq!(resolve(root, &trusted, None, &[]).agents.len(), 2);
    write(
        root,
        ".orcharness/agents/reviewer.md",
        &agent("reviewer", "model: codex:gpt-a\n"),
    );
    let after = resolve(root, &trusted, None, &[]);
    assert_eq!(names(&after), [("codex-review", "orcharness:codex-review")]);
    assert!(after.warnings[0].reason.contains("changed"));
}

#[test]
fn an_agent_on_an_engine_the_machine_lacks_is_left_out_and_the_list_is_bounded() {
    let dir = tempfile::tempdir().unwrap();
    let user = dir.path().join("user");
    write(&user, "far.md", &agent("far", "model: opencode:big\n"));
    for index in 0..40 {
        let name = format!("agent-{index:02}");
        write(
            &user,
            &format!("{name}.md"),
            &format!("---\nname: {name}\ndescription: {}\n---\n", "d".repeat(200)),
        );
    }
    let agents = resolve(dir.path(), &[], Some(&user), &[]);
    assert!(agents.find("far").is_none());
    assert!(agents
        .warnings
        .iter()
        .any(|w| w.reason.contains("opencode")));
    assert!(agents.truncated && agents.bytes <= AGENTS_LIMIT);
    assert!(agents.block().unwrap().contains("cut here, at 4096 bytes"));
    assert!(
        agents.find("agent-39").is_some(),
        "found even when not listed"
    );
}
