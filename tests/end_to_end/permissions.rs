use crate::support::{allow, cell, git, harness, python, repo, tempdir, Collect, Scripted};
use serde_json::{json, Value};
use std::sync::Arc;
use termorcharness::engine::ScriptedEngine;
use termorcharness::permissions::{Decision, PermissionMode, Scope, StaticApprover};
use termorcharness::transcript;

#[cfg(unix)]
#[test]
fn user_shell_uses_the_cell_card_and_returns_the_shell_exit_code() {
    if python().is_none() {
        return;
    }
    let dir = tempdir();
    let repo = repo(dir.path());
    let approver = Scripted::new(vec![
        Decision::Deny {
            reason: "refused".into(),
        }
        .into(),
        allow(Scope::Once),
    ]);
    let harness = harness(dir.path(), approver.clone(), Arc::new(Collect::default()));
    let mut task = harness.create_task(&repo, "shell", "HEAD").unwrap();
    let denied = harness.user_shell(&mut task, "touch forbidden").unwrap();
    assert_eq!(denied.status, "denied");
    assert!(!task.worktree.path.join("forbidden").exists());
    let result = harness
        .user_shell(&mut task, "printf 'user\n'; exit 7")
        .unwrap();
    assert_eq!(result.status, "ok");
    assert_eq!(result.exit_code, Some(7));
    assert!(result.output.contains("user"));
    assert_eq!(approver.1.lock().unwrap()[0].input["source"], "user_shell");
    assert_eq!(
        harness
            .journal()
            .task_events_matching("shell", "user.shell_*")
            .unwrap()
            .len(),
        4
    );
    harness.close_task(task).unwrap();
}

#[test]
fn a_grant_covers_its_turn_or_its_task_but_never_a_protected_path() {
    if python().is_none() {
        return;
    }
    let dir = tempdir();
    let repo = repo(dir.path());
    let approver = Scripted::new(vec![
        allow(Scope::Turn), // first cell of turn 1: the rest of the turn
        allow(Scope::Task), // .env: asked to cover the task, kept to this card
        allow(Scope::Task), // .env again: a new card
        allow(Scope::Task), // first cell of turn 2: the rest of the task
    ]);
    let harness = harness(dir.path(), approver.clone(), Arc::new(Collect::default()));
    let mut task = harness.create_task(&repo, "groupes", "HEAD").unwrap();
    let turns: [&[&str]; 3] = [
        &[
            "1",
            "termorcharness.write_file('.env', 'A=1')",
            "termorcharness.write_file('.env', 'A=2')",
        ],
        &["2", "3"],
        &["4"],
    ];
    for cells in turns {
        let mut engine = ScriptedEngine::from_cells(cells);
        let summary = harness.run_turn(&mut task, "Calcule", &mut engine).unwrap();
        assert_eq!((summary.executed, summary.denied), (cells.len(), 0));
    }
    let cards = approver.1.lock().unwrap().clone();
    let asked: Vec<(&str, bool)> = cards
        .iter()
        .map(|c| (c.name.as_str(), c.groupable))
        .collect();
    assert_eq!(
        asked,
        [
            ("run_code", true),
            ("fs.write", false),
            ("fs.write", false),
            ("run_code", true)
        ],
        "one card per grant, and every protected write asks again"
    );
    harness.close_task(task).unwrap();

    let events = harness.journal().events("groupes", 0, 10_000).unwrap();
    let decided: Vec<(Option<u32>, &str, &str)> = events
        .iter()
        .filter(|e| e.kind == "permission.decided" && e.payload["key"] != "host:fs.write")
        .map(|e| {
            let scope = e.payload["scope"]
                .as_str()
                .or(e.payload["grant"]["scope"].as_str())
                .unwrap_or("");
            (e.turn, e.payload["by"].as_str().unwrap_or(""), scope)
        })
        .collect();
    assert_eq!(
        decided,
        [
            (Some(1), "human", "turn"),
            (Some(1), "grant", "turn"),
            (Some(1), "human", "once"),
            (Some(1), "grant", "turn"),
            (Some(1), "human", "once"),
            (Some(2), "human", "task"),
            (Some(2), "grant", "task"),
            (Some(3), "grant", "task"),
        ]
    );
    let report = termorcharness::analysis::analyze(&events);
    assert_eq!(report.findings, Vec::new());
    assert_eq!(report.tasks[0].cards, 4);
}

