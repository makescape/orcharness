//! The declarative driver: its unhappy paths first (malformed entries, http, missing
//! key, flag off, endpoint failures, malformed stream, undeclared model), then its
//! contract against a loopback mock of an OpenAI-compatible endpoint: no inference, no
//! network beyond 127.0.0.1. The mock speaks plain HTTP through the transport's test
//! seam (`ApiTarget::loopback`), the one OpenRouter's own transport tests use; every
//! production address is https and checked as such.
use super::*;
use crate::engines::AccountId;
use crate::providers::{Availability, InstanceUpdate};
use crate::HarnessHost;
use orcharness_kernel_core::engine::{Capabilities, EngineStep, ModelChoice, ToolResult};
use serde_json::json;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::mpsc;

const KEY: &str = "sk-compat-never-shown-0123456789";
const ID: &str = "openai-compatible-mock";

fn entry() -> Value {
    json!({
        "driver": DRIVER,
        "label": "Mock",
        "home": { "managed": format!("instances/{ID}") },
        "auth": "api-key",
        "environment": [{ "name": KEY_VAR, "secret": reference() }],
        "baseUrl": "https://llm.example/v1/",
        "protocol": PROTOCOL,
        "models": [
            { "id": "mock-large", "name": "Mock Large", "contextTokens": 131072, "maxOutputTokens": 8192 },
            { "id": "mock-small" }
        ]
    })
}

fn reference() -> String {
    crate::providers::reference_for(&InstanceId::parse(ID).unwrap(), KEY_VAR).unwrap()
}

fn instance(value: Value) -> Instance {
    serde_json::from_value(value).unwrap()
}

/// A data directory holding `entries` in `providers.json`, the flag as `flag` says.
fn machine(flag: bool, entries: &[(&str, Value)]) -> (tempfile::TempDir, HarnessHost) {
    let dir = tempfile::tempdir().unwrap();
    if flag {
        std::fs::write(
            dir.path().join("flags.json"),
            r#"{ "providers.declarative": true }"#,
        )
        .unwrap();
    }
    let instances: serde_json::Map<String, Value> = entries
        .iter()
        .map(|(id, value)| ((*id).to_owned(), value.clone()))
        .collect();
    std::fs::write(
        dir.path().join("providers.json"),
        json!({ "version": 1, "instances": instances }).to_string(),
    )
    .unwrap();
    let host = HarnessHost::open(dir.path().to_path_buf());
    (dir, host)
}

/// The key, through the existing call that keeps an instance's key in the vault.
fn store_key(host: &HarnessHost) {
    host.update_provider_instance(InstanceUpdate {
        instance: ID.into(),
        label: None,
        enabled: None,
        api_key: Some(KEY.into()),
    })
    .unwrap();
}

fn listed(host: &HarnessHost, id: &str) -> crate::providers::InstanceView {
    host.provider_instances()
        .unwrap()
        .into_iter()
        .find(|view| view.id.as_str() == id)
        .unwrap_or_else(|| panic!("{id} not listed"))
}

fn unavailable(view: &crate::providers::InstanceView) -> String {
    match &view.availability {
        Availability::Unavailable(reason) => reason.clone(),
        other => panic!("{} should be unavailable, is {other:?}", view.id),
    }
}

