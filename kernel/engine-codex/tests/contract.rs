//! Contract with the installed Codex (`ORCHARNESS_KERNEL_CODEX`, else `codex` on the
//! PATH): pinned version, app-server protocol used by orcharness, and the tools an
//! orcharness thread exposes to the model. Except for the ignored live web search, only
//! `--version`, `app-server generate-json-schema`, `debug models` and
//! `debug prompt-input`, in a temporary CODEX_HOME.
//!
//! The default contract is the pinned version's; ORCHARNESS_KERNEL_CODEX_CONTRACT_VERSION selects
//! an exact candidate for local validation. Without Codex, or with another
//! version, the tests are skipped (`orcharness_kernel_sandbox::testing::skip`, which names
//! the version found), unless `ORCHARNESS_KERNEL_CONTRACT_REQUIRED=1` (CI): then they fail.
//! The program is `CodexConfig::isolated`'s (the pinned release kept by the standalone
//! installer, else `codex` on the PATH), never the CLI's `CodexConfig::on_machine`, which
//! takes the machine's latest: by default a newer installed Codex is skipped, not validated.
#![cfg(unix)]
use orcharness_kernel_engine_codex::tools::ToolSet;
use orcharness_kernel_engine_codex::{CodexConfig, CODEX_VERSION};
use orcharness_kernel_sandbox::testing::skip;
use serde_json::Value;
use std::collections::BTreeMap;
use std::path::Path;
use std::process::Command;

/// A orcharness-mode config in a fresh CODEX_HOME, or `None` once the test is
/// skipped: no Codex, or not the pinned one.
#[track_caller]
fn codex(dir: &Path) -> Option<CodexConfig> {
    let mut config = CodexConfig::isolated(dir);
    let expected = std::env::var("ORCHARNESS_KERNEL_CODEX_CONTRACT_VERSION")
        .unwrap_or_else(|_| CODEX_VERSION.to_owned());
    config.accepted_versions = vec![expected.clone()];
    let program = config.program.first()?.clone();
    let Some(output) = Command::new(&program)
        .arg("--version")
        .output()
        .ok()
        .filter(|o| o.status.success())
    else {
        skip(format_args!(
            "Codex not found ({program:?}); give Codex {CODEX_VERSION} with ORCHARNESS_KERNEL_CODEX"
        ));
        return None;
    };
    // `codex-cli 0.164.0`
    let printed = String::from_utf8_lossy(&output.stdout);
    let version = printed.split_whitespace().last().unwrap_or("?");
    if version != expected {
        skip(format_args!(
            "Codex {version} found ({program:?}), contract asked for {expected}; give that Codex with ORCHARNESS_KERNEL_CODEX"
        ));
        return None;
    }
    Some(config)
}

fn run(config: &CodexConfig, args: &[&str], extra: &[std::ffi::OsString]) -> Vec<u8> {
    let (program, leading) = config.program.split_first().unwrap();
    let output = Command::new(program)
        .args(leading)
        .args(args)
        .args(extra)
        .env("CODEX_HOME", &config.codex_home)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "codex {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    output.stdout
}

#[test]
fn the_installed_codex_is_the_expected_version_and_starts_with_orcharness_kernel_flags() {
    let dir = tempfile::tempdir().unwrap();
    let Some(config) = codex(dir.path()) else {
        return;
    };
    // An unknown feature name or config key makes app-server refuse to start.
    let (_server, version) = config.connect_versioned().unwrap();
    assert_eq!(
        version.as_deref(),
        Some(config.accepted_versions[0].as_str())
    );
}

