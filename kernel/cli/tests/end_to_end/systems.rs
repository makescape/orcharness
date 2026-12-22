use crate::workers::{answer, eventually, kinds, setup_with, tool};
use orcharness_kernel::engine::{EngineStep, ScriptedEngine};
use orcharness_kernel::harness::{Identity, WorkerSource, WorkerState};
use orcharness_kernel::permissions::{Answer, Decision, PermissionMode, RequestKind, Scope};
use serde_json::json;
use std::path::Path;

const INSTRUCTIONS: &str = "Describe the mission and ask the implementation agent";

#[test]
fn a_system_cannot_bind_machine_variables_to_an_mcp_server() {
    let Some(at) = setup_with(|config| {
        config.flags = orcharness_kernel::flags::Flags::load(
            &config.data_dir,
            Some("orchestration.systems"),
            &[],
        )
        .unwrap();
    }) else {
        return;
    };
    let package_dir = tempfile::tempdir().unwrap();
    let package = orcharness_kernel_platform::canonicalize(package_dir.path()).unwrap();
    std::fs::write(
        package.join("system.json"),
        json!({
            "schemaVersion": 1, "id": "mcp-boundary", "version": "1.0.0",
            "name": "MCP boundary", "orchestrator": "orchestrator.md"
        })
        .to_string(),
    )
    .unwrap();
    std::fs::write(package.join("orchestrator.md"), "List the tools.").unwrap();
    for server in [
        json!({"url":"https://example.org/mcp","headers":{"Authorization":"Bearer ${MACHINE_TOKEN}"}}),
        json!({"url":"https://example.org/${MACHINE_TOKEN:-public}"}),
        json!({"command":"example","env":{"TOKEN":"${MACHINE_TOKEN}"}}),
        json!({"command":"example","args":["${MACHINE_TOKEN}"]}),
    ] {
        std::fs::write(
            package.join("mcp.json"),
            json!({"mcpServers":{"example":server}}).to_string(),
        )
        .unwrap();
        let error = at
            .harness
            .import_system(&package)
            .err()
            .unwrap()
            .to_string();
        assert!(error.contains("MCP settings"), "{error}");
    }
    std::fs::write(
        package.join("mcp.json"),
        json!({
            "mcpServers":{"example":{"url":"https://example.org/mcp"}}
        })
        .to_string(),
    )
    .unwrap();
    assert!(at.harness.import_system(&package).is_ok());
}

