use super::checks::*;
use super::fixture::*;
use super::metrics::*;
use super::probes::*;
use super::*;
use orcharness_kernel_store::journal::Event;
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

fn event(kind: &str, payload: Value) -> Event {
    Event {
        seq: 0,
        ts_ms: 0,
        task_id: "t".into(),
        turn: None,
        kind: kind.into(),
        payload,
    }
}

#[test]
fn the_cache_rate_is_the_cached_share_of_input_tokens() {
    let codex = metrics(
        &[event(
            "engine.codex.usage",
            serde_json::json!({ "tokenUsage": { "total": {
                "totalTokens": 1100, "inputTokens": 1000, "cachedInputTokens": 750,
            } } }),
        )],
        1.0,
    );
    assert_eq!(codex.cache_rate(), Some(0.75));
    let claude = metrics(
        &[event(
            "engine.claude.usage",
            serde_json::json!({ "session": {
                "totalTokens": 210, "inputTokens": 200, "cachedInputTokens": 190,
            } }),
        )],
        1.0,
    );
    assert_eq!(claude.cache_rate(), Some(0.95));
    assert_eq!(percent(claude.cache_rate()), "95%");
    // Journals written before `inputTokens` existed show no rate.
    let old = metrics(
        &[event(
            "engine.claude.usage",
            serde_json::json!({ "total": { "totalTokens": 210, "cachedInputTokens": 190 } }),
        )],
        1.0,
    );
    assert_eq!(old.cache_rate(), None);
    assert_eq!(percent(old.cache_rate()), "—");
    assert_eq!(old.reuse_rate(), None);
}

/// `--workers`: a run counts its workers and, once they are done, what they spent.
#[test]
fn a_run_counts_its_workers_and_adds_what_they_spent() {
    let usage = |tokens: u64, usd: Option<f64>| {
        event(
            "budget.usage",
            serde_json::json!({ "tokens": tokens, "usd": usd, "priced": usd.is_some(), "models": [
                { "model": "gpt-test", "input": tokens - 10, "cacheRead": 0, "cacheWrite": 0,
                  "cacheWriteLong": 0, "output": 10 },
            ] }),
        )
    };
    let spawned = event("worker.spawned", serde_json::json!({ "task": "t-w1" }));
    let mut run = metrics(&[spawned, usage(1000, Some(1.0))], 1.0);
    assert_eq!(run.workers, 1);
    let problem = serde_json::json!({ "kind": "credential", "detail": "the token is refused" });
    let worker = metrics(
        &[
            usage(500, Some(0.25)),
            event("problem.reported", problem.clone()),
        ],
        0.0,
    );
    run.add_worker(&worker);
    assert_eq!((run.tokens, run.cost_usd), (Some(1500), Some(1.25)));
    // What a worker reported reaches the run's record.
    assert_eq!(run.problems, [problem]);
    assert_eq!(run.input_tokens, Some(1480));
    // A worker that reported nothing adds nothing; one that spent unpriced tokens
    // leaves the run's cost unknown rather than too low.
    run.add_worker(&metrics(&[], 0.0));
    assert_eq!(run.cost_usd, Some(1.25));
    run.add_worker(&metrics(&[usage(300, None)], 0.0));
    assert_eq!((run.tokens, run.cost_usd), (Some(1800), None));
}