#[test]
#[ignore = "requires a supported Codex CLI, a signed-in account and provider network access"]
fn live_caller_output_schema_is_validated_through_codex() {
    use orcharness_kernel_core::engine::Engine;
    use orcharness_kernel_core::flags::{write_file, Flag};
    use orcharness_kernel_core::output_schema::OutputSchema;
    use orcharness_kernel_core::permissions::{Decision, PermissionMode, StaticApprover};
    use orcharness_kernel_core::{Harness, HarnessConfig, NullSink};
    use orcharness_kernel_engine_codex::engine::CodexEngine;
    use serde_json::json;
    use std::sync::Arc;
    use std::time::Duration;

    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    std::fs::create_dir(&data).unwrap();
    let Some(config) = codex(&data) else { return };
    let folder = dir.path().join("project");
    std::fs::create_dir(&folder).unwrap();
    write_file(&data, Flag::PythonEnv, Some(false)).unwrap();
    let harness = Harness::open(
        HarnessConfig::new(data),
        Arc::new(StaticApprover(Decision::Deny {
            reason: "Fixture uses no tools".into(),
        })),
        Arc::new(NullSink),
    )
    .unwrap();
    let mut task = harness
        .create_task_in_folder_with(&folder, "codex-structured", PermissionMode::Auto, None)
        .unwrap();
    let mut engine =
        CodexEngine::connect(config.with_cli_login(), Duration::from_secs(60)).unwrap();
    engine.set_cwd(folder);
    let schema = OutputSchema::parse(json!({
        "type":"object", "properties":{"verdict":{"type":"string","enum":["pass"]}},
        "required":["verdict"], "additionalProperties":false
    }))
    .unwrap();
    engine.set_output_schema(Some(schema)).unwrap();
    let summary = harness
        .run_turn(
            &mut task,
            "Report a passing verdict. No tools are needed.",
            &mut engine,
        )
        .unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(summary.messages.last().unwrap()).unwrap(),
        json!({"verdict":"pass"})
    );
    harness.close_task(task).unwrap();
}

#[test]
#[ignore = "uses the Codex CLI account and a real web search with a declared MCP server"]
fn live_web_search_through_codex_with_mcp_configured() {
    use orcharness_kernel_core::engine::{Engine, EngineError, ScriptedEngine};
    use orcharness_kernel_core::harness::AgentDeadline;
    use orcharness_kernel_core::permissions::{Decision, PermissionMode, StaticApprover};
    use orcharness_kernel_core::{Harness, HarnessConfig, NullSink};
    use orcharness_kernel_engine_codex::engine::CodexEngine;
    use std::sync::Arc;

    fn connect(
        data: &Path,
        worktree: &Path,
        deadline: &AgentDeadline,
        _: &orcharness_kernel_core::harness::Borrowable<'_>,
    ) -> Result<Box<dyn Engine>, EngineError> {
        let mut config = CodexConfig::isolated(data).with_cli_login();
        config.accepted_versions = vec![config
            .installed_version()
            .expect("installed Codex")
            .expect("Codex version")];
        std::fs::create_dir_all(&config.codex_home).unwrap();
        std::fs::write(
            config.codex_home.join("config.toml"),
            "[mcp_servers.\"contract.server\"]\ncommand = \"/usr/bin/false\"\nenabled = true\n",
        )
        .unwrap();
        Ok(Box::new(CodexEngine::connect_web_search(
            config, worktree, data, deadline,
        )?))
    }

    let dir = tempfile::tempdir().unwrap();
    let folder = dir.path().join("project");
    std::fs::create_dir(&folder).unwrap();
    let mut config = HarnessConfig::new(dir.path().join("data"));
    config.web_search_fallback = Some(connect);
    let harness = Harness::open(
        config,
        Arc::new(StaticApprover(Decision::Allow)),
        Arc::new(NullSink),
    )
    .unwrap();
    let mut task = harness
        .create_task_in_folder_with(&folder, "codex-search", PermissionMode::Full, None)
        .unwrap();
    let mut parent = ScriptedEngine::from_cells(&[
        "any(row['url'].startswith(('http://', 'https://')) for row in orcharness.web_search('Python tomllib official documentation'))",
    ]);
    harness.run_turn(&mut task, "Search", &mut parent).unwrap();
    let events = harness.journal().task_events(&task.id).unwrap();
    let outcome = &events
        .iter()
        .find(|event| event.kind == "kernel.result")
        .unwrap()
        .payload["outcome"];
    assert_eq!(outcome["value"], "True", "{outcome}");
    let started = &events
        .iter()
        .find(|event| event.kind == "runtime.auxiliary_started")
        .unwrap()
        .payload;
    assert_eq!(started["role"], "web_search");
    assert_eq!(started["engine"], "codex");
    assert!(
        started["version"].as_str().is_some_and(|v| !v.is_empty()),
        "{started}"
    );
}

