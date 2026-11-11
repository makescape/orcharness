use super::*;
use sha2::{Digest, Sha256};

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
