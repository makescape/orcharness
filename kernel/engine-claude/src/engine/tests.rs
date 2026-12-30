use super::*;
use std::process::Command;

fn scripted(dir: &std::path::Path, mode: &str) -> Option<ClaudeEngine> {
    let Some(python) = orcharness_kernel_python::find_python() else {
        orcharness_kernel_sandbox::testing::skip("Python unavailable for the scripted transport");
        return None;
    };
    let mut command = Command::new(python);
    command
        .arg(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fake_claude.py"))
        .arg("-p")
        .env("FAKE_TURN", mode)
        .env("FAKE_LOG", dir.join("fake.log"));
    let process = ClaudeProcess::spawn(command).unwrap();
    let config = ClaudeConfig::isolated(dir);
    let turn_timeout = Duration::from_secs(5);
    let account = auth::Status::default();
    Some(ClaudeEngine {
        config,
        native: Default::default(),
        process: Some(process),
        cwd: None,
        web_search: None,
        web_search_version: None,
        turn_timeout,
        deadline: None,
        activity_window: orcharness_kernel_core::engine::ACTIVITY_WINDOW,
        last_activity: None,
        last_progress: Instant::now(),
        awaiting_answer: false,
        reasoning_cut: false,
        thinking_resumptions: 0,
        output_cut_before_answer: false,
        prompt_accepted: false,
        pending_call: None,
        steps: VecDeque::new(),
        session_id: None,
        prompt_id: None,
        steer_prompts: Default::default(),
        session_cost_usd: None,
        context_read: false,
        auth_failed: false,
        model: None,
        catalog_models: BTreeMap::new(),
        foreground_model: None,
        init_choice: None,
        result_model: None,
        model_refused: false,
        last_model_mismatch: None,
        requests: HashSet::new(),
        turn_tokens: None,
        steering_usage: Vec::new(),
        request_usage: BTreeMap::new(),
        streaming_request: None,
        plan_preview: None,
        pending_thinking: Vec::new(),
        streamed_requests: BTreeMap::new(),
        handled_permissions: HashSet::new(),
        tool_errors: BTreeMap::new(),
        stopped: None,
        exit: None,
        failed: None,
        continuable: false,
        rejected_window: None,
        assistant_error: None,
        refusal: None,
        refused_by_every_model: false,
        permission_mode: ClaudePermissionMode::Default,
        applied_permission_mode: Some(ClaudePermissionMode::Default),
        stop_probe: Default::default(),
        input: Default::default(),
        account,
    })
}

#[test]
fn claude_reconfigures_auto_compaction_on_the_same_sdk_session() {
    let dir = tempfile::tempdir().unwrap();
    let Some(mut engine) = scripted(dir.path(), "text") else {
        return;
    };
    let mut choice = ModelChoice::default();
    choice.model_context.auto_compact = AutoCompact::Off;
    assert!(engine.set_model(&choice).is_err());
    engine.config.sdk_bridge = Some(dir.path().join("bridge"));
    for policy in [
        AutoCompact::Off,
        AutoCompact::Tokens(500000),
        AutoCompact::Auto,
    ] {
        choice.model_context.auto_compact = policy;
        engine.set_model(&choice).unwrap();
        assert_eq!(engine.auto_compact(), policy);
    }
    engine.config.harness_compaction = true;
    choice.model_context.auto_compact = AutoCompact::Off;
    engine.set_model(&choice).unwrap();
    let log = std::fs::read_to_string(dir.path().join("fake.log")).unwrap();
    let changes: Vec<_> = log
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap()["received"]["request"].clone())
        .filter(|r| r["subtype"] == "apply_flag_settings")
        .collect();
    assert_eq!(changes.len(), 3);
    assert_eq!(changes[0]["settings"]["autoCompactEnabled"], false);
    assert_eq!(changes[1]["settings"]["autoCompactWindow"], 500000);
    assert_eq!(changes[2]["settings"]["autoCompactWindow"], Value::Null);
}

#[test]
fn native_auto_compaction_is_session_only_and_reversible() {
    let request = compact_settings(AutoCompact::Off).unwrap();
    assert_eq!(request["subtype"], "apply_flag_settings");
    for key in [
        "autoCompactEnabled",
        "precomputeCompactionEnabled",
        "idleCompaction",
    ] {
        assert_eq!(request["settings"][key], false);
        assert!(compact_settings(AutoCompact::Auto).unwrap()["settings"][key].is_null());
    }
    let limited = compact_settings(AutoCompact::Tokens(500000)).unwrap();
    assert_eq!(limited["settings"]["autoCompactWindow"], 500000);
    assert!(limited["settings"]["autoCompactEnabled"].is_null());
    assert!(compact_settings(AutoCompact::Tokens(99999)).is_err());
    assert!(compact_settings(AutoCompact::Tokens(1000001)).is_err());
    assert!(compact_settings(AutoCompact::Percent(70)).is_err());
}

#[test]
fn overlapping_claude_tool_calls_both_receive_answers() {
    let dir = tempfile::tempdir().unwrap();
    let Some(mut engine) = scripted(dir.path(), "parallel_tools") else {
        return;
    };
    engine.start_turn("Do it").unwrap();
    let first = loop {
        match engine.next(None).unwrap() {
            EngineStep::UseTool { id, .. } => break id,
            EngineStep::Done => panic!("missing first request"),
            _ => {}
        }
    };
    assert_eq!(first, "mcp-41");
    loop {
        match engine.next(None).unwrap() {
            EngineStep::Say { text } if text == "Waiting" => break,
            EngineStep::UseTool { .. } | EngineStep::Done => {
                panic!("the pending call was replaced")
            }
            _ => {}
        }
    }
    let mut answer = Some(ToolResult::Completed {
        id: first,
        output: json!({"status": "ok", "stdout": "1"}),
        images: Vec::new(),
    });
    while !matches!(engine.next(answer.take()).unwrap(), EngineStep::Done) {}
    let log = std::fs::read_to_string(dir.path().join("fake.log")).unwrap();
    let entries: Vec<Value> = log
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert!(entries.iter().any(|e| e["first"] == false));
    assert!(entries.iter().any(|e| e["second"] == true));
}

