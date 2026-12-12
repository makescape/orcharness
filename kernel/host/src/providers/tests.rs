use super::*;
use orcharness_kernel_core::engine_env::SecretValue;
use orcharness_kernel_engine_claude::accounts as claude_accounts;
use std::path::Path;

fn host() -> (tempfile::TempDir, HarnessHost) {
    let dir = tempfile::tempdir().unwrap();
    let host = HarnessHost::open(dir.path().to_path_buf());
    (dir, host)
}

fn ids(views: &[InstanceView]) -> Vec<&str> {
    views.iter().map(|v| v.id.as_str()).collect()
}

fn claude() -> EngineChoice {
    EngineChoice::parse("claude").unwrap()
}

#[test]
fn every_driver_has_its_default_instance_and_its_borrowed_login() {
    let (_dir, host) = host();
    let views = host.provider_instances().unwrap();
    let listed = ids(&views);
    for id in [
        "codex-cli",
        "codex",
        "claude-cli",
        "claude",
        "grok-cli",
        "grok",
    ] {
        assert!(listed.contains(&id), "{id} missing from {listed:?}");
    }
    // The borrowed login first, then the default one, per driver.
    let at = |id| listed.iter().position(|l| *l == id).unwrap();
    assert!(at("claude-cli") < at("claude"));
    assert!(at("grok-cli") < at("grok"));
    let claude = views.iter().find(|v| v.id.as_str() == "claude").unwrap();
    assert!(claude.default && !claude.borrowed);
    assert_eq!(claude.availability, Availability::Ready);
    let cli = views
        .iter()
        .find(|v| v.id.as_str() == "claude-cli")
        .unwrap();
    assert!(cli.borrowed && !cli.default);
}

#[test]
fn nothing_is_written_while_there_is_nothing_to_import() {
    let (dir, host) = host();
    host.provider_instances().unwrap();
    assert!(!store::path(dir.path()).exists());
}

#[test]
fn an_old_claude_account_becomes_an_instance_in_its_own_folder() {
    let (dir, host) = host();
    let account = claude_accounts::create(dir.path(), "Travail").unwrap();
    let views = host.provider_instances().unwrap();
    let id = format!("claude-{}", account.id);
    let view = views
        .iter()
        .find(|v| v.id.as_str() == id)
        .expect("account not imported");
    assert_eq!(view.label.as_deref(), Some("Travail"));
    assert_eq!(view.legacy_account.as_deref(), Some(account.id.as_str()));
    assert_eq!(view.availability, Availability::Ready);
    let book = store::load(dir.path()).unwrap();
    let instance = book.get(&view.id).unwrap().unwrap();
    assert_eq!(
        instance.home,
        Home::Managed(format!("claude-accounts/{}", account.id))
    );
    // The same id the old journal's engine and account resolve to.
    let account = AccountId::parse(&account.id).unwrap();
    assert_eq!(instance_of(claude(), &account), view.id);
}

#[test]
fn the_import_is_idempotent() {
    let (dir, host) = host();
    claude_accounts::create(dir.path(), "Travail").unwrap();
    host.provider_instances().unwrap();
    let first = std::fs::read_to_string(store::path(dir.path())).unwrap();
    host.provider_instances().unwrap();
    assert_eq!(
        std::fs::read_to_string(store::path(dir.path())).unwrap(),
        first
    );
}

