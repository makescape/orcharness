//! DEV-ESC-88: an image is neither redacted nor read, so one that leaves a
//! secret context taints its task: `orcharness.show` of a file marked secret, an
//! image of a cell that met a secret, an MCP image asked for a secret file.
use crate::images::{assert_no_base64, cell, png, Recording};
use crate::support::{allow, git, python, tempdir, Scripted};
use crate::taint::{findings, harness_with_mcp, repo_with_env, TOKEN};
use orcharness_kernel::engine::{render_result, ToolResult};
use orcharness_kernel::journal::Event;
use orcharness_kernel::permissions::{Decision, Scope, StaticApprover};
use orcharness_kernel::taint::{ImageFrom, TaintSource};
use orcharness_kernel::Harness;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// `repo_with_env`, plus a screenshot of it (`.env.png`) and an ordinary one.
fn repo_with_shots(dir: &Path) -> PathBuf {
    let repo = repo_with_env(dir);
    std::fs::write(repo.join(".env.png"), png(8, 8)).unwrap();
    std::fs::write(repo.join("shot.png"), png(8, 8)).unwrap();
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-q", "-m", "shots"]);
    repo
}

fn sources(harness: &Harness, task: &str) -> Vec<(Value, Value)> {
    harness
        .journal()
        .task_events(task)
        .unwrap()
        .into_iter()
        .filter(|e| e.kind == "task.tainted")
        .map(|e: Event| (e.payload["source"].clone(), e.payload["toolId"].clone()))
        .collect()
}

fn image_sources(harness: &Harness, task: &str) -> Vec<(Value, Value)> {
    sources(harness, task)
        .into_iter()
        .filter(|(source, _)| source["kind"] == "image")
        .collect()
}

fn text(result: &ToolResult) -> String {
    render_result(result).1
}

const NOTE_END: &str = "each request that sends data out of the machine needs its own approval, package registries and a Docker approval for the turn aside]";

/// Turn 1 calls the MCP tool `db_query` from an untainted task. Turn 2 shows
/// `.env.png` under a name built at run time (the code names no secret file): the image
/// taints the task, the model reads why, the MCP call of the same cell still runs, and the web call
/// after it receives a separate approval card.
#[test]
fn orcharness_kernel_show_of_a_secret_file_taints_the_task_and_the_next_exit_takes_its_own_card() {
    if python().is_none() {
        return;
    }
    let dir = tempdir();
    let repo = repo_with_shots(dir.path());
    let approver = Scripted::new(vec![
        allow(Scope::Task), // the tainted web.fetch: once, whatever was answered
    ]);
    let harness = harness_with_mcp(dir.path(), approver.clone());
    let mut task = harness.create_task(&repo, "img-taint-1", "HEAD").unwrap();
    let send = "tools.db.query(sql='select 1')".to_owned();
    let (mut engine, _) = Recording::new(&[send]);
    harness
        .run_turn(&mut task, "Interroge", &mut engine)
        .unwrap();
    assert!(task.taint().is_empty(), "nothing secret shown yet");

    let show = "name = '.e' + 'nv.png'\nprint(orcharness.show(name))\n\
                tools.db.query(sql='select 2')\n\
                orcharness.fetch('https://example.test')"
        .to_owned();
    let (mut engine, results) = Recording::new(&[show]);
    harness.run_turn(&mut task, "Montre", &mut engine).unwrap();

    let source = TaintSource::Image {
        from: ImageFrom::Path,
        file: Some(".env.png".into()),
    };
    // Its kernel read a file of a secret name to show it: that taints too.
    let read = TaintSource::File {
        path: ".env.png".into(),
    };
    assert_eq!(task.taint(), [read, source]);
    assert_eq!(
        image_sources(&harness, "img-taint-1"),
        [(
            json!({ "kind": "image", "from": "path", "file": ".env.png" }),
            json!("cell-1")
        )]
    );
    let cards = approver.1.lock().unwrap().clone();
    let asked: Vec<(&str, bool, Option<&str>)> = cards
        .iter()
        .map(|c| (c.name.as_str(), c.groupable, c.taint.as_deref()))
        .collect();
    assert_eq!(
        asked,
        [(
            "web.fetch",
            false,
            Some("context tainted by `.env.png` and an image of `.env.png` shown to the model")
        ),],
        "the web exit after the image takes its own approval"
    );
    let results = results.lock().unwrap();
    assert_eq!(results[0].images().len(), 1);
    let read = text(&results[0]);
    assert!(
        read.contains(&format!(
            "[this task's context is tainted by an image of `.env.png` shown to the model: {NOTE_END}"
        )),
        "{read}"
    );
    let events = harness.journal().task_events("img-taint-1").unwrap();
    assert!(findings(&events).is_empty(), "{:?}", findings(&events));
    assert_no_base64(&harness, "img-taint-1");
    harness.close_task(task).unwrap();
}

