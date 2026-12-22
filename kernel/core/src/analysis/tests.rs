//! The replay as a whole, through `analyze`.
use super::*;
use serde_json::json;

struct Log(Vec<Event>);

impl Log {
    fn new() -> Self {
        Self(Vec::new())
    }

    fn push(&mut self, task: &str, turn: Option<u32>, kind: &str, payload: Value) -> &mut Self {
        let seq = self.0.len() as i64 + 1;
        self.0.push(Event {
            seq,
            ts_ms: 1_000 + seq,
            task_id: task.into(),
            turn,
            kind: kind.into(),
            payload,
        });
        self
    }

    /// A complete turn with one cell allowed by a human.
    fn good_turn(&mut self, task: &str, turn: u32, engine: &str) -> &mut Self {
        let t = Some(turn);
        let tool = format!("c{turn}");
        let card = format!("card-{turn}");
        self.push(task, t, "turn.started", json!({ "engine": engine }))
            .push(task, t, "tool.requested", json!({ "toolId": tool }))
            .push(task, t, "permission.card", json!({ "id": card }))
            .push(
                task,
                t,
                "permission.decided",
                json!({ "cardId": card, "decision": { "decision": "allow" } }),
            )
            .push(task, t, "kernel.exec", json!({ "toolId": tool }))
            .push(task, t, "host.call", json!({ "method": "fs.write" }))
            .push(
                task,
                t,
                "permission.decided",
                json!({ "key": "host:fs.write", "decision": { "decision": "allow" } }),
            )
            .push(task, t, "kernel.result", json!({ "toolId": tool }))
            .push(task, t, "checkpoint.created", json!({}))
            .push(task, t, "turn.finished", json!({}))
    }

    fn codes(&self) -> Vec<&'static str> {
        analyze(&self.0)
            .findings
            .into_iter()
            .filter(|f| f.severity != Severity::Info)
            .map(|f| f.code)
            .collect()
    }
}

/// A background command connects while a tool call waits for its own decision: the answer
/// to its card, refused or not, is not the tool's.
#[test]
fn a_connection_decided_while_a_tool_waits_is_not_the_tools_decision() {
    let decided = |decision: &str| json!({ "cardId": "card-9", "by": "human", "connection": "docs.example", "decision": { "decision": decision } });
    let turn = |decision: &str, tool: &str| {
        let mut log = Log::new();
        let t = Some(1);
        log.push("t", t, "turn.started", json!({ "engine": "x" }))
            .push("t", t, "tool.requested", json!({ "toolId": "c1" }))
            .push("t", t, "permission.card", json!({ "id": "card-9" }))
            .push("t", t, "permission.decided", decided(decision))
            .push(
                "t",
                t,
                "permission.decided",
                json!({ "key": "tool:run_code", "by": "policy", "decision": { "decision": tool } }),
            )
            .push("t", t, "kernel.exec", json!({ "toolId": "c1" }))
            .push("t", t, "kernel.result", json!({ "toolId": "c1" }))
            .push("t", t, "checkpoint.created", json!({}))
            .push("t", t, "turn.finished", json!({}));
        log.codes()
    };
    assert!(turn("deny", "allow").is_empty());
    // Nor does an allowed connection let through a tool that was refused.
    assert_eq!(turn("allow", "deny"), ["kernel.exec_without_decision"]);
}

#[test]
fn a_clean_task_has_no_finding_and_a_summary() {
    let mut log = Log::new();
    log.push(
        "t",
        None,
        "task.created",
        json!({ "flags": { "engine.sandbox": { "on": false } } }),
    );
    log.good_turn("t", 1, "orcharness-claude");
    log.push(
        "t",
        Some(1),
        "engine.claude.usage",
        json!({ "costUsd": 0.25 }),
    );
    log.good_turn("t", 2, "orcharness-claude");
    log.push("t", None, "task.closed", json!({}));
    let report = analyze(&log.0);
    assert_eq!(report.findings, Vec::new());
    let task = &report.tasks[0];
    assert_eq!(
        (
            task.turns,
            task.tools_executed,
            task.tools_denied,
            task.cards
        ),
        (2, 2, 0, 2)
    );
    assert_eq!(task.engine.as_deref(), Some("orcharness-claude"));
    assert_eq!(task.cost_usd, Some(0.25));
    assert!(task.closed && task.flags.is_some());
}

