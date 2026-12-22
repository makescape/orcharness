//! The update through the host, on imaginary installs in temporary folders: a native
//! `claude` and a Homebrew keg whose scripts write the arguments they get. Nothing of
//! the user's installs is run.
use super::*;
use crate::attachments::Turn;
use crate::engines::{self, AccountId};
use orcharness_kernel_core::permissions::{Answer, Decision, Scope};
use std::sync::Arc;
use std::time::Instant;

fn script(path: &Path, body: &str) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    crate::executable_fixture::write(path, format!("#!/bin/sh\n{body}\n"), 0o755);
}

/// A program that prints the version in `state`, and whose `update` (or `brew upgrade`)
/// logs its arguments to `seen` and bumps it.
fn updatable(program: &Path, state: &Path, seen: &Path) {
    std::fs::write(state, "2.1.0").unwrap();
    script(
        program,
        &format!(
            "if [ \"$1\" = --version ]; then echo \"$(cat '{state}') (Claude Code)\"; exit 0; fi\n\
             echo \"$@\" >> '{seen}'\necho 2.1.1 > '{state}'\necho 'Updated to 2.1.1'",
            state = state.display(),
            seen = seen.display()
        ),
    );
}

fn claude() -> EngineChoice {
    EngineChoice::parse("claude").unwrap()
}

#[test]
fn a_native_claude_updates_itself_and_its_version_is_read_again() {
    let dir = tempfile::tempdir().unwrap();
    let host = HarnessHost::open(dir.path().join("data"));
    let program = dir.path().join("home/.local/bin/claude");
    let (state, seen) = (dir.path().join("state"), dir.path().join("seen"));
    updatable(&program, &state, &seen);

    let view = host
        .engine_update_view(claude(), Some(&program), Some("2.1.0"))
        .unwrap();
    assert_eq!(
        serde_json::to_value(&view.owner).unwrap()["installer"],
        "claude"
    );
    assert!(view.can_update && !view.updating && view.manual_command.is_none());
    assert_eq!(view.update_command.as_deref(), Some("claude update"));

    let outcome = host.update_engine_at(claude(), &program, false).unwrap();
    assert_eq!(
        outcome,
        UpdateOutcome {
            ok: true,
            before: Some("2.1.0".into()),
            after: Some("2.1.1".into()),
            output: "Updated to 2.1.1".into(),
            error: None,
        }
    );
    assert_eq!(std::fs::read_to_string(&seen).unwrap(), "update\n");
    assert!(!host.ready_ref().unwrap().updates.updating("claude"));
}

/// The update a window or a phone starts runs in the background: the call returns while it
/// works, a second one is refused meanwhile, and the view keeps what it did.
#[test]
fn an_update_started_runs_in_the_background_and_the_view_keeps_its_outcome() {
    let dir = tempfile::tempdir().unwrap();
    let host = HarnessHost::open(dir.path().join("data"));
    let program = dir.path().join("home/.local/bin/claude");
    let (state, seen) = (dir.path().join("state"), dir.path().join("seen"));
    std::fs::write(&state, "2.1.0").unwrap();
    script(
        &program,
        &format!(
            "if [ \"$1\" = --version ]; then echo \"$(cat '{state}') (Claude Code)\"; exit 0; fi\n\
             sleep 1\necho \"$@\" >> '{seen}'\necho 2.1.1 > '{state}'\necho done",
            state = state.display(),
            seen = seen.display()
        ),
    );
    host.start_update_at(claude(), &program, false, UPDATE_TIMEOUT)
        .unwrap();
    let updates = Arc::clone(&host.ready_ref().unwrap().updates);
    assert!(updates.updating("claude") && updates.last("claude").is_none());
    let again = host.start_update_at(claude(), &program, false, UPDATE_TIMEOUT);
    assert!(again.unwrap_err().contains("already running"));
    let deadline = Instant::now() + Duration::from_secs(30);
    while updates.updating("claude") {
        assert!(Instant::now() < deadline, "the update does not end");
        std::thread::sleep(Duration::from_millis(50));
    }
    let last = updates.last("claude").unwrap();
    assert!(last.ok, "{last:?}");
    assert_eq!(
        (last.before.as_deref(), last.after.as_deref()),
        (Some("2.1.0"), Some("2.1.1"))
    );
    let view = host
        .engine_update_view(claude(), Some(&program), Some("2.1.1"))
        .unwrap();
    assert_eq!(view.last, Some(last));
    assert!(!view.updating);
}