#[test]
fn the_installed_codex_starts_under_the_engine_sandbox() {
    if orcharness_kernel_sandbox::testing::backend_or_skip().is_none() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let Some(mut config) = codex(dir.path()) else {
        return;
    };
    config.sandbox = Some(orcharness_kernel_engine_codex::EngineSandbox::default());
    let (mut server, version) = config.connect_versioned().unwrap();
    assert_eq!(
        version.as_deref(),
        Some(config.accepted_versions[0].as_str())
    );
    // Signed out in this CODEX_HOME: the answer comes back without an error.
    let account = orcharness_kernel_engine_codex::auth::account(&mut server).unwrap();
    assert!(account.kind.is_none());
}

fn read_schema(path: &Path) -> Value {
    serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap()
}

/// Every schema of the bundle by name: one file per type, plus the
/// definitions of the bundled files.
fn schemas(dir: &Path) -> BTreeMap<String, Value> {
    let mut all = BTreeMap::new();
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.extension().is_none_or(|e| e != "json") {
            continue;
        }
        let schema = read_schema(&path);
        if let Some(definitions) = schema.get("definitions").and_then(Value::as_object) {
            for (name, definition) in definitions {
                all.entry(name.clone())
                    .or_insert_with(|| definition.clone());
            }
        }
        let name = path.file_stem().unwrap().to_string_lossy().into_owned();
        all.insert(name, schema);
    }
    all
}

fn methods(schemas: &BTreeMap<String, Value>, union: &str) -> Vec<String> {
    schemas[union]["oneOf"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|v| v.pointer("/properties/method/enum")?.as_array())
        .flatten()
        .filter_map(|m| m.as_str().map(str::to_owned))
        .collect()
}

#[track_caller]
fn assert_fields(name: &str, schema: &Value, used: &[&str]) {
    let available = schema["properties"]
        .as_object()
        .unwrap_or_else(|| panic!("type {name} without properties"));
    let missing: Vec<_> = used
        .iter()
        .filter(|field| !available.contains_key(**field))
        .collect();
    assert!(missing.is_empty(), "{name}: {missing:?} missing");
}

fn schema_node<'a>(document: &'a Value, node: &'a Value) -> &'a Value {
    let Some(reference) = node["$ref"].as_str() else {
        return node;
    };
    reference
        .strip_prefix('#')
        .and_then(|pointer| document.pointer(pointer))
        .unwrap_or_else(|| panic!("unresolved local schema reference {reference}"))
}

fn tagged_variant<'a>(schema: &'a Value, kind: &str) -> &'a Value {
    schema["oneOf"]
        .as_array()
        .unwrap()
        .iter()
        .find(|variant| {
            variant.pointer("/properties/type/enum") == Some(&serde_json::json!([kind]))
        })
        .unwrap_or_else(|| panic!("{}: {kind} variant missing", schema["title"]))
}

fn assert_login_contract(out: &Path) {
    let params = read_schema(&out.join("v2/LoginAccountParams.json"));
    let reply = read_schema(&out.join("v2/LoginAccountResponse.json"));
    let flows: [(&str, &[&str], &[&str]); 3] = [
        ("chatgpt", &["type"], &["authUrl", "loginId"]),
        (
            "chatgptDeviceCode",
            &["type"],
            &["verificationUrl", "userCode", "loginId"],
        ),
        (
            "chatgptAuthTokens",
            &["type", "accessToken", "chatgptAccountId", "chatgptPlanType"],
            &["type"],
        ),
    ];
    for (flow, sent, received) in flows {
        let request = tagged_variant(&params, flow);
        assert_fields(flow, request, sent);
        assert!(
            request["required"]
                .as_array()
                .unwrap()
                .iter()
                .all(|field| field.as_str().is_some_and(|field| sent.contains(&field))),
            "{flow}: request needs fields orcharness does not send"
        );
        assert_fields(flow, tagged_variant(&reply, flow), received);
    }
}