#[test]
fn malformed_entries_are_refused_with_their_reason() {
    type Change = Box<dyn Fn(&mut Value)>;
    let cases: Vec<(&str, Change, &str)> = vec![
        (
            "no address",
            Box::new(|e| drop(e.as_object_mut().unwrap().remove("baseUrl"))),
            "address missing",
        ),
        (
            "address not a string",
            Box::new(|e| e["baseUrl"] = json!(42)),
            "is not an address",
        ),
        (
            "http",
            Box::new(|e| e["baseUrl"] = json!("http://llm.example/v1")),
            "http:// refused",
        ),
        (
            "loopback http",
            Box::new(|e| e["baseUrl"] = json!("http://127.0.0.1:8080/v1")),
            "http:// refused",
        ),
        (
            "another scheme",
            Box::new(|e| e["baseUrl"] = json!("ftp://llm.example/v1")),
            "ftp:// refused",
        ),
        (
            "credentials",
            Box::new(|e| e["baseUrl"] = json!("https://user:pw@llm.example/v1")),
            "credentials",
        ),
        (
            "query",
            Box::new(|e| e["baseUrl"] = json!("https://llm.example/v1?key=x")),
            "without query",
        ),
        (
            "unreadable",
            Box::new(|e| e["baseUrl"] = json!("https://")),
            "baseUrl",
        ),
        (
            "spaces",
            Box::new(|e| e["baseUrl"] = json!("https://llm.example/v 1")),
            "invalid baseUrl",
        ),
        (
            "no protocol",
            Box::new(|e| drop(e.as_object_mut().unwrap().remove("protocol"))),
            "protocol missing",
        ),
        (
            "unknown protocol",
            Box::new(|e| e["protocol"] = json!("anthropic-messages")),
            "unknown protocol",
        ),
        (
            "no models",
            Box::new(|e| drop(e.as_object_mut().unwrap().remove("models"))),
            "models missing",
        ),
        (
            "empty models",
            Box::new(|e| e["models"] = json!([])),
            "1 to",
        ),
        (
            "models of another shape",
            Box::new(|e| e["models"] = json!({ "discover": true })),
            "list of models",
        ),
        (
            "unknown model field",
            Box::new(|e| e["models"][0]["context"] = json!(1)),
            "unknown model field",
        ),
        (
            "model without id",
            Box::new(|e| e["models"] = json!([{ "name": "x" }])),
            "without an identifier",
        ),
        (
            "model id with spaces",
            Box::new(|e| e["models"][1]["id"] = json!("a b")),
            "invalid model identifier",
        ),
        (
            "duplicate model",
            Box::new(|e| e["models"][1]["id"] = json!("mock-large")),
            "twice",
        ),
        (
            "zero context",
            Box::new(|e| e["models"][0]["contextTokens"] = json!(0)),
            "positive integer",
        ),
        (
            "images not a bool",
            Box::new(|e| e["models"][0]["images"] = json!("yes")),
            "true or false",
        ),
    ];
    for (case, change, reason) in cases {
        let mut value = entry();
        change(&mut value);
        let error = check(&instance(value)).unwrap_err();
        assert!(error.contains(reason), "{case}: {error}");
    }
    // A orcharness endpoint does not go with an address of its own.
    let mut value = entry();
    value["endpoint"] = json!("openrouter");
    assert!(check(&instance(value)).unwrap_err().contains("endpoint"));
    // The good one: its paths under the base address, without its trailing `/`.
    let declared = check(&instance(entry())).unwrap();
    assert_eq!(declared.chat_url, "https://llm.example/v1/chat/completions");
    assert_eq!(declared.models_url, "https://llm.example/v1/models");
    assert_eq!(declared.name, "Mock");
    let mut value = entry();
    value["models"] = json!(DISCOVER);
    assert_eq!(check(&instance(value)).unwrap().models, Models::Discover);
}

#[test]
fn with_the_flag_off_a_declarative_instance_is_what_it_was_before_the_driver() {
    let (dir, host) = machine(false, &[(ID, entry())]);
    // Listed as an entry of no driver of this build, word for word as before.
    let view = listed(&host, ID);
    assert_eq!(view.driver, DRIVER);
    assert_eq!(
        unavailable(&view),
        "engine \"openai-compatible\" unknown to this version of orcharness"
    );
    // The driver's name is refused as an unknown engine's, nothing is written.
    let unknown = EngineChoice::parse(DRIVER).unwrap_err();
    assert!(
        unknown.starts_with("engine openai-compatible is not plugged"),
        "{unknown}"
    );
    assert_eq!(host.engine_named(DRIVER).unwrap_err(), unknown);
    assert!(EngineChoice::of_provider(DRIVER).is_none());
    let update = host.update_provider_instance(InstanceUpdate {
        instance: ID.into(),
        label: None,
        enabled: None,
        api_key: Some(KEY.into()),
    });
    assert_eq!(update.unwrap_err(), unknown);
    assert_eq!(host.remove_provider_instance(ID).unwrap_err(), unknown);
    let vault = crate::providers::Vault::for_machine(dir.path());
    assert!(!vault.contains(&reference()).unwrap());
    assert!(!dir.path().join("secrets").exists());
    let refused = host
        .bind_instance(
            EngineChoice::declarative(),
            Some(&InstanceId::parse(ID).unwrap()),
            &AccountId::default(),
        )
        .unwrap_err();
    assert!(refused.contains("providers.declarative"), "{refused}");
    // The window's registry is the same as before: no new engine.
    let engines = host.engine_descriptors().unwrap();
    assert!(!engines.to_string().contains(DRIVER));
    assert!(!EngineChoice::all().any(|engine| engine.id() == DRIVER));
    assert!(!crate::engines::ENGINE_IDS.contains(&DRIVER));
    drop(dir);
}

