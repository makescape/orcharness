//! The relay after a refused turn: unhappy paths on the journal alone (a turn taken since,
//! an unconfirmed stop, the flag off, a file that does not read, a refusal that is not a
//! quota), then a real session of the scripted ACP agent refused for its weekly limit.
use super::relay::{self, Pending, Step, RELAYS_FILE};
use super::*;
use crate::accounts::UsageWindow;
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use termorcharness_core::flags::{write_file, Flag};
use termorcharness_core::refusal::Refusal;

const NOW: i64 = 1_800_000_000_000;
const RESET: i64 = NOW + 7_200_000;

fn host_with(flag: bool, policy: Option<&str>) -> (tempfile::TempDir, HarnessHost) {
    let dir = tempfile::tempdir().unwrap();
    if flag {
        write_file(dir.path(), Flag::QuotaFallback, Some(true)).unwrap();
    }
    if let Some(policy) = policy {
        std::fs::write(dir.path().join(POLICY_FILE), policy).unwrap();
    }
    let host = HarnessHost::open(dir.path().to_path_buf());
    (dir, host)
}

fn append(host: &HarnessHost, task: &str, turn: Option<u32>, kind: &str, payload: Value) {
    host.ready_ref()
        .unwrap()
        .harness
        .journal()
        .append(task, turn, kind, payload)
        .unwrap();
}

fn quota() -> Refusal {
    Refusal::Quota {
        limit: Some("seven_day".into()),
        resets_at_ms: Some(RESET),
    }
}

/// A Claude task closed after its turn 2 was refused with `refusal`.
fn refused_task(host: &HarnessHost, task: &str, refusal: &Refusal) {
    append(
        host,
        task,
        None,
        "task.created",
        json!({ "account": "default", "instance": "claude" }),
    );
    append(host, task, Some(1), "engine.claude.init", json!({}));
    append(host, task, Some(2), "turn.started", json!({}));
    append(
        host,
        task,
        Some(2),
        "turn.failed",
        json!({ "error": "refusé", "refusal": refusal.payload() }),
    );
    append(host, task, None, "task.closed", json!({}));
}

fn decisions(host: &HarnessHost, task: &str) -> Vec<Value> {
    host.ready_ref()
        .unwrap()
        .harness
        .journal()
        .task_events(task)
        .unwrap()
        .into_iter()
        .filter(|e| e.kind == "engine.claude.quota_fallback")
        .map(|e| e.payload)
        .collect()
}

fn ready(driver: &str, used: f64) -> Observed {
    Observed::Ready {
        driver: driver.into(),
        usage: Usage::Windows {
            windows: vec![UsageWindow {
                id: "seven_day".into(),
                limit: "seven_day".into(),
                minutes: Some(10_080),
                used: Some(used),
                resets_at_ms: Some(RESET),
            }],
            live: true,
        },
        subscription: None,
    }
}

