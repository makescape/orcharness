use super::{
    deletion_asked, kept_copies, read_sessions, write_transcript, Daemon, Export, HarnessKind,
};
use crate::daemon::tests::stdio_daemon;
use crate::i18n::{self, Lang};
use serde_json::{json, Value};
use std::fs;
use std::path::Path;

fn fixture(dir: &Path, kind: HarnessKind) -> Daemon {
    let alpha = dir.join("alpha");
    let beta = dir.join("beta");
    fs::create_dir(&alpha).unwrap();
    fs::create_dir(&beta).unwrap();
    let running = json!({"taskId": "desk-alpha", "repo": alpha, "state": "running"});
    let tasks = if kind == HarnessKind::Kernel {
        let listing = json!([
            {"taskId": "desk-beta", "repo": beta, "title": "Beta", "updatedAtMs": 1500, "archived": true},
            {"taskId": "desk-alpha", "repo": alpha, "title": "Alpha", "updatedAtMs": 1000, "archived": false},
            {"taskId": "desk-empty", "repo": beta, "title": null, "updatedAtMs": 900, "archived": false}
        ]);
        fs::write(dir.join("sessions.json"), listing.to_string()).unwrap();
        json!([running])
    } else {
        json!([{"taskId": "desk-beta", "repo": beta, "state": "closed"}, running])
    };
    fs::write(
        dir.join("snapshot.json"),
        json!({"tasks": tasks}).to_string(),
    )
    .unwrap();
    let turns: Vec<_> = (2..=501).rev().map(|seq| {
        json!({"seq": seq, "taskId":"desk-beta","tsMs":2500,"payload":{"consigne":"And then?"}})
    }).collect();
    fs::write(dir.join("turns.json"), json!(turns).to_string()).unwrap();
    let transcript = json!([
        {"role": "user", "content": [{"type": "text", "text": "Question from Beta"}]},
        {"role": "assistant", "content": [{"type": "text", "text": "Answer from Beta"}]}
    ]);
    fs::write(dir.join("transcript.json"), transcript.to_string()).unwrap();
    // The test transport uses the same JSON RPC as the CLI. Any additional call, such as
    // starting or resuming a task, fails the fixture.
    stdio_daemon(
        dir,
        r#"
cd "$1" || exit 1
while IFS= read -r line; do
    id=${line#*'"id":'}
    id=${id%%,*}
    case "$line" in
        *'"method":"harness_sessions"'*) result=$(cat sessions.json) || exit 1 ;;
        *'"method":"subscribe"'*) result=$(cat snapshot.json) || exit 1 ;;
        *'"method":"harness_transcript"'*'"taskId":"desk-beta"'*) result=$(cat transcript.json) ;;
        *'"method":"harness_transcript"'*) result='[]' ;;
        *'"method":"harness_journal"'*'"beforeSeq":2,'*)
            result='[{"seq":1,"taskId":"desk-beta","tsMs":2000,"payload":{"consigne":"First words\nof Beta"}}]' ;;
        *'"method":"harness_journal"'*'"kinds":["turn.started"]'*) result=$(cat turns.json) ;;
        *'"method":"harness_journal"'*'"kind":"task.created"'*'"taskId":"desk-copy"'*)
            result=$(cat created.json) ;;
        *'"method":"harness_journal"'*'"kind":"task.created"'*'"taskId":"desk-empty"'*)
            result='[{"kind":"task.created","taskId":"desk-empty"}]' ;;
        *'"method":"harness_journal"'*'"kind":"task.created"'*'"taskId":"desk-unknown"'*) result='[]' ;;
        *) exit 1 ;;
    esac
    printf '{"id":%s,"result":%s}\n' "$id" "$result"
done
"#,
        |_| {},
    )
}