#[test]
fn a_missing_or_literal_key_and_a_broken_entry_stay_listed_unavailable() {
    let mut literal = entry();
    literal["environment"] = json!([{ "name": KEY_VAR, "value": "literal-in-the-file" }]);
    let mut http = entry();
    http["baseUrl"] = json!("http://llm.example/v1");
    let (_dir, host) = machine(
        true,
        &[
            (ID, entry()),
            ("openai-compatible-literal", literal),
            ("openai-compatible-http", http),
            (
                "openai-compatible-garbled",
                json!({ "driver": DRIVER, "auth": 3 }),
            ),
        ],
    );
    // Before its key is in the vault.
    assert!(unavailable(&listed(&host, ID)).contains("key missing from the machine's vault"));
    let literal = unavailable(&listed(&host, "openai-compatible-literal"));
    assert!(
        literal.contains("vault") && !literal.contains("literal-in"),
        "{literal}"
    );
    assert!(unavailable(&listed(&host, "openai-compatible-http")).contains("http://"));
    assert!(unavailable(&listed(&host, "openai-compatible-garbled")).contains("unreadable"));
    // Its key, through the existing call: ready, and nothing of it in the view.
    store_key(&host);
    let view = listed(&host, ID);
    assert_eq!(view.availability, Availability::Ready);
    assert_eq!(view.endpoint, None);
    let shown = serde_json::to_string(&host.provider_instances().unwrap()).unwrap();
    assert!(!shown.contains(KEY));
    let book = std::fs::read_to_string(_dir.path().join("providers.json")).unwrap();
    assert!(!book.contains(KEY));
    // The window may not create one: phase 1 is data written in providers.json.
    let refused = host
        .add_provider_instance(crate::providers::InstanceAdd {
            driver: DRIVER.into(),
            label: "Other".into(),
            auth: crate::providers::AuthMethod::ApiKey,
            endpoint: None,
            api_key: Some(KEY.into()),
        })
        .unwrap_err();
    assert!(!refused.contains(KEY), "{refused}");
}

#[test]
fn removing_a_declarative_instance_takes_its_key_and_never_erases_a_folder() {
    let mut aimed = entry();
    // A hand-written home naming another folder of the data directory.
    aimed["home"] = json!({ "managed": "repos" });
    let (dir, host) = machine(true, &[(ID, aimed)]);
    store_key(&host);
    let repos = dir.path().join("repos");
    std::fs::create_dir_all(&repos).unwrap();
    std::fs::write(repos.join("keep"), "x").unwrap();
    host.remove_provider_instance(ID).unwrap();
    assert!(repos.join("keep").is_file());
    let vault = crate::providers::Vault::for_machine(dir.path());
    assert!(!vault.contains(&reference()).unwrap());
    assert!(!host
        .provider_instances()
        .unwrap()
        .iter()
        .any(|view| view.id.as_str() == ID));
}

/// As an OpenRouter session offers OpenRouter: a session on a declarative instance may
/// start sub-agents and workers on its own driver, on its own instance (read-only and
/// kernel-isolated as any). No other session is offered it.
#[test]
fn a_declarative_session_offers_its_own_driver_to_its_agents() {
    use orcharness_kernel_core::harness::AgentSource;
    let (dir, host) = machine(true, &[(ID, entry())]);
    store_key(&host);
    let engine = host.engine_named(DRIVER).unwrap();
    let id = InstanceId::parse(ID).unwrap();
    let bound = host
        .bind_instance(engine, Some(&id), &AccountId::default())
        .unwrap();
    let (identity, _) = bound.identity(dir.path()).unwrap();
    let flags = host.ready_ref().unwrap().flags.clone();
    let agents = crate::engines::Agents::new(dir.path().to_path_buf(), flags, identity, engine);
    let allowed = ["codex", "claude", "openrouter", "grok", "opencode", DRIVER];
    assert_eq!(
        engine.agent_engines(),
        allowed,
        "its own driver, never a native engine"
    );
    // Of these, what this machine can start.
    let offered = agents.engines();
    assert!(offered.iter().any(|id| id == DRIVER), "{offered:?}");
    assert!(
        offered.iter().all(|id| allowed.contains(&id.as_str())),
        "{offered:?}"
    );
    let withheld: &[&str] = if cfg!(feature = "agy") { &["agy"] } else { &[] };
    assert_eq!(agents.withheld(), withheld);
    let models = agents.models(DRIVER).unwrap();
    let ids: Vec<&str> = models.iter().map(|m| m.id.as_str()).collect();
    assert_eq!(
        ids,
        ["mock-large", "mock-small"],
        "on the session's own instance"
    );
    // Every other session's offer is the registry's, as before.
    for other in EngineChoice::all() {
        assert!(!other.agent_engines().contains(&DRIVER), "{}", other.id());
    }
    // Its flag off since: the name is refused as an unknown engine's.
    std::fs::remove_file(dir.path().join("flags.json")).unwrap();
    let refused = agents.models(DRIVER).unwrap_err();
    assert!(refused.contains("not plugged"), "{refused}");
}