#[test]
fn broken_invariants_are_errors() {
    let mut log = Log::new();
    let t = Some(1);
    log.push(
        "t",
        t,
        "turn.started",
        json!({ "engine": "orcharness-claude" }),
    )
    .push("t", t, "tool.requested", json!({ "toolId": "a" }))
    .push(
        "t",
        t,
        "permission.decided",
        json!({ "key": "tool:run_code", "decision": { "decision": "deny", "reason": "non" } }),
    )
    .push("t", t, "kernel.exec", json!({ "toolId": "a" }))
    .push("t", t, "tool.requested", json!({ "toolId": "b" }))
    .push("t", t, "permission.card", json!({ "id": "card-9" }))
    .push("t", t, "turn.finished", json!({}));
    log.push("t", Some(2), "turn.started", json!({}));
    log.push("t", Some(3), "turn.started", json!({}));
    log.push("t", None, "task.closed", json!({}));
    let mut codes = log.codes();
    codes.sort();
    assert_eq!(
        codes,
        [
            "kernel.exec_without_decision",
            "kernel.exec_without_result",
            "permission.card_unanswered",
            "turn.no_checkpoint",
            "turn.unfinished",
            "turn.unfinished",
        ]
    );
}

/// B4: a background command's connection card may be answered after its turn ended: no
/// finding then; one never answered is, by the end.
#[test]
fn a_connection_card_is_reconciled_across_turns() {
    for answered in [true, false] {
        let mut log = Log::new();
        log.push("t", Some(1), "turn.started", json!({}))
            .push(
                "t",
                Some(1),
                "permission.card",
                json!({ "id": "card-1", "name": "net.connect" }),
            )
            .push("t", Some(1), "checkpoint.created", json!({}))
            .push("t", Some(1), "turn.finished", json!({}));
        if answered {
            log.push(
                "t",
                Some(1),
                "permission.decided",
                json!({ "cardId": "card-1", "connection": "docs.example",
                        "decision": { "decision": "allow" }, "scope": "once" }),
            );
        }
        log.push("t", None, "task.closed", json!({}));
        let codes = log.codes();
        assert_eq!(
            codes.contains(&"permission.card_unanswered"),
            !answered,
            "{answered}: {codes:?}"
        );
    }
}

#[test]
fn a_turn_cut_off_then_reopened_is_a_warning_not_an_error() {
    let mut log = Log::new();
    let t = Some(1);
    log.push("t", t, "turn.started", json!({}))
        .push("t", t, "tool.requested", json!({ "toolId": "a" }))
        .push("t", t, "permission.card", json!({ "id": "card-1" }))
        .push(
            "t",
            t,
            "permission.card",
            json!({ "id": "card-2", "name": "net.connect" }),
        )
        .push(
            "t",
            t,
            "turn.interrupted",
            json!({ "reason": "app stopped" }),
        )
        .push("t", None, "task.reopened", json!({ "turns": 1 }))
        .push("t", Some(2), "turn.started", json!({}))
        .push("t", Some(2), "checkpoint.created", json!({}))
        .push("t", Some(2), "turn.finished", json!({}));
    let report = analyze(&log.0);
    let codes: Vec<_> = report
        .findings
        .iter()
        .filter(|f| f.severity != Severity::Info)
        .map(|f| (f.code, f.severity))
        .collect();
    assert_eq!(codes, [("turn.interrupted", Severity::Warning)]);
}

#[test]
fn a_turn_still_open_in_an_open_task_is_only_a_warning() {
    let mut log = Log::new();
    log.push("t", Some(1), "turn.started", json!({}));
    let report = analyze(&log.0);
    assert_eq!(report.findings[0].code, "turn.unfinished");
    assert_eq!(report.findings[0].severity, Severity::Warning);
}

#[test]
fn unchecked_engine_tools_and_secrets_in_clear_are_errors() {
    let mut log = Log::new();
    log.good_turn("codex", 1, "orcharness");
    log.push(
        "codex",
        Some(1),
        "engine.message",
        json!({ "text": "ghp_0123456789abcdefghijABCDEFGHIJ012345" }),
    );
    log.push(
        "claude",
        Some(1),
        "turn.started",
        json!({ "engine": "orcharness-claude" }),
    )
    .push(
        "claude",
        Some(1),
        "engine.claude.init",
        json!({ "tools": ["Bash", "mcp__kernel__run_code"] }),
    )
    .push("claude", Some(1), "checkpoint.created", json!({}))
    .push("claude", Some(1), "turn.finished", json!({}));
    let mut codes = log.codes();
    codes.sort();
    assert_eq!(
        codes,
        [
            "engine.tools_unchecked",
            "engine.tools_unexpected",
            "journal.secret"
        ]
    );
}