fn assert_dynamic_tool_result(out: &Path) {
    let document = read_schema(&out.join("DynamicToolCallResponse.json"));
    // Codex 0.164 has one object. 0.177 keeps it as an alternative to structured
    // content and error messages. Follow the actual alternative, not a detached definition.
    let content = match document["anyOf"].as_array() {
        None => &document,
        Some(variants) => variants
            .iter()
            .map(|node| schema_node(&document, node))
            .find(|node| node.pointer("/properties/contentItems").is_some())
            .expect("DynamicToolCallResponse has no contentItems alternative"),
    };
    assert_fields(
        "DynamicToolCallResponse",
        content,
        &["success", "contentItems"],
    );
    assert_eq!(content["type"], "object");
    let success = &content["properties"]["success"];
    assert_eq!(success["type"], "boolean");
    assert!(success.get("const").is_none() && success.get("enum").is_none());
    let items = &content["properties"]["contentItems"];
    assert_eq!(items["type"], "array");
    let item = schema_node(&document, &items["items"]);
    for (kind, field) in [("inputText", "text"), ("inputImage", "imageUrl")] {
        let variant = tagged_variant(item, kind);
        assert_eq!(variant["properties"][field]["type"], "string");
        let required = variant["required"].as_array().unwrap();
        assert!(
            required.contains(&serde_json::json!(field)),
            "DynamicToolCallOutputContentItem: {kind}.{field} is not required"
        );
    }
}

#[test]
fn the_app_server_protocol_still_has_what_orcharness_kernel_uses() {
    let dir = tempfile::tempdir().unwrap();
    let Some(config) = codex(dir.path()) else {
        return;
    };
    let out = dir.path().join("schema");
    let out_arg = out.to_str().unwrap();
    run(
        &config,
        &[
            "app-server",
            "generate-json-schema",
            "--experimental",
            "--out",
            out_arg,
        ],
        &[],
    );
    let schemas = schemas(&out);
    let expect = |union: &str, used: &[&str]| {
        let available = methods(&schemas, union);
        let missing: Vec<&&str> = used
            .iter()
            .filter(|m| !available.iter().any(|a| a == *m))
            .collect();
        assert!(missing.is_empty(), "{union}: {missing:?} missing");
    };
    expect(
        "ClientRequest",
        &[
            "initialize",
            "account/read",
            "account/login/start",
            "account/login/cancel",
            "account/logout",
            "account/rateLimits/read",
            "thread/start",
            "thread/read",
            "thread/inject_items",
            "turn/start",
            "turn/interrupt",
            "turn/steer",
        ],
    );
    expect("ClientNotification", &["initialized"]);
    expect(
        "ServerRequest",
        &[
            "item/tool/call",
            "item/commandExecution/requestApproval",
            "item/fileChange/requestApproval",
            "execCommandApproval",
            "applyPatchApproval",
            "mcpServer/elicitation/request",
            "item/tool/requestUserInput",
            "account/chatgptAuthTokens/refresh",
        ],
    );
    expect(
        "ServerNotification",
        &[
            "item/completed",
            "turn/started",
            "turn/completed",
            "turn/plan/updated",
            "thread/tokenUsage/updated",
            "error",
            "account/login/completed",
            "model/rerouted",
        ],
    );
    let expect_fields = |name: &str, used: &[&str]| {
        let schema = schemas
            .get(name)
            .unwrap_or_else(|| panic!("type {name} missing from the protocol"));
        assert_fields(name, schema, used);
    };
    assert_login_contract(&out);
    expect_fields("GetAccountParams", &["refreshToken"]);
    expect_fields("GetAccountResponse", &["account", "requiresOpenaiAuth"]);
    expect_fields(
        "AccountLoginCompletedNotification",
        &["loginId", "success", "error"],
    );
    expect_fields("CancelLoginAccountParams", &["loginId"]);
    expect_fields(
        "ChatgptAuthTokensRefreshResponse",
        &["accessToken", "chatgptAccountId", "chatgptPlanType"],
    );
    expect_fields(
        "ThreadStartParams",
        &[
            "cwd",
            "ephemeral",
            "approvalPolicy",
            "sandbox",
            "environments",
            "dynamicTools",
            "developerInstructions",
            "serviceName",
            "experimentalRawEvents",
            "model",
        ],
    );
    expect_fields("ThreadStartResponse", &["thread", "model"]);
    expect_fields("ThreadReadParams", &["threadId", "includeTurns"]);
    expect_fields("ThreadInjectItemsParams", &["threadId", "items"]);
    // The items an imported conversation may hold: Codex drops any other one without a word.
    for kind in orcharness_kernel_core::conversation::CODEX_ITEMS {
        tagged_variant(&schemas["ResponseItem"], kind);
    }
    // The confirmation used when journaling a restored choice lives on the thread
    // returned by thread/read. turn/start only returns the new turn.
    let read = read_schema(&out.join("v2/ThreadReadResponse.json"));
    let thread = schema_node(&read, &read["properties"]["thread"]);
    assert_fields(
        "ThreadReadResponse.thread",
        thread,
        &["id", "model", "reasoningEffort"],
    );
    expect_fields("TurnStartedNotification", &["threadId", "turn"]);
    expect_fields(
        "TurnStartParams",
        &[
            "threadId",
            "input",
            "outputSchema",
            "model",
            "effort",
            "serviceTier",
            "collaborationMode",
        ],
    );
    expect_fields("TurnInterruptParams", &["threadId", "turnId"]);
    expect_fields("DynamicToolCallParams", &["tool", "callId", "arguments"]);
    assert_dynamic_tool_result(&out);
    // The tool list arrives as this notification (`rawResponseItem/completed`).
    expect_fields("RawResponseItemCompletedNotification", &["item"]);
    let versions = &schemas["MultiAgentVersion"]["enum"];
    assert!(
        versions.as_array().unwrap().iter().any(|v| v == "disabled"),
        "MultiAgentVersion: {versions}"
    );
}

