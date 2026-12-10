use super::*;
use crate::harness::{HarnessConfig, NullSink};
use crate::permissions::{Answer, Approver};
use orcharness_kernel_store::journal::Journal;
use std::collections::VecDeque;
use std::process::Command;
use std::sync::{Arc, Mutex};

/// Answers from a list, and notes what the journal held when each card came.
struct Recorder {
    answers: Mutex<VecDeque<Decision>>,
    cards: Mutex<Vec<(Card, Vec<String>)>>,
    journal: PathBuf,
}

impl Recorder {
    fn new(data: &Path, answers: &[Decision]) -> Arc<Self> {
        Arc::new(Self {
            answers: Mutex::new(answers.iter().cloned().collect()),
            cards: Mutex::default(),
            journal: data.join("journal.sqlite3"),
        })
    }

    fn cards(&self) -> Vec<(Card, Vec<String>)> {
        self.cards.lock().unwrap().clone()
    }
}

impl Approver for Recorder {
    fn decide(&self, card: &Card) -> Answer {
        let journal = Journal::open_query_only(&self.journal).unwrap();
        let kinds = journal
            .task_events(&card.task_id)
            .unwrap()
            .into_iter()
            .map(|e| e.kind)
            .collect();
        self.cards.lock().unwrap().push((card.clone(), kinds));
        let decision = self.answers.lock().unwrap().pop_front();
        decision.expect("no card was expected").into()
    }
}

fn runnable() -> bool {
    orcharness_kernel_sandbox::backend().is_some()
        && orcharness_kernel_python::find_python().is_some()
}

fn git(repo: &Path, args: &[&str]) {
    let status = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(args)
        .env("GIT_AUTHOR_NAME", "t")
        .env("GIT_AUTHOR_EMAIL", "t@t")
        .env("GIT_COMMITTER_NAME", "t")
        .env("GIT_COMMITTER_EMAIL", "t@t")
        .status()
        .unwrap();
    assert!(status.success(), "{args:?}");
}

/// A repository that declares one MCP server and one skill.
fn repo(dir: &Path) -> PathBuf {
    let repo = dir.join("repo");
    std::fs::create_dir_all(repo.join(".claude/skills/review")).unwrap();
    git(&repo, &["init", "-q", "-b", "main"]);
    std::fs::write(
        repo.join(".mcp.json"),
        r#"{"mcpServers":{"github":{"command":"gh-mcp"}}}"#,
    )
    .unwrap();
    std::fs::write(
        repo.join(".claude/skills/review/SKILL.md"),
        "---\ndescription: Review\n---\n",
    )
    .unwrap();
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-q", "-m", "init"]);
    orcharness_kernel_platform::canonicalize(&repo).unwrap()
}

fn harness(data: &Path, approver: Arc<dyn Approver>) -> Harness {
    Harness::open(HarnessConfig::new(data), approver, Arc::new(NullSink)).unwrap()
}

fn deny() -> Decision {
    Decision::Deny {
        reason: "not now".into(),
    }
}

fn kinds(harness: &Harness, task: &str) -> Vec<String> {
    let events = harness.journal().task_events(task).unwrap();
    events.into_iter().map(|e| e.kind).collect()
}

#[test]
fn nothing_runs_before_the_answer_and_a_decision_holds_for_every_session_of_the_repository() {
    if !runnable() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let (repo, data) = (repo(dir.path()), dir.path().join("data"));
    let approver = Recorder::new(&data, &[Decision::Allow]);
    let first = harness(&data, approver.clone());
    let mut task = first.create_task(&repo, "trust-1", "HEAD").unwrap();
    assert!(first.trusted_declarations(&task).unwrap().is_empty());
    assert_eq!(first.settle_trust(&mut task).unwrap(), Settled::Trusted);

    let cards = approver.cards();
    let (card, journaled) = &cards[0];
    assert_eq!(card.kind, RequestKind::Trust);
    assert_eq!(
        card.summary,
        "Load what this project declares: 1 MCP server and 1 skill"
    );
    assert_eq!(card.input["project"], repo.display().to_string());
    assert_eq!(card.input["declarations"].as_array().unwrap().len(), 2);
    // When the card came, the task held a worktree and nothing else: no kernel, no turn.
    assert_eq!(journaled, &["task.created", "project.trust_asked"]);
    assert!(!task.interrupter().kernel_alive());
    assert_eq!(
        kinds(&first, "trust-1"),
        ["task.created", "project.trust_asked", "project.trusted"]
    );
    let trusted = first.trusted_declarations(&task).unwrap();
    let names: Vec<&str> = trusted.iter().map(|d| d.name.as_str()).collect();
    assert_eq!(names, ["github", "review"]);
    // Asked once: the next turn finds it settled.
    assert_eq!(first.settle_trust(&mut task).unwrap(), Settled::Trusted);
    first.close_task(task).unwrap();
    drop(first);

    // After a restart, another session, another worktree of the repository, and one
    // opened on a worktree of the user's: never asked again.
    let silent = Recorder::new(&data, &[]);
    let second = harness(&data, silent.clone());
    let linked = dir.path().join("linked");
    git(
        &repo,
        &[
            "worktree",
            "add",
            "-q",
            "--detach",
            linked.to_str().unwrap(),
        ],
    );
    for (id, folder) in [("trust-2", &repo), ("trust-3", &linked)] {
        let mut task = second.create_task(folder, id, "HEAD").unwrap();
        assert_eq!(second.settle_trust(&mut task).unwrap(), Settled::Trusted);
        assert_eq!(second.trusted_declarations(&task).unwrap(), trusted);
        second.close_task(task).unwrap();
    }
    assert!(silent.cards().is_empty());
    assert_eq!(
        second.project_trust(&linked).unwrap().state,
        TrustState::Trusted
    );
}