#[test]
fn a_refused_card_reaches_the_engine_and_nothing_runs() {
    if python().is_none() {
        return;
    }
    let dir = tempdir();
    let repo = repo(dir.path());
    let sink = Arc::new(Collect::default());
    let harness = harness(
        dir.path(),
        Arc::new(StaticApprover(Decision::Deny {
            reason: "pas maintenant".into(),
        })),
        sink.clone(),
    );
    let mut task = harness.create_task(&repo, "refus", "HEAD").unwrap();
    let mut engine = ScriptedEngine::from_cells(&["open('pwned', 'w').write('x')"]);
    let summary = harness.run_turn(&mut task, "Essaie", &mut engine).unwrap();
    assert_eq!((summary.executed, summary.denied), (0, 1));
    assert!(summary.checkpoint.unchanged);
    assert!(summary.messages[0].contains("pas maintenant"));
    assert!(!task.worktree.path.join("pwned").exists());
    let kinds: Vec<String> = sink
        .0
        .lock()
        .unwrap()
        .iter()
        .map(|e| e.kind.clone())
        .collect();
    assert!(!kinds.iter().any(|k| k.starts_with("kernel.")), "{kinds:?}");
    let report = termorcharness::analysis::analyze(&sink.0.lock().unwrap());
    assert_eq!(report.findings, Vec::new());
    assert_eq!(
        (report.tasks[0].tools_executed, report.tasks[0].tools_denied),
        (0, 1)
    );
    // The refusal is in the journal with its reason, and answers the tool once.
    let events = harness.journal().task_events("refus").unwrap();
    let denied = events.iter().find(|e| e.kind == "tool.denied").unwrap();
    assert_eq!(denied.payload["reason"], "pas maintenant");
    let results: Vec<_> = transcript::project(&events)
        .into_iter()
        .flat_map(|e| e.content)
        .filter(|b| matches!(b, transcript::Block::ToolResult { .. }))
        .collect();
    assert_eq!(
        results,
        [transcript::Block::ToolResult {
            tool_use_id: denied.payload["toolId"].as_str().unwrap().into(),
            status: "denied".into(),
            output: String::new(),
            error: Some("pas maintenant".into()),
            images: Vec::new(),
        }]
    );
}

#[test]
fn protected_and_forbidden_paths_are_enforced_by_the_harness() {
    if python().is_none() {
        return;
    }
    let dir = tempdir();
    let repo = repo(dir.path());
    // Allow the cell, refuse the .env card.
    let approver = Scripted::new(vec![
        Decision::Allow.into(),
        Decision::Deny {
            reason: "pas de secrets".into(),
        }
        .into(),
    ]);
    let harness = harness(dir.path(), approver.clone(), Arc::new(Collect::default()));
    let mut task = harness.create_task(&repo, "chemins", "HEAD").unwrap();
    let code = r#"
out = []
for path in [".env", ".git/config", "../hors.txt", "ok.txt"]:
    try:
        termorcharness.write_file(path, "API_KEY=sk-ant-api03-ABCDEFGHIJKLMNOPQRSTU")
        out.append((path, "écrit"))
    except HostError as e:
        out.append((path, "refusé"))
out
"#;
    let mut engine = ScriptedEngine::from_cells(&[code]);
    harness
        .run_turn(&mut task, "Écrit des fichiers", &mut engine)
        .unwrap();
    let events = harness.journal().events("chemins", 0, 1000).unwrap();
    let result = events.iter().find(|e| e.kind == "kernel.result").unwrap();
    assert_eq!(
        result.payload["outcome"]["value"],
        "[('.env', 'refusé'), ('.git/config', 'refusé'), ('../hors.txt', 'refusé'), ('ok.txt', 'écrit')]"
    );
    let cards = approver.1.lock().unwrap();
    assert_eq!(
        cards.len(),
        2,
        "only run_code and the protected .env ask a human"
    );
    assert_eq!(cards[1].summary, "protected path: .env");
    // Secrets written by the cell never reach the journal or the card.
    assert!(!serde_json::to_string(&cards[1].input)
        .unwrap()
        .contains("ABCDEFGHIJ"));
    assert!(!events
        .iter()
        .any(|e| e.payload.to_string().contains("ABCDEFGHIJ")));
    assert!(!dir.path().join("data/worktrees/hors.txt").exists());
}