#[test]
fn a_rename_or_a_removal_by_the_old_calls_reaches_the_book() {
    let (dir, host) = host();
    let account = claude_accounts::create(dir.path(), "Travail").unwrap();
    let id = AccountId::parse(&account.id).unwrap();
    host.provider_instances().unwrap();
    claude_accounts::rename(dir.path(), &id, "Équipe").unwrap();
    let views = host.provider_instances().unwrap();
    let instance = instance_of(claude(), &id);
    let view = views.iter().find(|v| v.id == instance).unwrap();
    assert_eq!(view.label.as_deref(), Some("Équipe"));
    // Removed by its folder: the instance goes, and its id is never given again.
    std::fs::remove_dir_all(dir.path().join("claude-accounts").join(id.as_str())).unwrap();
    let views = host.provider_instances().unwrap();
    assert!(!views.iter().any(|v| v.id == instance));
    let book = store::load(dir.path()).unwrap();
    assert!(book.removed.contains(instance.as_str()));
    // A new folder of the same id does not bring the removed instance back.
    std::fs::create_dir_all(dir.path().join("claude-accounts").join(id.as_str())).unwrap();
    let views = host.provider_instances().unwrap();
    assert!(!views.iter().any(|v| v.id == instance));
}

#[test]
fn an_entry_of_an_unknown_driver_is_listed_unavailable_and_kept() {
    let (dir, host) = host();
    let text = r#"{"version":1,"instances":{"future-perso":{"driver":"future","home":{"managed":"future"},"auth":"api-key","future":42}},"removed":[]}"#;
    std::fs::write(store::path(dir.path()), text).unwrap();
    claude_accounts::create(dir.path(), "Travail").unwrap();
    let views = host.provider_instances().unwrap();
    let future = views
        .iter()
        .find(|v| v.id.as_str() == "future-perso")
        .unwrap();
    assert!(matches!(&future.availability, Availability::Unavailable(r) if r.contains("future")));
    // Written again for the import, the unknown entry keeps every field.
    let book = store::load(dir.path()).unwrap();
    assert_eq!(book.instances["future-perso"]["future"], 42);
}

#[test]
fn an_unreadable_book_is_an_error_and_never_written_over() {
    let (dir, host) = host();
    std::fs::write(store::path(dir.path()), "{ not json").unwrap();
    claude_accounts::create(dir.path(), "Travail").unwrap();
    let error = host.provider_instances().unwrap_err();
    assert!(error.contains("unreadable"), "{error}");
    assert_eq!(
        std::fs::read_to_string(store::path(dir.path())).unwrap(),
        "{ not json"
    );
}

#[test]
fn a_book_of_a_newer_version_is_read_but_not_written_over() {
    let (dir, host) = host();
    let text = r#"{"version":9,"instances":{},"removed":[]}"#;
    std::fs::write(store::path(dir.path()), text).unwrap();
    claude_accounts::create(dir.path(), "Travail").unwrap();
    let error = host.provider_instances().unwrap_err();
    assert!(error.contains("newer"), "{error}");
    assert_eq!(
        std::fs::read_to_string(store::path(dir.path())).unwrap(),
        text
    );
}

#[test]
fn a_home_outside_the_data_directory_or_a_wrong_method_is_unavailable() {
    let (dir, host) = host();
    let text = r#"{"version":1,"instances":{
        "claude-loin":{"driver":"claude","home":{"managed":"../ailleurs"},"auth":"subscription"},
        "claude-cle":{"driver":"claude","home":{"managed":"claude-accounts/x"},"auth":"agent-providers"},
        "claude-var":{"driver":"claude","home":"borrowed","auth":"subscription","environment":[{"name":"NODE_OPTIONS","value":"--require x"}]},
        "claude-off":{"driver":"claude","home":"borrowed","auth":"subscription","enabled":false}
    },"removed":[]}"#;
    std::fs::write(store::path(dir.path()), text).unwrap();
    let views = host.provider_instances().unwrap();
    let state = |id: &str| {
        views
            .iter()
            .find(|v| v.id.as_str() == id)
            .unwrap()
            .availability
            .clone()
    };
    assert!(matches!(state("claude-loin"), Availability::Unavailable(r) if r.contains("leaves")));
    assert!(matches!(state("claude-cle"), Availability::Unavailable(_)));
    assert!(
        matches!(state("claude-var"), Availability::Unavailable(r) if r.contains("NODE_OPTIONS"))
    );
    assert_eq!(state("claude-off"), Availability::Disabled);
}

