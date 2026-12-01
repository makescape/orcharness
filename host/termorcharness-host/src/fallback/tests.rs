//! Unhappy paths first: a policy that does not read, an instance it names that is gone,
//! a cycle, unknown usage, no fallback available, a window reopened, the flag off, and a
//! restart with an exhaustion recorded in the journal.
use super::policy::parse;
use super::*;
use crate::accounts::UsageWindow;
use crate::providers::InstanceId;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use termorcharness_core::flags::{write_file, Flag};

const NOW: i64 = 1_800_000_000_000;

fn id(s: &str) -> InstanceId {
    InstanceId::parse(s).unwrap()
}

fn window(limit: &str, used: Option<f64>, resets_at_ms: Option<i64>) -> UsageWindow {
    UsageWindow {
        id: limit.into(),
        limit: limit.into(),
        minutes: Some(300),
        used,
        resets_at_ms,
    }
}

fn ready(driver: &str, used: f64) -> Observed {
    Observed::Ready {
        driver: driver.into(),
        subscription: None,
        usage: Usage::Windows {
            windows: vec![window("five_hour", Some(used), Some(NOW + 3_600_000))],
            live: true,
        },
    }
}

fn unknown_usage(driver: &str) -> Observed {
    Observed::Ready {
        driver: driver.into(),
        subscription: None,
        usage: Usage::Unknown("Claude Code ne donne pas les quotas de ce compte".into()),
    }
}

/// Observations by instance; any other instance asked is unknown. Counts the reads.
struct World {
    seen: BTreeMap<String, Observed>,
    reads: Vec<String>,
}

impl World {
    fn new(seen: &[(&str, Observed)]) -> Self {
        Self {
            seen: seen
                .iter()
                .map(|(id, o)| ((*id).to_owned(), o.clone()))
                .collect(),
            reads: Vec::new(),
        }
    }

    fn observe(&mut self, id: &InstanceId) -> Observed {
        self.reads.push(id.to_string());
        self.seen
            .get(id.as_str())
            .cloned()
            .unwrap_or(Observed::Unknown)
    }
}

fn run(policy: &PolicyRead, current: &str, home: Option<&str>, world: &mut World) -> Decision {
    let current = id(current);
    let home = home.map(id);
    decide(
        true,
        policy,
        Standing {
            current: &current,
            home: home.as_ref(),
            busy: false,
            now_ms: NOW,
        },
        &mut |i| world.observe(i),
    )
}

fn policy(lists: &[(&str, &[&str])]) -> PolicyRead {
    PolicyRead::Policy(Policy::of(lists))
}

fn switched_to(decision: &Decision) -> Option<&str> {
    match &decision.outcome {
        Outcome::Switch { to, .. } => Some(to.as_str()),
        _ => None,
    }
}

// --- Policy file ---------------------------------------------------------------------