#[test]
fn an_overloaded_result_after_steering_keeps_its_refusal_and_reports_the_undelivered_message() {
    let dir = tempfile::tempdir().unwrap();
    let Some(mut engine) = scripted(dir.path(), "steer_overloaded") else {
        return;
    };
    engine.start_turn("Opening prompt").unwrap();
    // The fake emits the SDK's frames directly, so no SDK process or provider is needed.
    engine.config.sdk_bridge = Some(dir.path().join("fake-sdk"));
    assert_eq!(engine.steer("Focus on the tests."), SteeringResult::Steered);
    let mut undelivered = false;
    let mut reported = false;
    let error = loop {
        match engine.next(None) {
            Ok(EngineStep::Event { kind, .. }) if kind == "claude.steering_undelivered" => {
                undelivered = true
            }
            Ok(EngineStep::Usage(tokens)) if tokens.iter().any(|u| u.output == 4) => {
                reported = true
            }
            Ok(EngineStep::Done) => panic!("missing overloaded result"),
            Ok(_) => {}
            Err(error) => break error,
        }
    };
    assert_eq!(
        engine.refusal(),
        Some(orcharness_kernel_core::refusal::Refusal::Overloaded)
    );
    assert!(error.0.contains("Overloaded"), "{error}");
    assert!(undelivered && reported);
    assert!(engine.exited().is_none());
}

/// Two messages in a row, each answered in a provider turn of its own: the turn ends with
/// the last one, never before.
#[test]
fn two_steers_in_a_row_keep_the_turn_until_both_were_read() {
    let dir = tempfile::tempdir().unwrap();
    let Some(mut engine) = scripted(dir.path(), "steer_two") else {
        return;
    };
    engine.start_turn("Opening prompt").unwrap();
    engine.config.sdk_bridge = Some(dir.path().join("fake-sdk"));
    // From another thread, as while a tool runs.
    let line = engine.steering_line().unwrap();
    let sent = std::thread::spawn(move || ["In German.", "And short."].map(line));
    assert_eq!(sent.join().unwrap(), [SteeringResult::Steered; 2]);
    let mut results = 0;
    loop {
        match engine.next(None).unwrap() {
            EngineStep::Usage(_) => results += 1,
            EngineStep::Done => break,
            _ => {}
        }
    }
    assert_eq!(results, 3);
    assert!(engine.steers().is_empty());
    assert!(engine.steering_line().is_none(), "no request runs");
}

/// A result that says nothing of a message given to its turn: never taken for read.
#[test]
fn a_result_that_names_no_message_ends_the_turn_as_a_failure() {
    let dir = tempfile::tempdir().unwrap();
    let Some(mut engine) = scripted(dir.path(), "steer_unnamed") else {
        return;
    };
    engine.start_turn("Opening prompt").unwrap();
    engine.config.sdk_bridge = Some(dir.path().join("fake-sdk"));
    assert_eq!(engine.steer("In German."), SteeringResult::Steered);
    let error = loop {
        match engine.next(None) {
            Ok(EngineStep::Done) => panic!("the turn ended as if the message was read"),
            Ok(_) => {}
            Err(error) => break error,
        }
    };
    assert!(error.0.contains("did not confirm"), "{error}");
}

#[test]
fn a_steer_run_in_a_second_provider_turn_reports_both_turns_cumulatively() {
    let dir = tempfile::tempdir().unwrap();
    let Some(mut engine) = scripted(dir.path(), "steer_queued") else {
        return;
    };
    engine.start_turn("Opening prompt").unwrap();
    engine.config.sdk_bridge = Some(dir.path().join("fake-sdk"));
    assert_eq!(engine.steer("Focus on the tests."), SteeringResult::Steered);
    let mut reports = Vec::new();
    loop {
        match engine.next(None).unwrap() {
            EngineStep::Usage(tokens) => {
                reports.push(tokens.iter().fold((0, 0), |(cache, output), u| {
                    (cache + u.cache_read, output + u.output)
                }));
            }
            EngineStep::Done => break,
            _ => {}
        }
    }
    assert_eq!(reports, [(2_000_000, 4), (2_060_000, 7)]);
    let receipt = engine.stop_with_usage("late Stop");
    assert!(receipt.complete);
    assert_eq!(
        receipt.report.iter().map(|u| u.cache_read).sum::<u64>(),
        2_060_000
    );
}

#[test]
fn a_late_init_cannot_replace_or_clear_the_session_id() {
    let dir = tempfile::tempdir().unwrap();
    let Some(mut engine) = scripted(dir.path(), "hang") else {
        return;
    };
    engine.session_id = Some("reserved".into());
    for session in [json!("reserved"), json!("different"), Value::Null] {
        engine
            .handle(
                json!({
                    "type": "system", "subtype": "init", "session_id": session, "tools": [TOOL_ID]
                }),
                false,
            )
            .unwrap();
        assert_eq!(engine.runtime_session().as_deref(), Some("reserved"));
    }
    assert_eq!(
        engine
            .steps
            .iter()
            .filter(|s| matches!(s,
        EngineStep::Event { kind, .. } if kind == "claude.init"))
            .count(),
        1
    );
}