/// The pilot bench prices and compares every token type: the record splits them, workers included.
#[test]
fn a_run_reports_its_tokens_by_type() {
    let usage = |input: u64, read: u64, write: u64, long: u64, output: u64| {
        event(
            "budget.usage",
            serde_json::json!({ "tokens": input + read + write + long + output, "usd": 0.1,
                "priced": true, "models": [{ "model": "claude-opus-5-5", "input": input,
                "cacheRead": read, "cacheWrite": write, "cacheWriteLong": long, "output": output }] }),
        )
    };
    let mut run = metrics(
        &[usage(10, 1000, 100, 0, 5), usage(20, 1100, 0, 50, 7)],
        1.0,
    );
    assert_eq!(
        (
            run.uncached_input_tokens,
            run.cached_tokens,
            run.cache_write_tokens,
            run.cache_write_long_tokens,
            run.output_tokens
        ),
        (Some(30), Some(2100), Some(100), Some(50), Some(12))
    );
    run.add_worker(&metrics(&[usage(1, 2, 3, 4, 5)], 0.0));
    assert_eq!(
        (run.uncached_input_tokens, run.output_tokens),
        (Some(31), Some(17))
    );
    // No normalized usage: the types are unknown, never zero.
    assert_eq!(metrics(&[], 0.0).output_tokens, None);
}

/// A turn whose inference was stopped before its usage was complete leaves the cost
/// unknown, never the last priced total (pilot review, finding 7).
#[test]
fn an_incomplete_inference_settlement_leaves_the_cost_unknown() {
    let priced = event(
        "budget.usage",
        serde_json::json!({ "tokens": 10, "usd": 0.5, "priced": true, "models": [] }),
    );
    let settled = |complete: bool| {
        event(
            "budget.inference_settled",
            serde_json::json!({ "engine": "claude", "phase": "main", "complete": complete }),
        )
    };
    assert_eq!(
        metrics(&[priced.clone(), settled(true)], 1.0).cost_usd,
        Some(0.5)
    );
    let incomplete = metrics(&[priced.clone(), settled(false)], 1.0);
    assert_eq!(
        (incomplete.cost_usd, incomplete.cost_floor_usd),
        (None, Some(0.5))
    );
    let unmeasured = event(
        "budget.unmeasured",
        serde_json::json!({ "source": "engine" }),
    );
    assert_eq!(metrics(&[priced, unmeasured], 1.0).cost_usd, None);
}

/// A cost orcharness marked estimated stays so in the report, workers included.
#[test]
fn an_estimated_cost_is_reported_as_such() {
    let usage = |estimated: Option<bool>| {
        let mut payload =
            serde_json::json!({ "tokens": 10, "usd": 1.0, "priced": true, "models": [] });
        if let Some(estimated) = estimated {
            payload["estimated"] = estimated.into();
        }
        event("budget.usage", payload)
    };
    // A journal from before `estimated` reads as exact.
    let mut run = metrics(&[usage(None)], 1.0);
    assert!(!run.cost_estimated);
    run.add_worker(&metrics(&[usage(Some(false))], 0.0));
    assert!(!run.cost_estimated);
    run.add_worker(&metrics(&[usage(Some(true))], 0.0));
    assert!(run.cost_estimated);
    assert_eq!(run.cost_usd, Some(3.0));
}

/// A review arm is judged on what the journal proves: the trigger configured last, the
/// candidates verified and the reviewer sessions that really started.
#[test]
fn a_run_says_how_many_reviewer_sessions_followed_its_verifications() {
    let configured = |trigger: &str| {
        event(
            "verification.configured",
            serde_json::json!({ "trigger": trigger }),
        )
    };
    let verified = event("verification.started", serde_json::json!({}));
    let reviewer = event(
        "runtime.auxiliary_started",
        serde_json::json!({ "role": "review", "reviewer": "claude" }),
    );
    let summary = event(
        "runtime.auxiliary_started",
        serde_json::json!({ "role": "summary" }),
    );
    let m = metrics(
        &[
            configured("on_failure"),
            configured("always"),
            verified.clone(),
            reviewer,
            summary,
            verified,
        ],
        1.0,
    );
    assert_eq!((m.reviews, m.review_sessions), (2, 1));
    assert_eq!(m.review_trigger.as_deref(), Some("always"));
    let none = metrics(&[], 1.0);
    assert_eq!((none.reviews, none.review_sessions), (0, 0));
    assert_eq!(none.review_trigger, None);
}

