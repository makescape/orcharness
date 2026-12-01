use super::*;
use std::io::{Read, Write};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const TIMEOUT: Duration = Duration::from_secs(15);

enum Fetched {
    Document(Value, Option<String>),
    Unchanged,
}

pub(super) fn refresh(data_dir: &Path, source: Source) {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as i64);
    refresh_with(data_dir, source, now, |etag| fetch(source, etag));
}

fn refresh_with(
    data_dir: &Path,
    source: Source,
    now: i64,
    fetch: impl FnOnce(Option<&str>) -> Result<Fetched, String>,
) {
    let claimed = with_state(data_dir, source, |state| {
        // Materialize the embedded snapshot too: it remains readable on disk offline.
        if state.needs_save {
            match save(data_dir, source, &state.cached) {
                Ok(()) => state.needs_save = false,
                Err(error) => eprintln!(
                    "[termorcharness] catalogue {} non enregistré : {error}",
                    source.file()
                ),
            }
        }
        let at = state.cached.checked_at_ms;
        if state.refreshing || (at <= now && now.saturating_sub(at) < DAY_MS) {
            return None;
        }
        state.refreshing = true;
        state.cached.checked_at_ms = now;
        Some(state.cached.clone())
    });
    let Some(mut cached) = claimed else { return };
    // Persist the claim before requesting: relaunching offline cannot retry endlessly.
    if let Err(error) = save(data_dir, source, &cached) {
        eprintln!(
            "[termorcharness] date de vérification {} non enregistrée : {error}",
            source.file()
        );
    }
    let fetched = fetch(cached.etag.as_deref()).and_then(|fetched| {
        if let Fetched::Document(document, _) = &fetched {
            source.validate(document)?;
        }
        Ok(fetched)
    });
    match fetched {
        Ok(Fetched::Document(document, etag)) => {
            cached.document = document;
            cached.etag = etag;
            cached.fetched_at_ms = now;
            cached.error = None;
        }
        Ok(Fetched::Unchanged) => cached.error = None,
        Err(error) => {
            eprintln!(
                "[termorcharness] catalogue {} conservé : {error}",
                source.file()
            );
            cached.error = Some(error);
        }
    }
    let saved = save(data_dir, source, &cached);
    if let Err(error) = &saved {
        eprintln!(
            "[termorcharness] catalogue {} non enregistré : {error}",
            source.file()
        );
    }
    with_state(data_dir, source, |state| {
        state.document = Arc::new(cached.document.clone());
        state.cached = cached;
        state.refreshing = false;
        state.needs_save = saved.is_err();
    });
}

fn fetch(source: Source, etag: Option<&str>) -> Result<Fetched, String> {
    let client = reqwest::blocking::Client::builder()
        .https_only(true)
        .connect_timeout(TIMEOUT)
        .timeout(TIMEOUT)
        .user_agent("termorcharness-desktop")
        .build()
        .map_err(|e| e.to_string())?;
    let mut request = client.get(source.url());
    if let Some(etag) = etag {
        request = request.header(reqwest::header::IF_NONE_MATCH, etag);
    }
    let response = request.send().map_err(|e| e.without_url().to_string())?;
    if response.status() == reqwest::StatusCode::NOT_MODIFIED {
        return if etag.is_some() {
            Ok(Fetched::Unchanged)
        } else {
            Err("HTTP 304 sans ETag envoyé".into())
        };
    }
    let response = response
        .error_for_status()
        .map_err(|e| e.without_url().to_string())?;
    let etag = response
        .headers()
        .get(reqwest::header::ETAG)
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);
    let mut bytes = Vec::new();
    response
        .take(MAX_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| e.to_string())?;
    if bytes.len() as u64 > MAX_BYTES {
        return Err("catalogue de plus de 32 Mio".into());
    }
    serde_json::from_slice(&bytes)
        .map(|document| Fetched::Document(document, etag))
        .map_err(|e| format!("JSON illisible : {e}"))
}