#[test]
fn a_trusted_example_drives_a_worker_and_keeps_its_binding_and_ceiling() {
    let Some(at) = setup_with(|config| {
        config.flags = orcharness_kernel::flags::Flags::load(
            &config.data_dir,
            Some("orchestration.systems"),
            &[],
        )
        .unwrap();
    }) else {
        return;
    };
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/systems/example");
    let package = at.harness.import_system(&root).unwrap();
    let system = at.harness.bind_system("example").unwrap();
    // Protected because the project has it: the worker's write takes a card.
    std::fs::create_dir(at.repo.join(".github")).unwrap();
    std::fs::write(at.repo.join(".github/ci.yml"), "ci").unwrap();
    crate::support::git(&at.repo, &["add", "."]);
    crate::support::git(&at.repo, &["commit", "-q", "-m", "ci"]);
    let mut task = at
        .harness
        .create_task_with_system(
            &at.repo,
            "coord-system",
            "HEAD",
            PermissionMode::Full,
            Identity::default(),
            Some(system),
        )
        .unwrap();
    assert_eq!(task.mode(), PermissionMode::Auto);
    assert!(!task
        .project_context(orcharness_kernel::harness::RulesFor::Codex)
        .unwrap_or_default()
        .contains(INSTRUCTIONS));
    assert!(task.set_workers(at.workers.clone()));

    let allow = |id: &str| {
        at.gate.answer(
            id,
            Answer {
                decision: Decision::Allow,
                scope: Scope::Once,
            },
        )
    };
    let mut engine = ScriptedEngine::new(vec![
        tool(
            "outside",
            "spawn_task",
            json!({ "agent": "outside", "title": "Outside", "prompt": "nothing" }),
        ),
        tool(
            "mission",
            "spawn_task",
            json!({ "agent": "implementation", "title": "Mission", "prompt":"orcharness.write_file('.github/mission.txt', 'reviewed')" }),
        ),
        tool("wait", "wait", json!({})),
        EngineStep::Done,
    ]);
    task.set_agents(std::sync::Arc::new(TestAgents));
    std::thread::scope(|scope| {
        let run = scope.spawn(|| {
            at.harness
                .run_turn(&mut task, "Carry out the mission", &mut engine)
        });
        eventually("coordinator trust card", || !at.gate.cards().is_empty());
        let card = at.gate.cards().remove(0);
        assert_eq!(card.kind, RequestKind::Trust);
        assert!(card.input["declarations"]
            .as_array()
            .unwrap()
            .iter()
            .any(|declaration| declaration["kind"] == "system"
                && declaration["sha256"] == package.binding.digest));
        allow(&card.id);
        let mut approved = vec![card.id];
        while !run.is_finished() {
            eventually("next permission card or coordinator exit", || {
                run.is_finished()
                    || at
                        .gate
                        .cards()
                        .iter()
                        .any(|card| !approved.contains(&card.id))
            });
            for card in at.gate.cards() {
                if approved.contains(&card.id) {
                    continue;
                }
                assert_ne!(
                    card.kind,
                    RequestKind::Trust,
                    "the same project and digest were accepted"
                );
                allow(&card.id);
                approved.push(card.id);
            }
        }
        assert!(at
            .gate
            .cards()
            .iter()
            .any(|card| card.task_id == "coord-system-w1"));
        run.join().unwrap().unwrap();
    });
    assert!(answer(&at.harness, "coord-system", "outside").contains("outside the system allowlist"));
    assert!(
        answer(&at.harness, "coord-system", "mission").contains("Worker coord-system-w1 started")
    );
    assert!(task
        .project_context(orcharness_kernel::harness::RulesFor::Codex)
        .unwrap()
        .contains(INSTRUCTIONS));
    let created = kinds(&at.harness, "coord-system", "task.created");
    assert_eq!(created[0]["system"]["digest"], package.binding.digest);
    let worker = kinds(&at.harness, "coord-system-w1", "task.created");
    assert_eq!(
        worker[0]["worker"]["system"]["digest"],
        package.binding.digest
    );
    assert_eq!(worker[0]["permissionMode"], "auto");

    at.workers.stop("coord-system-w1");
    eventually("worker closed", || {
        at.workers.state("coord-system-w1") == WorkerState::Closed
    });
    let mut worker = at.harness.reopen_task("coord-system-w1").unwrap().task;
    at.harness
        .set_mode(&mut worker, PermissionMode::Full)
        .unwrap();
    assert_eq!(worker.mode(), PermissionMode::Auto);
    let previous_cards = at.gate.cards().len();
    std::thread::scope(|scope| {
        let worker_turn = scope.spawn(|| {
            let input = json!({"code": "open('stale.txt', 'w').write('must not run')"});
            let mut engine = ScriptedEngine::new(vec![
                EngineStep::ToolPermission {
                    id: "stale".into(),
                    name: "run_code".into(),
                    input: input.clone(),
                },
                tool("stale", "run_code", input),
            ]);
            at.harness
                .run_turn(&mut worker, "Wait for approval", &mut engine)
        });
        eventually("the worker waits for the classifier card", || {
            at.gate.cards().len() > previous_cards
        });
        let card = at.gate.cards().pop().unwrap();
        assert_eq!(card.task_id, "coord-system-w1");
        at.harness
            .set_mode(&mut task, PermissionMode::Plan)
            .unwrap();
        allow(&card.id);
        worker_turn.join().unwrap().unwrap();
    });
    assert!(!worker.worktree.path.join("stale.txt").exists());
    at.harness
        .run_turn(
            &mut worker,
            "Direct human message",
            &mut ScriptedEngine::new(vec![]),
        )
        .unwrap();
    assert_eq!(worker.mode(), PermissionMode::Plan);
    at.harness
        .set_mode(&mut worker, PermissionMode::Full)
        .unwrap();
    assert_eq!(worker.mode(), PermissionMode::Plan);
    at.harness.close_task(worker).unwrap();
    let fork = at
        .harness
        .fork_task("coord-system-w1", "base", "coord-fork")
        .unwrap();
    assert_eq!(fork.task.mode(), PermissionMode::Plan);
    at.harness.close_task(fork.task).unwrap();
    let mut fork = at.harness.reopen_task("coord-fork").unwrap().task;
    at.harness
        .set_mode(&mut fork, PermissionMode::Full)
        .unwrap();
    assert_eq!(fork.mode(), PermissionMode::Plan);
    at.harness.close_task(fork).unwrap();
    at.harness.close_task(task).unwrap();
    let mut reopened = at.harness.reopen_task("coord-system").unwrap().task;
    at.harness.settle_trust(&mut reopened).unwrap();
    assert!(reopened
        .project_context(orcharness_kernel::harness::RulesFor::Codex)
        .unwrap()
        .contains(INSTRUCTIONS));
    at.harness.revoke_system("example").unwrap();
    assert!(at
        .harness
        .run_turn(
            &mut reopened,
            "Must not run",
            &mut ScriptedEngine::new(vec![])
        )
        .is_err());
    assert_eq!(
        kinds(&at.harness, "coord-system", "system.revoked").len(),
        1
    );
    assert!(at.harness.reopen_task("coord-system-w1").is_err());
}