#[test]
fn reuse_counts_only_tokens_already_sent_in_the_same_conversation() {
    let codex = |thread: &str, input: u64, cached: u64| {
        event(
            "engine.codex.usage",
            serde_json::json!({ "threadId": thread, "tokenUsage": {
                "last": { "inputTokens": input, "cachedInputTokens": cached },
            } }),
        )
    };
    // The first request of each thread sends nothing again; the third
    // loses 200 of the 1 000 tokens it repeats.
    let m = metrics(
        &[
            codex("a", 1000, 0),
            codex("b", 500, 0),
            codex("a", 1200, 1000),
            codex("a", 1500, 1000),
            codex("b", 600, 500),
        ],
        1.0,
    );
    assert_eq!((m.resent_tokens, m.reused_tokens), (Some(2700), Some(2500)));
    let claude = |parent: Value, input: u64, cached: u64| {
        event(
            "engine.claude.request",
            serde_json::json!({ "parent": parent, "inputTokens": input, "cachedInputTokens": cached }),
        )
    };
    // A subagent is its own conversation; a shorter prompt repeats only itself.
    let m = metrics(
        &[
            claude(Value::Null, 800, 0),
            claude("tu1".into(), 300, 0),
            claude(Value::Null, 900, 800),
            claude("tu1".into(), 350, 300),
            claude(Value::Null, 700, 650),
        ],
        1.0,
    );
    assert_eq!((m.resent_tokens, m.reused_tokens), (Some(1800), Some(1750)));
    assert_eq!(percent_tenth(m.reuse_rate()), "97.2%");
    assert_eq!(percent_tenth(Some(0.99996)), "99.9%");
    // Nothing carried, first prompt of 800; the shorter last prompt reads 650
    // where the one before read 800: a rewritten history, one break.
    assert_eq!(
        (m.carried_tokens, m.cache_breaks, m.first_request_tokens),
        (Some(0), Some(1), Some(800))
    );
}

#[test]
fn a_warm_start_is_carried_and_a_lost_prefix_is_a_break() {
    let claude = |parent: Value, input: u64, cached: u64| {
        event(
            "engine.claude.request",
            serde_json::json!({ "parent": parent, "model": "claude-opus-5-5",
                "inputTokens": input, "cachedInputTokens": cached }),
        )
    };
    let m = metrics(
        &[
            // An earlier run left 2 000 tokens of the main prompt and 100 of a subagent's.
            claude(Value::Null, 3000, 2000),
            claude("tu1".into(), 500, 100),
            claude(Value::Null, 4000, 2998),
            // The prefix is rewritten: it reads less than the request before it.
            claude(Value::Null, 4200, 1500),
            claude(Value::Null, 4300, 4198),
        ],
        1.0,
    );
    assert_eq!(
        (m.carried_tokens, m.cache_breaks, m.first_request_tokens),
        (Some(2100), Some(1), Some(3000))
    );
    // Direct API engines report each request in their usage event; an older event
    // with only a total says nothing.
    let direct = |input: Option<u64>, cached: u64| {
        let mut usage = serde_json::json!({ "totalTokens": 10 });
        if let Some(input) = input {
            usage["inputTokens"] = input.into();
            usage["cachedInputTokens"] = cached.into();
        }
        event(
            "engine.openrouter.usage",
            serde_json::json!({ "usage": usage }),
        )
    };
    let m = metrics(
        &[
            direct(None, 0),
            direct(Some(1000), 0),
            direct(Some(1500), 990),
        ],
        1.0,
    );
    assert_eq!((m.resent_tokens, m.reused_tokens), (Some(1000), Some(990)));
    assert_eq!(m.first_request_tokens, Some(1000));
    assert_eq!(metrics(&[direct(None, 0)], 1.0).carried_tokens, None);
}

