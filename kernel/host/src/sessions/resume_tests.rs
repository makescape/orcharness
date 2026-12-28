//! A closed fork has a provider identity but no engine events before its
//! first message. Stop at binding or at journaling, before starting any
//! provider, kernel or checkout.
use super::*;
use serde_json::json;

mod after_turn;

const TASK: &str = "desk-variant-1";

fn disable(host: &HarnessHost, name: &str) {
    set_enabled(host, name, false);
}

fn set_enabled(host: &HarnessHost, name: &str, enabled: bool) {
    host.update_provider_instance(providers::InstanceUpdate {
        instance: name.to_owned(),
        label: None,
        enabled: Some(enabled),
        api_key: None,
    })
    .unwrap();
}

fn variant(instance: Option<&str>, account: Option<&str>) -> (tempfile::TempDir, HarnessHost) {
    let dir = tempfile::tempdir().unwrap();
    let host = HarnessHost::open(dir.path().to_path_buf());
    disable(&host, "codex");
    let harness = &host.ready_ref().unwrap().harness;
    let journal = harness.journal();
    let path = dir.path().join("closed-copy");
    let checkpoint = "a".repeat(40);
    journal
        .append(
            TASK,
            None,
            "task.created",
            json!({
                "forkedFrom":{"task":"source","turn":15,"checkpoint":checkpoint,"variant":"fork"},
                "repo":path,"worktree":path,"inPlace":true,"base":checkpoint,
                "instance":instance,"account":account,
            }),
        )
        .unwrap();
    journal
        .append(TASK, None, "task.closed", json!({}))
        .unwrap();
    for kind in ["task.worktree_release_started", "task.worktree_released"] {
        journal
            .append(
                TASK,
                None,
                kind,
                json!({"path":path,"checkpoint":checkpoint}),
            )
            .unwrap();
    }
    assert_eq!(harness.task_engine(TASK).unwrap(), None);
    (dir, host)
}

fn refused(
    host: &HarnessHost,
    target: &str,
    account: Option<&str>,
    instance: Option<&str>,
) -> String {
    let engine = EngineChoice::parse(target).unwrap();
    let account = account.map(|s| AccountId::parse(s).unwrap());
    let instance = instance.map(|s| InstanceId::parse(s).unwrap());
    let error = resume_target(host, TASK, engine, None, account.clone(), instance.clone())
        .and_then(|target| host.bind_instance(engine, target.instance.as_ref(), &target.account))
        .unwrap_err();
    // Test the same refusal through the actual admission path where the sandbox is available.
    if orcharness_kernel_sandbox::require().is_ok() {
        let turn = Turn {
            runtime: None,
            review: None,
            request_review: false,
            unattended: false,
            attended: true,
            output_schema: None,
            limits: Default::default(),
            consigne: "NARCISSE".into(),
            attachments: vec![],
            images: vec![],
            model: None,
            permission_mode: None,
        };
        assert_eq!(
            host.resume(TASK.to_owned(), engine, account, instance, turn, false)
                .unwrap_err(),
            error
        );
    }
    let journal = host.ready_ref().unwrap().harness.journal();
    assert_eq!(journal.task_events(TASK).unwrap().len(), 4);
    assert!(host.sessions().unwrap().is_empty());
    error
}

#[test]
fn a_released_variant_without_a_turn_selects_the_requested_engine() {
    let (dir, host) = variant(Some("claude"), None);
    assert_eq!(
        refused(&host, "codex", None, None),
        "instance codex disabled"
    );
    disable(&host, "claude");
    assert_eq!(
        refused(&host, "claude", None, None),
        "instance claude disabled"
    );
    assert!(!dir.path().join("closed-copy").exists());
}