#[test]
fn a_ready_instance_binds_its_own_key_and_lists_only_its_declared_models() {
    let (dir, host) = machine(true, &[(ID, entry())]);
    store_key(&host);
    let engine = host.engine_named(DRIVER).unwrap();
    let id = InstanceId::parse(ID).unwrap();
    let bound = host
        .bind_instance(engine, Some(&id), &AccountId::default())
        .unwrap();
    let (identity, resolved) = bound.identity(dir.path()).unwrap();
    assert_eq!(identity.secret_env.names(), [KEY_VAR]);
    assert_eq!(identity.endpoint, None);
    // Masked under its own variable, as every instance's key.
    assert_eq!(resolved[0].0, KEY_VAR);
    assert!(!format!("{bound:?} {identity:?} {resolved:?}").contains(KEY));
    let models = host.instance_models(engine, &id).unwrap();
    let ids: Vec<&str> = models.iter().map(|m| m.id.as_str()).collect();
    assert_eq!(ids, ["mock-large", "mock-small"]);
    assert_eq!(models[0].name, "Mock Large");
    assert_eq!(models[0].description, "Via Mock · context 131 k");
    assert_eq!(models[1].description, "Via Mock");
    assert_eq!(
        models[0].modes,
        [
            PermissionMode::Plan,
            PermissionMode::Auto,
            PermissionMode::Full
        ]
    );
    // The registry the window reads now names it.
    let engines = host.engine_descriptors().unwrap();
    let entry = engines
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["id"] == DRIVER)
        .unwrap();
    assert_eq!(entry["api"], true);
    assert_eq!(entry["isolation"], json!(crate::engines::Isolation::Kernel));
    // Not an instance of another driver, and no other instance of it.
    let codex = EngineChoice::parse("codex").unwrap();
    assert!(host
        .bind_instance(codex, Some(&id), &AccountId::default())
        .is_err());
    assert!(host
        .bind_instance(engine, None, &AccountId::default())
        .is_err());
}

#[test]
fn connect_refuses_a_harness_opened_with_the_flag_off() {
    let (dir, host) = machine(true, &[(ID, entry())]);
    store_key(&host);
    let bound = host
        .bind_instance(
            EngineChoice::declarative(),
            Some(&InstanceId::parse(ID).unwrap()),
            &AccountId::default(),
        )
        .unwrap();
    let (identity, _) = bound.identity(dir.path()).unwrap();
    let off = Flags::default();
    let at = |flags| Connection {
        flags,
        identity: &identity,
        data_dir: dir.path(),
        capabilities: Capabilities::from_flags(&Default::default()),
        sandbox: None,
        worktree: dir.path(),
        notes: None,
        rules: None,
        program: None,
        ahead: false,
        sessions: false,
    };
    let refused = connect(at(&off)).err().unwrap();
    assert!(refused.contains("providers.declarative"), "{refused}");
    // On for the harness, but turned off on the machine since: refused too.
    let on = Flags::load(dir.path(), None, &[]).unwrap();
    std::fs::remove_file(dir.path().join("flags.json")).unwrap();
    let refused = connect(at(&on)).err().unwrap();
    assert!(refused.contains("providers.declarative"), "{refused}");
}