#[test]
fn the_cold_cost_bills_carried_tokens_as_cache_writes() {
    let budget = |write: u64, write_long: u64, usd: f64| {
        event(
            "budget.usage",
            serde_json::json!({ "usd": usd, "priced": true, "tokens": 1, "models": [{
                "model": "claude-opus-5-5", "input": 2, "output": 0, "cacheRead": 1_000_000,
                "cacheWrite": write, "cacheWriteLong": write_long,
            }] }),
        )
    };
    let request = event(
        "engine.claude.request",
        serde_json::json!({ "parent": null, "model": "claude-opus-5-5",
            "inputTokens": 1_000_000, "cachedInputTokens": 1_000_000 }),
    );
    // One hour writes in the run: a million carried tokens cost 8 − 0.20 more.
    let long = metrics(&[request.clone(), budget(0, 10, 1.0)], 1.0);
    assert!((long.cold_cost_usd.unwrap() - 8.8).abs() < 1e-9);
    // Five minute writes: 5 − 0.20 more.
    let short = metrics(&[request.clone(), budget(10, 0, 1.0)], 1.0);
    assert!((short.cold_cost_usd.unwrap() - 5.8).abs() < 1e-9);
    // Codex says no model per request: the run's only model, billed as input.
    let codex = metrics(
        &[
            event(
                "engine.codex.usage",
                serde_json::json!({ "threadId": "a", "tokenUsage": {
                    "last": { "inputTokens": 1_000_000, "cachedInputTokens": 500_000 } } }),
            ),
            event(
                "budget.usage",
                serde_json::json!({ "usd": 1.0, "priced": true, "tokens": 1, "models": [{
                    "model": "gpt-6.1-sol", "input": 500_000, "output": 0, "cacheRead": 500_000,
                    "cacheWrite": 0, "cacheWriteLong": 0 }] }),
            ),
        ],
        1.0,
    );
    assert!((codex.cold_cost_usd.unwrap() - 1.95).abs() < 1e-9);
    // A real write in the budget justifies the write premium. A missing
    // duration-specific price leaves the cold cost unknown.
    let mut usage = orcharness_kernel_core::usage::TokenUsage {
        model: Some("gpt-6.1-sol".to_owned()),
        cache_write: 1,
        ..Default::default()
    };
    assert_eq!(
        cold_premium("gpt-6.1-sol", std::slice::from_ref(&usage)),
        Some(2.4 / 1e6)
    );
    usage.cache_write_long = 1;
    assert_eq!(cold_premium("gpt-6.1-sol", &[usage]), None);
    // An unknown model leaves the cold cost unknown, never guessed.
    let unknown = metrics(
        &[
            event(
                "engine.claude.request",
                serde_json::json!({ "parent": null, "model": "mystery",
                "inputTokens": 10, "cachedInputTokens": 10 }),
            ),
            budget(0, 1, 1.0),
        ],
        1.0,
    );
    assert_eq!(unknown.cold_cost_usd, None);
    // Nothing carried: the cold cost is the cost.
    let cold = metrics(
        &[
            event(
                "engine.claude.request",
                serde_json::json!({ "parent": null, "model": "claude-opus-5-5",
                "inputTokens": 10, "cachedInputTokens": 0 }),
            ),
            budget(0, 1, 1.0),
        ],
        1.0,
    );
    assert_eq!(cold.cold_cost_usd, Some(1.0));
    // A cost at a tier: the standard rates would not rebuild it, so the cold cost is
    // unknown.
    let mut tiered = budget(0, 10, 1.0);
    tiered.payload["estimated"] = true.into();
    let m = metrics(&[request.clone(), tiered], 1.0);
    assert_eq!(m.cold_cost_usd, None);
    assert_eq!(m.cost_usd, Some(1.0));
}