#[test]
fn current_and_all_folders_share_the_same_ids_and_report_live_and_closed_states() {
    let dir = tempfile::tempdir().unwrap();
    let kind = HarnessKind::Kernel;
    let daemon = fixture(dir.path(), kind);
    let alpha = dir.path().join("alpha");
    let beta = dir.path().join("beta");
    let list =
        |scope| serde_json::to_value(read_sessions(&daemon, kind, scope, true).unwrap()).unwrap();
    let running = json!({"id": "desk-alpha", "folder": alpha, "status": "running", "title": "Alpha", "updatedAtMs": 1000, "archived": false});
    let closed = json!({"id": "desk-beta", "folder": beta, "status": "closed", "title": "Beta", "updatedAtMs": 1500, "archived": true});
    let empty = json!({"id": "desk-empty", "folder": beta, "status": "closed", "title": null, "updatedAtMs": 900, "archived": false});
    assert_eq!(list(Some(&alpha)), json!([running]));
    assert_eq!(list(Some(&beta)), json!([closed, empty]));
    assert_eq!(list(None), json!([closed, running, empty]));

    let repo = dir.path().join("alpha.worktrees/other");
    let row = json!({"taskId":"desk-copy", "repo":repo});
    fs::write(dir.path().join("sessions.json"), json!([row]).to_string()).unwrap();
    let mut created = json!({"taskId":"desk-copy","kind":"task.created","payload":{"repo":repo}});
    let journal = dir.path().join("created.json");
    fs::write(&journal, json!([created]).to_string()).unwrap();
    assert_eq!(list(Some(&alpha)), json!([]));
    created["payload"]["copy"] = json!({"root":repo,"folder":repo,"checkout":alpha});
    fs::write(&journal, json!([created]).to_string()).unwrap();
    assert_eq!(list(Some(&alpha))[0]["id"], "desk-copy");
}

#[test]
fn bash_history_and_state_come_from_the_snapshot() {
    let dir = tempfile::tempdir().unwrap();
    let kind = HarnessKind::Bash;
    let daemon = fixture(dir.path(), kind);
    let list = serde_json::to_value(read_sessions(&daemon, kind, None, false).unwrap()).unwrap();
    assert_eq!(
        list,
        json!([
            // Named by its first message and dated by its last one, the newest first.
            {"id": "desk-beta", "folder": dir.path().join("beta"), "status": "closed", "title": "First words", "updatedAtMs": 2500, "archived": false},
            {"id": "desk-alpha", "folder": dir.path().join("alpha"), "status": "running", "title": null, "updatedAtMs": null, "archived": false}
        ])
    );
}

#[test]
fn named_exports_reuse_markdown_and_raw_json_even_for_an_empty_transcript() {
    let dir = tempfile::tempdir().unwrap();
    let daemon = fixture(dir.path(), HarnessKind::Kernel);
    let alpha = dir.path().join("alpha");
    let markdown = Export::new("desk-beta", &alpha, None, false, false);
    i18n::with(Lang::En, || {
        write_transcript(&daemon, "desk-beta", &markdown)
    })
    .unwrap();
    assert_eq!(
        fs::read_to_string(alpha.join("desk-beta.md")).unwrap(),
        "## User\n\nQuestion from Beta\n\n## Assistant\n\nAnswer from Beta\n\n"
    );
    let out = Path::new("saved transcript.json");
    let json = Export::new("desk-beta", &alpha, Some(out), true, false);
    write_transcript(&daemon, "desk-beta", &json).unwrap();
    let read = |file| serde_json::from_slice::<Value>(&fs::read(file).unwrap()).unwrap();
    assert_eq!(
        read(alpha.join(out)),
        read(dir.path().join("transcript.json"))
    );

    let empty = Export::new("desk-empty", &alpha, None, true, false);
    write_transcript(&daemon, "desk-empty", &empty).unwrap();
    assert_eq!(read(alpha.join("desk-empty.json")), json!([]));
}

