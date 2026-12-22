use super::*;
use serde_json::json;

#[test]
fn limits_survive_a_restart_and_a_bad_file_applies_none_and_says_so() {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    let host = HarnessHost::open(data.clone());
    let view = rpc(
        &host,
        "harness_set_engine_limit",
        json!({ "engine": "codex", "limit": 2 }),
    )
    .unwrap();
    let codex = |view: &Value| {
        view["engines"]
            .as_array()
            .unwrap()
            .iter()
            .find(|e| e["engine"] == "codex")
            .cloned()
            .unwrap()
    };
    assert_eq!(codex(&view)["limit"], 2);
    assert_eq!(view["maxLimit"], MAX_LIMIT);
    // Out of bounds, unknown engine: refused, nothing changes.
    for call in [
        json!({ "engine": "codex", "limit": 0 }),
        json!({ "engine": "codex", "limit": 9 }),
        json!({ "engine": "api", "limit": 1 }),
    ] {
        assert!(rpc(&host, "harness_set_engine_limit", call).is_err());
    }
    drop(host);

    // Reopened, the host reads it again and applies it.
    let host = HarnessHost::open(data.clone());
    let view = rpc(&host, "harness_engine_places", Value::Null).unwrap();
    assert_eq!(codex(&view)["limit"], 2);
    assert!(view["error"].is_null());
    // Every engine of the registry is listed, those without a limit too.
    assert!(view["engines"]
        .as_array()
        .unwrap()
        .iter()
        .any(|e| e["engine"] == "claude" && e["limit"].is_null()));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(data.join(LIMITS_FILE))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o077, 0, "private to the user");
    }
    // Back to no limit.
    let view = rpc(
        &host,
        "harness_set_engine_limit",
        json!({ "engine": "codex", "limit": null }),
    )
    .unwrap();
    assert!(codex(&view)["limit"].is_null());
    drop(host);

    // A file that does not read: no limit, and the screen is told why.
    std::fs::write(data.join(LIMITS_FILE), r#"{"limits":{"codex":99}}"#).unwrap();
    let host = HarnessHost::open(data.clone());
    let view = host.engine_places().unwrap();
    assert!(view.error.as_deref().unwrap().contains("unreadable"));
    assert!(view.engines.iter().all(|e| e.limit.is_none()));
    // Deciding anew replaces it, and keeps the old one aside.
    let view = host
        .set_engine_limit(EngineChoice::parse("claude").unwrap(), Some(3))
        .unwrap();
    assert!(view.error.is_none());
    assert!(data.join("engine-limits.json.illisible").exists());
    let kept = read(&data);
    assert_eq!(kept.applied, BTreeMap::from([("claude".to_owned(), 3)]));
}

/// The scripted ACP agent is a Python script refused under Windows, like any ACP agent.
#[cfg(unix)]
mod line {
    use super::*;
    use crate::attachments::Turn;
    use crate::engines::AccountId;
    use crate::hub::TaskState;
    use crate::workspace::Placement;
    use orcharness_kernel_core::permissions::{Answer, Decision, PermissionMode, Scope};
    use serde_json::json;
    use std::process::Command;
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    fn repository(dir: &Path) -> PathBuf {
        let repo = dir.join("project");
        std::fs::create_dir_all(&repo).unwrap();
        std::fs::write(repo.join("a.txt"), "a\n").unwrap();
        // The protected write of the scripted agent takes a card: the project has the folder.
        std::fs::create_dir(repo.join(".github")).unwrap();
        std::fs::write(repo.join(".github/ci.yml"), "ci\n").unwrap();
        for args in [
            &["init", "-q", "-b", "main"][..],
            &["add", "."],
            &[
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@t",
                "commit",
                "-q",
                "-m",
                "init",
            ],
        ] {
            assert!(Command::new("git")
                .arg("-C")
                .arg(&repo)
                .args(args)
                .status()
                .unwrap()
                .success());
        }
        repo
    }

