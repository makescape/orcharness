//! The mail a turn carries around a stop, with the real Claude Code adapter and its fake
//! process (`crates/termorcharness-engine-claude/tests/fake_claude.py`): until Claude Code says
//! the provider took the prompt, a stop waits for that, as it always did: in these cases
//! mail stays pending when no prompt was sent, and is delivered once when this turn's
//! acceptance was journaled. Checked on the durable state after the task is reopened.
use crate::support::{repo, tempdir};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use termorcharness::claude::engine::ClaudeEngine;
use termorcharness::claude::ClaudeConfig;
use termorcharness::flags::Flags;
use termorcharness::permissions::{Decision, StaticApprover};
use termorcharness::{Harness, HarnessConfig, HarnessError, NullSink};

// The fake reads its scenario from this process's environment: one test at a time.
static SERIAL: Mutex<()> = Mutex::new(());

const FAKE: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/crates/termorcharness-engine-claude/tests/fake_claude.py"
);

/// What became of a turn's mail around its stop, read after the task is reopened.
struct AfterStop {
    /// The messages still pending.
    pending: usize,
    /// How long after the stop the turn ended.
    after: Duration,
    /// Whether the journal says the provider took this turn's prompt
    /// (`turn.prompt_accepted` of its turn): `mail.done` alone also clears the mail.
    accepted: bool,
}

/// Runs a turn of a task with one message in its mail on the fake Claude Code playing
/// `mode`, stopped `stop` after its start (or before it), then reopens the task. `None`
/// when the machine cannot run the fake (no sandbox, no Python).
fn mail_after_a_stop(mode: &str, stop: Option<Duration>) -> Option<AfterStop> {
    termorcharness::sandbox::testing::backend_or_skip()?;
    let python = termorcharness::kernel::find_python()?;
    let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let dir = tempdir();
    let repo = repo(dir.path());
    let mut config = ClaudeConfig::isolated(dir.path());
    config.program = vec![python.into(), FAKE.into()];
    config.request_timeout = Duration::from_secs(10);
    std::env::set_var("FAKE_LOG", dir.path().join("fake.log"));
    std::env::set_var("FAKE_SIGNED_IN", "1");
    std::env::set_var("FAKE_TURN", mode);
    // Its own lifetime: a stop that is never seen fails the test at 30 s, never hangs it.
    std::env::set_var("FAKE_LIFETIME", "30");
    std::env::set_var(
        "FAKE_CLAUDE_VERSION",
        termorcharness::claude::CLAUDE_VERSION,
    );
    let mut harness_config = HarnessConfig::new(dir.path().join("data"));
    harness_config.flags =
        Flags::load(&harness_config.data_dir, Some("orchestration.mail"), &[]).unwrap();
    let harness = Harness::open(
        harness_config,
        Arc::new(StaticApprover(Decision::Allow)),
        Arc::new(NullSink),
    )
    .unwrap();
    let mut task = harness.create_task(&repo, "claude-mail", "HEAD").unwrap();
    harness
        .journal()
        .append(
            "claude-mail",
            None,
            "mail.sent",
            serde_json::json!({
                "id": "m-1", "from": "coordinator", "to": "claude-mail", "kind": "message",
                "text": "Garde l'API compatible.", "tainted": false,
            }),
        )
        .unwrap();
    assert_eq!(harness.pending_mail("claude-mail").unwrap().len(), 1);
    let mut engine = ClaudeEngine::connect(config, Duration::from_secs(60)).unwrap();
    engine.set_cwd(task.worktree.path.clone());
    let control = task.turn_control();
    let stopper = match stop {
        Some(after) => std::thread::spawn(move || {
            std::thread::sleep(after);
            control.stop("le système d’orchestration a été révoqué");
            Instant::now()
        }),
        None => {
            control.stop("le système d’orchestration a été révoqué");
            std::thread::spawn(Instant::now)
        }
    };
    let ran = harness.run_turn(&mut task, "Travaille", &mut engine);
    let ended = Instant::now();
    let after = ended.saturating_duration_since(stopper.join().unwrap());
    assert!(matches!(ran, Err(HarnessError::Stopped(_))), "{ran:?}");
    harness.close_task(task).unwrap();
    let events = harness.journal().task_events("claude-mail").unwrap();
    let turn = events
        .iter()
        .rfind(|e| e.kind == "turn.started")
        .and_then(|e| e.turn);
    let accepted = events
        .iter()
        .any(|e| e.kind == "turn.prompt_accepted" && e.turn == turn);
    let reopened = harness.reopen_task("claude-mail").unwrap().task;
    let pending = harness.pending_mail("claude-mail").unwrap().len();
    harness.close_task(reopened).unwrap();
    Some(AfterStop {
        pending,
        after,
        accepted,
    })
}

/// Stopped before its prompt is sent: the mail stays pending for the next turn.
#[test]
fn a_stop_before_the_prompt_is_sent_leaves_its_mail_pending() {
    let Some(AfterStop {
        pending, accepted, ..
    }) = mail_after_a_stop("started_hang", None)
    else {
        return;
    };
    assert_eq!(pending, 1);
    assert!(!accepted);
}

/// Stopped after the prompt is sent, before Claude Code says the provider took it (1.5 s
/// late here): the stop waits for that frame, so the mail is delivered once, not again.
#[test]
fn a_stop_before_a_late_acceptance_waits_for_it_and_does_not_replay_the_mail() {
    let Some(AfterStop {
        pending,
        after,
        accepted,
    }) = mail_after_a_stop("late_start_hang", Some(Duration::from_millis(300)))
    else {
        return;
    };
    assert!(accepted, "the acceptance of this turn is not journaled");
    assert_eq!(pending, 0, "the mail Claude Code took is sent again");
    assert!(after >= Duration::from_millis(900), "{after:?}");
}

/// Stopped after the provider took the prompt, Claude Code then silent: the stop is seen
/// within `STOP_POLL` instead of the turn timeout, and the mail is delivered once.
#[test]
fn a_stop_after_acceptance_is_seen_within_a_second_and_delivers_the_mail_once() {
    let Some(AfterStop {
        pending,
        after,
        accepted,
    }) = mail_after_a_stop("started_hang", Some(Duration::from_millis(500)))
    else {
        return;
    };
    assert!(accepted, "the acceptance of this turn is not journaled");
    assert_eq!(pending, 0);
    // `STOP_POLL`, then Claude Code's interrupt answered by the fake.
    assert!(after < Duration::from_millis(1000 + 1500), "{after:?}");
}