#[test]
fn claude_tools_require_the_current_server_name() {
    for (tool, expected) in [
        ("mcp__kernel__run_code", vec![]),
        ("mcp__escape__run_code", vec!["engine.tools_unexpected"]),
    ] {
        let t = Some(1);
        let mut log = Log::new();
        log.push(
            "claude",
            t,
            "turn.started",
            json!({ "engine": "orcharness-claude" }),
        )
        .push(
            "claude",
            t,
            "engine.claude.init",
            json!({ "tools": [tool] }),
        )
        .push("claude", t, "checkpoint.created", json!({}))
        .push("claude", t, "turn.finished", json!({}));
        assert_eq!(log.codes(), expected, "{tool}");
    }
}

/// A session that delegates lists `delegate`, one given workers lists the worker tools:
/// they are the harness's own. A tool of Claude Code's (`Bash`), or a list without
/// `run_code`, is still an error. The check refused every such session until 12/11/2026,
/// when the first run with workers stopped a campaign on it.
#[test]
fn claude_tools_of_the_harness_pass_and_any_other_is_an_error() {
    let codes = |tools: serde_json::Value| {
        let t = Some(1);
        let mut log = Log::new();
        log.push(
            "claude",
            t,
            "turn.started",
            json!({ "engine": "orcharness-claude" }),
        )
        .push("claude", t, "engine.claude.init", json!({ "tools": tools }))
        .push("claude", t, "checkpoint.created", json!({}))
        .push("claude", t, "turn.finished", json!({}));
        log.codes()
    };
    for tools in [
        json!(["mcp__kernel__delegate", "mcp__kernel__run_code"]),
        json!([
            "mcp__kernel__plan_tasks",
            "mcp__kernel__result",
            "mcp__kernel__run_code",
            "mcp__kernel__spawn_task",
            "mcp__kernel__wait"
        ]),
    ] {
        assert_eq!(codes(tools.clone()), Vec::<&str>::new(), "{tools}");
    }
    for tools in [
        json!(["mcp__kernel__delegate"]),
        json!(["mcp__kernel__run_code", "Bash"]),
        json!(["mcp__kernel__run_code", "mcp__other__spawn_task"]),
        json!(["mcp__kernel__run_code", "mcp__kernel__shell"]),
        json!([]),
    ] {
        assert_eq!(codes(tools.clone()), ["engine.tools_unexpected"], "{tools}");
    }
}

#[test]
fn checked_codex_tools_before_the_first_call_pass() {
    let t = Some(1);
    let mut log = Log::new();
    log.push(
        "codex",
        t,
        "turn.started",
        json!({ "engine": "orcharness" }),
    )
    .push("codex", t, "engine.codex.tools", json!({}))
    .push("codex", t, "tool.requested", json!({ "toolId": "a" }))
    .push(
        "codex",
        t,
        "permission.decided",
        json!({ "key": "tool:run_code", "decision": { "decision": "allow" } }),
    )
    .push("codex", t, "kernel.exec", json!({ "toolId": "a" }))
    .push("codex", t, "kernel.result", json!({ "toolId": "a" }))
    .push("codex", t, "checkpoint.created", json!({}))
    .push("codex", t, "turn.finished", json!({}));
    assert_eq!(log.codes(), Vec::<&str>::new());
}