#[test]
fn named_exports_require_force_to_replace_a_file() {
    let dir = tempfile::tempdir().unwrap();
    let daemon = fixture(dir.path(), HarnessKind::Kernel);
    let alpha = dir.path().join("alpha");
    let path = Path::new("saved.md");
    fs::write(alpha.join(path), "keep this").unwrap();
    let export = |force| {
        let request = Export::new("desk-beta", &alpha, Some(path), false, force);
        i18n::with(Lang::En, || {
            write_transcript(&daemon, "desk-beta", &request)
        })
    };
    assert!(export(false)
        .unwrap_err()
        .contains("already exists. Use --force"));
    assert_eq!(fs::read_to_string(alpha.join(path)).unwrap(), "keep this");
    export(true).unwrap();
    assert!(fs::read_to_string(alpha.join(path))
        .unwrap()
        .contains("Answer from Beta"));
}

#[test]
fn named_exports_report_unknown_ids_and_destination_errors() {
    let dir = tempfile::tempdir().unwrap();
    let daemon = fixture(dir.path(), HarnessKind::Kernel);
    let alpha = dir.path().join("alpha");
    let export = |id, path| {
        let request = Export::new(id, &alpha, Some(path), false, false);
        let error = i18n::with(Lang::En, || write_transcript(&daemon, id, &request)).unwrap_err();
        assert!(!request.path.exists());
        error
    };
    assert_eq!(
        export("desk-unknown", Path::new("unknown.md")),
        "unknown session: desk-unknown"
    );
    let path = Path::new("missing/out.md");
    assert!(export("desk-beta", path)
        .starts_with(&format!("Could not write {}", alpha.join(path).display())));
}

/// Bash names every worktree a deleted session leaves, the Kernel the only one.
#[test]
fn the_work_a_deleted_session_leaves_is_named() {
    let first = json!({ "path": "/work/a" });
    let copies = json!([{ "path": "/work/a" }, { "path": "/work/b" }]);
    let bash = json!({ "keptCopy": first, "keptCopies": copies });
    assert_eq!(kept_copies(&bash), ["/work/a", "/work/b"]);
    assert_eq!(kept_copies(&json!({ "keptCopy": first })), ["/work/a"]);
    assert!(kept_copies(&Value::Null).is_empty());
}

#[test]
fn deletion_requires_preservation_and_the_same_creation() {
    for version in [Value::Null, json!(1), json!("2")] {
        let status = json!({"deleteProtocol":version, "keptCopiesProtocol":1});
        assert!(super::require_preservation(&status).is_err());
    }
    assert!(super::require_preservation(&json!({"deleteProtocol":2})).is_err());
    super::require_preservation(&json!({"deleteProtocol":2,"keptCopiesProtocol":1})).unwrap();
    let created = json!({"seq":1,"tsMs":20});
    super::check_creation("desk", &created, &created).unwrap();
    for other in [
        json!({"seq":2,"tsMs":20}),
        json!({"seq":1,"tsMs":21}),
        json!({}),
    ] {
        assert!(super::check_creation("desk", &created, &other).is_err());
    }
    assert!(super::check_creation("desk", &json!({}), &json!({})).is_err());
}

/// The question says what is lost, including files of a session without a project.
#[test]
fn the_question_of_a_deletion_says_what_goes_with_it() {
    let asked =
        |kind, created: Value| i18n::with(Lang::En, || deletion_asked("desk-1", kind, &created));
    assert!(asked(HarnessKind::Bash, json!({"repo": ""})).contains("all files"));
    assert!(asked(
        HarnessKind::Kernel,
        json!({"repo": "/data/sessions/desk-1", "inPlace":true})
    )
    .contains("loses all its files"));
    let old = json!({ "inPlace": false, "worktree": "/data/w" });
    let apart = json!({ "inPlace": true, "copy": { "folder": "/p.worktrees/1" } });
    assert!(asked(HarnessKind::Kernel, old.clone()).contains("uncommitted changes"));
    for unknown in [json!({"repo":"/p"}), json!({"truncated":"{"})] {
        assert!(asked(HarnessKind::Kernel, unknown).contains("uncommitted changes"));
    }
    assert!(asked(HarnessKind::Kernel, apart).contains("unless it holds work"));
    assert!(asked(HarnessKind::Bash, old).contains("unless it holds work"));
}