#[test]
fn orcharness_kernel_threads_expose_no_tool_outside_the_harness_for_any_model() {
    let dir = tempfile::tempdir().unwrap();
    let Some(config) = codex(dir.path()) else {
        return;
    };
    let overrides = config.overrides().unwrap();
    let catalog: Value = serde_json::from_slice(
        &std::fs::read(
            config
                .codex_home
                .join(orcharness_kernel_engine_codex::MODEL_CATALOG_FILE),
        )
        .unwrap(),
    )
    .unwrap();
    let mut checked = 0;
    for model in catalog["models"].as_array().unwrap() {
        let slug = model["slug"].as_str().unwrap();
        let mut extra = overrides.clone();
        extra.extend(["-c".into(), format!("model=\"{slug}\"").into()]);
        let items: Vec<Value> =
            serde_json::from_slice(&run(&config, &["debug", "prompt-input"], &extra)).unwrap();
        // Models without the item never get a verified tool list: the engine
        // refuses their tool calls, so they cannot act either.
        let Some(tools) = items.iter().find_map(ToolSet::from_item) else {
            continue;
        };
        assert_eq!(
            tools.unexpected(),
            Vec::<String>::new(),
            "{slug}: {tools:?}"
        );
        checked += 1;
    }
    assert!(checked > 0, "no model exposes a tool list");
}

