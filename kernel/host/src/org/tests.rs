//! What a client gets of the rules, over the calls it makes.
use crate::rpc::dispatch;
use crate::HarnessHost;
use orcharness_kernel_core::org_policy::Source;
use serde_json::{json, Value};
use std::os::unix::fs::MetadataExt;
use std::path::Path;

const CLAUDE: &str = r#"{"schema": 1, "organization": "Example", "engines": ["claude"]}"#;
const AUDITED: &str = r#"{"schema": 1, "organization": "Example", "audit": {}}"#;

/// A host whose rules are `text`, in a file only this account could have written; `None`: no
/// file there.
fn host(dir: &Path, text: Option<&str>) -> HarnessHost {
    let folder = dir.join("rules");
    std::fs::create_dir_all(&folder).unwrap();
    let folder = folder.canonicalize().unwrap();
    let path = folder.join("policy.json");
    // Rules somebody else may write are no rules, and the umask of a group gives them that right.
    let alone = |at: &Path, mode| {
        let mode = std::os::unix::fs::PermissionsExt::from_mode(mode);
        std::fs::set_permissions(at, mode).unwrap();
    };
    alone(&folder, 0o700);
    if let Some(text) = text {
        std::fs::write(&path, text).unwrap();
        alone(&path, 0o600);
    }
    let owner = std::fs::metadata(&folder).unwrap().uid();
    let source = Source::at(path, folder, owner);
    HarnessHost::open_under(dir.join("data"), Some(source))
}

fn start(dir: &Path, engine: &str) -> Value {
    json!({
        "taskId": "desk-policy", "repo": dir, "engine": engine, "placement": "folder",
        "permissionMode": "auto", "consigne": "Hello", "attachments": [],
        "idempotencyKey": "key-1",
    })
}

fn refused(host: &HarnessHost, method: &str, params: Value, key: &str) {
    let error = dispatch(host, method, params).unwrap_err();
    assert!(error.starts_with(&format!("policy:{key}: ")), "{error}");
}

fn events(host: &HarnessHost) -> usize {
    let journal = host.ready_ref().unwrap().harness.journal();
    journal.task_events("desk-policy").unwrap().len()
}

#[test]
fn status_announces_the_policy_and_its_digest() {
    let dir = tempfile::tempdir().unwrap();
    let served = host(dir.path(), Some(CLAUDE));
    let status = dispatch(&served, "harness_status", json!({})).unwrap();
    assert_eq!(status["policyProtocol"], 1);
    assert_eq!(status["policyState"], "applied");
    assert_eq!(status["auditProtocol"], 1);
    let digest = status["policyDigest"].as_str().unwrap();
    assert_eq!(digest.len(), 64);
    let view = dispatch(&served, "harness_policy", json!({})).unwrap();
    assert_eq!(view["digest"], digest);
    assert_eq!(view["organization"], "Example");
    assert_eq!(view["rules"]["engines"], json!(["claude"]));
    // The file changes under it: said at once, whoever asks.
    std::fs::write(dir.path().join("rules/policy.json"), AUDITED).unwrap();
    let status = dispatch(&served, "harness_status", json!({})).unwrap();
    assert_eq!(status["policyState"], "changed");

    let other = tempfile::tempdir().unwrap();
    let free = host(other.path(), None);
    let status = dispatch(&free, "harness_status", json!({})).unwrap();
    assert_eq!(status["policyState"], "none");
    assert!(status["policyDigest"].is_null());
    let page = dispatch(&free, "harness_audit", json!({})).unwrap();
    assert_eq!(page, json!({"lines": [], "hasMore": false}));
}

#[test]
fn an_invalid_policy_keeps_the_host_available() {
    let dir = tempfile::tempdir().unwrap();
    let host = host(dir.path(), Some(&CLAUDE.replace("engines", "engins")));
    let status = dispatch(&host, "harness_status", json!({})).unwrap();
    assert_eq!(status["available"], true);
    assert_eq!(status["policyState"], "invalid");
    let view = dispatch(&host, "harness_policy", json!({})).unwrap();
    assert_eq!(view["problem"]["key"], "engins");
    assert!(view["rules"].is_null());
    dispatch(&host, "harness_sessions", json!({})).unwrap();
    dispatch(&host, "harness_journal", json!({"limit": 10})).unwrap();
    for engine in ["claude", "codex"] {
        refused(&host, "harness_start", start(dir.path(), engine), "invalid");
    }
    assert_eq!(events(&host), 0);
    // A reset would erase what the rules may well keep.
    let reset = json!({ "dataDir": dir.path().join("data") });
    refused(&host, "harness_factory_reset", reset, "invalid");
}

#[test]
fn a_refused_start_or_preparation_writes_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let host = host(dir.path(), Some(CLAUDE));
    let codex = start(dir.path(), "codex");
    refused(&host, "harness_start", codex.clone(), "engines");
    let mut prepared = codex;
    prepared.as_object_mut().unwrap().remove("idempotencyKey");
    refused(&host, "harness_prepare", prepared, "engines");
    assert_eq!(events(&host), 0);
    let key = json!({"idempotencyKey": "key-1"});
    let admission = dispatch(&host, "harness_start_admission", key).unwrap();
    assert_eq!(admission["admitted"], false);
}

#[test]
fn the_reset_is_refused_while_the_audit_is_imposed() {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    let reset = json!({ "dataDir": data });
    let host = host(dir.path(), Some(AUDITED));
    refused(&host, "harness_factory_reset", reset, "audit");
    assert!(data.join("audit").is_dir());
    assert!(data.join("journal.sqlite3").exists());
}