/// An existing OpenRouter instance is untouched: an address of its own is still refused,
/// and its driver is still the registry's own.
#[test]
fn openrouter_instances_and_driver_are_unchanged() {
    let (_dir, host) = machine(true, &[]);
    let view = host
        .add_provider_instance(crate::providers::InstanceAdd {
            driver: "openrouter".into(),
            label: "OpenRouter".into(),
            auth: crate::providers::AuthMethod::ApiKey,
            endpoint: None,
            api_key: Some(KEY.into()),
        })
        .unwrap();
    assert_eq!(view.id.as_str(), "openrouter-openrouter");
    assert_eq!(view.endpoint, Some(crate::providers::Endpoint::Openrouter));
    assert_eq!(view.availability, Availability::Ready);
    let path = _dir.path().join("providers.json");
    let mut book: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    let saved = book["instances"][view.id.as_str()].clone();
    // Written as before: no field of the declarative driver.
    for field in ["baseUrl", "protocol", "models"] {
        assert!(saved.get(field).is_none(), "{field}");
    }
    book["instances"][view.id.as_str()]["baseUrl"] = json!("https://elsewhere.example/v1");
    book["instances"][view.id.as_str()]["protocol"] = json!(PROTOCOL);
    std::fs::write(&path, book.to_string()).unwrap();
    assert!(unavailable(&listed(&host, view.id.as_str())).contains("address"));
    let router = EngineChoice::parse("openrouter").unwrap();
    assert!(router.is_api());
    assert_eq!(
        EngineChoice::of_provider("openrouter").unwrap().id(),
        "openrouter"
    );
}

// ---- The contract, against a loopback mock of an OpenAI-compatible endpoint. ----

/// One request as the mock read it.
struct Seen {
    head: String,
    body: Value,
}