#[test]
fn an_old_journal_names_its_instance_without_a_table() {
    let codex = EngineChoice::parse("codex").unwrap();
    assert_eq!(instance_of(codex, &AccountId::default()).as_str(), "codex");
    assert_eq!(
        instance_of(claude(), &AccountId::cli()).as_str(),
        "claude-cli"
    );
    let odd = AccountId::parse("a--b-").unwrap();
    let id = instance_of(claude(), &odd);
    assert_eq!(InstanceId::parse(id.as_str()), Ok(id));
}

#[test]
fn a_book_is_written_private() {
    let (dir, host) = host();
    claude_accounts::create(dir.path(), "Travail").unwrap();
    host.provider_instances().unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(store::path(dir.path()))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);
    }
    let leftovers: Vec<_> = std::fs::read_dir(dir.path())
        .unwrap()
        .filter_map(Result::ok)
        .filter(|e| e.file_name().to_string_lossy().ends_with(".tmp"))
        .collect();
    assert!(leftovers.is_empty());
}

/// Codex accounts (`codex-accounts/<id>/`) import as `codex-<id>` through the same
/// generic loop, and a homonymous Claude account stays its own instance.
#[test]
fn an_old_codex_account_becomes_an_instance_beside_a_homonymous_claude_one() {
    let (dir, host) = host();
    let codex = EngineChoice::parse("codex").unwrap();
    let account = orcharness_kernel_engine_codex::accounts::create(dir.path(), "Travail").unwrap();
    std::fs::create_dir_all(dir.path().join("claude-accounts").join(&account.id)).unwrap();
    let views = host.provider_instances().unwrap();
    let id = AccountId::parse(&account.id).unwrap();
    let (on_codex, on_claude) = (instance_of(codex, &id), instance_of(claude(), &id));
    assert_eq!(on_codex.as_str(), format!("codex-{}", account.id));
    assert_ne!(on_codex, on_claude);
    let view = views
        .iter()
        .find(|v| v.id == on_codex)
        .expect("account not imported");
    assert_eq!(
        (view.driver.as_str(), view.label.as_deref()),
        ("codex", Some("Travail"))
    );
    assert_eq!(view.availability, Availability::Ready);
    assert!(views
        .iter()
        .any(|v| v.id == on_claude && v.driver == "claude"));
    let book = store::load(dir.path()).unwrap();
    let instance = book.get(&on_codex).unwrap().unwrap();
    assert_eq!(
        instance.home,
        Home::Managed(format!("codex-accounts/{}", account.id))
    );
}

/// Fake: no real key is ever written by a test.
const FAKE_KEY: &str = "fake-anthropic-key-0123456789";