    fn wait_for(what: &str, mut done: impl FnMut() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(60);
        while !done() {
            assert!(Instant::now() < deadline, "waited in vain: {what}");
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    fn kinds(host: &HarnessHost, task: &str) -> Vec<String> {
        let harness = &host.ready_ref().unwrap().harness;
        harness
            .journal()
            .task_events(task)
            .unwrap()
            .into_iter()
            .map(|e| e.kind)
            .collect()
    }

    fn turn(consigne: &str) -> Turn {
        Turn {
            runtime: None,
            review: None,
            request_review: false,
            unattended: false,
            attended: false,
            output_schema: None,
            limits: Default::default(),
            consigne: consigne.into(),
            attachments: Vec::new(),
            images: Vec::new(),
            model: None,
            permission_mode: None,
        }
    }

    fn state(host: &HarnessHost, task: &str) -> Option<TaskState> {
        host.sessions().unwrap().get(task).map(|s| s.view().state)
    }

    /// Two sessions of a scripted agent limited to one place: the first holds it while
    /// its card waits, the second goes in line with its reason, then starts once the
    /// first turn ends; a limit raised meanwhile lets a third start at once.
    #[test]
    fn beyond_the_limit_a_session_waits_in_line_then_starts_when_a_place_frees() {
        if orcharness_kernel_sandbox::testing::backend_or_skip().is_none() {
            return;
        }
        if orcharness_kernel_python::find_python().is_none() {
            orcharness_kernel_sandbox::testing::skip(
                "the scripted agent is a Python 3 script, not found here",
            );
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("data");
        let repo = repository(dir.path());
        // Kept before the opening, as a launch of the app finds it.
        write(&data, &BTreeMap::from([("scripted".to_owned(), 1)])).unwrap();
        engines::unsandboxed(&data);
        let host = HarnessHost::open(data.clone());
        let start = |task: &str, kind: &str| {
            host.start(
                task.into(),
                &repo,
                engines::scripted(kind, &dir.path().join(format!("{task}.log"))),
                AccountId::default(),
                None,
                Placement::Worktree,
                PermissionMode::Auto,
                turn("Work"),
                false,
            )
            .unwrap();
        };
        let scripted = |host: &HarnessHost| {
            host.engine_places()
                .unwrap()
                .engines
                .into_iter()
                .find(|e| e.engine == "scripted")
                .unwrap_or_else(|| EnginePlaces {
                    engine: "scripted".into(),
                    limit: None,
                    running: Vec::new(),
                    queued: Vec::new(),
                })
        };
        start("desk-place-a", "protected");
        let approver = Arc::clone(&host.ready_ref().unwrap().approver);
        let cards = |task: &str| {
            approver
                .waiting()
                .into_iter()
                .filter(|card| card.task_id == task)
                .collect::<Vec<_>>()
        };
        // A card waiting for the human: its turn still holds the place.
        wait_for("a card of a", || !cards("desk-place-a").is_empty());
        assert_eq!(scripted(&host).running, ["desk-place-a"]);

        start("desk-place-b", "text");
        wait_for("b queued", || {
            kinds(&host, "desk-place-b").contains(&"turn.queued".to_owned())
        });
        let places = scripted(&host);
        assert_eq!(places.limit, Some(1));
        assert_eq!(places.queued.len(), 1);
        assert_eq!(places.queued[0].task, "desk-place-b");
        assert!(places.queued[0].since_ms > 0);
        let harness = Arc::clone(&host.ready_ref().unwrap().harness);
        let queued = harness.journal().task_events("desk-place-b").unwrap();
        let queued = queued.iter().find(|e| e.kind == "turn.queued").unwrap();
        assert_eq!(
            (
                queued.payload["limit"].clone(),
                queued.payload["running"].clone()
            ),
            (json!(1), json!(1))
        );
        // Its thread says it: the notice is projected in its transcript.
        let transcript = serde_json::to_string(&host.transcript("desk-place-b").unwrap()).unwrap();
        assert!(transcript.contains("turn.queued"), "{transcript}");
        assert!(!kinds(&host, "desk-place-b").contains(&"turn.placed".to_owned()));

        // The first turn ends: b takes its place and runs to its end.
        for card in cards("desk-place-a") {
            let allow = Answer {
                decision: Decision::Allow,
                scope: Scope::Once,
            };
            host.answer(&card.id, allow).unwrap();
        }
        wait_for("the end of b's turn", || {
            state(&host, "desk-place-b") == Some(TaskState::Idle)
        });
        let order = kinds(&host, "desk-place-b");
        let at = |kind: &str| order.iter().position(|k| k == kind).unwrap();
        assert!(at("turn.queued") < at("turn.placed"));
        assert!(at("turn.placed") < at("turn.finished"));
        wait_for("a idle", || {
            state(&host, "desk-place-a") == Some(TaskState::Idle)
        });
        assert!(scripted(&host).running.is_empty() && scripted(&host).queued.is_empty());

        // Changed from the window, without a restart: two places, a third starts at once.
        host.apply_engine_limit("scripted", Some(2)).unwrap();
        start("desk-place-c", "protected");
        wait_for("a card of c", || !cards("desk-place-c").is_empty());
        start("desk-place-d", "text");
        wait_for("the end of d's turn", || {
            state(&host, "desk-place-d") == Some(TaskState::Idle)
        });
        assert!(!kinds(&host, "desk-place-d").contains(&"turn.queued".to_owned()));
        assert_eq!(read(&data).applied["scripted"], 2);
        for card in cards("desk-place-c") {
            let deny = Answer {
                decision: Decision::Deny {
                    reason: "end of the test".into(),
                },
                scope: Scope::Once,
            };
            let _ = host.answer(&card.id, deny);
        }
        for task in [
            "desk-place-a",
            "desk-place-b",
            "desk-place-c",
            "desk-place-d",
        ] {
            host.close(task).unwrap();
        }
        wait_for("the closed sessions", || {
            [
                "desk-place-a",
                "desk-place-b",
                "desk-place-c",
                "desk-place-d",
            ]
            .iter()
            .all(|task| state(&host, task) == Some(TaskState::Closed))
        });
    }
}