#[test]
fn orcharness_kernel_s_copy_and_an_unproven_install_are_never_updated() {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    let host = HarnessHost::open(data.clone());
    let seen = dir.path().join("seen");
    let codex = EngineChoice::parse("codex").unwrap();
    let copy = data.join("runtime/codex/0.164.0-x/bin/codex");
    updatable(&copy, &dir.path().join("state"), &seen);
    let refused = host.update_engine_at(codex, &copy, false).unwrap_err();
    assert!(
        refused.contains("follows the version of orcharness"),
        "{refused}"
    );
    let view = host
        .engine_update_view(codex, Some(&copy), Some("0.164.0"))
        .unwrap();
    assert_eq!(
        serde_json::to_value(&view.owner).unwrap()["kind"],
        "orcharness"
    );
    assert!(!view.can_update && view.latest_version.is_none());
    assert_eq!(view.status, Advisory::Unknown);

    let elsewhere = dir.path().join("bin/codex");
    updatable(&elsewhere, &dir.path().join("state2"), &seen);
    let refused = host.update_engine_at(codex, &elsewhere, false).unwrap_err();
    assert!(refused.contains("nothing says who installed"), "{refused}");
    assert!(!seen.exists(), "nothing was run");

    let gone = host
        .engine_update_view(codex, Some(&dir.path().join("absent")), None)
        .unwrap();
    assert_eq!(gone.owner, Owner::Missing);
}

/// A Homebrew keg of a test engine, with the `brew` of its prefix: `--prefix` names it,
/// `upgrade` logs its arguments.
fn keg(dir: &Path, engine: &str, seen: &Path) -> PathBuf {
    let prefix = dir.join("homebrew");
    let program = prefix.join(format!("Cellar/{engine}/1.0.0/bin/{engine}"));
    updatable(&program, &dir.join("state"), seen);
    script(
        &prefix.join("bin/brew"),
        &format!(
            "if [ \"$1\" = --prefix ]; then echo '{prefix}'; exit 0; fi\necho \"$@\" >> '{seen}'",
            prefix = prefix.display(),
            seen = seen.display()
        ),
    );
    program
}