#[test]
fn the_log_is_read_by_pages_and_an_actor_is_one_of_four() {
    let dir = tempfile::tempdir().unwrap();
    let host = host(dir.path(), Some(AUDITED));
    let page = dispatch(&host, "harness_audit", json!({"limit": 1})).unwrap();
    assert_eq!(page["hasMore"], false);
    let line: Value = serde_json::from_str(page["lines"][0].as_str().unwrap()).unwrap();
    assert_eq!((&line["event"], &line["seq"]), (&json!("rules"), &json!(1)));
    let view = dispatch(&host, "harness_policy", json!({})).unwrap();
    assert_eq!(view["audit"]["state"], "open");
    for query in [
        json!({"limit": 0}),
        json!({"limit": 501}),
        json!({"page": 1}),
    ] {
        assert!(dispatch(&host, "harness_audit", query).is_err());
    }
    let mut named = start(dir.path(), "codex");
    named["actor"] = json!("someone@example.test");
    let error = dispatch(&host, "harness_start", named).unwrap_err();
    assert!(error.contains("user, device, mcp or schedule"), "{error}");
}

/// The client's own actions (an update, an access, an export): among names, with no text of its
/// own, and only where the rules ask for a log.
#[test]
fn a_client_notes_its_own_actions_among_names_and_without_text() {
    use std::os::unix::fs::PermissionsExt;
    let note = |host: &HarnessHost, note: Value| dispatch(host, "harness_audit_note", note);
    let installed = json!({"event": "updateInstalled", "actor": "schedule",
        "detail": {"version": "0.1.6+dev"}});
    let dir = tempfile::tempdir().unwrap();
    let audited = host(dir.path(), Some(AUDITED));
    assert_eq!(note(&audited, installed.clone()).unwrap(), Value::Null);
    let told = json!({"event": "logExported", "detail": {"version": "marker text", "lines": 12}});
    note(&audited, told).unwrap();
    for wrong in [
        json!({"event": "update.checked"}),
        json!({"event": "markerText"}),
        json!({"detail": {"lines": 1}}),
        json!({"event": "linkShared", "detail": {"link": "marker text"}}),
        json!({"event": "linkShared", "detail": {"lines": "marker text"}}),
        json!({"event": "linkShared", "text": "marker text"}),
        json!({"event": "linkShared", "actor": "marker text"}),
    ] {
        assert!(note(&audited, wrong.clone()).is_err(), "{wrong}");
    }
    let page = dispatch(&audited, "harness_audit", json!({})).unwrap();
    assert!(!page.to_string().contains("marker"), "{page}");
    let said: Vec<Value> = page["lines"].as_array().unwrap()[1..]
        .iter()
        .map(|line| serde_json::from_str(line.as_str().unwrap()).unwrap())
        .map(|line: Value| json!([line["event"], line["actor"], line["detail"]]))
        .collect();
    let expected = [
        json!(["update.installed", "schedule", {"version": "0.1.6"}]),
        json!(["log.exported", "user", {"version": "other", "lines": 12}]),
    ];
    assert_eq!(said, expected);
    // A log that takes no line: the client gives its action up.
    let folder = dir.path().join("data/audit");
    let set = |mode| std::fs::set_permissions(&folder, PermissionsExt::from_mode(mode)).unwrap();
    set(0o755);
    refused(&audited, "harness_audit_note", installed.clone(), "audit");
    set(0o700);
    note(&audited, installed.clone()).unwrap();

    for text in [None, Some(CLAUDE)] {
        let dir = tempfile::tempdir().unwrap();
        let free = host(dir.path(), text);
        assert_eq!(note(&free, installed.clone()).unwrap(), Value::Null);
        assert!(note(&free, json!({"event": "markerText"})).is_err());
        assert!(!dir.path().join("data/audit").exists());
    }
    let dir = tempfile::tempdir().unwrap();
    let unread = host(dir.path(), Some("{"));
    refused(&unread, "harness_audit_note", installed, "invalid");
}

#[test]
fn the_gateway_names_its_rules_and_serves_none_it_no_longer_has() {
    let dir = tempfile::tempdir().unwrap();
    let project = dir.path().join("project");
    std::fs::create_dir(&project).unwrap();
    let ask = json!({
        "op": "servers", "session": "s", "folder": project, "engine": "claude"
    });
    let served = host(dir.path(), Some(CLAUDE));
    let digest = served.ready_ref().unwrap().harness.org_policy().digest();
    let listed = dispatch(&served, "harness_mcp_gateway", ask.clone()).unwrap();
    assert_eq!(listed["policyDigest"].as_str(), digest);
    let hooks = |policy: Option<&str>| {
        json!({ "op": "hooksRun", "session": "s", "turn": 1, "cwd": project,
            "call": { "id": "one", "policyDigest": policy },
            "event": { "kind": "message", "prompt": "hello" } })
    };
    refused(&served, "harness_mcp_gateway", hooks(None), "changed");
    dispatch(&served, "harness_mcp_gateway", hooks(digest)).unwrap();
    std::fs::write(dir.path().join("rules/policy.json"), AUDITED).unwrap();
    refused(&served, "harness_mcp_gateway", ask.clone(), "changed");
    refused(&served, "harness_mcp_gateway", hooks(digest), "changed");

    let other = tempfile::tempdir().unwrap();
    let free = host(other.path(), None);
    refused(&free, "harness_mcp_gateway", hooks(digest), "changed");
    let listed = dispatch(&free, "harness_mcp_gateway", ask).unwrap();
    assert!(listed.get("policyDigest").is_none());
}
