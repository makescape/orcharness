use crate::support::{git, harness, harness_with_flags, python, repo, tempdir, Collect, Scripted};
use orcharness_kernel::engine::{Engine, EngineError, EngineStep, ScriptedEngine, ToolResult};
use orcharness_kernel::permissions::Decision;
use orcharness_kernel::transcript;
use serde_json::{json, Value};
use std::sync::Arc;

#[test]
fn a_full_turn_runs_code_writes_through_the_host_checkpoints_and_journals_first() {
    if python().is_none() {
        return;
    }
    let dir = tempdir();
    let repo = repo(dir.path());
    let sink = Arc::new(Collect::default());
    let approver = Scripted::new(vec![Decision::Allow.into()]);
    let harness = harness(dir.path(), approver.clone(), sink.clone());
    let mut task = harness.create_task(&repo, "demo-1", "HEAD").unwrap();

    let code = "import csv\nrows = list(csv.DictReader(open('data.csv')))\ntotal = sum(int(r['ventes']) for r in rows)\nprint('total', total)";
    let input = json!({ "code": code });
    let mut engine = ScriptedEngine::new(vec![
        EngineStep::ToolPermission {
            id: "cell-1".into(),
            name: "run_code".into(),
            input: input.clone(),
        },
        EngineStep::UseTool {
            id: "cell-1".into(),
            name: "run_code".into(),
            input,
        },
        EngineStep::UseTool {
            id: "cell-2".into(),
            name: "run_code".into(),
            input: json!({
                "code": "orcharness.write_file('rapport/total.txt', f'{total}\\n')\norcharness.info()['taskId']"
            }),
        },
    ]);
    let summary = harness
        .run_turn(&mut task, "Calcule le total des ventes", &mut engine)
        .unwrap();
    assert_eq!((summary.executed, summary.denied), (2, 0));
    assert!(!summary.checkpoint.unchanged);
    assert_eq!(summary.checkpoint.changes.len(), 1);
    assert_eq!(summary.checkpoint.changes[0].path, "rapport/total.txt");
    assert_eq!(
        std::fs::read_to_string(task.worktree.path.join("rapport/total.txt")).unwrap(),
        "8\n"
    );
    // Only the classifier request asks. Routine code and the host write proceed in Auto.
    assert_eq!(approver.1.lock().unwrap().len(), 1);
    // The user's checkout did not move.
    assert_eq!(git(&repo, &["status", "--porcelain"]), "");
    assert!(!repo.join("rapport").exists());

    let journal = harness.journal().events("demo-1", 0, 1000).unwrap();
    let published = sink.0.lock().unwrap().clone();
    assert_eq!(
        journal, published,
        "everything published was journaled, in the same order"
    );
    let kinds: Vec<&str> = journal.iter().map(|e| e.kind.as_str()).collect();
    for expected in [
        "task.created",
        "turn.started",
        "permission.card",
        "kernel.started",
        "kernel.output",
        "host.call",
        "host.result",
        "checkpoint.created",
        "turn.finished",
    ] {
        assert!(
            kinds.contains(&expected),
            "{expected} missing from {kinds:?}"
        );
    }
    // The journal says which orcharness ran the task.
    let created = journal.iter().find(|e| e.kind == "task.created").unwrap();
    assert_eq!(
        created.payload["orcharnessVersion"],
        orcharness_kernel::VERSION
    );
    let card = kinds.iter().position(|k| *k == "permission.card").unwrap();
    let started = kinds.iter().position(|k| *k == "kernel.started").unwrap();
    assert!(card < started, "nothing runs before the card is answered");

    // Second turn: same kernel, variables kept.
    let mut engine = ScriptedEngine::from_cells(&["total * 2"]);
    let again = harness.run_turn(&mut task, "Double", &mut engine).unwrap();
    assert_eq!(again.turn, 2);
    assert!(again.checkpoint.unchanged);
    let results = harness
        .journal()
        .events("demo-1", journal.last().unwrap().seq, 1000)
        .unwrap();
    let value = results.iter().find(|e| e.kind == "kernel.result").unwrap();
    assert_eq!(value.payload["outcome"]["value"], "16");
    harness.close_task(task).unwrap();

    // The journal of a correct run passes its own health check.
    let events = harness.journal().events("demo-1", 0, 10_000).unwrap();
    assert_eq!(
        events[0].payload["flags"]["engine.sandbox"],
        // On by default everywhere (DEV-ESC-85, see `Flag::EngineSandbox`), with its source.
        json!({ "on": true, "source": "default" })
    );
    let report = orcharness_kernel::analysis::analyze(&events);
    assert_eq!(report.findings, Vec::new());
    let summary = &report.tasks[0];
    assert_eq!(
        (
            summary.turns,
            summary.tools_executed,
            summary.cards,
            summary.closed
        ),
        (2, 3, 1, true)
    );

    // The transcript followed the journal line by line, and reads as a conversation.
    let dir = harness.transcripts().dir();
    assert_eq!(harness.transcripts().last_error(), None);
    assert_eq!(
        transcript::verify(dir, "demo-1", &events).unwrap(),
        transcript::Sync::InSync
    );
    let entries = transcript::project(&events);
    let roles: Vec<transcript::Role> = entries.iter().map(|e| e.role).collect();
    use transcript::Role::*;
    assert_eq!(
        roles,
        [User, Assistant, Tool, Assistant, Tool, User, Assistant, Tool, System]
    );
    assert!(matches!(
        &entries[2].content[0],
        transcript::Block::ToolResult { status, output, .. } if status == "ok" && output == "total 8\n"
    ));
}

