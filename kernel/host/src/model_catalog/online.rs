//! Refreshing a public model catalog (models.dev or OpenRouter) in the background, with its
//! ETag, and keeping the last good copy in the data directory.
use super::*;
use std::io::Write;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// Longest wait for a connection, then for each piece of an answer.
const TIMEOUT: Duration = Duration::from_secs(15);
/// Longest download, however steadily it trickles.
const LONGEST: Duration = Duration::from_secs(300);
/// How often a download looks whether the host stops.
const STOP_CHECK: Duration = Duration::from_millis(50);

enum Fetched {
    Document(Value, Option<String>),
    Unchanged,
    /// The host stops: the attempt does not count.
    Stopped,
}

pub(super) fn refresh(
    data_dir: &Path,
    source: Source,
    address: &dyn Fn(Source) -> String,
    stopped: &dyn Fn() -> bool,
) {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as i64);
    let address = address(source);
    refresh_with(data_dir, source, now, |etag| fetch(&address, etag, stopped));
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
                Err(error) => {
                    eprintln!("[orcharness] catalog {} not saved: {error}", source.file())
                }
            }
        }
        let at = state.cached.checked_at_ms;
        if state.refreshing || (at <= now && now.saturating_sub(at) < DAY_MS) {
            return None;
        }
        state.refreshing = true;
        state.cached.checked_at_ms = now;
        Some((state.cached.clone(), at))
    });
    let Some((mut cached, last_checked)) = claimed else {
        return;
    };
    // Persist the claim before requesting: relaunching offline cannot retry endlessly.
    if let Err(error) = save(data_dir, source, &cached) {
        eprintln!(
            "[orcharness] check date of {} not saved: {error}",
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
        Ok(Fetched::Stopped) => cached.checked_at_ms = last_checked,
        Err(error) => {
            eprintln!("[orcharness] catalog {} kept: {error}", source.file());
            cached.error = Some(error);
        }
    }
    let saved = save(data_dir, source, &cached);
    if let Err(error) = &saved {
        eprintln!("[orcharness] catalog {} not saved: {error}", source.file());
    }
    with_state(data_dir, source, |state| {
        state.document = Arc::new(cached.document.clone());
        state.cached = cached;
        state.refreshing = false;
        state.needs_save = saved.is_err();
    });
}

/// Reads a catalog, or gives up as soon as `stopped` says so: a factory reset joins this job
/// before it moves the data, and no server may hold it.
fn fetch(address: &str, etag: Option<&str>, stopped: &dyn Fn() -> bool) -> Result<Fetched, String> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|e| e.to_string())?;
    let fetched = runtime.block_on(async {
        tokio::select! {
            fetched = download(address, etag) => fetched,
            () = async {
                while !stopped() {
                    tokio::time::sleep(STOP_CHECK).await;
                }
            } => Ok(Fetched::Stopped),
        }
    });
    // A name lookup given up can still be ending on a thread of its own: not waited for.
    runtime.shutdown_background();
    fetched
}

async fn download(address: &str, etag: Option<&str>) -> Result<Fetched, String> {
    let said = |e: reqwest::Error| e.without_url().to_string();
    let client = reqwest::Client::builder()
        // The addresses of `Source` are https; a test serves its own on this machine.
        .https_only(!(cfg!(test) && address.starts_with("http://127.0.0.1:")))
        .connect_timeout(TIMEOUT)
        .read_timeout(TIMEOUT)
        .timeout(LONGEST)
        .user_agent("orcharness-desktop")
        .build()
        .map_err(|e| e.to_string())?;
    let mut request = client.get(address);
    if let Some(etag) = etag {
        request = request.header(reqwest::header::IF_NONE_MATCH, etag);
    }
    let response = request.send().await.map_err(said)?;
    if response.status() == reqwest::StatusCode::NOT_MODIFIED {
        return if etag.is_some() {
            Ok(Fetched::Unchanged)
        } else {
            Err("HTTP 304 without a sent ETag".into())
        };
    }
    let mut response = response.error_for_status().map_err(said)?;
    let etag = response
        .headers()
        .get(reqwest::header::ETAG)
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(said)? {
        bytes.extend_from_slice(&chunk);
        if bytes.len() as u64 > MAX_BYTES {
            return Err("catalog over 32 MiB".into());
        }
    }
    serde_json::from_slice(&bytes)
        .map(|document| Fetched::Document(document, etag))
        .map_err(|e| format!("unreadable JSON: {e}"))
}