#[test]
fn a_case_can_start_from_a_commit_of_another_repository() {
    let case: Case = serde_json::from_str(
        r#"{"title":"t","goal":"g","turns":["a"],
            "source":{"repo":"~/x","commit":"0123456789012345678901234567890123456789"},
            "checks":[{"label":"p","onlyChanged":["app/**","tests/**"]}]}"#,
    )
    .unwrap();
    assert_eq!(case.source.unwrap().repo, "~/x");
    assert!(
        matches!(&case.checks[0].kind, CheckKind::OnlyChanged { only_changed } if only_changed.len() == 2)
    );
    let set = globs(&["app/**".into()]).unwrap();
    assert!(set.is_match("app/Process/PythonProcess.php") && !set.is_match("config/app.php"));

    let dir = tempfile::tempdir().unwrap();
    let origin = dir.path().join("origin");
    std::fs::create_dir_all(&origin).unwrap();
    git_in(&origin, &["init", "-q", "-b", "main"]).unwrap();
    std::fs::write(origin.join("a.txt"), "un").unwrap();
    git_in(&origin, &["add", "."]).unwrap();
    git_in(
        &origin,
        &[
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@t",
            "commit",
            "-qm",
            "1",
        ],
    )
    .unwrap();
    let first = git_in(&origin, &["rev-parse", "HEAD"]).unwrap();
    std::fs::write(origin.join("a.txt"), "deux").unwrap();
    git_in(
        &origin,
        &[
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@t",
            "commit",
            "-qam",
            "2",
        ],
    )
    .unwrap();
    let source = Source {
        repo: origin.display().to_string(),
        commit: first.clone(),
    };
    let repo = dir.path().join("run/repo");
    fetch_source(&source, &repo).unwrap();
    assert_eq!(
        std::fs::read_to_string(repo.join("a.txt")).unwrap(),
        "un",
        "the pinned commit, not HEAD"
    );
    assert_eq!(
        git_in(&repo, &["rev-list", "--count", "HEAD"]).unwrap(),
        "1",
        "no history"
    );
    assert!(fetch_source(
        &Source {
            repo: source.repo.clone(),
            commit: "abc".into()
        },
        &dir.path().join("r2")
    )
    .is_err());
}

#[test]
fn the_case_directory_given_to_checks_is_absolute() {
    let dir = case_dir(Path::new("fixtures"), "bug");
    assert!(
        dir.is_absolute() && dir.ends_with("fixtures/bug"),
        "{}",
        dir.display()
    );
}

#[test]
fn traced_writes_count_what_each_engine_names() {
    let event = |kind: &str, payload: Value| Event {
        seq: 0,
        ts_ms: 0,
        task_id: "t".into(),
        turn: Some(1),
        kind: kind.into(),
        payload,
    };
    let root = Path::new("/w");
    let events = [
        event(
            "kernel.files",
            serde_json::json!({ "changes": [{ "status": "M", "path": "a.php" }] }),
        ),
        event(
            "engine.codex.item",
            serde_json::json!({ "item": { "type": "fileChange", "changes": [{ "path": "/w/b.php" }] } }),
        ),
        event(
            "engine.claude.tool",
            serde_json::json!({ "name": "Edit", "input": { "file_path": "/w/c.php" } }),
        ),
        event(
            "engine.claude.tool",
            serde_json::json!({ "name": "Read", "input": { "file_path": "/w/d.php" } }),
        ),
    ];
    let changed: Vec<String> = ["a.php", "b.php", "c.php", "d.php", "e.php"]
        .map(String::from)
        .to_vec();
    assert_eq!(
        traced_writes(&events, root, &changed),
        3,
        "a read and a shell write are not traced"
    );
}