/// A mock serving `answers` (status line, content type, body) one connection each, in
/// order, then closing. What it read comes back on the channel.
fn mock(answers: Vec<(&'static str, &'static str, String)>) -> (String, mpsc::Receiver<Seen>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/v1", listener.local_addr().unwrap());
    let (sender, receiver) = mpsc::channel();
    std::thread::spawn(move || {
        for (status, kind, body) in answers {
            let Ok((mut socket, _)) = listener.accept() else {
                return;
            };
            socket
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            let mut bytes = Vec::new();
            let mut buffer = [0; 8192];
            let head_end = loop {
                let count = socket.read(&mut buffer).unwrap();
                assert!(count > 0, "request cut");
                bytes.extend_from_slice(&buffer[..count]);
                if let Some(at) = bytes.windows(4).position(|w| w == b"\r\n\r\n") {
                    break at + 4;
                }
            };
            let head = String::from_utf8_lossy(&bytes[..head_end]).to_string();
            let length = head
                .lines()
                .find_map(|line| {
                    let (name, value) = line.split_once(':')?;
                    name.eq_ignore_ascii_case("content-length")
                        .then(|| value.trim().parse::<usize>().ok())?
                })
                .unwrap_or(0);
            while bytes.len() < head_end + length {
                let count = socket.read(&mut buffer).unwrap();
                assert!(count > 0, "body cut");
                bytes.extend_from_slice(&buffer[..count]);
            }
            let request = serde_json::from_slice(&bytes[head_end..]).unwrap_or(Value::Null);
            let response = format!(
                "HTTP/1.1 {status}\r\nContent-Type: {kind}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            socket.write_all(response.as_bytes()).unwrap();
            let _ = sender.send(Seen {
                head,
                body: request,
            });
        }
    });
    (url, receiver)
}

fn sse(events: &[Value]) -> String {
    let mut text: String = events
        .iter()
        .map(|event| format!("data: {event}\n\n"))
        .collect();
    text.push_str("data: [DONE]\n\n");
    text
}

fn declared_models() -> Vec<Model> {
    match check(&instance(entry())).unwrap().models {
        Models::Listed(models) => models.iter().map(engine_model).collect(),
        Models::Discover => unreachable!(),
    }
}

fn engine_on(url: &str) -> Box<dyn Engine> {
    engines::compatible_engine(
        ApiTarget::loopback(format!("{url}/chat/completions"), "Mock"),
        SecretValue::new(KEY.into()),
        declared_models(),
        Capabilities::from_flags(&Default::default()),
        Some("Project rules"),
        None,
    )
    .unwrap()
}

/// The next step that is not an empty wait.
fn step(engine: &mut dyn Engine, last: Option<ToolResult>) -> Result<EngineStep, String> {
    let mut last = last;
    loop {
        match engine.next(last.take()).map_err(|e| e.0)? {
            EngineStep::Delta { text, .. } if text.is_empty() => continue,
            step => return Ok(step),
        }
    }
}

#[test]
fn contract_a_turn_with_a_tool_call_against_the_mock() {
    let (url, seen) = mock(vec![
        (
            "200 OK",
            "text/event-stream",
            sse(&[
                json!({"choices":[{"delta":{"tool_calls":[{"index":0,"id":"call-1","function":{"name":"run_code","arguments":"{\"code\":"}}]}}]}),
                json!({"choices":[{"delta":{"tool_calls":[{"index":0,"function":{"arguments":"\"1+1\"}"}}]},"finish_reason":"tool_calls"}]}),
                json!({"choices":[],"usage":{"prompt_tokens":10,"completion_tokens":2}}),
            ]),
        ),
        (
            "200 OK",
            "text/event-stream",
            sse(&[
                json!({"choices":[{"delta":{"content":"done"},"finish_reason":"stop"}],"usage":{"prompt_tokens":20,"completion_tokens":3}}),
            ]),
        ),
    ]);
    let mut engine = engine_on(&url);
    assert_eq!(engine.id(), DRIVER);
    engine
        .set_model(&ModelChoice {
            model: Some("mock-small".into()),
            ..Default::default()
        })
        .unwrap();
    engine.start_turn("inspect").unwrap();
    let mut kinds = Vec::new();
    let call = loop {
        match step(engine.as_mut(), None).unwrap() {
            EngineStep::UseTool { id, name, input } => break (id, name, input),
            EngineStep::Event { kind, .. } => kinds.push(kind),
            _ => {}
        }
    };
    assert_eq!((call.0.as_str(), call.1.as_str()), ("call-1", "run_code"));
    assert_eq!(call.2["code"], "1+1");
    let first = seen.recv_timeout(Duration::from_secs(5)).unwrap();
    let head = first.head.to_ascii_lowercase();
    assert!(head.starts_with("post /v1/chat/completions "), "{head}");
    assert!(head.contains(&format!(
        "authorization: bearer {}",
        KEY.to_ascii_lowercase()
    )));
    assert_eq!(first.body["model"], "mock-small");
    assert_eq!(first.body["stream"], true);
    assert_eq!(first.body["tools"][0]["function"]["name"], "run_code");
    // No output limit declared for it: none sent.
    assert!(first.body.get("max_tokens").is_none());
    assert!(first.body["messages"][0]["content"]
        .as_str()
        .unwrap()
        .contains("Project rules"));
    let mut said = String::new();
    let mut last = Some(ToolResult::Denied {
        id: "call-1".into(),
        reason: "read only".into(),
    });
    loop {
        match step(engine.as_mut(), last.take()).unwrap() {
            EngineStep::Say { text } => said = text,
            EngineStep::Event { kind, .. } => kinds.push(kind),
            EngineStep::Done => break,
            _ => {}
        }
    }
    assert_eq!(said, "done");
    assert_eq!(
        kinds,
        [
            "openai-compatible.usage",
            "openai-compatible.response_usage",
            "openai-compatible.usage",
            "openai-compatible.response_usage",
        ]
    );
    let second = seen.recv_timeout(Duration::from_secs(5)).unwrap();
    assert_eq!(second.body["messages"][3]["tool_call_id"], "call-1");
}

#[test]
fn contract_a_declared_output_limit_is_sent() {
    let (url, seen) = mock(vec![(
        "200 OK",
        "text/event-stream",
        sse(&[json!({"choices":[{"delta":{"content":"ok"},"finish_reason":"stop"}]})]),
    )]);
    let mut engine = engine_on(&url);
    engine
        .set_model(&ModelChoice {
            model: Some("mock-large".into()),
            ..Default::default()
        })
        .unwrap();
    engine.start_turn("x").unwrap();
    while !matches!(step(engine.as_mut(), None).unwrap(), EngineStep::Done) {}
    let body = seen.recv_timeout(Duration::from_secs(5)).unwrap().body;
    assert_eq!(body["model"], "mock-large");
    assert_eq!(body["max_tokens"], 8192);
}

#[test]
fn contract_permanent_endpoint_failures_end_the_turn_with_their_status_and_no_retry() {
    for (status, code, category) in [
        ("401 Unauthorized", "401", "invalid_api_key"),
        ("429 Too Many Requests", "429", "insufficient_quota"),
        ("403 Forbidden", "403", "content_policy_violation"),
    ] {
        let (url, seen) = mock(vec![
            (
                status,
                "application/json",
                json!({"error": {"code": category, "message": KEY}}).to_string(),
            ),
            ("200 OK", "text/event-stream", sse(&[])),
        ]);
        let mut engine = engine_on(&url);
        engine.start_turn("x").unwrap();
        let error = step(engine.as_mut(), None).unwrap_err();
        assert!(
            error.contains(&format!("Mock answered HTTP {code}")),
            "{error}"
        );
        assert!(!error.contains(KEY), "{error}");
        assert!(engine.exited().is_some());
        assert!(seen.recv_timeout(Duration::from_secs(5)).is_ok());
        assert!(
            seen.recv_timeout(Duration::from_millis(500)).is_err(),
            "retried on {code}"
        );
    }
}

#[test]
fn contract_a_malformed_stream_chunk_fails_the_turn() {
    for (body, reason) in [
        (
            "data: {not json\n\n".to_owned(),
            "Mock JSON event unreadable",
        ),
        (
            "data: {\"nothing\":1}\n\ndata: [DONE]\n\n".to_owned(),
            "Mock stream without choices",
        ),
        (
            "data: {\"choices\":[{\"delta\":{\"content\":\"x\"}}]}\n\n".to_owned(),
            "Mock stream incomplete",
        ),
    ] {
        let (url, _seen) = mock(vec![("200 OK", "text/event-stream", body)]);
        let mut engine = engine_on(&url);
        engine.start_turn("x").unwrap();
        let error = loop {
            match step(engine.as_mut(), None) {
                Err(error) => break error,
                Ok(EngineStep::Done) => panic!("{reason}: a malformed stream ended well"),
                Ok(_) => {}
            }
        };
        assert!(error.contains(reason), "{error}");
    }
}

#[test]
fn contract_a_model_out_of_the_declared_list_is_refused() {
    let mut engine = engine_on("http://127.0.0.1:9/v1");
    let refused = engine
        .set_model(&ModelChoice {
            model: Some("gpt-unlisted".into()),
            ..Default::default()
        })
        .unwrap_err();
    assert!(
        refused.0.contains("model missing from the Mock catalog"),
        "{}",
        refused.0
    );
    // Nor under OpenRouter's naming.
    assert!(engine
        .set_model(&ModelChoice {
            model: Some("openrouter/mock-small".into()),
            ..Default::default()
        })
        .is_err());
}

#[test]
fn contract_model_discovery_reads_the_list_or_says_why_not() {
    let key = SecretValue::new(KEY.into());
    let (url, seen) = mock(vec![(
        "200 OK",
        "application/json",
        json!({ "object": "list", "data": [
            { "id": "alpha", "object": "model", "created": 1796996550 }, { "id": "alpha" }, { "id": "be ta" },
            { "object": "model" }, { "id": "gamma" }
        ]})
        .to_string(),
    )]);
    let listed = discover(&format!("{url}/models"), false, "Mock", &key).unwrap();
    let ids: Vec<&str> = listed.iter().map(|m| m.id.as_str()).collect();
    assert_eq!(ids, ["alpha", "gamma"]);
    assert_eq!(listed[0].release_date.as_deref(), Some("2026-12-11"));
    assert_eq!(listed[1].release_date, None);
    let head = seen.recv_timeout(Duration::from_secs(5)).unwrap().head;
    assert!(head.starts_with("GET /v1/models "), "{head}");
    for (status, body, reason) in [
        ("401 Unauthorized", "{}".to_owned(), "key refused by Mock"),
        ("429 Too Many Requests", "{}".to_owned(), "HTTP 429"),
        ("500 Internal Server Error", KEY.to_owned(), "HTTP 500"),
        ("200 OK", "not json".to_owned(), "unreadable"),
        (
            "200 OK",
            json!({ "data": [] }).to_string(),
            "lists no model",
        ),
        (
            "200 OK",
            json!({ "models": [] }).to_string(),
            "without data",
        ),
    ] {
        let (url, _seen) = mock(vec![(status, "application/json", body)]);
        let error = discover(&format!("{url}/models"), false, "Mock", &key).unwrap_err();
        assert!(error.contains(reason), "{status}: {error}");
        assert!(!error.contains(KEY), "{error}");
    }
    // The production path is https only: a plain address is never read with the key.
    let error = discover("http://127.0.0.1:9/v1/models", true, "Mock", &key).unwrap_err();
    assert!(!error.contains(KEY), "{error}");
}