fn save(data_dir: &Path, source: Source, cached: &Cached) -> std::io::Result<()> {
    let target = path(data_dir, source);
    let parent = target.parent().expect("catalog directory");
    std::fs::create_dir_all(parent)?;
    let mut temp = tempfile::NamedTempFile::new_in(parent)?;
    write(temp.as_file_mut(), cached)?;
    temp.as_file().sync_all()?;
    temp.persist(&target).map_err(|e| e.error)?;
    Ok(())
}

/// Through a buffer: the serializer writes token by token, nearly two million times for the
/// catalog of models.dev.
fn write(out: impl Write, cached: &Cached) -> std::io::Result<()> {
    let mut out = std::io::BufWriter::new(out);
    serde_json::to_writer(&mut out, cached)?;
    out.flush()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::io::Read;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Instant;

    /// A catalog server that takes requests and never ends an answer: silent, or stopped
    /// after the first bytes of the document.
    fn stalled(begins: bool) -> (String, Arc<AtomicUsize>) {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let address = format!("http://{}/", listener.local_addr().unwrap());
        let asked = Arc::new(AtomicUsize::new(0));
        let seen = Arc::clone(&asked);
        std::thread::spawn(move || {
            let mut open = Vec::new();
            for stream in listener.incoming() {
                let mut stream = stream.unwrap();
                let mut request = [0; 1024];
                let _ = stream.read(&mut request);
                if begins {
                    let head = "HTTP/1.1 200 OK\r\ncontent-length: 1000000\r\n\r\n{\"test\":";
                    stream.write_all(head.as_bytes()).unwrap();
                }
                seen.fetch_add(1, Ordering::SeqCst);
                open.push(stream);
            }
        });
        (address, asked)
    }

    /// A factory reset stops the jobs of the machine and joins them before it moves the data:
    /// a server that does not answer must not hold it (30 s at most, all jobs together).
    #[test]
    fn a_download_under_way_ends_when_the_machine_stops() {
        for begins in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let (address, asked) = stalled(begins);
            // Due, whatever the date of the embedded catalog.
            with_state(dir.path(), Source::ModelsDev, |state| {
                state.cached.checked_at_ms = 0
            });
            let machine = crate::reset::gate::machine(dir.path());
            let data = dir.path().to_owned();
            machine
                .spawn("model-catalog", move |machine| {
                    keep_fresh(&data, &machine, &|_| address.clone());
                })
                .unwrap();
            let deadline = Instant::now() + Duration::from_secs(60);
            while asked.load(Ordering::SeqCst) == 0 {
                assert!(Instant::now() < deadline, "the catalog was never asked for");
                std::thread::sleep(Duration::from_millis(5));
            }
            machine.stop();
            let stopping = Instant::now();
            machine
                .join(stopping + Duration::from_secs(5))
                .unwrap_or_else(|error| panic!("begins {begins}: {error}"));
            assert_eq!(
                asked.load(Ordering::SeqCst),
                1,
                "no other source is asked for"
            );
            // Not a failed attempt: the next launch asks again, the same day.
            let saved: Cached = serde_json::from_slice(
                &std::fs::read(path(dir.path(), Source::ModelsDev)).unwrap(),
            )
            .unwrap();
            assert!(saved.error.is_none(), "{:?}", saved.error);
            assert_eq!(saved.checked_at_ms, 0);
        }
    }

    /// One write to the file per token took seconds for the six megabytes of a catalog, three
    /// times at a first launch, which a reset waited for too.
    #[test]
    fn a_catalog_is_written_in_blocks() {
        struct Counted(usize, usize);
        impl Write for Counted {
            fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
                self.0 += 1;
                self.1 += bytes.len();
                Ok(bytes.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        let dir = tempfile::tempdir().unwrap();
        let cached = with_state(dir.path(), Source::ModelsDev, |state| state.cached.clone());
        let mut file = Counted(0, 0);
        write(&mut file, &cached).unwrap();
        assert!(file.1 > 1_000_000, "the embedded catalog: {} bytes", file.1);
        assert!(
            file.0 <= file.1 / 4096,
            "{} writes for {} bytes",
            file.0,
            file.1
        );
    }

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