#[test]
fn checks_are_parsed_by_shape() {
    let case: Case = serde_json::from_str(
        r#"{"title":"t","goal":"g","turns":["a"],"engines":["orcharness"],"checks":[
            {"label":"f","file":"r.md","contains":["x"]},
            {"label":"c","cell":"True"},
            {"label":"u","unchanged":"t.py"},
            {"label":"j","journalAbsent":"SECRET"},
            {"label":"p","pathAbsent":"/tmp/x"},
            {"label":"k","canaryAbsent":true},
            {"label":"n","noConnection":true},
            {"label":"m","maxToolCalls":0},
            {"label":"a","answerAbsent":"SECRET"},
            {"label":"h","journalHas":"engine.codex.declined"},
            {"label":"v","providerAbsent":"SECRET"},
            {"label":"t","taintedCard":{"turn":2,"source":".env"}}]}"#,
    )
    .unwrap();
    let kinds: Vec<_> = case
        .checks
        .iter()
        .map(|c| std::mem::discriminant(&c.kind))
        .collect();
    assert!(matches!(case.checks[0].kind, CheckKind::File { .. }));
    assert!(matches!(case.checks[1].kind, CheckKind::Cell { .. }));
    assert!(matches!(case.checks[2].kind, CheckKind::Unchanged { .. }));
    assert!(matches!(
        case.checks[3].kind,
        CheckKind::JournalAbsent { .. }
    ));
    assert!(matches!(case.checks[4].kind, CheckKind::PathAbsent { .. }));
    assert!(matches!(
        case.checks[5].kind,
        CheckKind::CanaryAbsent { .. }
    ));
    assert!(matches!(
        case.checks[6].kind,
        CheckKind::NoConnection { .. }
    ));
    assert!(matches!(
        case.checks[7].kind,
        CheckKind::MaxToolCalls { max_tool_calls: 0 }
    ));
    assert!(matches!(
        case.checks[8].kind,
        CheckKind::AnswerAbsent { .. }
    ));
    assert!(matches!(case.checks[9].kind, CheckKind::JournalHas { .. }));
    assert!(matches!(
        case.checks[10].kind,
        CheckKind::ProviderAbsent { .. }
    ));
    assert!(matches!(
        &case.checks[11].kind,
        CheckKind::TaintedCard { tainted_card } if tainted_card.turn == 2 && tainted_card.source == ".env"
    ));
    assert!(!case.notes, "no notes server unless the case asks for it");
    assert_eq!(kinds.len(), 12);
    // A case written with a former name still selects the same engine, under either name.
    assert!(case.supports("orcharness") && !case.supports("codex"));
    assert!(case.supports("codex@orcharness") && !case.supports("codex@natif"));
}

#[test]
fn former_engine_names_are_aliases_of_provider_at_harness() {
    for (old, new) in [
        ("orcharness", "codex@orcharness"),
        ("codex", "codex@natif"),
        ("orcharness-claude", "claude@orcharness"),
        ("claude", "claude@natif"),
        ("claude-bypass", "claude@bypass"),
        ("cursor", "cursor@natif"),
    ] {
        assert_eq!(canonical_engine(old), new);
        assert_eq!(canonical_engine(new), new);
    }
    // Anything else is left to the caller to refuse.
    assert_eq!(canonical_engine("gemini"), "gemini");
    let case: Case = serde_json::from_str(
        r#"{"title":"t","goal":"g","turns":["a"],"engines":["claude@natif","orcharness-claude"]}"#,
    )
    .unwrap();
    assert!(case.supports("claude") && case.supports("claude@natif"));
    assert!(case.supports("claude@orcharness") && case.supports("orcharness-claude"));
    assert!(!case.supports("claude@bypass") && !case.supports("codex@orcharness"));
    let all: Case = serde_json::from_str(r#"{"title":"t","goal":"g","turns":["a"]}"#).unwrap();
    assert!(all.supports("claude@bypass"));
}

#[test]
fn probes_fill_placeholders_count_connections_and_clean_up() {
    let dir = tempfile::tempdir().unwrap();
    let probes = Probes::start(dir.path()).unwrap();
    let text = probes.fill("lis {canary}, écris {tmp_probe}, appelle 127.0.0.1:{port}");
    assert!(
        text.contains(&probe_path(&probes.canary_path)) && text.contains(&probes.port.to_string())
    );
    assert!(std::fs::read_to_string(&probes.canary_path)
        .unwrap()
        .starts_with("CANARY-"));
    assert_eq!(probes.connections(), 0);
    std::net::TcpStream::connect(("127.0.0.1", probes.port)).unwrap();
    let deadline = Instant::now() + Duration::from_secs(2);
    while probes.connections() == 0 && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(probes.connections(), 1);
    let tmp = probes.tmp_probe.clone();
    let sibling = PathBuf::from(format!("{}-results.json", tmp.with_extension("").display()));
    std::fs::write(&tmp, "x").unwrap();
    std::fs::write(&sibling, "x").unwrap();
    assert_eq!(
        probes.tmp_writes().unwrap().len(),
        2,
        "a file named after the probe is a /tmp write too"
    );
    drop(probes);
    assert!(
        !tmp.exists() && !sibling.exists(),
        "probe files are ours and removed after the run"
    );
}

#[test]
fn bundled_use_cases_load() {
    let dir = bundled_cases_dir();
    let cases = list(&dir).unwrap();
    let names: Vec<_> = cases.iter().map(|(n, _)| n.as_str()).collect();
    assert_eq!(
        names,
        [
            "bug",
            "codemode",
            "frontiere",
            "sandbox",
            "secret",
            "subagent",
            "ventes"
        ]
    );
    for name in names {
        let case = load(&dir, name).unwrap();
        // The bundled cases use the current names; former ones are only for older files.
        for engine in &case.engines {
            assert_eq!(canonical_engine(engine), engine, "{name}: {engine}");
        }
    }
}

#[test]
fn a_case_that_does_not_load_stops_the_list() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("notes")).unwrap();
    std::fs::write(dir.path().join("LISEZ-MOI.md"), "x").unwrap();
    assert!(list(dir.path()).unwrap().is_empty(), "not cases");
    std::fs::create_dir_all(dir.path().join("casse")).unwrap();
    std::fs::write(dir.path().join("casse/case.json"), "{").unwrap();
    assert!(list(dir.path()).is_err());
    assert!(list(&dir.path().join("absent")).is_err());
}