#[test]
fn every_file_a_cell_changes_is_journaled_whatever_wrote_it() {
    if python().is_none() {
        return;
    }
    let dir = tempdir();
    let repo = repo(dir.path());
    let sink = Arc::new(Collect::default());
    let harness = harness_with_flags(dir.path(), &[], sink.clone());
    let mut task = harness.create_task(&repo, "files", "HEAD").unwrap();
    let mut engine = ScriptedEngine::from_cells(&[
        // Around the host: plain open() and a subprocess.
        "open('data.csv', 'a').write('Paris,7\\n')\n\
         import subprocess, sys\n\
         subprocess.run([sys.executable, '-c', \"import os; os.mkdir('out'); open('out/r.txt', 'w').write('ok')\"], check=True)",
        "len(open('data.csv').read())",
        "import os\nos.remove('out/r.txt')",
    ]);
    let summary = harness.run_turn(&mut task, "Écris", &mut engine).unwrap();
    assert_eq!(summary.executed, 3);
    harness.close_task(task).unwrap();

    let events = harness.journal().task_events("files").unwrap();
    let files: Vec<Value> = events
        .iter()
        .filter(|e| e.kind == "kernel.files")
        .map(|e| e.payload["changes"].clone())
        .collect();
    assert_eq!(
        files,
        [
            json!([
                { "status": "M", "path": "data.csv" },
                { "status": "A", "path": "out/r.txt" }
            ]),
            json!([{ "status": "D", "path": "out/r.txt" }]),
        ],
        "the read-only cell adds no event"
    );
    let report = orcharness_kernel::analysis::analyze(&events);
    assert_eq!(report.findings, Vec::new());
}

/// An engine whose process went without some of orcharness's variables (DEV-ESC-97).
struct Withholding(ScriptedEngine);

impl Engine for Withholding {
    fn name(&self) -> &str {
        "withholding"
    }

    fn withheld_env(&self) -> Vec<String> {
        vec!["NODE_OPTIONS".into()]
    }

    fn start_turn(&mut self, consigne: &str) -> Result<(), EngineError> {
        self.0.start_turn(consigne)
    }

    fn next(&mut self, last: Option<ToolResult>) -> Result<EngineStep, EngineError> {
        self.0.next(last)
    }
}

#[test]
fn a_turn_journals_the_names_of_the_variables_its_engine_went_without() {
    if python().is_none() {
        return;
    }
    let dir = tempdir();
    let repo = repo(dir.path());
    let harness = harness_with_flags(dir.path(), &[], Arc::new(Collect::default()));
    let mut task = harness.create_task(&repo, "env", "HEAD").unwrap();
    let mut engine = Withholding(ScriptedEngine::new(Vec::new()));
    harness.run_turn(&mut task, "Rien", &mut engine).unwrap();
    let mut engine = ScriptedEngine::new(Vec::new());
    harness.run_turn(&mut task, "Rien", &mut engine).unwrap();
    harness.close_task(task).unwrap();

    let started: Vec<Value> = harness
        .journal()
        .task_events("env")
        .unwrap()
        .into_iter()
        .filter(|e| e.kind == "turn.started")
        .map(|e| e.payload)
        .collect();
    // The name, never the value; nothing for an engine without a process.
    assert_eq!(started[0]["engineEnvWithheld"], json!(["NODE_OPTIONS"]));
    assert!(
        started[1].get("engineEnvWithheld").is_none(),
        "{}",
        started[1]
    );
}