fn wait_for(what: &str, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(60);
    while !done() {
        assert!(Instant::now() < deadline, "{what} did not happen");
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// While a turn of the engine works, its update is refused; while it updates, no turn of
/// it starts.
#[test]
fn an_update_waits_for_the_turns_of_its_engine_and_the_turns_for_it() {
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
    engines::unsandboxed(&data);
    let host = HarnessHost::open(data);
    // Its turn waits on a card: it works until the card is answered.
    let scripted = engines::scripted("protected", &dir.path().join("agent.log"));
    let seen = dir.path().join("seen");
    let program = keg(dir.path(), scripted.id(), &seen);
    let repo = dir.path().join("repo");
    // The project has the folder: writing in it takes that card.
    std::fs::create_dir_all(repo.join(".github")).unwrap();
    let turn = || Turn {
        runtime: None,
        review: None,
        request_review: false,
        unattended: false,
        attended: false,
        output_schema: None,
        limits: Default::default(),
        consigne: "Compute".into(),
        attachments: Vec::new(),
        images: Vec::new(),
        model: None,
        permission_mode: None,
    };
    let placement = crate::workspace::Placement::Folder;
    let task = "desk-maint-1";
    host.start(
        task.into(),
        &repo,
        scripted,
        AccountId::default(),
        None,
        placement,
        Default::default(),
        turn(),
        false,
    )
    .unwrap();
    let approver = Arc::clone(&host.ready_ref().unwrap().approver);
    let waiting = || {
        approver
            .waiting()
            .into_iter()
            .filter(|card| card.task_id == task)
            .collect::<Vec<_>>()
    };
    wait_for("a card of the turn", || !waiting().is_empty());
    let refused = host
        .update_engine_at(scripted, &program, false)
        .unwrap_err();
    assert!(refused.contains("session(s) of"), "{refused}");
    assert!(!seen.exists());
    wait_for("the end of the turn", || {
        for card in waiting() {
            let allow = Answer {
                decision: Decision::Allow,
                scope: Scope::Once,
            };
            let _ = host.answer(&card.id, allow);
        }
        host.sessions().unwrap()[task].view().state == TaskState::Idle
    });

    // Idle: the update runs, through the Homebrew of its prefix.
    let outcome = host.update_engine_at(scripted, &program, false).unwrap();
    assert!(outcome.ok, "{outcome:?}");
    // `brew info` reads the last version before; `brew upgrade` runs once.
    let upgrades: Vec<_> = std::fs::read_to_string(&seen)
        .unwrap()
        .lines()
        .filter(|line| !line.starts_with("info "))
        .map(str::to_owned)
        .collect();
    assert_eq!(upgrades, [format!("upgrade {}", scripted.id())]);
    // While it updates, neither a message nor a new session of this engine starts, and
    // the same tool does not run twice.
    let ready = host.ready_ref().unwrap();
    let held = ready.updates.begin("homebrew", scripted.id()).unwrap();
    let refused = host.send(task, turn()).unwrap_err();
    assert!(refused.contains("is being updated"), "{refused}");
    let refused = host
        .start(
            "desk-maint-2".into(),
            &repo,
            scripted,
            AccountId::default(),
            None,
            placement,
            Default::default(),
            turn(),
            false,
        )
        .unwrap_err();
    assert!(refused.contains("is being updated"), "{refused}");
    let refused = host
        .update_engine_at(scripted, &program, false)
        .unwrap_err();
    assert!(refused.contains("already running"), "{refused}");
    let view = host
        .engine_update_view(scripted, Some(&program), Some("1.0.0"))
        .unwrap();
    assert!(view.updating && view.can_update);
    // Another engine, by another tool, goes on.
    let claude_program = dir.path().join("claude-home/.local/bin/claude");
    updatable(
        &claude_program,
        &dir.path().join("cstate"),
        &dir.path().join("cseen"),
    );
    assert!(
        host.update_engine_at(claude(), &claude_program, false)
            .unwrap()
            .ok
    );
    drop(held);
    host.close(task).unwrap();
}

/// DEV-ESC-99: a supported Codex of Homebrew, whose `brew upgrade` takes no version and
/// whose last version is unknown here. orcharness would no longer take it afterwards, with no
/// copy to fall back on: the view says so before the click, and the host refuses the
/// update until it is confirmed.
#[test]
fn an_update_out_of_orcharness_kernel_s_reach_is_said_and_refused_unconfirmed() {
    let dir = tempfile::tempdir().unwrap();
    let host = HarnessHost::open(dir.path().join("data"));
    let codex = EngineChoice::parse("codex").unwrap();
    let seen = dir.path().join("seen");
    let program = keg(dir.path(), "codex", &seen);
    let supported = orcharness_kernel_engine_codex::CODEX_VERSION;
    std::fs::write(dir.path().join("state"), supported).unwrap();

    let view = host
        .engine_update_view(codex, Some(&program), Some(supported))
        .unwrap();
    assert_eq!(
        serde_json::to_value(&view.owner).unwrap()["kind"],
        "homebrew"
    );
    assert!(view.can_update && view.blocked.is_none());
    assert!(view.target.confirm && !view.target.pinned);
    assert_eq!(view.target.afterwards, Afterwards::Nothing);
    let note = view.target.note.clone().unwrap();
    assert!(
        note.contains("will no longer be able to run Codex"),
        "{note}"
    );
    // The window reads it under `update.target`.
    let json = serde_json::to_value(&view).unwrap();
    assert_eq!(json["target"]["afterwards"], "nothing");
    assert_eq!(json["target"]["confirm"], true);

    let refused = host.update_engine_at(codex, &program, false).unwrap_err();
    assert_eq!(refused, note);
    let upgraded = || {
        std::fs::read_to_string(&seen)
            .unwrap_or_default()
            .lines()
            .any(|line| line.starts_with("upgrade"))
    };
    assert!(!upgraded(), "nothing was run");
    // The lock is let go: the confirmed update runs.
    assert!(!host.ready_ref().unwrap().updates.updating("codex"));

    let outcome = host.update_engine_at(codex, &program, true).unwrap();
    assert!(outcome.ok, "{outcome:?}");
    assert!(upgraded());
}

#[test]
fn the_rpc_names_the_engine_and_refuses_an_unknown_one() {
    let dir = tempfile::tempdir().unwrap();
    let host = HarnessHost::open(dir.path().to_path_buf());
    let refused = crate::rpc::dispatch(
        &host,
        "harness_engine_update",
        serde_json::json!({ "engine": "api" }),
    )
    .unwrap_err();
    assert!(refused.contains("not plugged"), "{refused}");
    let refused =
        crate::rpc::dispatch(&host, "harness_engine_update", serde_json::json!({})).unwrap_err();
    assert!(refused.contains("invalid parameters"), "{refused}");
    assert!(crate::daemon::STARTS_WORK.contains(&"harness_engine_update"));
}

/// The owners of this machine's engines, read without updating anything (`--version`,
/// `brew --prefix`, `brew info`), no network in a test:
/// `cargo test -p orcharness-kernel-host the_owners_of_this_machine -- --ignored --nocapture`.
#[test]
#[ignore = "reads the installs of this machine"]
fn the_owners_of_this_machine() {
    let dir = tempfile::tempdir().unwrap();
    let host = HarnessHost::open(dir.path().to_path_buf());
    for id in crate::engines::ENGINE_IDS.iter() {
        let engine = EngineChoice::parse(id).unwrap();
        let program = machine_program(engine);
        let view = host
            .engine_update_view(engine, program.as_deref(), None)
            .unwrap();
        println!(
            "{id}: {program:?} {}",
            serde_json::to_string(&view).unwrap()
        );
    }
}