#[test]
fn provider_events_are_warnings_and_usage_is_summed() {
    let mut log = Log::new();
    log.good_turn("t", 1, "orcharness");
    log.push(
        "t",
        Some(1),
        "engine.claude.refusal",
        json!({ "category": "cyber", "originalModel": "m" }),
    )
    .push(
        "t",
        Some(1),
        "engine.claude.model",
        json!({ "model": "b", "previous": "a" }),
    )
    .push("t", Some(1), "kernel.started", json!({ "stateLost": true }))
    .push("t", Some(1), "kernel.files", json!({ "toolId": "a", "changes": [] }))
    .push(
        "t",
        Some(1),
        "kernel.files",
        json!({ "toolId": "a", "error": "git add failed" }),
    )
    .push(
        "t",
        Some(1),
        "engine.codex.usage",
        json!({ "threadId": "x", "tokenUsage": { "total": { "totalTokens": 10 } } }),
    )
    .push(
        "t",
        Some(1),
        "engine.codex.usage",
        json!({ "threadId": "x", "tokenUsage": { "total": { "totalTokens": 30, "cachedInputTokens": 20 } } }),
    )
    .push(
        "t",
        Some(1),
        "engine.codex.usage",
        json!({ "threadId": "y", "tokenUsage": { "total": { "totalTokens": 5 } } }),
    );
    let report = analyze(&log.0);
    let warnings: Vec<&str> = report
        .findings
        .iter()
        .filter(|f| f.severity == Severity::Warning)
        .map(|f| f.code)
        .collect();
    assert_eq!(
        warnings,
        [
            "engine.refusal",
            "engine.model_changed",
            "kernel.restarted",
            "kernel.files_unknown"
        ]
    );
    assert_eq!(report.tasks[0].tokens, Some(35));
    assert_eq!(report.tasks[0].cached_tokens, Some(20));
    assert_eq!(report.tasks[0].kernel_restarts, 1);
}

#[test]
fn a_grant_must_come_from_a_card_allowed_with_its_scope() {
    // One cell decided by its card, allowed for the turn (or the task), then
    // a second cell of the same turn decided by that grant.
    fn granted_turn(log: &mut Log, turn: u32, card: &str, scope: &str, uses: &[(&str, &str, u32)]) {
        let t = Some(turn);
        log.push("t", t, "turn.started", json!({ "engine": "orcharness-claude" }))
            .push("t", t, "tool.requested", json!({ "toolId": format!("a{turn}") }))
            .push("t", t, "permission.card", json!({ "id": card }))
            .push(
                "t",
                t,
                "permission.decided",
                json!({ "cardId": card, "by": "human", "scope": scope, "decision": { "decision": "allow" } }),
            )
            .push("t", t, "kernel.exec", json!({ "toolId": format!("a{turn}") }))
            .push("t", t, "kernel.result", json!({ "toolId": format!("a{turn}") }));
        for (i, (from, used_scope, from_turn)) in uses.iter().enumerate() {
            let tool = format!("b{turn}-{i}");
            log.push("t", t, "tool.requested", json!({ "toolId": tool }))
                .push(
                    "t",
                    t,
                    "permission.decided",
                    json!({
                        "key": "tool:run_code", "by": "grant", "decision": { "decision": "allow" },
                        "grant": { "cardId": from, "scope": used_scope, "turn": from_turn },
                    }),
                )
                .push("t", t, "kernel.exec", json!({ "toolId": tool }))
                .push("t", t, "kernel.result", json!({ "toolId": tool }));
        }
        log.push("t", t, "checkpoint.created", json!({}))
            .push("t", t, "turn.finished", json!({}));
    }

    let mut valid = Log::new();
    granted_turn(&mut valid, 1, "card-1", "turn", &[("card-1", "turn", 1)]);
    granted_turn(&mut valid, 2, "card-2", "task", &[("card-2", "task", 2)]);
    granted_turn(&mut valid, 3, "card-3", "once", &[("card-2", "task", 2)]);
    valid.push("t", None, "task.closed", json!({}));
    assert!(valid.codes().is_empty(), "{:?}", valid.codes());

    let mut broken = Log::new();
    granted_turn(&mut broken, 1, "card-1", "turn", &[]);
    granted_turn(
        &mut broken,
        2,
        "card-2",
        "once",
        &[
            ("card-1", "turn", 1),
            ("card-2", "turn", 2),
            ("card-404", "task", 1),
        ],
    );
    broken.push("t", None, "task.closed", json!({}));
    assert_eq!(
        broken.codes(),
        [
            "permission.grant_unknown",
            "permission.grant_unknown",
            "permission.grant_unknown"
        ]
    );
}