#[test]
fn only_an_unanswered_main_thread_output_cut_in_orcharness_kernel_mode_triggers_recovery() {
    let dir = tempfile::tempdir().unwrap();
    let Some(mut engine) = scripted(dir.path(), "hang") else {
        return;
    };
    for (mode, parent, block, stop, expected) in [
        (Mode::Orcharness, None, "thinking", "max_tokens", true),
        (Mode::Orcharness, None, "text", "max_tokens", false),
        (Mode::Orcharness, None, "tool_use", "max_tokens", false),
        (Mode::Orcharness, None, "thinking", "end_turn", false),
        (
            Mode::Orcharness,
            Some("parent"),
            "thinking",
            "max_tokens",
            false,
        ),
        (Mode::Native, None, "thinking", "max_tokens", false),
    ] {
        engine.config.mode = mode;
        for event in [
            json!({"type":"message_start", "message":{"model":"claude-fake"}}),
            json!({"type":"content_block_start", "content_block":{"type":block}}),
            json!({"type":"message_delta", "delta":{"stop_reason":stop}}),
            json!({"type":"message_stop"}),
        ] {
            engine
                .handle(
                    json!({"type":"stream_event", "parent_tool_use_id":parent, "event":event}),
                    false,
                )
                .unwrap();
        }
        assert_eq!(std::mem::take(&mut engine.reasoning_cut), expected);
    }
}

/// Claude 5.1 and later write what they say before a tool call in a second thinking block: the
/// user reads it as a message, as in T3 Code. A thinking block alone, one followed by text or
/// by another response, and an older model's stay reasoning; an empty first block counts.
#[test]
fn a_second_thinking_block_before_a_tool_call_is_said_to_the_user() {
    let dir = tempfile::tempdir().unwrap();
    let Some(mut engine) = scripted(dir.path(), "hang") else {
        return;
    };
    let thinking = |text: &str| json!({"type": "thinking", "thinking": text});
    let tool =
        || json!({"type": "tool_use", "id": "t1", "name": "mcp__kernel__run_code", "input": {}});
    let text = || json!({"type": "text", "text": "Done."});
    let mut told = |model: &str, frames: &[(&str, Option<&str>, Value)]| {
        engine.steps.clear();
        for (response, parent, block) in frames {
            let message = json!({"id": response, "model": model, "content": [block]});
            engine
                .handle(
                    json!({"type": "assistant", "parent_tool_use_id": parent, "message": message}),
                    false,
                )
                .unwrap();
        }
        engine
            .handle(json!({"type": "result", "subtype": "success"}), false)
            .unwrap();
        let steps = engine.steps.drain(..).filter_map(|step| match step {
            EngineStep::Say { text } => Some(format!("say {text}")),
            EngineStep::Event { kind, payload } if kind == "claude.reasoning" => {
                Some(format!("thought {}", payload["text"].as_str().unwrap()))
            }
            _ => None,
        });
        steps.collect::<Vec<_>>()
    };
    let opus = "claude-opus-5-6";
    let update = [
        ("a", None, thinking("Why.")),
        ("a", None, thinking("29 of 30 pass.")),
        ("a", None, tool()),
    ];
    assert_eq!(told(opus, &update), ["thought Why.", "say 29 of 30 pass."]);
    let hidden = [
        ("b", None, thinking("")),
        ("b", None, thinking("I install.")),
        ("b", None, tool()),
    ];
    assert_eq!(told(opus, &hidden), ["say I install."]);
    assert_eq!(
        told(opus, &[("c", None, thinking("Why.")), ("c", None, tool())]),
        ["thought Why."]
    );
    let answered = [
        ("d", None, thinking("Why.")),
        ("d", None, thinking("More.")),
        ("d", None, text()),
    ];
    assert_eq!(
        told(opus, &answered),
        ["thought Why.", "thought More.", "say Done."]
    );
    let apart = [
        ("e", None, thinking("Why.")),
        ("f", None, thinking("Else.")),
        ("f", None, tool()),
    ];
    assert_eq!(told(opus, &apart), ["thought Else.", "thought Why."]);
    let older = [
        ("g", None, thinking("Why.")),
        ("g", None, thinking("More.")),
        ("g", None, tool()),
    ];
    for model in [
        "claude-opus-5",
        "claude-opus-5-20260101",
        "claude-opus-4-8",
        "claude-fake",
    ] {
        assert_eq!(
            told(model, &older),
            ["thought Why.", "thought More."],
            "{model}"
        );
    }
    let interleaved = [
        ("same", None, thinking("Why.")),
        ("same", None, thinking("My update.")),
        ("same", Some("child"), tool()),
        ("same", Some("child"), thinking("Child reasoning.")),
        ("same", None, tool()),
    ];
    assert_eq!(
        told(opus, &interleaved),
        ["thought Why.", "say My update.", "thought Child reasoning."]
    );
}

#[test]
fn only_a_literal_true_marks_an_output_cut_as_resumable() {
    let dir = tempfile::tempdir().unwrap();
    let Some(mut engine) = scripted(dir.path(), "hang") else {
        return;
    };
    for (top, nested, interrupting, expected) in [
        (json!(false), json!("true"), false, true),
        (json!(1), Value::Null, false, true),
        (json!(true), json!(false), false, false),
        (Value::Null, json!(true), false, false),
        (json!(true), Value::Null, true, false),
    ] {
        for event in [
            json!({"type":"message_start", "message":{"id":"msg_cut","model":"claude-fake"}}),
            json!({"type":"message_delta", "resumable":top,
                "delta":{"stop_reason":"max_tokens", "resumable":nested}}),
        ] {
            engine
                .handle(json!({"type":"stream_event", "event":event}), interrupting)
                .unwrap();
        }
        assert_eq!(std::mem::take(&mut engine.reasoning_cut), expected);
    }
    assert_eq!(engine.thinking_resumptions, 2);
}