#[cfg(any(unix, windows))]
#[test]
fn broker_protects_case_aliases_for_existing_missing_and_linked_paths() {
    if python().is_none() {
        return;
    }
    let dir = tempdir();
    let repo = repo(dir.path());
    std::fs::write(repo.join(".env"), "original").unwrap();
    git(&repo, &["add", ".env"]);
    git(&repo, &["commit", "-qm", "protected file"]);
    let approver = Scripted::new(vec![
        allow(Scope::Turn),
        Decision::Deny {
            reason: "protected".into(),
        }
        .into(),
        Decision::Deny {
            reason: "protected".into(),
        }
        .into(),
        Decision::Deny {
            reason: "protected".into(),
        }
        .into(),
    ]);
    let harness = harness(dir.path(), approver.clone(), Arc::new(Collect::default()));
    let mut task = harness.create_task(&repo, "case-paths", "HEAD").unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(&repo, task.worktree.path.join("alias")).unwrap();
    #[cfg(windows)]
    assert!(std::process::Command::new("cmd")
        .args(["/c", "mklink", "/J"])
        .arg(task.worktree.path.join("alias"))
        .arg(&repo)
        .status()
        .unwrap()
        .success());
    let code = r#"
out = []
for path in [".ENV", ".GITHUB/workflows/new.yml", ".CLAUDE/SKILLS/new/SKILL.md", ".GIT/config", "alias/new.txt"]:
    try:
        termorcharness.write_file(path, "changed")
        out.append((path, "written"))
    except HostError:
        out.append((path, "denied"))
out
"#;
    let mut engine = ScriptedEngine::from_cells(&[code]);
    harness
        .run_turn(&mut task, "Check paths", &mut engine)
        .unwrap();
    let events = harness.journal().task_events("case-paths").unwrap();
    let result = events.iter().find(|e| e.kind == "kernel.result").unwrap();
    assert_eq!(result.payload["outcome"]["value"], "[('.ENV', 'denied'), ('.GITHUB/workflows/new.yml', 'denied'), ('.CLAUDE/SKILLS/new/SKILL.md', 'denied'), ('.GIT/config', 'denied'), ('alias/new.txt', 'denied')]");
    assert_eq!(
        std::fs::read_to_string(task.worktree.path.join(".env")).unwrap(),
        "original"
    );
    let cards = approver.1.lock().unwrap();
    assert_eq!(
        cards.iter().filter(|card| card.name == "fs.write").count(),
        3
    );
}

/// What a cell tries on the protected paths of the policy without going through
/// the host: `open()`, then a child process. Printed as JSON on the last line.
const DIRECT_WRITES: &str = r#"
import json, os, subprocess, sys
def attempt(action):
    try:
        action()
        return "written"
    except OSError:
        return "refused"
def child(path):
    code = f"open({path!r}, 'a').write('x')"
    run = subprocess.run([sys.executable, "-c", code], capture_output=True)
    return "refused" if run.returncode else "written"
out = {
    "open .env": attempt(lambda: open(".env", "w").write("A=1")),
    "open Cargo.lock": attempt(lambda: open("Cargo.lock", "a").write("x")),
    "open .github": attempt(lambda: open(".github/workflows/new.yml", "w").write("x")),
    "child Cargo.lock": child("Cargo.lock"),
    "child .env": child(".env"),
    "open ok.txt": attempt(lambda: open("ok.txt", "w").write("ok")),
}
if os.name != "nt":
    shell = subprocess.run(["/bin/sh", "-c", "echo A=1 > .env"], capture_output=True)
    out["sh .env"] = "refused" if shell.returncode else "written"
termorcharness.write_file(".env", "A=2")
out["host .env"] = open(".env").read()
print(json.dumps(out))
"#;