#[test]
fn a_reopened_variant_needs_an_explicit_engine_and_can_retry_the_same_key() {
    let (dir, host) = variant(Some("claude"), None);
    drop(host);
    let host = HarnessHost::open(dir.path().to_path_buf());
    let request = |engine: Option<&str>| {
        crate::rpc::dispatch(
            &host,
            "harness_resume",
            json!({
                "taskId":TASK,"engine":engine,"account":null,"instance":null,
                "idempotencyKey":"resume-variant","consigne":"NARCISSE",
                "attachments":[],"attended":true,"model":"gpt-test","effort":"low"
            }),
        )
        .unwrap_err()
    };
    assert_eq!(
        request(None),
        "no engine has run for this task yet: name `engine`"
    );
    if orcharness_kernel_sandbox::require().is_ok() {
        for _ in 0..2 {
            assert_eq!(request(Some("codex")), "instance codex disabled");
        }
    }
    let harness = &host.ready_ref().unwrap().harness;
    assert_eq!(harness.journal().task_events(TASK).unwrap().len(), 4);
    assert_eq!(harness.task_engine(TASK).unwrap(), None);
    assert!(!dir.path().join("closed-copy").exists());
}

#[test]
fn a_released_variant_cannot_reuse_the_other_drivers_account_name() {
    let (_dir, host) = variant(Some("claude-cli"), Some("cli"));
    assert_eq!(
        refused(&host, "codex", None, None),
        "instance codex disabled"
    );
    disable(&host, "claude-cli");
    assert_eq!(
        refused(&host, "claude", None, None),
        "instance claude-cli disabled"
    );
}

#[test]
fn the_other_direction_and_an_explicit_instance_are_respected() {
    let (_dir, host) = variant(Some("codex"), None);
    disable(&host, "claude");
    assert_eq!(
        refused(&host, "claude", None, None),
        "instance claude disabled"
    );
    assert_eq!(
        refused(&host, "claude", None, Some("codex")),
        "instance codex is not an instance of Claude Code"
    );
    assert_eq!(
        refused(&host, "codex", None, Some("absent")),
        "instance absent unknown on this machine"
    );
}

#[test]
fn an_unattributable_instance_cannot_trigger_a_silent_fallback() {
    let (dir, host) = variant(Some("claude-old"), None);
    assert_eq!(
        refused(&host, "codex", None, None),
        "instance claude-old unknown on this machine"
    );
    let mut book = providers::store::load(dir.path()).unwrap();
    book.remove(&InstanceId::parse("claude-old").unwrap());
    providers::store::save(dir.path(), &book).unwrap();
    assert_eq!(
        refused(&host, "codex", None, None),
        "instance claude-old was removed"
    );
    assert_eq!(
        refused(&host, "codex", None, Some("codex")),
        "instance codex disabled"
    );
}

#[test]
fn a_registered_driver_is_not_inferred_from_an_instance_prefix() {
    let (dir, host) = variant(Some("codex-mirror"), None);
    disable(&host, "claude");
    let mut book = providers::store::load(dir.path()).unwrap();
    let entry = book
        .get(&InstanceId::parse("claude").unwrap())
        .unwrap()
        .unwrap();
    std::fs::create_dir(entry.home.managed_dir(dir.path()).unwrap().unwrap()).unwrap();
    book.put(&InstanceId::parse("codex-mirror").unwrap(), &entry)
        .unwrap();
    providers::store::save(dir.path(), &book).unwrap();
    assert_eq!(
        refused(&host, "codex", None, None),
        "instance codex disabled"
    );
    assert_eq!(
        refused(&host, "claude", None, None),
        "instance codex-mirror disabled"
    );
}

#[test]
fn contradictory_implicit_and_registered_owners_cannot_trigger_a_switch() {
    let (dir, host) = variant(Some("claude"), None);
    let mut book = providers::store::load(dir.path()).unwrap();
    let entry = book
        .get(&InstanceId::parse("codex").unwrap())
        .unwrap()
        .unwrap();
    book.put(&InstanceId::parse("claude").unwrap(), &entry)
        .unwrap();
    providers::store::save(dir.path(), &book).unwrap();
    assert_eq!(
        refused(&host, "codex", None, None),
        "instance claude has an ambiguous engine"
    );
}