#[test]
fn a_malformed_policy_is_refused_whole_with_its_reason() {
    for (bad, why) in [
        ("{", "EOF"),
        (r#"{"fallbacks": {"claude": "codex"}}"#, "sequence"),
        (r#"{"fallbacks": {}, "extra": 1}"#, "unknown field"),
        (r#"{"fallbacks": {"Claude": ["codex"]}}"#, "invalide"),
        (
            r#"{"fallbacks": {"claude": ["codex", "codex"]}}"#,
            "deux fois",
        ),
        (r#"{"fallbacks": {"claude": ["claude"]}}"#, "lui-même"),
        (
            r#"{"fallbacks": {"claude": ["a","b","c","d","e","f","g","h","i"]}}"#,
            "au plus",
        ),
    ] {
        let error = parse(bad.as_bytes()).unwrap_err();
        assert!(error.contains(why), "{bad}: {error}");
    }
    // Read from the data dir: the feature is off and says why, never a half policy.
    let dir = tempfile::tempdir().unwrap();
    assert_eq!(policy::read(dir.path()), PolicyRead::Absent);
    std::fs::write(dir.path().join(POLICY_FILE), "{ not json").unwrap();
    let PolicyRead::Unreadable(reason) = policy::read(dir.path()) else {
        panic!("a broken file must not apply");
    };
    assert!(
        reason.contains(POLICY_FILE) && reason.contains("aucune bascule"),
        "{reason}"
    );
    // The decision says so, reading no usage at all.
    let mut world = World::new(&[("claude", ready("claude", 100.0))]);
    let decision = run(&policy::read(dir.path()), "claude", None, &mut world);
    assert!(matches!(decision.outcome, Outcome::PolicyUnreadable(_)));
    assert!(decision.journaled());
    assert!(world.reads.is_empty());
    assert_eq!(decision.payload()["decision"], "off");
}

#[test]
fn a_policy_change_applies_at_the_next_read_without_restart() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join(POLICY_FILE);
    std::fs::write(&file, r#"{"fallbacks": {"claude": ["codex"]}}"#).unwrap();
    assert_eq!(policy::read(dir.path()), policy(&[("claude", &["codex"])]));
    std::fs::write(&file, r#"{"fallbacks": {"claude": []}}"#).unwrap();
    assert_eq!(policy::read(dir.path()), policy(&[("claude", &[])]));
}

// --- Decision -------------------------------------------------------------------------

#[test]
fn the_flag_off_decides_nothing_and_reads_nothing() {
    let mut world = World::new(&[
        ("claude", ready("claude", 100.0)),
        ("codex", ready("codex", 5.0)),
    ]);
    let current = id("claude");
    let decision = decide(
        false,
        &policy(&[("claude", &["codex"])]),
        Standing {
            current: &current,
            home: None,
            busy: false,
            now_ms: NOW,
        },
        &mut |i| world.observe(i),
    );
    assert_eq!(decision.outcome, Outcome::Untouched);
    assert!(!decision.journaled());
    assert!(world.reads.is_empty());
}

#[test]
fn nothing_switches_during_a_turn() {
    let mut world = World::new(&[
        ("claude", ready("claude", 100.0)),
        ("codex", ready("codex", 5.0)),
    ]);
    let current = id("claude");
    let decision = decide(
        true,
        &policy(&[("claude", &["codex"])]),
        Standing {
            current: &current,
            home: None,
            busy: true,
            now_ms: NOW,
        },
        &mut |i| world.observe(i),
    );
    assert_eq!(decision.outcome, Outcome::Busy);
    assert!(world.reads.is_empty());
}

#[test]
fn unknown_usage_is_never_zero_and_decides_nothing() {
    // The task's own usage unread: no fallback on a missing reading, said in the journal.
    let mut world = World::new(&[
        ("claude", unknown_usage("claude")),
        ("codex", ready("codex", 5.0)),
    ]);
    let decision = run(
        &policy(&[("claude", &["codex"])]),
        "claude",
        None,
        &mut world,
    );
    let Outcome::Stay(reason) = &decision.outcome else {
        panic!("{decision:?}");
    };
    assert!(reason.contains("inconnu"), "{reason}");
    assert_eq!(world.reads, ["claude"], "no fallback read for nothing");
    // Windows without a percentage are not a reading either.
    let mut world = World::new(&[(
        "claude",
        Observed::Ready {
            driver: "claude".into(),
            subscription: None,
            usage: Usage::Windows {
                windows: vec![window("five_hour", None, None)],
                live: false,
            },
        },
    )]);
    let decision = run(
        &policy(&[("claude", &["codex"])]),
        "claude",
        None,
        &mut world,
    );
    assert!(matches!(decision.outcome, Outcome::Stay(_)), "{decision:?}");
    // A fallback whose usage is unknown is never taken for open.
    let mut world = World::new(&[
        ("claude", ready("claude", 100.0)),
        ("codex", unknown_usage("codex")),
    ]);
    let decision = run(
        &policy(&[("claude", &["codex"])]),
        "claude",
        None,
        &mut world,
    );
    assert_eq!(switched_to(&decision), None);
    assert!(decision.skipped[0].reason.contains("usage inconnu"));
}

#[test]
fn an_instance_the_policy_names_but_this_machine_lacks_is_skipped_not_fatal() {
    let mut world = World::new(&[
        ("claude", ready("claude", 100.0)),
        ("codex", ready("codex", 10.0)),
    ]);
    let decision = run(
        &policy(&[("claude", &["claude-supprimee", "codex"])]),
        "claude",
        None,
        &mut world,
    );
    assert_eq!(switched_to(&decision), Some("codex"));
    assert_eq!(decision.skipped.len(), 1);
    assert_eq!(decision.skipped[0].instance.as_str(), "claude-supprimee");
    assert!(decision.skipped[0].reason.contains("inconnue"));
    let payload = decision.payload();
    assert_eq!(payload["decision"], "switch");
    assert_eq!(payload["from"], "claude");
    assert_eq!(payload["to"], "codex");
    assert_eq!(payload["home"], "claude");
    assert_eq!(payload["window"]["limit"], "five_hour");
    assert_eq!(payload["window"]["used"], 100.0);
}

#[test]
fn signed_out_disabled_or_programless_fallbacks_are_skipped_with_their_reason() {
    let mut world = World::new(&[
        ("claude", ready("claude", 100.0)),
        ("claude-travail-1", Observed::SignedOut),
        ("codex", Observed::ProgramMissing),
        ("claude-cle", Observed::Disabled),
        (
            "opencode",
            Observed::Unavailable("serveur injoignable".into()),
        ),
        ("claude-perso-2", ready("claude", 100.0)),
    ]);
    let decision = run(
        &policy(&[(
            "claude",
            &[
                "claude-travail-1",
                "codex",
                "claude-cle",
                "opencode",
                "claude-perso-2",
            ],
        )]),
        "claude",
        None,
        &mut world,
    );
    let Outcome::Stay(reason) = &decision.outcome else {
        panic!("{decision:?}");
    };
    assert!(reason.contains("aucune instance de secours"), "{reason}");
    let reasons: Vec<&str> = decision.skipped.iter().map(|s| s.reason.as_str()).collect();
    assert_eq!(reasons.len(), 5);
    assert!(reasons[0].contains("déconnectée"));
    assert!(reasons[1].contains("programme"));
    assert!(reasons[2].contains("désactivée"));
    assert!(reasons[3].contains("serveur injoignable"));
    assert!(reasons[4].contains("épuisé"));
    assert_eq!(decision.payload()["decision"], "stay");
    assert!(
        decision.window.is_some(),
        "the exhausted window is journaled"
    );
}

#[test]
fn never_onto_an_instance_the_policy_does_not_list_and_a_refusal_stays_one() {
    // Ready, open, but not listed: never chosen.
    let mut world = World::new(&[
        ("claude", ready("claude", 100.0)),
        ("codex", ready("codex", 0.0)),
    ]);
    let decision = run(&policy(&[("claude", &[])]), "claude", None, &mut world);
    let Outcome::Stay(reason) = &decision.outcome else {
        panic!("{decision:?}");
    };
    assert!(reason.contains("refuse"), "{reason}");
    assert_eq!(world.reads, ["claude"]);
    // Nothing said of the instance: untouched, not even read.
    let mut world = World::new(&[("claude", ready("claude", 100.0))]);
    let decision = run(
        &policy(&[("codex", &["claude"])]),
        "claude",
        None,
        &mut world,
    );
    assert_eq!(decision.outcome, Outcome::Untouched);
    assert!(world.reads.is_empty());
    // No file at all: the same.
    let decision = run(&PolicyRead::Absent, "claude", None, &mut world);
    assert_eq!(decision.outcome, Outcome::Untouched);
}

#[test]
fn an_open_window_or_an_api_key_instance_is_used_and_a_past_reset_is_open() {
    // Exhausted at 100 % but reset already passed: open again, nothing to do.
    let mut world = World::new(&[(
        "claude",
        Observed::Ready {
            driver: "claude".into(),
            subscription: None,
            usage: Usage::Windows {
                windows: vec![window("five_hour", Some(100.0), Some(NOW - 1))],
                live: true,
            },
        },
    )]);
    let decision = run(
        &policy(&[("claude", &["codex"])]),
        "claude",
        None,
        &mut world,
    );
    assert_eq!(decision.outcome, Outcome::Untouched);
    // A fallback billed to the API has no window to exhaust.
    let mut world = World::new(&[
        ("claude", ready("claude", 100.0)),
        (
            "claude-cle",
            Observed::Ready {
                driver: "claude".into(),
                subscription: None,
                usage: Usage::NoQuota,
            },
        ),
    ]);
    let decision = run(
        &policy(&[("claude", &["claude-cle"])]),
        "claude",
        None,
        &mut world,
    );
    assert_eq!(switched_to(&decision), Some("claude-cle"));
}

#[test]
fn another_sign_in_to_the_same_subscription_is_no_fallback() {
    let signed = |driver: &str, used: f64, subscription: &str| Observed::Ready {
        driver: driver.into(),
        usage: Usage::Windows {
            windows: vec![window("seven_day", Some(used), Some(NOW + 3_600_000))],
            live: true,
        },
        subscription: Some(subscription.into()),
    };
    let mut world = World::new(&[
        ("claude", signed("claude", 100.0, "claude:a@x.fr:org")),
        ("claude-cli", signed("claude", 10.0, "claude:a@x.fr:org")),
        ("codex", signed("codex", 30.0, "codex:a@x.fr:")),
    ]);
    let decision = run(
        &policy(&[("claude", &["claude-cli", "codex"])]),
        "claude",
        None,
        &mut world,
    );
    assert_eq!(switched_to(&decision), Some("codex"));
    assert_eq!(decision.skipped[0].instance.as_str(), "claude-cli");
    assert!(
        decision.skipped[0].reason.contains("même abonnement"),
        "{}",
        decision.skipped[0].reason
    );
}

#[test]
fn a_cycle_never_turns_round() {
    let cycle = policy(&[("claude", &["codex"]), ("codex", &["claude"])]);
    // Both exhausted: no switch, each read once.
    let mut world = World::new(&[
        ("claude", ready("claude", 100.0)),
        ("codex", ready("codex", 100.0)),
    ]);
    let decision = run(&cycle, "claude", None, &mut world);
    assert_eq!(switched_to(&decision), None);
    assert_eq!(world.reads, ["claude", "codex"]);
    // On codex, fallen from claude, codex exhausted too and claude still: it stays, and
    // claude is read once though it is both the home and codex's fallback.
    let mut world = World::new(&[
        ("claude", ready("claude", 100.0)),
        ("codex", ready("codex", 100.0)),
    ]);
    let decision = run(&cycle, "codex", Some("claude"), &mut world);
    assert_eq!(switched_to(&decision), None);
    assert_eq!(world.reads, ["claude", "codex"]);
    assert_eq!(
        decision.home.as_ref().map(InstanceId::as_str),
        Some("claude")
    );
    // One switch per dispatch: claude → codex, then nothing until codex itself is exhausted.
    let mut world = World::new(&[
        ("claude", ready("claude", 100.0)),
        ("codex", ready("codex", 20.0)),
    ]);
    let first = run(&cycle, "claude", None, &mut world);
    assert_eq!(switched_to(&first), Some("codex"));
    let second = run(&cycle, "codex", Some("claude"), &mut world);
    let Outcome::Stay(reason) = &second.outcome else {
        panic!("{second:?}");
    };
    assert!(
        reason.contains("reste sur l'instance de secours"),
        "{reason}"
    );
}

#[test]
fn a_reopened_window_brings_the_task_back_home() {
    let lists = policy(&[("claude", &["claude-travail-1"])]);
    let mut world = World::new(&[
        ("claude", ready("claude", 40.0)),
        ("claude-travail-1", ready("claude", 10.0)),
    ]);
    let decision = run(&lists, "claude-travail-1", Some("claude"), &mut world);
    assert_eq!(
        decision.outcome,
        Outcome::Switch {
            to: id("claude"),
            driver: "claude".into(),
            back: true
        }
    );
    assert_eq!(decision.home, None);
    assert_eq!(decision.payload()["decision"], "return");
    assert_eq!(world.reads, ["claude"]);
    // Home's usage unknown: it stays where it runs, and says why.
    let mut world = World::new(&[
        ("claude", unknown_usage("claude")),
        ("claude-travail-1", ready("claude", 10.0)),
    ]);
    let decision = run(&lists, "claude-travail-1", Some("claude"), &mut world);
    let Outcome::Stay(reason) = &decision.outcome else {
        panic!("{decision:?}");
    };
    assert!(reason.contains("inconnu"), "{reason}");
}

#[test]
fn an_account_read_becomes_an_observation() {
    let view = InstanceView {
        id: id("claude"),
        driver: "claude".into(),
        label: None,
        auth: crate::providers::AuthMethod::Subscription,
        borrowed: false,
        default: true,
        availability: crate::providers::Availability::Ready,
        created_at_ms: None,
        legacy_account: None,
        duplicate_of: None,
        endpoint: None,
        base_url: None,
    };
    let mut account = crate::accounts::AccountView::failed("claude", String::new());
    assert_eq!(observed_from(&view, &account), Observed::SignedOut);
    account.error = Some("auth status a échoué".into());
    assert!(matches!(
        observed_from(&view, &account),
        Observed::Unavailable(_)
    ));
    account.connected = true;
    // Signed in, no window read: unknown, with the provider's reason.
    let Observed::Ready { usage, .. } = observed_from(&view, &account) else {
        panic!();
    };
    assert_eq!(usage, Usage::Unknown("auth status a échoué".into()));
    account.windows = vec![window("five_hour", Some(100.0), None)];
    assert!(matches!(
        observed_from(&view, &account),
        Observed::Ready {
            usage: Usage::Windows { .. },
            ..
        }
    ));
    account.runtime.state = "missing";
    assert_eq!(observed_from(&view, &account), Observed::ProgramMissing);
}

// --- Host edge: journal, flag, restart ------------------------------------------------

fn turn() -> crate::attachments::Turn {
    crate::attachments::Turn {
        runtime: None,
        review: None,
        request_review: false,
        consigne: "suite".into(),
        attachments: Vec::new(),
        model: Some(termorcharness_core::engine::ModelChoice {
            model: Some("opus".into()),
            ..Default::default()
        }),
        permission_mode: None,
    }
}

fn engine(name: &str) -> EngineChoice {
    EngineChoice::parse(name).unwrap()
}

/// A Claude task created on `claude`, run once, then closed.
fn closed_task(host: &HarnessHost, task: &str) {
    let journal = host.ready_ref().unwrap().harness.journal();
    journal
        .append(
            task,
            None,
            "task.created",
            json!({ "account": "default", "instance": "claude" }),
        )
        .unwrap();
    journal
        .append(task, Some(1), "engine.claude.init", json!({}))
        .unwrap();
    journal
        .append(task, None, "task.closed", json!({}))
        .unwrap();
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

#[test]
fn the_flag_off_leaves_resume_and_send_as_they_were() {
    let (_dir, host) = host_with(false, Some(r#"{"fallbacks": {"claude": ["codex"]}}"#));
    assert!(!host.quota_fallback_on());
    // A send to a task this window does not have fails as `send` fails, nothing journaled.
    let sent = host
        .send_with_quota_fallback("desk-off-1", turn())
        .unwrap_err();
    assert_eq!(sent, host.send("desk-off-1", turn()).unwrap_err());
    assert!(decisions(&host, "desk-off-1").is_empty());
}

#[test]
fn a_resume_on_an_exhausted_instance_goes_to_its_fallback_through_the_engine_switch() {
    let (_dir, host) = host_with(
        true,
        Some(r#"{"fallbacks": {"claude": ["claude-cli", "codex"]}}"#),
    );
    let task = "desk-fall-1";
    closed_task(&host, task);
    let mut world = World::new(&[
        ("claude", ready("claude", 100.0)),
        ("claude-cli", Observed::SignedOut),
        ("codex", ready("codex", 30.0)),
    ]);
    let (to_engine, account, instance, turn) = host
        .plan_resume(task, engine("claude"), None, None, turn(), &mut |i| {
            world.observe(i)
        })
        .unwrap();
    assert_eq!(to_engine.id(), "codex");
    assert_eq!(account, None);
    assert_eq!(instance.as_ref().map(InstanceId::as_str), Some("codex"));
    assert_eq!(turn.model, None, "Claude's model is not Codex's");
    let journaled = decisions(&host, task);
    assert_eq!(journaled.len(), 1);
    assert_eq!(journaled[0]["decision"], "switch");
    assert_eq!(journaled[0]["skipped"][0]["instance"], "claude-cli");
    // `resume` journals the switch itself, as for a switch chosen in the window.
    let harness = &host.ready_ref().unwrap().harness;
    harness
        .record_engine_change(
            task,
            "codex",
            "default",
            "codex",
            crate::session::journaled_alias,
        )
        .unwrap();
    let events = harness.journal().task_events(task).unwrap();
    assert_eq!(journaled_home(&events, &id("codex")), Some(id("claude")));
    assert_eq!(harness.task_engine(task).unwrap().as_deref(), Some("codex"));
}

#[test]
fn a_restart_with_a_recorded_exhaustion_reads_it_again_before_each_dispatch() {
    let dir = tempfile::tempdir().unwrap();
    write_file(dir.path(), Flag::QuotaFallback, Some(true)).unwrap();
    std::fs::write(
        dir.path().join(POLICY_FILE),
        r#"{"fallbacks": {"claude": ["claude-travail-1"]}}"#,
    )
    .unwrap();
    let task = "desk-fall-2";
    {
        let host = HarnessHost::open(dir.path().to_path_buf());
        closed_task(&host, task);
        let mut world = World::new(&[
            ("claude", ready("claude", 100.0)),
            ("claude-travail-1", ready("claude", 5.0)),
        ]);
        let (to_engine, _, instance, turn) = host
            .plan_resume(task, engine("claude"), None, None, turn(), &mut |i| {
                world.observe(i)
            })
            .unwrap();
        assert_eq!(to_engine.id(), "claude");
        assert!(turn.model.is_some(), "the same engine keeps its model");
        let instance = instance.unwrap();
        host.ready_ref()
            .unwrap()
            .harness
            .record_engine_change(
                task,
                "claude",
                "travail-1",
                instance.as_str(),
                crate::session::journaled_alias,
            )
            .unwrap();
    }
    // The app restarts: the journal alone says the task runs on a fallback of `claude`.
    let host = HarnessHost::open(dir.path().to_path_buf());
    let harness = &host.ready_ref().unwrap().harness;
    assert_eq!(
        harness.task_instance(task).unwrap().as_deref(),
        Some("claude-travail-1")
    );
    // Still exhausted: it stays, and says why.
    let mut world = World::new(&[
        ("claude", ready("claude", 100.0)),
        ("claude-travail-1", ready("claude", 5.0)),
    ]);
    let (_, _, instance, _) = host
        .plan_resume(task, engine("claude"), None, None, turn(), &mut |i| {
            world.observe(i)
        })
        .unwrap();
    assert_eq!(instance, None, "unchanged: the journal's instance");
    let journaled = decisions(&host, task);
    assert_eq!(journaled.last().unwrap()["decision"], "stay");
    assert_eq!(
        world.reads[0], "claude",
        "the recorded exhaustion is read again"
    );
    // Its window reopened: back on it.
    let mut world = World::new(&[
        ("claude", ready("claude", 12.0)),
        ("claude-travail-1", ready("claude", 5.0)),
    ]);
    let (_, _, instance, _) = host
        .plan_resume(task, engine("claude"), None, None, turn(), &mut |i| {
            world.observe(i)
        })
        .unwrap();
    assert_eq!(instance.as_ref().map(InstanceId::as_str), Some("claude"));
    assert_eq!(decisions(&host, task).last().unwrap()["decision"], "return");
    harness
        .record_engine_change(
            task,
            "claude",
            "default",
            "claude",
            crate::session::journaled_alias,
        )
        .unwrap();
    let events = harness.journal().task_events(task).unwrap();
    assert_eq!(journaled_home(&events, &id("claude")), None, "home again");
}

#[test]
fn a_switch_whose_reopening_never_happened_is_no_fallback() {
    let (_dir, host) = host_with(true, Some(r#"{"fallbacks": {"claude": ["codex"]}}"#));
    let task = "desk-fall-3";
    closed_task(&host, task);
    let mut world = World::new(&[
        ("claude", ready("claude", 100.0)),
        ("codex", ready("codex", 1.0)),
    ]);
    host.plan_resume(task, engine("claude"), None, None, turn(), &mut |i| {
        world.observe(i)
    })
    .unwrap();
    // The resume failed before `task.engine_changed`: the task is still on `claude`.
    let harness = &host.ready_ref().unwrap().harness;
    let events = harness.journal().task_events(task).unwrap();
    assert_eq!(journaled_home(&events, &id("codex")), None);
    host.switch_failed(task, "claude", "instance codex désactivée");
    let journaled = decisions(&host, task);
    assert_eq!(journaled.last().unwrap()["decision"], "failed");
    assert_eq!(journaled.last().unwrap()["to"], "codex");
    // Said once: a second failure report finds nothing pending.
    host.switch_failed(task, "claude", "encore");
    assert_eq!(decisions(&host, task).len(), journaled.len());
    // A later switch chosen in the window is not a fallback either.
    harness
        .record_engine_change(
            task,
            "codex",
            "default",
            "codex",
            crate::session::journaled_alias,
        )
        .unwrap();
    harness
        .journal()
        .append(task, None, "task.closed", json!({}))
        .unwrap();
    let events = harness.journal().task_events(task).unwrap();
    assert_eq!(journaled_home(&events, &id("codex")), None);
}

#[test]
fn an_unreadable_policy_is_journaled_and_changes_nothing() {
    let (_dir, host) = host_with(true, Some("{ broken"));
    let task = "desk-fall-4";
    closed_task(&host, task);
    let mut world = World::new(&[("claude", ready("claude", 100.0))]);
    let (to_engine, account, instance, _) = host
        .plan_resume(task, engine("claude"), None, None, turn(), &mut |i| {
            world.observe(i)
        })
        .unwrap();
    assert_eq!((to_engine.id(), account, instance), ("claude", None, None));
    assert!(world.reads.is_empty());
    let journaled = decisions(&host, task);
    assert_eq!(journaled.len(), 1);
    assert_eq!(journaled[0]["decision"], "off");
    assert!(journaled[0]["reason"]
        .as_str()
        .unwrap()
        .contains(POLICY_FILE));
}

#[test]
fn a_send_to_a_session_this_window_lacks_is_sent_as_usual() {
    let (_dir, host) = host_with(true, Some(r#"{"fallbacks": {"claude": ["codex"]}}"#));
    let mut world = World::new(&[]);
    let kept = host
        .switch_before_send("desk-none-1", turn(), &mut |i| world.observe(i))
        .unwrap();
    assert!(kept.is_some());
    assert!(world.reads.is_empty());
}

/// `quota.fallback` with `providers.declarative`: an OpenAI-compatible instance the policy
/// lists serves as a fallback (an API key: no window to exhaust); its flag off, it is an
/// entry of no driver, passed over with that reason.
#[test]
fn a_declarative_instance_serves_as_a_fallback_only_with_its_flag() {
    const GROQ: &str = "openai-compatible-groq";
    for declarative in [true, false] {
        let dir = tempfile::tempdir().unwrap();
        write_file(dir.path(), Flag::QuotaFallback, Some(true)).unwrap();
        write_file(dir.path(), Flag::ProvidersDeclarative, Some(declarative)).unwrap();
        std::fs::write(
            dir.path().join(POLICY_FILE),
            format!(r#"{{"fallbacks": {{"claude": ["{GROQ}"]}}}}"#),
        )
        .unwrap();
        std::fs::write(
            dir.path().join("providers.json"),
            json!({ "version": 1, "instances": { GROQ: {
                "driver": "openai-compatible", "label": "Groq", "auth": "api-key",
                "home": { "managed": format!("instances/{GROQ}") },
                "environment": [{ "name": "OPENAI_COMPATIBLE_API_KEY",
                    "secret": format!("provider-env-{GROQ}-openai_compatible_api_key") }],
                "baseUrl": "https://api.groq.example/openai/v1", "protocol": "openai-chat",
                "models": [{ "id": "llama-3.3-70b-versatile", "maxOutputTokens": 8192 }]
            } } })
            .to_string(),
        )
        .unwrap();
        crate::providers::vault::Vault::for_machine(dir.path())
            .put(
                &format!("provider-env-{GROQ}-openai_compatible_api_key"),
                &termorcharness_core::engine_env::SecretValue::new(
                    "gsk-test-key-0123456789".into(),
                ),
            )
            .unwrap();
        let host = HarnessHost::open(dir.path().to_path_buf());
        let task = "desk-fall-decl";
        closed_task(&host, task);
        let views = host.provider_instances();
        let mut observe = |i: &InstanceId| match i.as_str() {
            "claude" => ready("claude", 100.0),
            _ => host.observe_instance(&views, i),
        };
        let (engine, account, instance, turn) = host
            .plan_resume(task, engine("claude"), None, None, turn(), &mut observe)
            .unwrap();
        let journaled = decisions(&host, task);
        assert_eq!(journaled.len(), 1);
        if declarative {
            assert_eq!(engine.id(), "openai-compatible");
            assert_eq!(account, None);
            assert_eq!(instance.as_ref().map(InstanceId::as_str), Some(GROQ));
            assert_eq!(turn.model, None, "Claude's model is not the endpoint's");
            assert_eq!(journaled[0]["decision"], "switch");
            assert_eq!(journaled[0]["to"], GROQ);
            // The reopening binds it with its own key, as `resume` will.
            let bound = host
                .bind_instance(
                    engine,
                    instance.as_ref(),
                    &crate::engines::AccountId::default(),
                )
                .unwrap();
            assert_eq!(bound.id.as_str(), GROQ);
        } else {
            assert_eq!((engine.id(), instance), ("claude", None));
            assert_eq!(journaled[0]["decision"], "stay");
            assert_eq!(journaled[0]["skipped"][0]["instance"], GROQ);
            let reason = journaled[0]["skipped"][0]["reason"].as_str().unwrap();
            assert!(reason.contains("inconnu de cette version"), "{reason}");
        }
    }
}

// --- End to end: a real session, the scripted agent, a real kernel ---------------------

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

    const TASK: &str = "desk-fall-e2e";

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

    fn state(host: &HarnessHost) -> Option<TaskState> {
        host.sessions().unwrap().get(TASK).map(|s| s.view().state)
    }

    /// Until `done`, answering every card of the task (the scripted turn asks one).
    fn run_until(host: &HarnessHost, what: &str, mut done: impl FnMut() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(60);
        let approver = &host.ready_ref().unwrap().approver;
        while !done() {
            assert!(Instant::now() < deadline, "attendu en vain : {what}");
            for card in approver.waiting().into_iter().filter(|c| c.task_id == TASK) {
                let allow = Answer {
                    decision: CardDecision::Allow,
                    scope: Scope::Once,
                };
                let _ = host.answer(&card.id, allow);
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    fn closed(host: &HarnessHost) {
        host.close(TASK).unwrap();
        run_until(host, "la session fermée", || {
            host.sessions()
                .unwrap()
                .get(TASK)
                .is_none_or(crate::session::Session::stopped)
        });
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
        crate::attachments::Turn {
            consigne: consigne.into(),
            model: None,
            ..super::turn()
        }
    }

    /// The prompts the scripted agent of `log` received, joined.
    fn prompts(log: &Path) -> String {
        let text = std::fs::read_to_string(log).unwrap_or_default();
        text.lines()
            .filter_map(|line| serde_json::from_str::<Value>(line).ok())
            .filter(|entry| entry["received"] == "session/prompt")
            .flat_map(|entry| {
                entry["params"]["prompt"]
                    .as_array()
                    .cloned()
                    .unwrap_or_default()
            })
            .filter_map(|block| block["text"].as_str().map(str::to_owned))
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// An exhausted instance, then its fallback resumes the task from the recap with a
    /// kernel cell, both journaled; once the first window reopens the task goes home;
    /// and a session tied to workers never switches from a send, only at its resume.
    #[test]
    fn a_fallback_resumes_a_real_session_then_goes_home_when_the_window_reopens() {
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
        // A second instance of the scripted driver, as a user would add one.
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
        let host = HarnessHost::open(data.clone());
        assert!(host.quota_fallback_on());

        // Turn 1 on the default instance, then closed.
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
                .run_turn(&mut task, "Note le plan du jour", engine.as_mut())
                .unwrap();
            drop(engine);
            harness.close_task(task).unwrap();
        }

        // Its window is exhausted: the resume goes to `scripted-b`, from the recap.
        let log = dir.path().join("fallback.log");
        let mut exhausted = World::new(&[
            ("scripted", ready("scripted", 100.0)),
            ("scripted-b", ready("scripted", 4.0)),
        ]);
        let view = host
            .resume_observed(
                TASK.into(),
                engines::scripted("tool", &log),
                None,
                None,
                turn("Continue"),
                false,
                &mut |i| exhausted.observe(i),
            )
            .unwrap();
        assert_eq!(view.instance, "scripted-b");
        run_until(&host, "le tour sur l’instance de repli", || {
            state(&host) == Some(TaskState::Idle)
        });
        let worktree = data.join("worktrees").join(TASK);
        assert!(
            worktree.join("hello.txt").exists(),
            "a kernel cell ran there"
        );
        assert!(
            prompts(&log).contains("Note le plan du jour"),
            "the fallback starts from the recap: {}",
            prompts(&log)
        );
        let all = events(&host);
        let decided = all
            .iter()
            .position(|e| e.kind == "engine.scripted.quota_fallback")
            .unwrap();
        assert_eq!(all[decided].payload["decision"], "switch");
        assert_eq!(all[decided].payload["from"], "scripted");
        assert_eq!(all[decided].payload["to"], "scripted-b");
        assert_eq!(all[decided].payload["window"]["limit"], "five_hour");
        assert_eq!(
            all[decided + 1].kind,
            "task.engine_changed",
            "{:?}",
            all[decided + 1]
        );
        assert_eq!(all[decided + 1].payload["toInstance"], "scripted-b");
        assert_eq!(
            journaled_home(&all, &id("scripted-b")),
            Some(id("scripted"))
        );

        // Still exhausted at the next resume: it stays, after reading `scripted` again.
        closed(&host);
        let mut still = World::new(&[
            ("scripted", ready("scripted", 100.0)),
            ("scripted-b", ready("scripted", 9.0)),
        ]);
        let view = host
            .resume_observed(
                TASK.into(),
                engines::scripted("text", &dir.path().join("stay.log")),
                None,
                None,
                turn("Encore"),
                false,
                &mut |i| still.observe(i),
            )
            .unwrap();
        assert_eq!(view.instance, "scripted-b");
        assert_eq!(
            still.reads[0], "scripted",
            "the recorded exhaustion is read again"
        );
        run_until(&host, "le tour resté sur le repli", || {
            state(&host) == Some(TaskState::Idle)
        });

        // Its window reopened: the next resume goes home.
        closed(&host);
        let mut reopened = World::new(&[
            ("scripted", ready("scripted", 12.0)),
            ("scripted-b", ready("scripted", 9.0)),
        ]);
        let view = host
            .resume_observed(
                TASK.into(),
                engines::scripted("text", &dir.path().join("home.log")),
                None,
                None,
                turn("Termine"),
                false,
                &mut |i| reopened.observe(i),
            )
            .unwrap();
        assert_eq!(view.instance, "scripted");
        run_until(&host, "le tour revenu chez lui", || {
            state(&host) == Some(TaskState::Idle)
        });
        let decisions: Vec<String> = events(&host)
            .iter()
            .filter(|e| e.kind == "engine.scripted.quota_fallback")
            .map(|e| e.payload["decision"].as_str().unwrap().to_owned())
            .collect();
        assert_eq!(decisions, ["switch", "stay", "return"]);
        let changes: Vec<Value> = events(&host)
            .iter()
            .filter(|e| e.kind == "task.engine_changed")
            .map(|e| e.payload["toInstance"].clone())
            .collect();
        assert_eq!(changes, [json!("scripted-b"), json!("scripted")]);
        assert_eq!(
            journaled_home(&events(&host), &id("scripted")),
            None,
            "home again"
        );

        // A coordinator never switches from a send: its workers' tools would be lost.
        host.ready_ref()
            .unwrap()
            .harness
            .journal()
            .append(
                TASK,
                None,
                "worker.spawned",
                json!({ "taskId": "desk-w-1" }),
            )
            .unwrap();
        let mut exhausted = World::new(&[
            ("scripted", ready("scripted", 100.0)),
            ("scripted-b", ready("scripted", 4.0)),
        ]);
        let kept = host
            .switch_before_send(TASK, turn("Et ensuite"), &mut |i| exhausted.observe(i))
            .unwrap();
        assert!(kept.is_some(), "sent as usual, on its own instance");
        let stayed = events(&host)
            .into_iter()
            .rfind(|e| e.kind == "engine.scripted.quota_fallback")
            .unwrap();
        assert_eq!(stayed.payload["decision"], "stay");
        assert!(
            stayed.payload["reason"]
                .as_str()
                .unwrap()
                .contains("ne bascule qu'à sa reprise"),
            "{}",
            stayed.payload
        );
        let session = host.sessions().unwrap().get(TASK).map(|s| s.view());
        assert_eq!(
            session.map(|v| (v.instance, v.state)),
            Some(("scripted".into(), TaskState::Idle))
        );
        closed(&host);
    }
}