fn observe<'a>(seen: &'a [(&'a str, Observed)]) -> impl FnMut(&InstanceId) -> Observed + 'a {
    move |id| {
        seen.iter()
            .find(|(known, _)| *known == id.as_str())
            .map_or(Observed::Unknown, |(_, o)| o.clone())
    }
}

fn tick(host: &HarnessHost, signaled: &[&str], now: i64, seen: &[(&str, Observed)]) {
    let signaled: BTreeSet<String> = signaled.iter().map(|t| (*t).to_owned()).collect();
    host.relay_tick(signaled, now, &mut observe(seen)).unwrap();
}

fn relays(dir: &tempfile::TempDir) -> BTreeMap<String, Pending> {
    relay::read(dir.path()).unwrap()
}

#[test]
fn only_the_last_failed_turn_with_no_turn_since_is_answered() {
    let (_dir, host) = host_with(true, None);
    refused_task(&host, "t-1", &quota());
    let events = host
        .ready_ref()
        .unwrap()
        .harness
        .journal()
        .task_events("t-1")
        .unwrap();
    let refused = relay::refused_turn(&events).unwrap();
    assert_eq!(refused.refusal, quota());
    assert_eq!(refused.turn, Some(2));
    assert!(!refused.unconfirmed);
    // A turn taken since (the user sent one): nothing to answer.
    append(&host, "t-1", Some(3), "turn.started", json!({}));
    let events = host
        .ready_ref()
        .unwrap()
        .harness
        .journal()
        .task_events("t-1")
        .unwrap();
    assert_eq!(relay::refused_turn(&events), None);
    // A failure without a refusal is no relay's.
    append(
        &host,
        "t-1",
        Some(3),
        "turn.failed",
        json!({ "error": "autre" }),
    );
    let events = host
        .ready_ref()
        .unwrap()
        .harness
        .journal()
        .task_events("t-1")
        .unwrap();
    assert_eq!(relay::refused_turn(&events), None);
}

/// A turn ended by a stop (the user's Stop, an interruption in line) is never relayed, even
/// with a refusal in its `turn.failed`.
#[test]
fn a_stopped_turn_is_never_relayed() {
    let (_dir, host) = host_with(true, None);
    append(
        &host,
        "t-stop",
        None,
        "task.created",
        json!({ "account": "default", "instance": "claude" }),
    );
    append(&host, "t-stop", Some(1), "turn.started", json!({}));
    append(
        &host,
        "t-stop",
        Some(1),
        "turn.failed",
        json!({
            "error": "tour arrêté avant sa fin : arrêté par l’utilisateur",
            "reason": "interrupted",
            "refusal": quota().payload(),
        }),
    );
    let events = host
        .ready_ref()
        .unwrap()
        .harness
        .journal()
        .task_events("t-stop")
        .unwrap();
    assert_eq!(relay::refused_turn(&events), None);
}

#[test]
fn the_refusal_wins_over_a_usage_reading_that_says_open() {
    // The account read says 20 %: the provider just refused the turn, so it is used up.
    let current = InstanceId::parse("claude").unwrap();
    let policy = PolicyRead::Policy(Policy::of(&[("claude", &["codex"])]));
    let seen = [
        ("claude", ready("claude", 20.0)),
        ("codex", ready("codex", 10.0)),
    ];
    let mut plain = observe(&seen);
    let before = decide(
        true,
        &policy,
        Standing {
            current: &current,
            home: None,
            busy: false,
            now_ms: NOW,
        },
        &mut plain,
    );
    assert!(!matches!(before.outcome, Outcome::Switch { .. }));
    let (_dir, host) = host_with(true, Some(r#"{"fallbacks": {"claude": []}}"#));
    refused_task(&host, "t-2", &quota());
    // The policy refuses any relay for `claude`: the task waits, journaled with its window.
    tick(&host, &["t-2"], NOW, &seen);
    let journaled = decisions(&host, "t-2");
    assert_eq!(journaled.len(), 1);
    assert_eq!(journaled[0]["decision"], "wait");
    assert_eq!(journaled[0]["window"]["limit"], "seven_day");
    assert_eq!(journaled[0]["window"]["used"], 100.0);
    assert!(
        journaled[0]["reason"]
            .as_str()
            .unwrap()
            .contains("refuse toute bascule"),
        "{}",
        journaled[0]["reason"]
    );
}

#[test]
fn with_no_relay_the_task_waits_until_the_reset_and_a_turn_taken_meanwhile_ends_it() {
    let (dir, host) = host_with(true, None);
    refused_task(&host, "t-3", &quota());
    let seen = [("claude", ready("claude", 100.0))];
    tick(&host, &["t-3"], NOW, &seen);
    let journaled = decisions(&host, "t-3");
    assert_eq!(journaled.len(), 1, "{journaled:?}");
    assert_eq!(journaled[0]["decision"], "wait");
    assert_eq!(journaled[0]["resetsAtMs"], RESET);
    assert_eq!(journaled[0]["dueMs"], RESET + relay::RESET_GRACE_MS);
    assert_eq!(journaled[0]["cause"]["refusal"]["kind"], "quota");
    let pending = relays(&dir)["t-3"].clone();
    assert_eq!(pending.due_ms, Some(RESET + relay::RESET_GRACE_MS));
    assert!(pending.failed_seq > 0);
    // Before its time: nothing more, nothing journaled again.
    tick(&host, &[], NOW + 60_000, &seen);
    tick(&host, &["t-3"], NOW + 120_000, &seen);
    assert_eq!(decisions(&host, "t-3").len(), 1);
    assert_eq!(relays(&dir)["t-3"], pending);
    // Refused again meanwhile (a turn sent by the user): looked at afresh at once.
    append(&host, "t-3", Some(3), "turn.started", json!({}));
    append(
        &host,
        "t-3",
        Some(3),
        "turn.failed",
        json!({ "error": "refusé", "refusal": quota().payload() }),
    );
    tick(&host, &["t-3"], NOW + 180_000, &seen);
    let journaled = decisions(&host, "t-3");
    assert_eq!(journaled.len(), 2, "{journaled:?}");
    assert_ne!(
        journaled[1]["cause"]["failedSeq"],
        journaled[0]["cause"]["failedSeq"]
    );
    assert_eq!(
        relays(&dir)["t-3"].failed_seq,
        journaled[1]["cause"]["failedSeq"].as_i64().unwrap()
    );
    // The user took a turn meanwhile: the wait is over without a resume.
    append(&host, "t-3", Some(4), "turn.started", json!({}));
    tick(&host, &[], RESET + relay::RESET_GRACE_MS, &seen);
    assert!(relays(&dir).is_empty());
    assert_eq!(decisions(&host, "t-3").len(), 2);
}

#[test]
fn an_unknown_reset_time_is_tried_again_after_an_hour() {
    assert_eq!(
        relay::due_after(None, NOW),
        NOW + relay::UNKNOWN_RESET_RETRY_MS
    );
    assert_eq!(
        relay::due_after(Some(NOW - 1), NOW),
        NOW + relay::UNKNOWN_RESET_RETRY_MS,
        "a reset already past is no reset time"
    );
    assert_eq!(
        relay::due_after(Some(RESET), NOW),
        RESET + relay::RESET_GRACE_MS
    );
}

#[test]
fn an_unconfirmed_stop_blocks_the_task_once_for_the_user() {
    let (dir, host) = host_with(true, Some(r#"{"fallbacks": {"claude": ["codex"]}}"#));
    refused_task(&host, "t-4", &quota());
    append(
        &host,
        "t-4",
        Some(2),
        "engine.execution_unconfirmed",
        json!({ "reason": "native server interruption was not confirmed" }),
    );
    let seen = [
        ("claude", ready("claude", 100.0)),
        ("codex", ready("codex", 0.0)),
    ];
    tick(&host, &["t-4"], NOW, &seen);
    tick(&host, &["t-4"], NOW + 1, &seen);
    let journaled = decisions(&host, "t-4");
    assert_eq!(journaled.len(), 1, "blocked once: {journaled:?}");
    assert_eq!(journaled[0]["decision"], "blocked");
    assert!(journaled[0]["reason"]
        .as_str()
        .unwrap()
        .contains("vérifie le worktree"));
    assert!(
        relays(&dir).is_empty(),
        "the user resumes it, not the relay"
    );
}

#[test]
fn a_spending_limit_or_the_flag_off_relays_nothing() {
    let (dir, host) = host_with(true, Some(r#"{"fallbacks": {"claude": ["codex"]}}"#));
    refused_task(&host, "t-5", &Refusal::SpendCap);
    let seen = [
        ("claude", ready("claude", 100.0)),
        ("codex", ready("codex", 0.0)),
    ];
    tick(&host, &["t-5"], NOW, &seen);
    assert!(decisions(&host, "t-5").is_empty());
    assert!(relays(&dir).is_empty());

    let (dir, host) = host_with(false, Some(r#"{"fallbacks": {"claude": ["codex"]}}"#));
    refused_task(&host, "t-6", &quota());
    assert_eq!(
        host.relay_step("t-6", &Pending::default(), NOW, &mut observe(&seen))
            .unwrap(),
        Step::Done
    );
    tick(&host, &["t-6"], NOW, &seen);
    assert!(decisions(&host, "t-6").is_empty());
    assert!(relays(&dir).is_empty());
}

#[test]
fn a_relays_file_that_does_not_read_is_kept_and_nothing_is_done() {
    let (dir, host) = host_with(true, None);
    refused_task(&host, "t-7", &quota());
    std::fs::write(dir.path().join(RELAYS_FILE), "{ pas du json").unwrap();
    let error = host
        .relay_tick(BTreeSet::from(["t-7".to_owned()]), NOW, &mut observe(&[]))
        .unwrap_err();
    assert!(error.contains(RELAYS_FILE), "{error}");
    assert_eq!(
        std::fs::read_to_string(dir.path().join(RELAYS_FILE)).unwrap(),
        "{ pas du json"
    );
    assert!(decisions(&host, "t-7").is_empty());
}

#[test]
fn a_worker_goes_on_only_on_a_relay_approved_with_its_route() {
    let (dir, host) = host_with(
        true,
        Some(r#"{"fallbacks": {"claude": ["claude-cli", "codex"]}}"#),
    );
    let task = "t-8";
    append(
        &host,
        task,
        None,
        "task.created",
        json!({ "account": "default", "instance": "claude",
            "worker": { "coordinator": "c-1", "title": "A", "relays": ["codex-perso"] } }),
    );
    append(&host, task, Some(1), "engine.claude.init", json!({}));
    append(&host, task, Some(2), "turn.started", json!({}));
    append(
        &host,
        task,
        Some(2),
        "turn.failed",
        json!({ "error": "refusé", "refusal": quota().payload() }),
    );
    append(&host, task, None, "task.closed", json!({}));
    // Both listed now, both open: neither was approved with the worker's route.
    let seen = [
        ("claude", ready("claude", 100.0)),
        ("claude-cli", ready("claude", 0.0)),
        ("codex", ready("codex", 0.0)),
    ];
    tick(&host, &[task], NOW, &seen);
    let journaled = decisions(&host, task);
    assert_eq!(journaled.len(), 1, "{journaled:?}");
    assert_eq!(journaled[0]["decision"], "wait");
    for skipped in journaled[0]["skipped"].as_array().unwrap() {
        assert!(
            skipped["reason"].as_str().unwrap().contains("non approuvé"),
            "{skipped}"
        );
    }
    assert_eq!(
        relays(&dir)[task].due_ms,
        Some(RESET + relay::RESET_GRACE_MS)
    );
}

#[cfg(unix)]
mod end_to_end {
    use super::*;
    use crate::engines;
    use crate::hub::TaskState;
    use std::path::{Path, PathBuf};
    use std::process::Command;
    use std::sync::Arc;
    use std::time::{Duration, Instant};
    use termorcharness_core::permissions::{Answer, Decision as CardDecision, Scope};

    const TASK: &str = "desk-relay-e2e";

    fn repository(dir: &Path) -> PathBuf {
        let repo = dir.join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        std::fs::write(repo.join("a.txt"), "a\n").unwrap();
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

    /// Until `done`, answering every card of the task.
    fn run_until(host: &HarnessHost, what: &str, mut done: impl FnMut() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(60);
        let approver = &host.ready_ref().unwrap().approver;
        while !done() {
            assert!(Instant::now() < deadline, "attendu en vain : {what}");
            for card in approver.waiting().into_iter().filter(|c| c.task_id == TASK) {
                let _ = host.answer(
                    &card.id,
                    Answer {
                        decision: CardDecision::Allow,
                        scope: Scope::Once,
                    },
                );
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    fn events(host: &HarnessHost) -> Vec<termorcharness_store::journal::Event> {
        host.ready_ref()
            .unwrap()
            .harness
            .journal()
            .task_events(TASK)
            .unwrap()
    }

    fn turn(consigne: &str) -> crate::attachments::Turn {
        crate::attachments::Turn::goal(consigne.into())
    }

    /// A session refused for its weekly limit after it wrote a file goes on, by itself,
    /// on the relay the policy lists: same task, same worktree, the file already there;
    /// the decision says why; a second look at the same refusal does nothing.
    #[test]
    fn a_refused_session_goes_on_on_its_relay_with_the_files_already_written() {
        if termorcharness_sandbox::testing::backend_or_skip().is_none() {
            return;
        }
        if termorcharness_kernel::find_python().is_none() {
            termorcharness_sandbox::testing::skip(
                "l’agent scripté est un script Python 3, introuvable ici",
            );
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("data");
        let repo = repository(dir.path());
        engines::unsandboxed(&data);
        write_file(&data, Flag::QuotaFallback, Some(true)).unwrap();
        std::fs::write(
            data.join(POLICY_FILE),
            r#"{"fallbacks": {"scripted": ["scripted-b"]}}"#,
        )
        .unwrap();
        std::fs::create_dir_all(data.join("acp/scripted-b")).unwrap();
        std::fs::write(
            data.join("providers.json"),
            json!({ "version": 1, "instances": { "scripted-b": {
                "driver": "scripted", "label": "B", "home": { "managed": "acp/scripted-b" },
                "auth": "agent-providers", "legacyAccount": "travail-b"
            } } })
            .to_string(),
        )
        .unwrap();
        // The account is used up for one turn: the agent's folder is shared by its
        // instances, so the refused turn consumes the mark and the relay's turn passes.
        std::fs::create_dir_all(data.join("acp/scripted")).unwrap();
        std::fs::write(data.join("acp/scripted/exhausted"), "").unwrap();
        let log = dir.path().join("agent.log");
        let scripted = engines::scripted("quota", &log);
        engines::name_for_this_thread(scripted);
        let host = HarnessHost::open(data.clone());
        assert!(host.quota_fallback_on());

        // A first turn, then closed: the task has a journal and an engine.
        {
            let harness = Arc::clone(&host.ready_ref().unwrap().harness);
            let mut task = harness.create_task(&repo, TASK, "HEAD").unwrap();
            let mut engine = engines::connect(
                engines::scripted("text", &dir.path().join("first.log")),
                &engines::EngineIdentity::default(),
                &data,
                &host.ready_ref().unwrap().flags,
                &task.worktree.path,
                None,
                None,
                false,
                false,
                false,
                None,
            )
            .unwrap();
            harness
                .run_turn(&mut task, "Prépare le travail", engine.as_mut())
                .unwrap();
            drop(engine);
            harness.close_task(task).unwrap();
        }

        // On the default instance, the turn writes half the work, then is refused.
        let view = host
            .resume(
                TASK.into(),
                scripted,
                None,
                None,
                turn("Écris la moitié"),
                false,
            )
            .unwrap();
        assert_eq!(view.instance, "scripted");
        run_until(&host, "le tour refusé", || {
            events(&host).iter().any(|e| e.kind == "turn.failed")
        });
        run_until(&host, "la session au repos", || {
            host.sessions()
                .unwrap()
                .get(TASK)
                .is_some_and(|s| s.view().state == TaskState::Idle)
        });
        let worktree = data.join("worktrees").join(TASK);
        assert!(
            worktree.join("partial.txt").exists(),
            "the refused turn wrote"
        );
        let failed = events(&host)
            .into_iter()
            .find(|e| e.kind == "turn.failed")
            .unwrap();
        assert_eq!(failed.payload["refusal"]["kind"], "quota");
        assert_eq!(failed.payload["refusal"]["limit"], "seven_day");

        // The session told the relay; its usage reads open, the refusal says otherwise.
        let signaled = host.ready_ref().unwrap().postman.relays().take();
        assert!(signaled.contains(TASK), "{signaled:?}");
        let seen = [
            ("scripted", ready("scripted", 30.0)),
            ("scripted-b", ready("scripted", 4.0)),
        ];
        let now = super::super::now_ms();
        host.relay_tick(signaled, now, &mut observe(&seen)).unwrap();
        run_until(&host, "le tour sur le relais", || {
            events(&host)
                .iter()
                .any(|e| e.kind == "turn.finished" && e.seq > failed.seq)
        });
        assert_eq!(
            std::fs::read_to_string(worktree.join("done.txt")).unwrap(),
            "moitié\nfin\n",
            "the relay went on from the file the refused turn wrote"
        );
        let all = events(&host);
        let switch = all
            .iter()
            .position(|e| {
                e.kind == "engine.scripted.quota_fallback" && e.payload["decision"] == "switch"
            })
            .expect("switch journaled");
        assert_eq!(all[switch].payload["to"], "scripted-b");
        assert_eq!(all[switch].payload["cause"]["failedSeq"], failed.seq);
        assert_eq!(all[switch].payload["cause"]["refusal"]["kind"], "quota");
        assert_eq!(all[switch + 1].kind, "task.engine_changed");
        assert_eq!(all[switch + 1].payload["toInstance"], "scripted-b");
        assert!(relay::read(&data).unwrap().is_empty());

        // The same refusal looked at again (a restart replaying the file): nothing.
        let mut replay = BTreeMap::new();
        replay.insert(
            TASK.to_owned(),
            Pending {
                failed_seq: failed.seq,
                due_ms: None,
            },
        );
        relay::write(&data, &replay).unwrap();
        host.relay_tick(BTreeSet::new(), now, &mut observe(&seen))
            .unwrap();
        let switches = events(&host)
            .iter()
            .filter(|e| {
                e.kind == "engine.scripted.quota_fallback" && e.payload["decision"] == "switch"
            })
            .count();
        assert_eq!(switches, 1);
        assert!(relay::read(&data).unwrap().is_empty());
        host.close(TASK).unwrap();
    }
}