/// Codex reads no `AGENTS.md` of the project in orcharness mode: the rules come from
/// orcharness, the same for every engine. The prompt Codex would send is read with
/// `debug prompt-input` in a repository that has one; native Codex, the control,
/// does read it.
#[test]
fn a_orcharness_kernel_thread_reads_no_agents_md_of_the_project() {
    let dir = tempfile::tempdir().unwrap();
    let Some(config) = codex(dir.path()) else {
        return;
    };
    let repo = dir.path().join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    let git = |args: &[&str]| {
        let status = Command::new("git")
            .args(args)
            .current_dir(&repo)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .status()
            .unwrap();
        assert!(status.success(), "git {args:?}");
    };
    git(&["init", "-q"]);
    const MARKER: &str = "ORCHARNESS-RULE-MARKER-61";
    std::fs::write(
        repo.join("AGENTS.md"),
        format!("{MARKER}: answer in verse.\n"),
    )
    .unwrap();
    git(&["add", "AGENTS.md"]);
    git(&[
        "-c",
        "user.name=e",
        "-c",
        "user.email=e@e",
        "commit",
        "-qm",
        "rules",
    ]);
    let prompt = |config: &CodexConfig| {
        let (program, leading) = config.program.split_first().unwrap();
        let output = Command::new(program)
            .args(leading)
            .args(["debug", "prompt-input"])
            .args(config.overrides().unwrap())
            .current_dir(&repo)
            .env("CODEX_HOME", &config.codex_home)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stdout).into_owned()
    };
    assert!(
        !prompt(&config).contains(MARKER),
        "Codex still reads the project's AGENTS.md in orcharness mode"
    );
    let mut native = config.clone();
    native.mode = orcharness_kernel_engine_codex::Mode::Native;
    assert!(
        prompt(&native).contains(MARKER),
        "control: native Codex should read the project's AGENTS.md"
    );
}

/// One request to a provider of this test, on the loopback: its body, and `ok` as an answer.
fn answer_once(listener: &std::net::TcpListener) -> Option<Value> {
    use std::io::{BufRead, BufReader, Read, Write};
    let (stream, _) = listener.accept().unwrap();
    let mut reader = BufReader::new(stream.try_clone().unwrap());
    let (mut line, mut length) = (String::new(), 0);
    let mut first = String::new();
    while reader.read_line(&mut line).unwrap() > 2 {
        if let Some(value) = line.to_ascii_lowercase().strip_prefix("content-length:") {
            length = value.trim().parse().unwrap();
        }
        if first.is_empty() {
            first.clone_from(&line);
        }
        line.clear();
    }
    let mut body = vec![0; length];
    reader.read_exact(&mut body).unwrap();
    let mut stream = stream;
    if !first.starts_with("POST /v1/responses") {
        let _ = stream
            .write_all(b"HTTP/1.1 404 Not Found\r\nconnection: close\r\ncontent-length: 0\r\n\r\n");
        return None;
    }
    let reply = serde_json::json!({"type": "message", "role": "assistant", "id": "m1",
        "content": [{"type": "output_text", "text": "ok"}]});
    let usage = serde_json::json!({"input_tokens": 10, "input_tokens_details": null,
        "output_tokens": 1, "output_tokens_details": null, "total_tokens": 11});
    let events: String = [
        serde_json::json!({"type": "response.created", "response": {"id": "r1"}}),
        serde_json::json!({"type": "response.output_item.done", "item": reply}),
        serde_json::json!({"type": "response.completed", "response": {"id": "r1", "usage": usage}}),
    ]
    .iter()
    .map(|event| {
        format!(
            "event: {}\ndata: {event}\n\n",
            event["type"].as_str().unwrap()
        )
    })
    .collect();
    stream
        .write_all(
            format!(
                "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\nconnection: close\r\n\
                 content-length: {}\r\n\r\n{events}",
                events.len()
            )
            .as_bytes(),
        )
        .unwrap();
    Some(serde_json::from_slice(&body).unwrap())
}

