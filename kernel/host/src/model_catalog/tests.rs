use super::*;
use serde_json::json;
use sha2::{Digest, Sha256};

#[test]
fn release_dates_match_the_provider_and_concrete_model_only() {
    let catalog = json!({
        "openai":{"models":{"gpt-x":{"release_date":"2026-12-11"}}},
        "anthropic":{"models":{"claude-x":{"release_date":"2026-02-01"}}},
        "xai":{"models":{"grok-x":{"release_date":"2026-08-01"}}}
    });
    let date = |engine, id| public_date(&catalog, engine, id);
    assert_eq!(date("codex", "gpt-x").as_deref(), Some("2026-12-11"));
    assert_eq!(
        date("claude", "claude-x-20261127[1m]").as_deref(),
        Some("2026-02-01")
    );
    assert_eq!(date("grok", "grok-x").as_deref(), Some("2026-08-01"));
    assert_eq!(
        date("openai-compatible", "openai/gpt-x").as_deref(),
        Some("2026-12-11")
    );
    assert_eq!(date("codex", "gpt-x-new"), None);
    assert_eq!(date("claude", "gpt-x"), None);
    assert_eq!(created_date(&json!({"created":0})), None);
}

#[test]
fn claude_aliases_reserve_output_before_choosing_the_smallest_budget() {
    let mut models = json!({
        "claude-opus-1": {"limit":{"context":100_000,"output":20_000}},
        "claude-opus-2": {"limit":{"context":140_000,"output":87_000}},
        "claude-sonnet-1": {"limit":{"context":96_000,"output":66_000}}
    });
    assert_eq!(claude_room(&models, "default"), Some(25_904));
    assert_eq!(claude_room(&models, "opus"), Some(48_904));
    assert_eq!(claude_room(&models, "opus[1m]"), Some(48_904));
    assert_eq!(claude_room(&models, "claude-opus-1[1m]"), Some(70_904));
    assert_eq!(claude_room(&models, "claude-opus-1"), Some(70_904));
    assert_eq!(claude_room(&models, "opus-unknown"), None);
    models["claude-sonnet-2"] = json!({"limit":{}});
    assert_eq!(claude_room(&models, "default"), None);
    assert_eq!(claude_room(&models, "sonnet"), None);
    assert_eq!(claude_room(&models, "opus"), Some(48_904));
}

#[test]
fn claude_default_handoff_respects_the_prompt_and_the_bound_provider() {
    let dir = tempfile::tempdir().unwrap();
    let mut target: crate::providers::Instance = serde_json::from_value(json!({
        "driver":"claude", "home":{"managed":"instances/test"}, "auth":"api-key"
    }))
    .unwrap();
    let budget = handoff_budget(dir.path(), &target, None, 2);
    assert!(budget > 39_000);
    assert_eq!(
        handoff_budget(dir.path(), &target, Some("default"), 2),
        budget
    );
    assert_eq!(handoff_budget(dir.path(), &target, None, budget + 3), 0);
    assert_eq!(
        handoff_budget(dir.path(), &target, Some("custom"), 2),
        20_478
    );
    target.endpoint = Some(crate::providers::Endpoint::Openrouter);
    for model in [None, Some("default"), Some("opus")] {
        assert_eq!(handoff_budget(dir.path(), &target, model, 2), 20_478);
    }
}

#[test]
fn snapshot_sources_dates_and_digests_match_the_embedded_documents() {
    let snapshot: Value = serde_json::from_str(include_str!("snapshot.json")).unwrap();
    assert!(snapshot["downloadedAtMs"].as_i64().unwrap() > 0);
    for source in [Source::ModelsDev, Source::OpenRouter] {
        let meta = snapshot["sources"]
            .as_array()
            .unwrap()
            .iter()
            .find(|m| m["file"] == source.file())
            .unwrap();
        assert_eq!(meta["url"], source.url());
        assert_eq!(
            meta["sha256"],
            format!("{:x}", Sha256::digest(source.embedded().as_bytes()))
        );
    }
}

#[test]
fn bundled_catalogs_are_valid_and_readable_without_network() {
    let dir = tempfile::tempdir().unwrap();
    for source in [Source::ModelsDev, Source::OpenRouter] {
        let value = current(dir.path(), source);
        source.validate(&value).unwrap();
    }
    let all = current(dir.path(), Source::ModelsDev);
    for provider in ["openai", "anthropic", "openrouter"] {
        assert!(!all[provider]["models"].as_object().unwrap().is_empty());
    }
}

#[test]
fn a_corrupt_or_wrong_source_cache_keeps_the_embedded_catalog() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("model-catalog")).unwrap();
    std::fs::write(path(dir.path(), Source::ModelsDev), "{truncated").unwrap();
    let value = current(dir.path(), Source::ModelsDev);
    Source::ModelsDev.validate(&value).unwrap();
}
