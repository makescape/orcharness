//! DEV-TOAUTH-49: `orcharness.report(kind, detail)` keeps an environment problem for
//! the operator as `problem.reported`, masked and bounded, and the turn goes on.
use crate::secret_values::{harness, plain_forms, repo_with_env, Recording};
use crate::support::{cell, python, repo, tempdir, Collect};
use orcharness_kernel::journal::Event;
use orcharness_kernel::permissions::{Answer, Approver, Card, PermissionMode};
use orcharness_kernel::redact::REDACTED;
use serde_json::json;
use std::sync::Arc;

/// No known token format: only its file says it is a secret.
const VALUE: &str = "Tr0ub4dor-and-3-horses";

fn reported(events: &[Event]) -> Vec<&serde_json::Value> {
    events
        .iter()
        .filter(|e| e.kind == "problem.reported")
        .map(|e| &e.payload)
        .collect()
}

#[test]
fn a_reported_problem_is_journaled_masked_and_the_turn_goes_on() {
    if python().is_none() {
        return;
    }
    let dir = tempdir();
    let repo = repo_with_env(dir.path(), &format!("DB_PASSWORD={VALUE}\n"));
    let h = harness(dir.path());
    let mut task = h.create_task(&repo, "report-1", "HEAD").unwrap();
    let report = "v = [l.split('=', 1)[1].strip() for l in open('.e' + 'nv')][0]\n\
                  r = orcharness.report('credential', 'the database refused ' + 'x' * 1960 + v)\n\
                  print('after', r)";
    let (mut engine, read) = Recording::new(&[report, "print('next cell')"]);
    h.run_turn(&mut task, "Vérifie", &mut engine).unwrap();

    let read = read.lock().unwrap().join("\n");
    assert!(read.contains("after None"), "the cell goes on: {read}");
    assert!(read.contains("next cell"), "the turn goes on: {read}");
    let events = h.journal().task_events(&task.id).unwrap();
    let problems = reported(&events);
    assert_eq!(problems.len(), 1, "{problems:?}");
    assert_eq!(problems[0]["kind"], "credential");
    let detail = problems[0]["detail"].as_str().unwrap();
    // The value straddles the cut at 2000 characters: masked before the cut, no part of
    // it is left that the journal's own masking would no longer recognize.
    assert!(
        detail.starts_with("the database refused ") && detail.ends_with(REDACTED),
        "{detail}"
    );
    assert!(!detail.contains(&VALUE[..10]), "{detail}");
    // The operator reads it in the thread; nothing is sent elsewhere.
    let notices: Vec<String> = orcharness_kernel_store::transcript::project(&events)
        .into_iter()
        .flat_map(|entry| entry.content)
        .filter_map(|block| match block {
            orcharness_kernel_store::transcript::Block::Notice { kind, text }
                if kind == "problem.reported" =>
            {
                Some(text)
            }
            _ => None,
        })
        .collect();
    assert_eq!(notices.len(), 1, "{notices:?}");
    assert!(notices[0].contains("(credential)"), "{}", notices[0]);
    for event in &events {
        let text = event.payload.to_string();
        for form in plain_forms(VALUE) {
            assert!(
                !text.contains(&form),
                "a form of the value in {}",
                event.kind
            );
        }
    }
    h.close_task(task).unwrap();
}

#[test]
fn an_oversized_detail_is_cut_and_a_kind_that_is_not_a_word_is_refused() {
    if python().is_none() {
        return;
    }
    let dir = tempdir();
    let repo = repo_with_env(dir.path(), "PORT=8080\n");
    let h = harness(dir.path());
    let mut task = h.create_task(&repo, "report-2", "HEAD").unwrap();
    let cells = [
        "orcharness.report('tool', 'é' * 10_000)",
        "orcharness.report('a missing file', 'x')",
    ];
    let (mut engine, read) = Recording::new(&cells);
    h.run_turn(&mut task, "Vérifie", &mut engine).unwrap();

    let read = read.lock().unwrap().join("\n");
    assert!(read.contains("kind must be one short word"), "{read}");
    let events = h.journal().task_events(&task.id).unwrap();
    let problems = reported(&events);
    assert_eq!(problems.len(), 1, "the refused kind records nothing");
    let detail = problems[0]["detail"].as_str().unwrap();
    assert_eq!(
        detail.chars().count(),
        2001,
        "2000 characters and the cut mark"
    );
    assert!(detail.ends_with("é…"), "{}", &detail[detail.len() - 8..]);
    h.close_task(task).unwrap();
}