/// What `CodexEngine` relies on to go on in a conversation of the CLI: an ephemeral thread with
/// the harness's tools takes its items word for word, its model reads them between the
/// instructions and the first message, and nothing of the thread is kept on the disk.
#[test]
fn an_ephemeral_thread_takes_the_items_of_another_conversation_before_its_first_message() {
    use orcharness_kernel_engine_codex::Message;
    use serde_json::json;
    use std::time::Duration;
    let dir = tempfile::tempdir().unwrap();
    let Some(mut config) = codex(dir.path()) else {
        return;
    };
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    config.program.extend([
        "-c".into(),
        "model_provider=\"fixture\"".into(),
        "-c".into(),
        format!(
            "model_providers.fixture={{name=\"fixture\",base_url=\"http://127.0.0.1:{port}/v1\",\
             wire_api=\"responses\",requires_openai_auth=false}}"
        )
        .into(),
    ]);
    let (read, asked) = std::sync::mpsc::channel();
    std::thread::spawn(move || loop {
        if let Some(body) = answer_once(&listener) {
            let _ = read.send(body);
            return;
        }
    });
    let (mut server, _) = config.connect_versioned().unwrap();
    const LIMIT: Duration = Duration::from_secs(30);
    let work = dir.path().join("work");
    std::fs::create_dir(&work).unwrap();
    let started = server
        .request(
            "thread/start",
            json!({"cwd": work, "ephemeral": true, "approvalPolicy": "untrusted",
                "sandbox": "read-only", "environments": [], "experimentalRawEvents": true,
                "dynamicTools": [{"type": "function", "name": "run_code", "description": "Runs.",
                    "inputSchema": {"type": "object", "properties": {"code": {"type": "string"}}}}],
                "developerInstructions": "RULES OF THE HARNESS"}),
            LIMIT,
        )
        .unwrap();
    let thread = started["thread"]["id"].clone();
    let said = |role: &str, kind: &str, text: &str| json!({"type": "message", "role": role, "content": [{"type": kind, "text": text}]});
    let items = [
        said("user", "input_text", "Keep the word APRICOT."),
        json!({"type": "reasoning", "summary": [], "encrypted_content": "opaque"}),
        json!({"type": "function_call", "name": "exec_command", "call_id": "c1", "arguments": "{}"}),
        json!({"type": "function_call_output", "call_id": "c1", "output": "done"}),
        json!({"type": "custom_tool_call", "name": "apply_patch", "call_id": "c2", "input": "x"}),
        json!({"type": "custom_tool_call_output", "call_id": "c2", "output": "done"}),
        said("assistant", "output_text", "Kept."),
        said("developer", "input_text", "RECAP"),
    ];
    let injected = json!({"threadId": thread, "items": items});
    server
        .request("thread/inject_items", injected, LIMIT)
        .unwrap();
    let turn = json!({"threadId": thread, "input": [{"type": "text", "text": "Which word?"}]});
    server.request("turn/start", turn, LIMIT).unwrap();
    let body = asked.recv_timeout(LIMIT).unwrap();
    let input = body["input"].as_array().unwrap();
    let place = |text: &str| {
        let found = |item: &Value| item.to_string().contains(text);
        input
            .iter()
            .position(found)
            .unwrap_or_else(|| panic!("{text} not read: {body}"))
    };
    let first = place("Keep the word APRICOT.");
    assert!(place("RULES OF THE HARNESS") < first);
    let kinds = |items: &[Value]| -> Vec<String> {
        items
            .iter()
            .map(|i| i["type"].as_str().unwrap().to_owned())
            .collect()
    };
    let read = &input[first..first + items.len()];
    assert_eq!(kinds(read), kinds(&items));
    for (read, given) in read.iter().zip(&items) {
        for field in [
            "role",
            "content",
            "call_id",
            "output",
            "arguments",
            "encrypted_content",
        ] {
            if !given[field].is_null() {
                assert_eq!(read[field], given[field], "{field}");
            }
        }
    }
    assert_eq!(place("Which word?"), first + items.len());

    // The tools of the thread are listed as those of any other one, injected items or not.
    let mut listed = None;
    while listed.is_none() {
        let message = server.next_message(LIMIT).unwrap().expect("the tool list");
        if let Message::Notification { method, params } = message {
            if method == "rawResponseItem/completed" {
                listed = ToolSet::from_item(&params["item"]);
            }
            assert_ne!(method, "turn/completed", "no tool list");
        }
    }
    drop(server);
    let kept = std::fs::read_dir(config.codex_home.join("sessions"));
    assert!(
        kept.is_err() || kept.unwrap().next().is_none(),
        "a thread was kept"
    );
}