/// A turn the harness stops before its result: the output each request announced is reported
/// (its largest value, the blocks repeat it). Incomplete when Claude Code is gone and its
/// result never comes (`crash`); complete when the interrupt drains it (`hang`, whose aborted
/// result counts nothing more).
#[test]
fn a_stopped_turn_reports_the_output_its_requests_announced() {
    let block = |output: u64| {
        json!({"type":"assistant", "message":{"id":"msg-1", "model":"claude-opus-5-5",
            "usage":{"input_tokens":100, "output_tokens":output},
            "content":[{"type":"text","text":"checking"}]}})
    };
    for (mode, complete) in [("crash", false), ("hang", true)] {
        let dir = tempfile::tempdir().unwrap();
        let Some(mut engine) = scripted(dir.path(), mode) else {
            return;
        };
        engine.start_turn("Review").unwrap();
        for output in [3, 40, 12] {
            engine.handle(block(output), false).unwrap();
        }
        let receipt = engine.stop_with_usage("cell limit");
        assert_eq!(receipt.complete, complete, "{mode}");
        let total: (u64, u64) = receipt
            .report
            .iter()
            .fold((0, 0), |(i, o), u| (i + u.input, o + u.output));
        assert_eq!(total, (100, 40), "{mode}");
    }
    // A turn whose result came counts its output there: nothing is announced twice.
    let dir = tempfile::tempdir().unwrap();
    let Some(mut engine) = scripted(dir.path(), "hang") else {
        return;
    };
    engine.start_turn("Review").unwrap();
    engine.handle(block(40), false).unwrap();
    engine
        .handle(
            json!({"type":"result", "is_error":false, "result":"done",
            "usage":{"input_tokens":100, "output_tokens":55}}),
            false,
        )
        .unwrap();
    let after: u64 = engine
        .stop_with_usage("late")
        .report
        .iter()
        .map(|u| u.output)
        .sum();
    assert_eq!(after, 55);
}

#[cfg(unix)]
#[test]
fn stop_is_bounded_even_when_the_bridge_wont_read_the_abort_reply() {
    let dir = tempfile::tempdir().unwrap();
    let Some(mut engine) = scripted(dir.path(), "hang") else {
        return;
    };
    let mut command = Command::new("/bin/sh");
    command
        .args(["-c", "read line; exec sleep 2"])
        .env("ORCHARNESS_KERNEL_SDK_BRIDGE", "1");
    engine.process = Some(ClaudeProcess::spawn(command).unwrap());
    engine.config.request_timeout = Duration::from_millis(100);
    engine.start_turn("Review").unwrap();
    engine.pending_call = Some(PendingCall::Tool {
        request_id: json!("x".repeat(1 << 20)),
        rpc_id: json!(42),
    });
    let started = Instant::now();
    let receipt = engine.stop_with_usage("Stop");
    assert!(!receipt.complete);
    assert!(
        started.elapsed() < Duration::from_secs(1),
        "{:?}",
        started.elapsed()
    );
}

#[test]
fn mail_claude_acceptance_waits_for_provider_content_and_resets_each_turn() {
    for (mode, accepted) in [("auth", false), ("crash", false), ("native", true)] {
        let dir = tempfile::tempdir().unwrap();
        let Some(mut engine) = scripted(dir.path(), mode) else {
            return;
        };
        engine.start_turn("Read this mail").unwrap();
        assert!(!engine.prompt_accepted());
        loop {
            match engine.next(None) {
                Ok(EngineStep::Done) | Err(_) => break,
                _ => {}
            }
        }
        assert_eq!(engine.prompt_accepted(), accepted, "{mode}");
        if mode == "native" {
            engine.start_turn("Second prompt").unwrap();
            assert!(!engine.prompt_accepted(), "previous turn leaked acceptance");
            engine
                .handle(
                    json!({"type":"result", "is_error":true, "result":"prompt rejected"}),
                    false,
                )
                .unwrap();
            assert!(!engine.prompt_accepted());
            for message in [
                json!({"type":"system", "subtype":"init", "tools":["mcp__kernel__run_code"]}),
                json!({"type":"assistant", "message":{"model":"<synthetic>","content":[{"type":"text","text":"rejected"}]}}),
                json!({"type":"stream_event", "event":{"type":"error"}}),
                json!({"type":"stream_event", "event":{"type":"message_start"}}),
                json!({"type":"assistant", "message":{"content":[{"type":"text"}]}}),
            ] {
                engine.handle(message, false).unwrap();
                assert!(
                    !engine.prompt_accepted(),
                    "local or invalid event accepted mail"
                );
            }
            engine.handle(json!({"type":"assistant", "message":{"content":[{"type":"text","text":"valid response"}]}}), false).unwrap();
            engine
                .handle(json!({"type":"result", "is_error":true}), false)
                .unwrap();
            assert!(
                engine.prompt_accepted(),
                "later failure lost provider acceptance"
            );
        }
    }
}