fn save(data_dir: &Path, source: Source, cached: &Cached) -> std::io::Result<()> {
    let target = path(data_dir, source);
    let parent = target.parent().expect("catalog directory");
    std::fs::create_dir_all(parent)?;
    let mut temp = tempfile::NamedTempFile::new_in(parent)?;
    serde_json::to_writer(temp.as_file_mut(), cached)?;
    temp.flush()?;
    temp.as_file().sync_all()?;
    temp.persist(&target).map_err(|e| e.error)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn catalog(id: &str) -> Value {
        json!({"test": {"id": "test", "models": {id: {"id": id, "name": id}}}})
    }

    #[test]
    fn a_failed_final_write_is_retried_without_another_download() {
        let dir = tempfile::tempdir().unwrap();
        let target = path(dir.path(), Source::ModelsDev);
        let at = i64::MAX / 2;
        refresh_with(dir.path(), Source::ModelsDev, at, |_| {
            std::fs::remove_file(&target).unwrap();
            std::fs::create_dir(&target).unwrap();
            Ok(Fetched::Document(catalog("a"), None))
        });
        assert!(with_state(dir.path(), Source::ModelsDev, |state| state.needs_save));
        std::fs::remove_dir(&target).unwrap();
        refresh_with(dir.path(), Source::ModelsDev, at + 1, |_| panic!("not due"));
        let cached: Cached = serde_json::from_slice(&std::fs::read(target).unwrap()).unwrap();
        assert_eq!(cached.document, catalog("a"));
        assert!(!with_state(dir.path(), Source::ModelsDev, |state| state.needs_save));
    }

    #[test]
    fn refreshed_once_daily_persisted_and_revalidated_with_etag() {
        let dir = tempfile::tempdir().unwrap();
        let at = i64::MAX / 2;
        refresh_with(dir.path(), Source::ModelsDev, at, |_| {
            Ok(Fetched::Document(catalog("a"), Some("v1".into())))
        });
        KNOWN
            .lock()
            .unwrap()
            .remove(&(dir.path().into(), Source::ModelsDev));
        refresh_with(dir.path(), Source::ModelsDev, at + DAY_MS - 1, |_| {
            panic!("not due")
        });
        assert_eq!(*current(dir.path(), Source::ModelsDev), catalog("a"));
        refresh_with(dir.path(), Source::ModelsDev, at + DAY_MS, |etag| {
            assert_eq!(etag, Some("v1"));
            Ok(Fetched::Unchanged)
        });
        let saved: Cached =
            serde_json::from_slice(&std::fs::read(path(dir.path(), Source::ModelsDev)).unwrap())
                .unwrap();
        assert_eq!(saved.checked_at_ms, at + DAY_MS);
        assert_eq!(saved.fetched_at_ms, at);
        assert_eq!(saved.document, catalog("a"));
    }

    #[test]
    fn invalid_or_failed_download_preserves_the_previous_catalog_and_throttles_retries() {
        let dir = tempfile::tempdir().unwrap();
        let mut at = i64::MAX / 2;
        refresh_with(dir.path(), Source::ModelsDev, at, |_| {
            Ok(Fetched::Document(catalog("a"), None))
        });
        for result in [
            Err("offline".into()),
            Ok(Fetched::Document(json!({}), None)),
        ] {
            at += DAY_MS;
            refresh_with(dir.path(), Source::ModelsDev, at, |_| result);
            assert_eq!(*current(dir.path(), Source::ModelsDev), catalog("a"));
            refresh_with(dir.path(), Source::ModelsDev, at + 1, |_| {
                panic!("failed attempt counts")
            });
            let saved: Cached = serde_json::from_slice(
                &std::fs::read(path(dir.path(), Source::ModelsDev)).unwrap(),
            )
            .unwrap();
            assert!(saved.error.is_some());
            assert_eq!(saved.document, catalog("a"));
        }
    }

    #[test]
    fn readers_and_duplicate_refreshes_do_not_wait_for_network_and_clock_rollback_recovers() {
        let dir = tempfile::tempdir().unwrap();
        let at = i64::MAX / 2;
        refresh_with(dir.path(), Source::ModelsDev, at, |_| {
            assert!(!current(dir.path(), Source::ModelsDev)
                .as_object()
                .unwrap()
                .is_empty());
            refresh_with(dir.path(), Source::ModelsDev, at, |_| {
                panic!("already refreshing")
            });
            Ok(Fetched::Document(catalog("a"), None))
        });
        refresh_with(dir.path(), Source::ModelsDev, at - DAY_MS, |_| {
            Ok(Fetched::Document(catalog("b"), None))
        });
        assert_eq!(*current(dir.path(), Source::ModelsDev), catalog("b"));
    }
}