#[test]
fn a_bare_account_without_a_known_engine_is_ambiguous() {
    let (_dir, host) = variant(None, Some("shared-name"));
    let refusal = refused(&host, "codex", None, None);
    assert!(
        refusal.contains("choose an account or instance"),
        "{refusal}"
    );
    assert_eq!(
        refused(&host, "codex", Some("default"), None),
        "instance codex disabled"
    );
}

// The common reopen path records a change before journaling the goal or
// spawning a session. Stop there and read the actual journal and projection.
fn record_only(host: &HarnessHost, engine: &str, instance: Option<&str>) -> Vec<String> {
    use orcharness_kernel_store::transcript::Block;
    let stop = "stop before starting the session";
    let error = host
        .reopen(
            &mut host.sessions().unwrap(),
            TASK.to_owned(),
            EngineChoice::parse(engine).unwrap(),
            None,
            instance.map(|s| InstanceId::parse(s).unwrap()),
            Opening::Goal(true, Box::new(|_| Err(stop.into()))),
            false,
            false,
        )
        .unwrap_err();
    assert_eq!(error, stop);
    assert!(host.sessions().unwrap().is_empty());
    host.transcript(TASK)
        .unwrap()
        .into_iter()
        .flat_map(|entry| entry.content)
        .filter_map(|block| match block {
            Block::Notice { kind, text } if kind == "task.engine_changed" => Some(text),
            _ => None,
        })
        .collect()
}

#[test]
fn a_new_variant_records_the_previous_instance_owner_exactly_once() {
    if orcharness_kernel_sandbox::require().is_err() {
        return;
    }
    let (dir, host) = variant(Some("claude"), None);
    set_enabled(&host, "codex", true);
    assert_eq!(record_only(&host, "codex", None), ["claude>codex"]);
    drop(host);
    let host = HarnessHost::open(dir.path().to_path_buf());
    assert_eq!(record_only(&host, "codex", None), ["claude>codex"]);
    let events = host
        .ready_ref()
        .unwrap()
        .harness
        .journal()
        .task_events(TASK)
        .unwrap();
    assert_eq!(events.len(), 5);
    assert_eq!(events[0].payload["instance"], "claude");
    assert_eq!(
        events[4].payload,
        json!({
            "from":"claude","to":"codex","fromAccount":"default","toAccount":"default",
            "fromInstance":"claude","toInstance":"codex"
        })
    );
    assert!(!dir.path().join("closed-copy").exists());
}

#[test]
fn a_new_variant_can_keep_its_engine_or_name_the_new_instance() {
    if orcharness_kernel_sandbox::require().is_err() {
        return;
    }
    let (_dir, host) = variant(Some("codex"), None);
    set_enabled(&host, "codex", true);
    assert!(record_only(&host, "codex", None).is_empty());
    assert_eq!(
        record_only(&host, "claude", Some("claude")),
        ["codex>claude"]
    );
}

#[test]
fn a_named_account_stays_on_its_own_side_of_the_notice() {
    if orcharness_kernel_sandbox::require().is_err() {
        return;
    }
    let (_dir, host) = variant(Some("claude-cli"), Some("cli"));
    set_enabled(&host, "codex", true);
    assert_eq!(
        record_only(&host, "codex", None),
        ["claude:cli>codex:default"]
    );
    let (_dir, host) = variant(Some("claude-cli"), Some("cli"));
    assert_eq!(
        record_only(&host, "claude", Some("claude")),
        ["claude:cli>claude:default"]
    );
}

#[test]
fn an_explicit_target_without_an_identifiable_source_keeps_the_legacy_format() {
    if orcharness_kernel_sandbox::require().is_err() {
        return;
    }
    let (_dir, host) = variant(Some("claude-missing"), None);
    set_enabled(&host, "codex", true);
    assert_eq!(record_only(&host, "codex", Some("codex")), ["codex>codex"]);
    let events = host
        .ready_ref()
        .unwrap()
        .harness
        .journal()
        .task_events(TASK)
        .unwrap();
    assert_eq!(events[4].payload["fromInstance"], "claude-missing");
    assert_eq!(events[4].payload["toInstance"], "codex");
}