fn api_key_book(dir: &Path, instances: &str) {
    std::fs::create_dir_all(dir.join("claude-api")).unwrap();
    let text = format!(r#"{{"version":1,"instances":{{{instances}}},"removed":[]}}"#);
    std::fs::write(store::path(dir), text).unwrap();
}

fn state(views: &[InstanceView], id: &str) -> Availability {
    views
        .iter()
        .find(|v| v.id.as_str() == id)
        .unwrap()
        .availability
        .clone()
}

const API_INSTANCE: &str = r#""claude-api":{"driver":"claude","home":{"managed":"claude-api"},"auth":"api-key","environment":[{"name":"ANTHROPIC_API_KEY","secret":"provider-env-claude-api-anthropic_api_key"}]}"#;

#[test]
fn an_api_key_instance_is_ready_only_once_its_key_is_in_the_vault() {
    let (dir, host) = host();
    api_key_book(dir.path(), API_INSTANCE);
    let views = host.provider_instances().unwrap();
    assert!(
        matches!(state(&views, "claude-api"), Availability::Unavailable(r) if r.contains("key missing from the machine's vault")),
        "{:?}",
        state(&views, "claude-api")
    );
    let book = store::load(dir.path()).unwrap();
    let id = InstanceId::parse("claude-api").unwrap();
    let instance = book.get(&id).unwrap().unwrap();
    let error = resolve_env(dir.path(), &instance).unwrap_err();
    assert!(
        error.contains("key missing from the machine's vault"),
        "{error}"
    );

    let vault = Vault::for_machine(dir.path());
    assert_eq!(
        vault.backend(),
        Backend::File,
        "tests never use the keychain"
    );
    let reference = reference_for(&id, "ANTHROPIC_API_KEY").unwrap();
    vault
        .put(&reference, &SecretValue::new(FAKE_KEY.into()))
        .unwrap();
    let views = host.provider_instances().unwrap();
    assert_eq!(state(&views, "claude-api"), Availability::Ready);
    // The window's view holds no value, and neither does the book.
    assert!(!serde_json::to_string(&views).unwrap().contains(FAKE_KEY));
    assert!(!std::fs::read_to_string(store::path(dir.path()))
        .unwrap()
        .contains(FAKE_KEY));
    let resolved = resolve_env(dir.path(), &instance).unwrap();
    assert_eq!(resolved.len(), 1);
    assert_eq!(resolved[0].0, "ANTHROPIC_API_KEY");
    assert_eq!(resolved[0].1.expose(), FAKE_KEY);
    assert!(!format!("{resolved:?}").contains(FAKE_KEY));

    // Gone from the vault: unavailable again, never another key instead.
    vault.remove(&reference).unwrap();
    let views = host.provider_instances().unwrap();
    assert!(matches!(
        state(&views, "claude-api"),
        Availability::Unavailable(_)
    ));
    assert!(resolve_env(dir.path(), &instance).is_err());
}

#[test]
fn a_key_goes_by_reference_to_an_api_key_instance_only() {
    let (dir, host) = host();
    let instances = [
        // A literal key in the book.
        r#""claude-lit":{"driver":"claude","home":{"managed":"claude-api"},"auth":"api-key","environment":[{"name":"ANTHROPIC_API_KEY","value":"fake-literal-key-000000"}]}"#,
        // A key on a subscription instance.
        r#""claude-sub":{"driver":"claude","home":{"managed":"claude-api"},"auth":"subscription","environment":[{"name":"ANTHROPIC_API_KEY","secret":"provider-env-claude-sub-anthropic_api_key"}]}"#,
        // An API-key instance without a key, or on the CLI's login.
        r#""claude-none":{"driver":"claude","home":{"managed":"claude-api"},"auth":"api-key"}"#,
        r#""claude-lent":{"driver":"claude","home":"borrowed","auth":"api-key","environment":[{"name":"ANTHROPIC_API_KEY","secret":"provider-env-claude-lent-anthropic_api_key"}]}"#,
        // Codex's key on Claude, and a reference that would leave the vault.
        r#""claude-oai":{"driver":"claude","home":{"managed":"claude-api"},"auth":"api-key","environment":[{"name":"OPENAI_API_KEY","secret":"provider-env-claude-oai-openai_api_key"}]}"#,
        r#""claude-out":{"driver":"claude","home":{"managed":"claude-api"},"auth":"api-key","environment":[{"name":"ANTHROPIC_API_KEY","secret":"../../outside"}]}"#,
    ];
    api_key_book(dir.path(), &instances.join(","));
    let vault = Vault::for_machine(dir.path());
    // Present in the vault: refused all the same, for what the instance is.
    for id in ["claude-sub", "claude-lent"] {
        let reference = format!("provider-env-{id}-anthropic_api_key");
        vault
            .put(&reference, &SecretValue::new(FAKE_KEY.into()))
            .unwrap();
    }
    let views = host.provider_instances().unwrap();
    let reason = |id: &str| match state(&views, id) {
        Availability::Unavailable(reason) => reason,
        other => panic!("{id}: {other:?}"),
    };
    assert!(reason("claude-lit").contains("providers.json"));
    assert!(reason("claude-sub").contains("\"API key\""));
    assert!(reason("claude-none").contains("one key and only one"));
    assert!(reason("claude-lent").contains("CLI's login"));
    assert!(reason("claude-oai").contains("OPENAI_API_KEY"));
    assert!(reason("claude-out").contains("invalid secret reference"));
    for id in ["claude-lit", "claude-sub"] {
        assert!(!reason(id).contains("fake-"), "{}", reason(id));
    }
}

#[test]
fn codex_takes_its_own_key() {
    let (dir, host) = host();
    std::fs::create_dir_all(dir.path().join("codex-api")).unwrap();
    let text = r#"{"version":1,"instances":{"codex-api":{"driver":"codex","home":{"managed":"codex-api"},"auth":"api-key","environment":[{"name":"OPENAI_API_KEY","secret":"provider-env-codex-api-openai_api_key"}]}},"removed":[]}"#;
    std::fs::write(store::path(dir.path()), text).unwrap();
    Vault::for_machine(dir.path())
        .put(
            "provider-env-codex-api-openai_api_key",
            &SecretValue::new("fake-openai-key-0123456789".into()),
        )
        .unwrap();
    let views = host.provider_instances().unwrap();
    assert_eq!(state(&views, "codex-api"), Availability::Ready);
}

#[test]
fn the_resolved_key_is_masked_in_the_task_journal_before_the_engine_starts() {
    use orcharness_kernel_core::permissions::{Decision, StaticApprover};
    use orcharness_kernel_core::{HarnessConfig, NullSink};
    if orcharness_kernel_sandbox::testing::backend_or_skip().is_none()
        || orcharness_kernel_python::find_python().is_none()
    {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    std::fs::create_dir_all(&data).unwrap();
    api_key_book(&data, API_INSTANCE);
    let id = InstanceId::parse("claude-api").unwrap();
    Vault::for_machine(&data)
        .put(
            &reference_for(&id, "ANTHROPIC_API_KEY").unwrap(),
            &SecretValue::new(FAKE_KEY.into()),
        )
        .unwrap();
    let instance = store::load(&data).unwrap().get(&id).unwrap().unwrap();
    let resolved = resolve_env(&data, &instance).unwrap();

    let repo = dir.path().join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    let git = |args: &[&str]| {
        let ok = std::process::Command::new("git")
            .arg("-C")
            .arg(&repo)
            .args(["-c", "user.name=t", "-c", "user.email=t@t"])
            .args(args)
            .status()
            .unwrap()
            .success();
        assert!(ok, "{args:?}");
    };
    git(&["init", "-q", "-b", "main"]);
    git(&["commit", "-q", "--allow-empty", "-m", "init"]);
    let harness = orcharness_kernel_core::Harness::open(
        HarnessConfig::new(data.clone()),
        std::sync::Arc::new(StaticApprover(Decision::Allow)),
        std::sync::Arc::new(NullSink),
    )
    .unwrap();
    let mut task = harness.create_task(&repo, "keyed", "HEAD").unwrap();
    mask_for_task(&harness, &mut task, &instance, &resolved).unwrap();
    // What an engine would print of its own environment, journaled by the host.
    harness
        .record_engine_fact(
            "keyed",
            "claude",
            "probe",
            serde_json::json!({ "said": format!("my key is {FAKE_KEY}") }),
        )
        .unwrap();
    let events = harness.journal().task_events("keyed").unwrap();
    let probe = events
        .iter()
        .find(|e| e.kind == "engine.claude.probe")
        .unwrap();
    let said = probe.payload["said"].as_str().unwrap();
    assert!(
        !said.contains(FAKE_KEY) && said.starts_with("my key is "),
        "masked"
    );
    harness.close_task(task).unwrap();
}