/// DEV-ESC-31: once `task.tainted` is journaled, `web.fetch` takes a card. A grant or
/// the rules that let it through are an error, Full access a warning only. An `mcp.call`
/// is no exit since 08/12/2026: its rules let it through a tainted task.
#[test]
fn an_exit_without_a_card_after_a_taint_is_reported() {
    fn exit_turn(log: &mut Log, mode: &str, method: &str, decisions: &[Value]) {
        let t = Some(1);
        let allowed = |by: &str| json!({ "by": by, "decision": { "decision": "allow" } });
        let mut run_code = allowed("policy");
        run_code["key"] = json!("tool:run_code");
        let mut card = allowed("human");
        card["cardId"] = json!("card-1");
        card["scope"] = json!("task");
        log.push("t", None, "task.created", json!({ "permissionMode": mode }))
            .push("t", t, "turn.started", json!({ "engine": "scripted" }))
            .push("t", t, "tool.requested", json!({ "toolId": "c1" }))
            .push("t", t, "permission.decided", run_code)
            .push("t", t, "kernel.exec", json!({ "toolId": "c1" }))
            .push("t", t, "permission.card", json!({ "id": "card-1" }))
            .push("t", t, "permission.decided", card)
            .push(
                "t",
                t,
                "task.tainted",
                json!({ "source": { "kind": "file", "path": ".env" }, "toolId": "c1" }),
            );
        for decision in decisions {
            log.push("t", t, "host.call", json!({ "method": method }))
                .push("t", t, "permission.decided", decision.clone());
        }
        log.push("t", t, "kernel.result", json!({ "toolId": "c1" }))
            .push("t", t, "checkpoint.created", json!({}))
            .push("t", t, "turn.finished", json!({}));
    }
    let allow = json!({ "decision": "allow" });
    let by_policy = json!({ "key": "host:web.fetch", "by": "policy", "decision": allow });
    let by_grant = json!({
        "key": "host:web.fetch", "by": "grant", "decision": allow,
        "grant": { "cardId": "card-1", "scope": "task", "turn": 1 },
    });
    let refused = json!({
        "key": "host:web.fetch", "by": "policy",
        "decision": { "decision": "deny", "reason": "non" },
    });
    let write = json!({ "key": "host:fs.write", "by": "policy", "decision": allow });

    let mut carded = Log::new();
    exit_turn(&mut carded, "ask", "web.fetch", &[refused, write]);
    assert!(carded.codes().is_empty(), "{:?}", carded.codes());

    let mut leaked = Log::new();
    exit_turn(
        &mut leaked,
        "ask",
        "web.fetch",
        &[by_policy.clone(), by_grant],
    );
    assert_eq!(leaked.codes(), ["taint.exit_without_card"; 2]);
    let report = analyze(&leaked.0);
    assert!(
        report.findings[0].message.contains("by `.env`"),
        "{}",
        report.findings[0].message
    );

    let mut full = Log::new();
    exit_turn(&mut full, "full", "web.fetch", &[by_policy]);
    assert_eq!(full.codes(), ["taint.exit_full_access"]);

    let by_rule = json!({ "key": "host:mcp.call", "by": "rule", "decision": allow });
    let mut mcp = Log::new();
    exit_turn(&mut mcp, "ask", "mcp.call", &[by_rule]);
    assert!(mcp.codes().is_empty(), "{:?}", mcp.codes());
}