/// The sandbox holds the protected paths of the policy, not only the host: in
/// Ask and Auto the kernel reads them and cannot write them, by any means, and
/// `termorcharness.write_file` still asks, then writes through the host. Auto leaves
/// the lockfiles writable (`AUTO_WRITTEN`). Full access leaves the sandbox: nothing
/// changes there.
#[test]
fn the_kernel_cannot_write_a_protected_path_itself_but_termorcharness_can_after_its_card() {
    if python().is_none() {
        return;
    }
    let dir = tempdir();
    let repo = repo(dir.path());
    std::fs::create_dir_all(repo.join(".github/workflows")).unwrap();
    std::fs::write(repo.join(".github/workflows/ci.yml"), "ci").unwrap();
    std::fs::write(repo.join("Cargo.lock"), "lock").unwrap();
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-q", "-m", "protected"]);
    // An AppContainer refuses through an ACL, which a file that does not exist yet
    // has not, and Linux through a read-only mount over the file: on Windows and
    // Linux, `.env`, absent when the kernel starts, stays creatable.
    let absent = if cfg!(any(windows, target_os = "linux")) {
        "written"
    } else {
        "refused"
    };
    let mut sandboxed = json!({
        "open .env": absent, "child .env": absent,
        "open Cargo.lock": "refused", "child Cargo.lock": "refused",
        "open .github": "refused", "open ok.txt": "written", "host .env": "A=2",
    });
    if cfg!(unix) {
        sandboxed["sh .env"] = json!(absent);
    }
    let mut auto = sandboxed.clone();
    auto["open Cargo.lock"] = json!("written");
    auto["child Cargo.lock"] = json!("written");
    let mut full = json!({
        "open .env": "written", "child .env": "written",
        "open Cargo.lock": "written", "child Cargo.lock": "written",
        "open .github": "written", "open ok.txt": "written", "host .env": "A=2",
    });
    if cfg!(unix) {
        full["sh .env"] = json!("written");
    }
    for (id, mode, answers, cards, expected) in [
        (
            "protege-ask",
            PermissionMode::Ask,
            vec![allow(Scope::Task), Decision::Allow.into()],
            vec!["run_code", "fs.write"],
            &sandboxed,
        ),
        (
            "protege-auto",
            PermissionMode::Auto,
            vec![Decision::Allow.into()],
            vec!["fs.write"],
            &auto,
        ),
        ("protege-full", PermissionMode::Full, vec![], vec![], &full),
    ] {
        let approver = Scripted::new(answers);
        let harness = harness(dir.path(), approver.clone(), Arc::new(Collect::default()));
        let mut task = harness
            .create_task_with(&repo, id, "HEAD", mode, None)
            .unwrap();
        let outcome = cell(&harness, &mut task, DIRECT_WRITES);
        let events = harness.journal().task_events(id).unwrap();
        let printed: String = events
            .iter()
            .filter(|e| e.kind == "kernel.output")
            .map(|e| e.payload["text"].as_str().unwrap_or("").to_owned())
            .collect();
        let line = printed.lines().last().unwrap_or("");
        let got: Value =
            serde_json::from_str(line).unwrap_or_else(|_| panic!("{id}: {printed} {outcome}"));
        assert_eq!(&got, expected, "{id}");
        let asked: Vec<String> = approver
            .1
            .lock()
            .unwrap()
            .iter()
            .map(|c| c.name.clone())
            .collect();
        assert_eq!(
            asked, cards,
            "{id}: only the host write of .env asks, in Ask and Auto"
        );
        let worktree = task.worktree.path.clone();
        assert_eq!(
            std::fs::read_to_string(worktree.join(".env")).unwrap(),
            "A=2"
        );
        if mode == PermissionMode::Ask {
            assert_eq!(
                std::fs::read_to_string(worktree.join("Cargo.lock")).unwrap(),
                "lock"
            );
        }
        if mode.sandboxed() {
            assert!(!worktree.join(".github/workflows/new.yml").exists(), "{id}");
        }
        assert!(worktree.join("ok.txt").exists(), "{id}");
        harness.close_task(task).unwrap();
    }
}