#[test]
fn web_search_only_advertises_websearch_and_reports_usage() {
    if orcharness_kernel_sandbox::testing::backend_or_skip().is_none()
        || orcharness_kernel_sandbox::unwrapped()
    {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let Some(mut engine) = scripted(dir.path(), "web_search") else {
        return;
    };
    // The fake transport is deliberately unsandboxed. Production builds a
    // fresh engine profile in connect_web_search.
    engine.web_search = Some(
        orcharness_kernel_core::engine::WebSearchSandbox::new(dir.path(), &dir.path().join("data"))
            .unwrap(),
    );
    let search = engine.web_search.as_ref().unwrap();
    let command = engine.config.one_shot_command(&search.cwd, search).unwrap();
    let args: Vec<_> = command
        .get_args()
        .map(|arg| arg.to_str().unwrap())
        .collect();
    assert!(args.windows(2).any(|pair| pair == ["--tools", "WebSearch"]));
    assert!(args
        .windows(2)
        .any(|pair| pair == ["--allowedTools", "WebSearch"]));
    assert!(args
        .windows(2)
        .any(|pair| pair == ["--permission-mode", "dontAsk"]));
    assert!(args.contains(&"--no-session-persistence") && args.contains(&"--strict-mcp-config"));
    assert!(args
        .windows(2)
        .any(|pair| pair == ["--mcp-config", r#"{"mcpServers":{}}"#]));
    assert_ne!(search.cwd, search.worktree);
    engine.start_turn("test search").unwrap();
    let mut searched = false;
    let mut usage = Vec::new();
    let mut answer = None;
    loop {
        match engine.next(None).unwrap() {
            EngineStep::Done => break,
            EngineStep::Event { kind, .. } if kind == "web.search_performed" => searched = true,
            EngineStep::Usage(report) => usage = report,
            EngineStep::Say { text } => answer = Some(text),
            _ => {}
        }
    }
    let answer: Value = serde_json::from_str(&answer.unwrap()).unwrap();
    assert_eq!(answer[0]["title"], "Claude result");
    assert!(searched);
    assert_eq!(usage.iter().map(TokenUsage::total).sum::<u64>(), 1116);
}

#[test]
fn a_claude_side_question_disables_native_tools_mcp_and_session_persistence() {
    if orcharness_kernel_sandbox::testing::backend_or_skip().is_none()
        || orcharness_kernel_sandbox::unwrapped()
    {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let Some(engine) = scripted(dir.path(), "web_search") else {
        return;
    };
    let scope = orcharness_kernel_core::engine::WebSearchSandbox::without_tools(
        dir.path(),
        &dir.path().join("data"),
        "Only answer",
    )
    .unwrap();
    let command = engine.config.one_shot_command(&scope.cwd, &scope).unwrap();
    let args: Vec<_> = command
        .get_args()
        .map(|arg| arg.to_str().unwrap())
        .collect();
    assert!(args.windows(2).any(|pair| pair == ["--tools", ""]));
    assert!(args.windows(2).any(|pair| pair == ["--allowedTools", ""]));
    assert!(args
        .windows(2)
        .any(|pair| pair == ["--mcp-config", r#"{"mcpServers":{}}"#]));
    assert!(args
        .windows(2)
        .any(|pair| pair == ["--system-prompt", "Only answer"]));
    assert!(args.contains(&"--no-session-persistence"));
    assert!(args.contains(&"--restricted"));
    assert!(!args.contains(&"--resume"));
    assert_eq!(command.get_current_dir(), Some(scope.cwd.as_path()));
    // Its session has no tool at all; a search keeps its own and nothing else.
    let mut engine = engine;
    engine.web_search = Some(scope);
    let check = |engine: &ClaudeEngine, tools: Value| engine.check_init(&json!({"tools": tools}));
    check(&engine, json!([])).unwrap();
    assert!(check(&engine, json!(["WebSearch"])).is_err());
    engine.web_search.as_mut().unwrap().allow_web_search = true;
    check(&engine, json!(["WebSearch"])).unwrap();
    assert!(check(&engine, json!([])).is_err());
}

#[test]
fn a_turn_refused_by_a_used_up_window_says_which_and_when_it_reopens() {
    let dir = tempfile::tempdir().unwrap();
    let Some(mut engine) = scripted(dir.path(), "hang") else {
        return;
    };
    engine.start_turn("First prompt").unwrap();
    for message in [
        json!({"type":"rate_limit_event", "rate_limit_info":
            {"status":"rejected", "rateLimitType":"seven_day", "resetsAt": 1_800_000_000}}),
        json!({"type":"assistant", "error":"rate_limit", "isApiErrorMessage": true,
            "message":{"model":"<synthetic>","content":[{"type":"text","text":"You've hit your weekly limit"}]}}),
        json!({"type":"result", "is_error":true, "api_error_status":429,
            "result":"You've hit your weekly limit · resets Nov 30, 4am"}),
    ] {
        engine.handle(message, false).unwrap();
    }
    assert_eq!(
        engine.refusal(),
        Some(orcharness_kernel_core::refusal::Refusal::Quota {
            limit: Some("seven_day".into()),
            resets_at_ms: Some(1_800_000_000_000),
        })
    );
    assert!(!engine.continuable_failure());

    // The next turn starts with nothing of the last one's refusal.
    engine.start_turn("Second prompt").unwrap();
    assert_eq!(engine.refusal(), None);
    engine
        .handle(
            json!({"type":"result", "is_error":true, "api_error_status":429, "result":"Request rejected (429)"}),
            false,
        )
        .unwrap();
    assert_eq!(
        engine.refusal(),
        Some(orcharness_kernel_core::refusal::Refusal::RateLimited {
            retry_after_ms: None
        })
    );
}

#[test]
fn client_uuids_are_valid_v4_uuids_the_sdk_bridge_accepts() {
    // The bridge validates every user message's uuid (`z.uuid()`); since 0.2.0 an invalid one made
    // it stop reading, and every SDK turn waited for its time limit.
    let (a, b) = (client_uuid(), client_uuid());
    for id in [&a, &b] {
        let parts: Vec<&str> = id.split('-').collect();
        assert_eq!(
            parts.iter().map(|p| p.len()).collect::<Vec<_>>(),
            [8, 4, 4, 4, 12],
            "{id}"
        );
        assert!(
            id.bytes().all(|c| c == b'-' || c.is_ascii_hexdigit()),
            "{id}"
        );
        assert!(
            parts[2].starts_with('4') && parts[3].starts_with('a'),
            "{id}"
        );
    }
    assert_ne!(a, b);
}

/// A prepared session takes its sign-in from Claude Code's answer to `initialize` only when
/// that answer names an account signed in; anything else is left to `claude auth status`.
#[test]
fn only_an_account_named_with_its_token_source_spares_the_sign_in_check() {
    let named = json!({ "account": { "apiProvider": "firstParty", "tokenSource": "claude.ai",
        "email": "kev@exemple.test", "organization": { "name": "Acme" },
        "subscriptionType": "max" } });
    let account = account_signed_in(&named).unwrap();
    assert!(account.logged_in);
    assert_eq!(account.email.as_deref(), Some("kev@exemple.test"));
    assert_eq!(account.subscription.as_deref(), Some("max"));
    assert_eq!(account.organization.as_deref(), Some("Acme"));
    // What Claude Code 2.1.332 answers signed out, then the shapes that prove nothing.
    for unproven in [
        json!({ "account": { "apiProvider": "firstParty", "tokenSource": "none" } }),
        json!({ "account": { "tokenSource": "none", "email": "kev@exemple.test" } }),
        json!({ "account": { "tokenSource": "claude.ai" } }),
        json!({ "account": { "email": "kev@exemple.test", "subscriptionType": "max" } }),
        json!({ "account": { "tokenSource": "", "email": "" } }),
        json!({ "account": null }),
        json!({ "models": [] }),
    ] {
        assert!(account_signed_in(&unproven).is_none(), "{unproven}");
    }
}

/// A bridge replaced after its check by an older build, which refuses an argument it does
/// not know and ends before it answers `initialize`: the launch falls back once to the
/// shipped bridge. Both are scripts here, the shipped one records that it ran.
#[cfg(unix)]
#[test]
fn a_bridge_that_ends_before_initialize_falls_back_once_to_the_shipped_one() {
    use sha2::{Digest, Sha256};
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let ran = dir.path().join("shipped-ran");
    let bridge = |folder: &str, script: String| {
        let folder = dir.path().join(folder);
        std::fs::create_dir_all(&folder).unwrap();
        let path = folder.join("orcharness-kernel-claude-sdk");
        std::fs::write(&path, &script).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        let metadata = json!({ "executable": "orcharness-kernel-claude-sdk",
            "protocolVersion": crate::sdk::PROTOCOL_VERSION,
            "sha256": format!("{:x}", Sha256::digest(script.as_bytes())) });
        std::fs::write(folder.join(crate::sdk::METADATA), metadata.to_string()).unwrap();
        path
    };
    // Each reads the `initialize` request, then ends: its output closes first, every time.
    let chosen = bridge(
        "data",
        format!(
            "#!/bin/sh\nread line\necho \"error: unknown option '--orcharness-sdk-harness-compaction' {FAKE_KEY}\" >&2\nexit 2\n"
        ),
    );
    let shipped = bridge(
        "shipped",
        format!(
            "#!/bin/sh\nread line\necho ran >> '{}'\nexit 2\n",
            ran.display()
        ),
    );
    let mut config = ClaudeConfig::isolated(dir.path());
    config.program = vec!["/bin/sh".into()];
    config.sandbox = None;
    config.harness_compaction = true;
    config.request_timeout = Duration::from_secs(10);
    config.sdk_bridge = Some(chosen);
    let launched = launch_or_shipped(
        &config,
        dir.path(),
        None,
        Duration::from_secs(10),
        &Default::default(),
        || Some(shipped.clone()),
    );
    let error = launched.err().expect("both bridges end at once").error.0;
    assert!(error.starts_with(BRIDGE_ENDED), "{error}");
    assert_eq!(std::fs::read_to_string(&ran).unwrap(), "ran\n");
    // The refusal of the chosen bridge holds its stderr, the key in it masked already
    // (`masked_tail`): the log line holds neither.
    let refused = launch_with(
        &config,
        dir.path(),
        None,
        Duration::from_secs(10),
        &Default::default(),
    )
    .err()
    .unwrap()
    .error
    .0;
    assert!(refused.contains("unknown option"), "{refused}");
    assert!(!refused.contains(FAKE_KEY), "{refused}");
    let note = fallback_note(config.sdk_bridge.as_ref().unwrap(), &refused, &shipped);
    assert!(!note.contains(FAKE_KEY), "{note}");
    assert!(!note.contains("unknown option"), "{note}");
    assert!(note.contains(BRIDGE_ENDED), "{note}");
}

#[test]
fn a_transient_spawn_failure_retries_the_same_native_claude_session() {
    let dir = tempfile::tempdir().unwrap();
    let Some(mut engine) = scripted(dir.path(), "hang") else {
        return;
    };
    engine.process = None;
    engine.config.persist_session = true;
    engine.cwd = Some(dir.path().to_path_buf());
    engine.native.notes = Some(Some("Original instructions".into()));
    let mut attempts = Vec::new();
    engine
        .restore_with("S1", |config, _, _, _| {
            attempts.push(config.resume_session.clone());
            assert_eq!(
                config.extra_instructions.as_deref(),
                Some("Original instructions")
            );
            let command = if attempts.len() == 1 {
                Command::new(dir.path().join("unavailable"))
            } else {
                let mut command = Command::new("/bin/sh");
                command.args(["-c", "read line; exec sleep 5"]);
                command
            };
            let process = ClaudeProcess::spawn(command).map_err(LaunchFailure::spawn)?;
            Ok((process, json!({})))
        })
        .unwrap();
    assert_eq!(attempts, [Some("S1".to_owned()), Some("S1".to_owned())]);
    assert_eq!(engine.runtime_session().as_deref(), Some("S1"));
    assert!(engine.native.pending_note && engine.process.is_some());
}

/// A provider key as a bridge might print it on stderr.
#[cfg(unix)]
const FAKE_KEY: &str = "sk-ant-api03-FAKEFAKEFAKEFAKEFAKEFAKEFAKEFAKEFAKEFAKE";

/// Both orders a bridge may end in before it answers `initialize`, each made certain: it
/// closed its input before the request is written (`EPIPE`, the test waits for that), or it
/// read the request and ended (its output closes). Both count as ended before the answer.
#[cfg(unix)]
#[test]
fn a_bridge_ending_before_the_answer_is_seen_whichever_comes_first() {
    let initialize = |process: &mut ClaudeProcess| {
        process
            .control_watched(
                json!({ "subtype": "initialize" }),
                Duration::from_secs(10),
                &mut |_, _| Ok(false),
                &mut || Ok(()),
            )
            .unwrap_err()
    };
    let mut command = Command::new("/bin/sh");
    command.args([
        "-c",
        r#"exec 0<&-; printf '%s\n' '{"stdinClosed":true}'; exec sleep 60"#,
    ]);
    let mut process = ClaudeProcess::spawn(command).unwrap();
    assert_eq!(
        process.next(Duration::from_secs(10)).unwrap(),
        Some(json!({"stdinClosed":true}))
    );
    let error = initialize(&mut process);
    assert!(
        matches!(&error, StreamError::Write(e) if e.kind() == std::io::ErrorKind::BrokenPipe),
        "{error:?}"
    );
    assert!(ended_before_answer(&error));

    let mut command = Command::new("/bin/sh");
    command.arg("-c").arg("read line; exit 2");
    let mut process = ClaudeProcess::spawn(command).unwrap();
    let error = initialize(&mut process);
    assert!(matches!(&error, StreamError::Closed(_)), "{error:?}");
    assert!(ended_before_answer(&error));
}

/// What the rules of an organization read: the login's own word, and a key or a gateway of ours
/// whatever that login says.
#[test]
fn the_connection_is_what_the_login_says_unless_a_key_is_ours() {
    use orcharness_kernel_core::engine_env::SecretEnv;
    let dir = tempfile::tempdir().unwrap();
    let paid = |source: Option<&str>, key: bool| {
        let mut config = ClaudeConfig::isolated(dir.path());
        if key {
            let value =
                orcharness_kernel_core::engine_env::SecretValue::new("not-a-real-key".into());
            config.secret_env = SecretEnv::new(vec![("ANTHROPIC_API_KEY".into(), value)]);
        }
        let account = auth::Status {
            auth_method: source.map(str::to_owned),
            ..Default::default()
        };
        ClaudeEngine::new(config, Duration::from_secs(1), account).connection()
    };
    assert_eq!(paid(Some("claude.ai"), false), Connection::Account);
    assert_eq!(paid(Some("claude.ai"), true), Connection::Api);
    assert_eq!(paid(Some("apiKeyHelper"), false), Connection::Api);
    assert_eq!(paid(Some("api_key"), false), Connection::Api);
    assert_eq!(paid(Some("bedrock"), false), Connection::Other);
    assert_eq!(paid(None, false), Connection::Other);
}

/// With its administrator's own MCP file, Claude Code quits as soon as it is given
/// `--strict-mcp-config`, and its words name no file: ours do. Any other end is told as it was.
#[cfg(unix)]
#[test]
fn a_managed_mcp_file_is_named_when_claude_code_quits() {
    let dir = tempfile::tempdir().unwrap();
    let mut config = ClaudeConfig::isolated(dir.path());
    let quits = |said: &str| format!("read line; echo '{said}' >&2; exit 1; #");
    config.sandbox = None;
    config.request_timeout = Duration::from_secs(10);
    config.managed_mcp = dir.path().join("managed-mcp.json");
    let named = format!("{} is on this machine", config.managed_mcp.display());
    let mut start = |said: &str| {
        config.program = ["/bin/sh", "-c", &quits(said)].map(Into::into).to_vec();
        let (limit, stop) = (Duration::from_secs(10), Default::default());
        let started = launch(&config, dir.path(), None, limit, &stop);
        started.err().expect("it quits at once").error.0
    };
    assert!(!start("not signed in").contains("managed-mcp.json"));
    let theirs =
        "You cannot dynamically configure MCP servers when an enterprise MCP config is present";
    let error = start(theirs);
    assert!(error.contains(&named), "{error}");
    std::fs::write(dir.path().join("managed-mcp.json"), "{}").unwrap();
    let error = start("");
    assert!(error.starts_with("Claude Code did not start. "), "{error}");
    assert!(error.contains(&named), "{error}");
}

/// The sandbox an app's session has, which reads its project: the title starts under it too
/// (22/12/2026: it was refused in the application alone, no test granted the project).
#[cfg(unix)]
#[test]
fn a_title_starts_under_the_sandbox_of_a_session_that_reads_its_project() {
    use std::os::unix::fs::PermissionsExt;
    if orcharness_kernel_sandbox::testing::backend_or_skip().is_none()
        || orcharness_kernel_sandbox::unwrapped()
    {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let Some(mut engine) = scripted(dir.path(), "hang") else {
        return;
    };
    let (data, project) = (dir.path().join("data"), dir.path().join("project"));
    let program = dir.path().join("install").join("claude");
    for folder in [&data, &project, &dir.path().join("install")] {
        std::fs::create_dir_all(folder).unwrap();
    }
    let reply = json!({"type": "result", "subtype": "success", "is_error": false,
        "result": "API de production", "usage": {}});
    let script = format!(
        "#!/bin/sh\nls '{}' >/dev/null 2>&1 && exit 3\nprintf '%s' '{reply}'\n",
        project.display()
    );
    std::fs::write(&program, script).unwrap();
    std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
    engine.config = ClaudeConfig::isolated(&data);
    engine.config.program = vec![program.into()];
    let flags = orcharness_kernel_core::flags::Flags::default();
    engine.config.sandbox =
        orcharness_kernel_core::engine::engine_sandbox(&data, &flags, Some(&project)).unwrap();
    assert!(engine.config.sandbox.is_some());
    engine.set_cwd(project);
    let reply = engine.session_title_request().unwrap()("Crée une API".into(), &|| false);
    assert_eq!(reply.title.as_deref(), Ok("API de production"));
}

/// The search's profile denies the data directory whether its engine ran with no profile
/// (`engine.sandbox` off) or with one, whose own denied folders it keeps: the one Claude
/// Code is given, with a program installed elsewhere than the data.
#[test]
fn a_search_never_reads_the_data_directory_whatever_its_engine_had() {
    if orcharness_kernel_sandbox::testing::backend_or_skip().is_none()
        || orcharness_kernel_sandbox::unwrapped()
    {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    let private = dir.path().join("private");
    let search = orcharness_kernel_core::engine::WebSearchSandbox::new(dir.path(), &data).unwrap();
    // Its engine unconfined, then confined with a denied folder of its own.
    let parents = [
        None,
        Some(orcharness_kernel_sandbox::EngineSandbox {
            denied: vec![private.clone()],
            ..Default::default()
        }),
    ];
    for parent in parents {
        let kept = parent.is_some();
        let mut config = ClaudeConfig::isolated(&data);
        config.sandbox = parent;
        let config = ClaudeEngine::web_search_config(config, &search).unwrap();
        let profile = config
            .sandbox
            .unwrap()
            .profile(&dir.path().join("install"), &[]);
        assert!(profile.denied.contains(&data), "{:?}", profile.denied);
        assert_eq!(
            profile.denied.contains(&private),
            kept,
            "{:?}",
            profile.denied
        );
        assert!(!profile.readable.contains(&data), "{:?}", profile.readable);
    }
}

#[test]
fn only_a_refusal_the_asked_fallback_model_also_refused_asks_for_a_new_session() {
    let dir = tempfile::tempdir().unwrap();
    let Some(mut engine) = scripted(dir.path(), "hang") else {
        return;
    };
    let refused = |subtype: &str| {
        json!({"type":"system", "subtype": subtype, "api_refusal_category":"reasoning_extraction",
            "original_model":"claude-opus-5", "fallback_model": null})
    };
    let failed = json!({"type":"result", "is_error":true,
        "result":"API Error: Opus 5's safeguards flagged this message"});
    for (fallback, subtype, expected) in [
        (true, "model_refusal_fallback", false),
        (true, "model_refusal_no_fallback", true),
        // Without a fallback asked for, the model under test refused alone: the turn fails.
        (false, "model_refusal_no_fallback", false),
    ] {
        engine.config.refusal_fallback = fallback;
        engine.start_turn("Prompt").unwrap();
        engine.handle(refused(subtype), false).unwrap();
        engine.handle(failed.clone(), false).unwrap();
        assert_eq!(
            engine.refused_by_every_model(),
            expected,
            "{fallback} {subtype}"
        );
    }
    engine.start_turn("Next prompt").unwrap();
    assert!(!engine.refused_by_every_model(), "reset for each turn");
}

/// D3': only a confirmed `auto` mode judges the cells; a fallback Claude Code reports ends it.
#[test]
fn the_cells_count_as_judged_only_while_claude_code_runs_its_auto_mode() {
    let dir = tempfile::tempdir().unwrap();
    let Some(mut engine) = scripted(dir.path(), "text") else {
        return;
    };
    assert!(!engine.judges_cells(), "the default mode judges nothing");
    engine.permission_mode = ClaudePermissionMode::Auto;
    assert!(!engine.judges_cells(), "asked, not applied yet");
    engine.applied_permission_mode = Some(ClaudePermissionMode::Auto);
    assert!(engine.judges_cells());
    let status = json!({ "type": "system", "subtype": "status", "permissionMode": "default" });
    engine.handle(status, false).unwrap();
    assert!(
        !engine.judges_cells(),
        "Claude Code fell back to another mode"
    );
    // Its `system/init` saying another mode does the same, and its own mode does not; the
    // init of another session changes nothing.
    engine.session_id = Some("s-1".into());
    for (session, reported, judged) in [
        ("s-1", "auto", true),
        ("s-2", "default", true),
        ("s-1", "default", false),
    ] {
        engine.applied_permission_mode = Some(ClaudePermissionMode::Auto);
        let init = json!({
            "type": "system", "subtype": "init", "session_id": session,
            "permissionMode": reported, "model": "claude-opus-5-5", "tools": [TOOL_ID],
        });
        engine.handle(init, false).unwrap();
        assert_eq!(engine.judges_cells(), judged, "{session} {reported}");
    }
    engine.applied_permission_mode = Some(ClaudePermissionMode::Auto);
    engine.config.mode = Mode::Native;
    assert!(
        !engine.judges_cells(),
        "a native session's own tools are not cells"
    );
}