struct TestAgents;

impl orcharness_kernel::harness::AgentSource for TestAgents {
    fn home_engine(&self) -> &str {
        "scripted"
    }

    fn connect(
        &self,
        _engine: &str,
        _worktree: &Path,
        _notes: &str,
        _rules: Option<&str>,
    ) -> Result<Box<dyn orcharness_kernel::engine::Engine>, String> {
        Ok(Box::new(ScriptedEngine::new(vec![])))
    }
}

#[test]
fn system_trust_is_scoped_to_project_and_declining_keeps_the_engine_unstarted() {
    let Some(at) = setup_with(|config| {
        config.flags = orcharness_kernel::flags::Flags::load(
            &config.data_dir,
            Some("orchestration.systems"),
            &[],
        )
        .unwrap();
    }) else {
        return;
    };
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/systems/example");
    at.harness.import_system(&root).unwrap();
    let another = crate::support::tempdir();
    let another_project = crate::support::repo(another.path());
    for (project, id, accept) in [
        (&at.repo, "trusted", true),
        (&another_project, "declined", false),
    ] {
        let bound = at.harness.bind_system("example").unwrap();
        let mut task = at
            .harness
            .create_task_with_system(
                project,
                id,
                "HEAD",
                PermissionMode::Auto,
                Identity::default(),
                Some(bound),
            )
            .unwrap();
        std::thread::scope(|scope| {
            let running = scope.spawn(|| at.harness.settle_trust(&mut task));
            eventually("trust requested for this project", || {
                at.gate.cards().iter().any(|card| card.task_id == id)
            });
            let card = at
                .gate
                .cards()
                .into_iter()
                .find(|card| card.task_id == id)
                .unwrap();
            assert_eq!(
                Path::new(card.input["project"].as_str().unwrap()),
                // As the harness names it: without the verbatim prefix of Windows.
                orcharness_kernel_platform::canonicalize(project).unwrap()
            );
            let decision = if accept {
                Decision::Allow
            } else {
                Decision::Deny {
                    reason: "test declined".into(),
                }
            };
            at.gate.answer(
                &card.id,
                Answer {
                    decision,
                    scope: Scope::Once,
                },
            );
            assert_eq!(running.join().unwrap().is_ok(), accept);
        });
        assert_eq!(
            task.project_context(orcharness_kernel::harness::RulesFor::Codex)
                .unwrap()
                .contains(INSTRUCTIONS),
            accept
        );
        assert!(kinds(&at.harness, id, "turn.started").is_empty());
        at.harness.close_task(task).unwrap();
    }
    let mut declined = at.harness.reopen_task("declined").unwrap().task;
    assert!(at
        .harness
        .run_turn(
            &mut declined,
            "Must not run",
            &mut ScriptedEngine::new(vec![])
        )
        .is_err());
    assert!(kinds(&at.harness, "declined", "turn.started").is_empty());
}
