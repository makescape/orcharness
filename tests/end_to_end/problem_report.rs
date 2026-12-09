//! DEV-TOAUTH-49: `termorcharness.report(kind, detail)` keeps an environment problem for
//! the operator as `problem.reported`, masked and bounded, and the turn goes on.
use crate::secret_values::{harness, plain_forms, repo_with_env, Recording};
use crate::support::{python, tempdir};
use termorcharness::journal::Event;
use termorcharness::redact::REDACTED;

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
                  r = termorcharness.report('credential', 'the database refused ' + 'x' * 1960 + v)\n\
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
    let notices: Vec<String> = termorcharness_store::transcript::project(&events)
        .into_iter()
        .flat_map(|entry| entry.content)
        .filter_map(|block| match block {
            termorcharness_store::transcript::Block::Notice { kind, text }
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
        "termorcharness.report('tool', 'é' * 10_000)",
        "termorcharness.report('a missing file', 'x')",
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