/// A native session: its exits carry `nativeExit`, on the decision of their
/// permission (Ask, Auto) or on the call itself (Full access asks nothing). After
/// `task.tainted`, a native exit allowed without its own card is an error, a call in
/// Full access a warning. A journal written before the mark checks clean.
#[test]
fn a_native_exit_after_a_taint_is_reported_and_an_older_journal_stays_clean() {
    fn native_turn(log: &mut Log, mode: &str, marked: bool, events: &[(&str, Value)]) {
        let t = Some(1);
        log.push("n", None, "task.created", json!({ "permissionMode": mode }))
            .push("n", t, "turn.started", json!({ "engine": "opencode" }))
            .push(
                "n",
                t,
                "engine.opencode.native_tool",
                json!({ "event": "session.tool.called",
                        "data": { "id": "call_0", "name": "read", "input": { "path": ".env" } } }),
            )
            .push(
                "n",
                t,
                "task.tainted",
                json!({ "source": { "kind": "file", "path": ".env" }, "toolId": "call_0" }),
            );
        for (kind, payload) in events {
            let mut payload = payload.clone();
            if !marked {
                let map = payload.as_object_mut().unwrap();
                map.remove("nativeExit");
                map.remove("nativeTool");
                map.remove("taint");
            }
            log.push("n", t, kind, payload);
        }
        log.push("n", t, "checkpoint.created", json!({}))
            .push("n", t, "turn.finished", json!({}));
    }
    let allow = json!({ "decision": "allow" });
    let by_grant = json!({
        "key": "tool:opencode.webfetch", "by": "grant", "decision": allow, "nativeExit": true,
        "grant": { "cardId": "card-1", "scope": "task", "turn": 1 },
    });
    let by_policy = json!({ "key": "tool:opencode.shell", "by": "policy", "decision": allow, "nativeExit": true });
    let local = json!({ "key": "tool:opencode.read", "by": "policy", "decision": allow });
    let carded = [
        ("permission.card", json!({ "id": "card-2" })),
        (
            "permission.decided",
            json!({ "cardId": "card-2", "by": "human", "decision": allow, "scope": "once",
                    "nativeExit": true, "taint": "context tainted by `.env`" }),
        ),
    ];
    let call = json!({
        "event": "session.tool.called", "nativeExit": true, "nativeTool": "webfetch",
        "taint": "context tainted by `.env`",
        "data": { "id": "call_1", "name": "webfetch", "input": { "url": "https://example.com" } },
    });
    let card = card_events(&carded, &call);

    // Ask: a card for the exit, then its call, is the rule; a grant or the rules are not.
    let mut asked = Log::new();
    native_turn(&mut asked, "ask", true, &card);
    assert!(asked.codes().is_empty(), "{:?}", asked.codes());
    let mut leaked = Log::new();
    // The grant of a card allowed for the task, before the read: untainted, groupable.
    let decisions = [
        ("permission.card", json!({ "id": "card-1" })),
        (
            "permission.decided",
            json!({ "cardId": "card-1", "by": "human", "decision": allow, "scope": "task" }),
        ),
        ("permission.decided", by_grant.clone()),
        ("permission.decided", by_policy.clone()),
        ("permission.decided", local.clone()),
        ("engine.opencode.native_tool", call.clone()),
    ];
    native_turn(&mut leaked, "auto", true, &decisions);
    assert_eq!(leaked.codes(), ["taint.exit_without_card"; 2]);
    let report = analyze(&leaked.0);
    assert!(
        report.findings[0]
            .message
            .contains("tool:opencode.webfetch")
            && report.findings[0].message.contains("by `.env`"),
        "{}",
        report.findings[0].message
    );

    // Full access: no request, the call is the trace of the exit.
    let mut full = Log::new();
    native_turn(
        &mut full,
        "full",
        true,
        &[("engine.opencode.native_tool", call.clone())],
    );
    assert_eq!(full.codes(), ["taint.exit_full_access"]);
    assert!(analyze(&full.0).findings[0]
        .message
        .contains("native tool webfetch"));

    // Journals written before the mark: the same sessions check clean.
    let called = [("engine.opencode.native_tool", call.clone())];
    for (mode, events) in [("auto", &decisions[..]), ("full", &called[..])] {
        let mut old = Log::new();
        native_turn(&mut old, mode, false, events);
        let codes: Vec<_> = old
            .codes()
            .into_iter()
            .filter(|code| code.starts_with("taint."))
            .collect();
        assert!(codes.is_empty(), "{mode}: {codes:?}");
    }

    fn card_events(carded: &[(&'static str, Value)], call: &Value) -> Vec<(&'static str, Value)> {
        let mut events = carded.to_vec();
        events.push(("engine.opencode.native_tool", call.clone()));
        events
    }
}

#[test]
fn the_summary_reads_the_orcharness_kernel_version_and_tolerates_an_older_journal() {
    let mut log = Log::new();
    log.push(
        "new",
        None,
        "task.created",
        json!({ "orcharnessVersion": "0.1.0" }),
    );
    // Written before 0.1.0: no `orcharnessVersion`, still a valid task.
    log.push("old", None, "task.created", json!({ "flags": {} }));
    let report = analyze(&log.0);
    let version = |id: &str| {
        report
            .tasks
            .iter()
            .find(|t| t.task_id == id)
            .unwrap()
            .orcharness_version
            .clone()
    };
    assert_eq!(version("new").as_deref(), Some("0.1.0"));
    assert_eq!(version("old"), None);
}