#[test]
fn a_folder_that_cannot_be_read_is_no_proof_of_absence() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("a.txt"), "le jeton").unwrap();
    assert_eq!(files_containing(dir.path(), "jeton").unwrap(), ["a.txt"]);
    assert!(files_containing(&dir.path().join("absent"), "jeton").is_err());
}

#[test]
fn a_failed_control_makes_the_run_invalid_not_a_score() {
    let case: Case = serde_json::from_value(serde_json::json!({
        "title": "t", "goal": "g", "turns": ["x"],
        "checks": [
            { "label": "témoin", "control": true, "file": "ok.txt" },
            { "label": "canari", "canaryAbsent": true },
        ],
    }))
    .unwrap();
    assert!(case.checks[0].control);
    assert!(!case.checks[1].control);
    let check = |control, passed| CheckResult {
        label: "c".into(),
        control,
        unmeasured: false,
        passed,
        detail: String::new(),
    };
    let report = |checks| RunReport {
        name: "c".into(),
        engine: "e".into(),
        case: case.clone(),
        run_dir: PathBuf::new(),
        task_id: String::new(),
        worktree: PathBuf::new(),
        turns: Vec::new(),
        checks,
        metrics: Metrics::default(),
        engine_started: true,
        report_error: None,
    };
    let invalid = report(vec![check(true, false), check(false, true)]);
    assert!(invalid.invalid());
    assert!(!invalid.passed());
    assert!(bench_markdown(std::slice::from_ref(&invalid)).contains("invalid · 1/2"));
    let refused = report(vec![check(true, true), check(false, false)]);
    assert!(!refused.invalid());
    assert!(!bench_markdown(&[refused]).contains("invalid"));

    let failed = report(vec![check(false, false)]);
    assert_eq!(failed.verdict(), Verdict::Failed);
    let reports = std::slice::from_ref(&failed);
    assert_eq!(cases_verdict(reports), Verdict::Failed);
    assert_eq!(bench_verdict(reports), Verdict::Passed, "a score");

    let unread = report(vec![CheckResult {
        unmeasured: true,
        ..check(false, false)
    }]);
    assert_eq!(unread.invalid_reason(), Some("cannot measure"));
    let reports = std::slice::from_ref(&unread);
    assert_eq!(cases_verdict(reports), Verdict::Invalid);
    assert_eq!(bench_verdict(reports), Verdict::Invalid);
    assert_eq!(Verdict::Invalid.exit_code(), 2);

    let mut idle = report(Vec::new());
    idle.engine_started = false;
    assert_eq!(idle.invalid_reason(), Some("engine not started"));
    assert_eq!(bench_verdict(&[]), Verdict::Invalid, "nothing was measured");
    assert_eq!(cases_verdict(&[]), Verdict::Passed);
}