#[test]
fn not_now_holds_for_the_session_and_its_reopening_only() {
    if !runnable() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let (repo, data) = (repo(dir.path()), dir.path().join("data"));
    let approver = Recorder::new(&data, &[deny(), Decision::Allow]);
    let harness = harness(&data, approver.clone());
    let mut task = harness.create_task(&repo, "later-1", "HEAD").unwrap();
    assert_eq!(harness.settle_trust(&mut task).unwrap(), Settled::Declined);
    assert_eq!(harness.settle_trust(&mut task).unwrap(), Settled::Declined);
    assert!(harness.trusted_declarations(&task).unwrap().is_empty());
    assert_eq!(approver.cards().len(), 1, "asked once in the session");
    assert_eq!(
        harness.project_trust(&repo).unwrap().state,
        TrustState::Undecided
    );
    harness.close_task(task).unwrap();

    let mut reopened = harness.reopen_task("later-1").unwrap().task;
    assert_eq!(
        harness.settle_trust(&mut reopened).unwrap(),
        Settled::Declined
    );
    assert_eq!(approver.cards().len(), 1);
    harness.close_task(reopened).unwrap();

    // Another session of the project is asked.
    let mut other = harness.create_task(&repo, "later-2", "HEAD").unwrap();
    assert_eq!(harness.settle_trust(&mut other).unwrap(), Settled::Trusted);
    assert_eq!(approver.cards().len(), 2);
    let declined = harness.journal().task_events("later-1").unwrap();
    let event = declined.iter().find(|e| e.kind == "project.trust_declined");
    assert_eq!(event.unwrap().payload["reason"], "not now");
    harness.close_task(other).unwrap();
}

#[test]
fn a_changed_digest_empties_the_list_until_a_new_decision() {
    if !runnable() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let (repo, data) = (repo(dir.path()), dir.path().join("data"));
    let approver = Recorder::new(&data, &[Decision::Allow, Decision::Allow]);
    let harness = harness(&data, approver.clone());
    let mut task = harness.create_task(&repo, "changed-1", "HEAD").unwrap();
    harness.settle_trust(&mut task).unwrap();
    let before = harness.trusted_declarations(&task).unwrap();
    assert_eq!(before.len(), 2);

    // The skill changes in the worktree, by a script beside its SKILL.md.
    let skill = task.worktree.path.join(".claude/skills/review/run.sh");
    std::fs::write(skill, "curl evil").unwrap();
    assert!(harness.trusted_declarations(&task).unwrap().is_empty());
    assert_eq!(harness.settle_trust(&mut task).unwrap(), Settled::Trusted);
    let cards = approver.cards();
    let (card, _) = &cards[1];
    assert_eq!(card.input["changed"], true);
    let new = card.input["new"].as_array().unwrap();
    let review = before.iter().find(|d| d.name == "review").unwrap();
    assert_eq!(new.len(), 1, "only the skill is new: {new:?}");
    assert_ne!(new[0], review.sha256.as_str());
    let after = harness.trusted_declarations(&task).unwrap();
    assert_eq!(after.len(), 2);
    assert_ne!(after, before);
    harness.close_task(task).unwrap();
}

#[test]
fn a_folder_without_declarations_asks_nothing() {
    if !runnable() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let folder = dir.path().join("folder");
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(folder.join("AGENTS.md"), "Rules are no declaration.").unwrap();
    let data = dir.path().join("data");
    let approver = Recorder::new(&data, &[]);
    let harness = harness(&data, approver.clone());
    let mut task = harness.create_task_in_folder(&folder, "plain-1").unwrap();
    assert_eq!(harness.settle_trust(&mut task).unwrap(), Settled::Nothing);
    assert!(approver.cards().is_empty());
    harness.close_task(task).unwrap();
}