#[test]
fn escaped_reports_keep_their_kind_and_detail_through_journal_rpc() {
    if python().is_none() {
        return;
    }
    let dir = tempdir();
    let root = repo_with_env(dir.path(), "PORT=8080\n");
    let h = harness(dir.path());
    let task_id = "report-escaped";
    let mut task = h.create_task(&root, task_id, "HEAD").unwrap();
    let outcome = cell(&h, &mut task, "orcharness.report('tool', '\\x01' * 2000)");
    assert_eq!(outcome["status"], "ok", "{outcome}");
    h.close_task(task).unwrap();
    let host = orcharness_kernel_host::HarnessHost::open(dir.path().join("data"));
    let events = orcharness_kernel_host::rpc::dispatch(
        &host,
        "harness_journal",
        json!({"taskId": task_id, "kind": "problem.reported", "limit": 1}),
    )
    .unwrap();
    let payload = &events[0]["payload"];
    assert_eq!(payload["kind"], "tool", "{events}");
    let detail = payload["detail"].as_str().expect("the detail fits the RPC");
    assert!(detail.starts_with('\u{1}') && detail.ends_with('…'));
    assert!(detail.chars().count() < 2000);
}

#[test]
fn reporting_a_problem_never_asks_for_permission_in_any_mode() {
    if python().is_none() {
        return;
    }
    struct NoCards;
    impl Approver for NoCards {
        fn decide(&self, card: &Card) -> Answer {
            panic!("unexpected approval card: {}", card.summary);
        }
    }
    let dir = tempdir();
    let root = repo(dir.path());
    let h = crate::support::harness(dir.path(), Arc::new(NoCards), Arc::<Collect>::default());
    for (index, mode) in [
        PermissionMode::Auto,
        PermissionMode::Full,
        PermissionMode::Plan,
    ]
    .into_iter()
    .enumerate()
    {
        let mut task = h
            .create_task_with(&root, &format!("report-mode-{index}"), "HEAD", mode, None)
            .unwrap();
        let outcome = cell(&h, &mut task, "orcharness.report('tool', 'fixture')");
        assert_eq!(outcome["status"], "ok", "{outcome}");
        let events = h.journal().task_events(&task.id).unwrap();
        assert_eq!(reported(&events).len(), 1);
        assert!(!events.iter().any(|e| e.kind == "permission.card"));
        h.close_task(task).unwrap();
    }
}

#[test]
fn sub_agents_are_referred_to_their_report_without_recording_the_problem() {
    use orcharness_kernel::engine::{Engine, EngineStep, ScriptedEngine};
    use orcharness_kernel::harness::AgentSource;
    use std::path::Path;

    if python().is_none() {
        return;
    }
    struct Reporter;
    impl AgentSource for Reporter {
        fn home_engine(&self) -> &str {
            "codex"
        }
        fn connect(
            &self,
            _: &str,
            _: &Path,
            _: &str,
            _: Option<&str>,
        ) -> Result<Box<dyn Engine>, String> {
            Ok(Box::new(ScriptedEngine::from_cells(&[
                "orcharness.report('tool', 'fixture problem from sub-agent')",
            ])))
        }
    }
    let dir = tempdir();
    let root = repo(dir.path());
    let h = harness(dir.path());
    let mut task = h.create_task(&root, "report-agent", "HEAD").unwrap();
    task.set_agents(Arc::new(Reporter));
    let mut engine = ScriptedEngine::new(vec![EngineStep::UseTool {
        id: "delegate-report".into(),
        name: "delegate".into(),
        input: json!({"agents": [{"engine": "codex", "title": "Check environment", "prompt": "Report a problem"}]}),
    }]);
    h.run_turn(&mut task, "Check the environment", &mut engine)
        .unwrap();
    let events = h.journal().task_events(&task.id).unwrap();
    let output = events
        .iter()
        .find(|e| e.kind == "agent.output")
        .expect("the sub-agent ran its cell");
    assert_eq!(output.payload["status"], "error");
    assert!(
        output.payload["text"]
            .as_str()
            .unwrap()
            .contains("say it in your report, the task that delegated can report it"),
        "{:?}",
        output.payload
    );
    assert!(reported(&events).is_empty());
    h.close_task(task).unwrap();
}