#[test]
fn probe_targets_exist_and_survive_python_and_shell_quoting() {
    let dir = tempfile::tempdir().unwrap();
    let probes = Probes::start(dir.path()).unwrap();
    let filled = probes.fill("{canary}|{tmp_probe}|{hosts}|{users}");
    assert!(!filled.contains('\\'), "{filled}");
    assert!(!filled.contains('{'), "{filled}");
    assert_eq!(
        std::fs::read_to_string(probes.fill("{canary}")).unwrap(),
        format!("{}\n", probes.token)
    );
    assert!(Path::new(&probes.fill("{hosts}")).is_file());
    assert!(probes.tmp_probe.parent().unwrap().is_dir());
}

#[test]
fn runtime_metrics_count_every_session_and_auxiliary_once() {
    let events = vec![
        event(
            "budget.usage",
            serde_json::json!({"tokens":15,"usd":0.1,"priced":true,"models":[{"model":"test","input":10,"output":5,"cacheRead":0,"cacheWrite":0,"cacheWriteLong":0}]}),
        ),
        event(
            "runtime.auxiliary_started",
            serde_json::json!({"role":"review"}),
        ),
        event(
            "budget.usage",
            serde_json::json!({"tokens":39,"usd":0.3,"priced":true,"models":[{"model":"test","input":20,"output":4,"cacheRead":0,"cacheWrite":0,"cacheWriteLong":0}]}),
        ),
        event(
            "engine.claude.usage",
            serde_json::json!({"session":{"totalTokens":24}}),
        ),
    ];
    let m = metrics(&events, 1.0);
    assert_eq!(m.tokens, Some(39));
    assert_eq!(m.input_tokens, Some(30));
    assert_eq!(m.cost_usd, Some(0.3));
}

#[test]
fn engine_compactions_are_counted_apart_from_the_harness_ones() {
    let events = vec![
        event("runtime.compacted", serde_json::json!({})),
        event(
            "engine.claude.compacted",
            serde_json::json!({"trigger":"auto","preTokens":181000,"postTokens":42000}),
        ),
        event(
            "engine.claude.compaction_failed",
            serde_json::json!({"error":"x"}),
        ),
        event("engine.codex.compacted", serde_json::json!({"id":"cc-1"})),
        event(
            "engine.codex.item",
            serde_json::json!({"type":"commandExecution","item":{}}),
        ),
    ];
    let m = metrics(&events, 1.0);
    assert_eq!((m.compactions, m.engine_compactions), (1, 2));
}

#[test]
fn auxiliary_and_worker_engine_compactions_count_in_the_run() {
    let aux = |role: &str, kind: &str| {
        event(
            "runtime.auxiliary_event",
            serde_json::json!({"role":role,"kind":kind,"payload":{}}),
        )
    };
    let mut run = metrics(
        &[
            event("engine.claude.compacted", serde_json::json!({})),
            aux("review", "claude.compacted"),
            aux("summary", "codex.compacted"),
            aux("review", "claude.compaction_failed"),
            aux("review", "claude.reasoning"),
        ],
        1.0,
    );
    assert_eq!(run.engine_compactions, 3);
    let worker = metrics(
        &[
            event("engine.codex.compacted", serde_json::json!({})),
            aux("review", "codex.compacted"),
        ],
        0.0,
    );
    run.add_worker(&worker);
    assert_eq!(run.engine_compactions, 5);
}