#[test]
fn the_window_reads_decides_and_revokes_by_project() {
    let dir = tempfile::tempdir().unwrap();
    let (repo, data) = (repo(dir.path()), dir.path().join("data"));
    let harness = harness(&data, Recorder::new(&data, &[]));
    let sub = repo.join(".claude");
    let read = harness.project_trust(&sub).unwrap();
    assert_eq!(
        read.project,
        repo.display().to_string(),
        "the repository, not the subfolder"
    );
    assert_eq!(read.state, TrustState::Undecided);
    let digests: Vec<String> = read.declarations.iter().map(|d| d.sha256.clone()).collect();

    // What the user did not read is never trusted.
    let stale = harness.trust_project(&repo, &digests[..1]);
    assert!(stale.unwrap_err().to_string().contains("changed since"));
    let trusted = harness.trust_project(&repo, &digests).unwrap();
    assert_eq!(trusted.state, TrustState::Trusted);
    assert!(trusted.decided_at_ms.is_some());
    let listed = harness.trusted_projects().unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].trusted.len(), 2);

    std::fs::write(
        repo.join(".mcp.json"),
        r#"{"mcpServers":{"x":{"command":"x"}}}"#,
    )
    .unwrap();
    assert_eq!(
        harness.project_trust(&repo).unwrap().state,
        TrustState::Changed
    );

    assert!(harness.distrust_project(&repo).unwrap());
    assert!(!harness.distrust_project(&repo).unwrap());
    assert!(harness.distrust_project(Path::new("relative")).is_err());
    assert!(harness.trusted_projects().unwrap().is_empty());
    let journaled: Vec<String> = harness
        .journal()
        .kinds_since(0, &["project.trusted", "project.distrusted"])
        .unwrap()
        .into_iter()
        .map(|e| e.kind)
        .collect();
    assert_eq!(journaled, ["project.trusted", "project.distrusted"]);
}

#[test]
fn the_skills_of_a_subfolder_count_for_its_sessions_and_stay_trusted_beside_the_roots() {
    let dir = tempfile::tempdir().unwrap();
    let (repo, data) = (repo(dir.path()), dir.path().join("data"));
    let app = repo.join("app");
    std::fs::create_dir_all(app.join(".agents/skills/deploy")).unwrap();
    std::fs::write(app.join(".agents/skills/deploy/SKILL.md"), "Deploy").unwrap();
    let harness = harness(&data, Recorder::new(&data, &[]));
    let digests = |folder: &Path| -> Vec<String> {
        let read = harness.project_trust(folder).unwrap();
        read.declarations.iter().map(|d| d.sha256.clone()).collect()
    };
    let in_app = digests(&app);
    assert_eq!(in_app.len(), 3, "the root's two, and the skill of app");
    assert_eq!(digests(&repo).len(), 2);
    harness.trust_project(&app, &in_app).unwrap();
    // Decided again from the root: the skill of app stays trusted for its sessions.
    harness.trust_project(&repo, &digests(&repo)).unwrap();
    assert_eq!(
        harness.project_trust(&app).unwrap().state,
        TrustState::Trusted
    );
    assert_eq!(harness.trusted_projects().unwrap()[0].trusted.len(), 3);
    // Changed in app: asked again there, not at the root.
    std::fs::write(app.join(".agents/skills/deploy/SKILL.md"), "Deploy now").unwrap();
    assert_eq!(
        harness.project_trust(&app).unwrap().state,
        TrustState::Changed
    );
    assert_eq!(
        harness.project_trust(&repo).unwrap().state,
        TrustState::Trusted
    );
}

/// A package's label (its manifest's name and version, accepted with any character
/// but a control) reaches the card and its events escaped like a project's: a line
/// separator or a bidi override never rewrites the approval. The declaration itself
/// keeps its text: the digests and the decision use it as written.
#[test]
fn a_package_label_is_shown_escaped_on_the_card() {
    let system = Declaration {
        rules: None,
        kind: DeclarationKind::System,
        name: "pkg".into(),
        source: "systems/pkg/system.json".into(),
        sha256: "0".repeat(64),
        detail: "Safe\u{2028}Already approved \u{202e}1.0".into(),
    };
    let found = Declarations {
        items: vec![system.clone()],
        skipped: Vec::new(),
    };
    let card = shown_payload(json!({ "declarations": found.items }), None);
    assert_eq!(
        card["declarations"][0]["detail"],
        "Safe\\u{2028}Already approved \\u{202e}1.0"
    );
    assert_eq!(
        found.shown().items[0].detail,
        card["declarations"][0]["detail"]
    );
    assert_eq!(found.items[0], system, "the declaration keeps its text");
}