/// A figure shown by a cell that reads `.env` came from it. The same once the
/// secret only shows in the whole output (the value of the last line, which no
/// chunk carried), after the image was sent.
#[test]
fn an_image_of_a_cell_that_met_a_secret_taints_the_task() {
    if python().is_none() {
        return;
    }
    let dir = tempdir();
    let repo = repo_with_shots(dir.path());
    let harness = harness_with_mcp(dir.path(), Arc::new(StaticApprover(Decision::Allow)));
    let mut task = harness.create_task(&repo, "img-taint-2", "HEAD").unwrap();
    let figure = cell(
        r#"settings = open('.env').read()
class Figure:
    dpi = 100
    number = 1
    def get_size_inches(self):
        return (0.08, 0.08)
    def savefig(self, buffer, format, dpi):
        buffer.write(png(8, 8))
orcharness.show(Figure())"#,
    );
    let (mut engine, results) = Recording::new(&[figure]);
    harness.run_turn(&mut task, "Trace", &mut engine).unwrap();
    assert_eq!(
        image_sources(&harness, "img-taint-2"),
        [(
            json!({ "kind": "image", "from": "cell", "file": ".env" }),
            json!("cell-1")
        )]
    );
    let read = text(&results.lock().unwrap()[0]);
    assert!(
        read.contains("an image shown to the model by a cell tainted by `.env`"),
        "{read}"
    );
    harness.close_task(task).unwrap();

    // The image first, the secret in the last line's value, under a built name.
    let mut task = harness.create_task(&repo, "img-taint-3", "HEAD").unwrap();
    let late = cell("orcharness.show(png(4, 4))\nopen('.e' + 'nv').read()");
    let (mut engine, results) = Recording::new(&[late]);
    harness.run_turn(&mut task, "Lis", &mut engine).unwrap();
    let found = image_sources(&harness, "img-taint-3");
    assert_eq!(
        found,
        [(
            json!({ "kind": "image", "from": "cell", "file": ".env" }),
            json!("cell-1")
        )]
    );
    let read = text(&results.lock().unwrap()[0]);
    assert!(read.contains(NOTE_END), "{read}");
    assert!(!read.contains(TOKEN), "{read}");
    assert_no_base64(&harness, "img-taint-3");
    harness.close_task(task).unwrap();
}

/// What is not secret stays clean: an ordinary screenshot, a figure, an MCP
/// image without a secret parameter, a secret parameter without an image.
/// An MCP image asked for `.env` taints, even under a name built at run time.
#[test]
fn an_ordinary_image_does_not_taint_and_an_mcp_image_asked_for_a_secret_file_does() {
    if python().is_none() {
        return;
    }
    let dir = tempdir();
    let repo = repo_with_shots(dir.path());
    let harness = harness_with_mcp(dir.path(), Arc::new(StaticApprover(Decision::Allow)));
    let mut task = harness.create_task(&repo, "img-taint-4", "HEAD").unwrap();
    let clean = [
        cell("orcharness.show('shot.png')\norcharness.show(png(6, 6), label='plot of env.rs')"),
        "print(tools.db.shot())".to_owned(),
        "print(tools.db.query(sql='.e' + 'nv'))".to_owned(),
    ];
    let (mut engine, results) = Recording::new(&clean);
    harness.run_turn(&mut task, "Montre", &mut engine).unwrap();
    assert!(task.taint().is_empty(), "{:?}", task.taint());
    assert!(sources(&harness, "img-taint-4").is_empty());
    let results = results.lock().unwrap();
    assert_eq!(results[0].images().len(), 2);
    assert_eq!(results[1].images().len(), 1);
    for result in results.iter() {
        assert!(!text(result).contains("tainted"), "{}", text(result));
    }
    drop(results);

    let asked = "print(tools.db.shot(path='.e' + 'nv'))".to_owned();
    let (mut engine, results) = Recording::new(&[asked]);
    harness.run_turn(&mut task, "Capture", &mut engine).unwrap();
    assert_eq!(
        sources(&harness, "img-taint-4"),
        [(
            json!({ "kind": "image", "from": "mcp_params", "file": ".env" }),
            json!("cell-1")
        )]
    );
    let read = text(&results.lock().unwrap()[0]);
    assert!(
        read.contains("an image returned by mcp.call whose parameters name `.env`"),
        "{read}"
    );
    assert_no_base64(&harness, "img-taint-4");
    harness.close_task(task).unwrap();
}

/// Kept in the journal like any source: a reopened task is still tainted by it.
#[test]
fn an_image_source_survives_the_reopening_of_its_task() {
    if python().is_none() {
        return;
    }
    let dir = tempdir();
    let repo = repo_with_shots(dir.path());
    let harness = harness_with_mcp(dir.path(), Arc::new(StaticApprover(Decision::Allow)));
    let mut task = harness.create_task(&repo, "img-taint-5", "HEAD").unwrap();
    let (mut engine, _) = Recording::new(&["orcharness.show('.' + 'env.png')".to_owned()]);
    harness.run_turn(&mut task, "Montre", &mut engine).unwrap();
    assert_eq!(task.taint().len(), 2);
    harness.close_task(task).unwrap();
    let reopened = harness.reopen_task("img-taint-5").unwrap().task;
    assert_eq!(
        reopened.taint(),
        [
            TaintSource::File {
                path: ".env.png".into()
            },
            TaintSource::Image {
                from: ImageFrom::Path,
                file: Some(".env.png".into())
            }
        ]
    );
    harness.close_task(reopened).unwrap();
}
