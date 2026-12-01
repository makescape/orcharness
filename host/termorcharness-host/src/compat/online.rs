//! The manifest read online, as T3 Code refreshes its own (`ModelManifest.ts`): HTTPS only,
//! 4 s at most, once an hour at most (a failed attempt counts), kept whole in
//! `compat-manifest.json` of the data directory, private. A manifest that does not read,
//! or of a lower `version` than the one known, is ignored: never a step back. Nor is one
//! more than [`MAX_LEAD`] revisions past the embedded manifest: a mistaken huge revision
//! would otherwise hold every later correction off for good. A network error blocks
//! nothing: the cache, else the embedded manifest, stays.
use super::{Manifest, COMPAT_URL, URL_ENV};
use std::collections::HashMap;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard};
use std::time::Duration;
use termorcharness_core::compat::cache::{self, acceptable, CacheFile, MAX_LEAD};

/// The copy of the last manifest read online, in the data directory of the machine: read
/// offline by `termorcharness_core::compat::cache`, written here alone.
pub use termorcharness_core::compat::cache::CACHE_FILE;
/// Longest wait for the manifest, connection included.
const TIMEOUT: Duration = Duration::from_secs(4);
/// One attempt an hour at most.
const EVERY_MS: i64 = 60 * 60 * 1000;
/// A manifest is a few kilobytes: past this, the answer is not one.
const MAX_BYTES: u64 = 512 * 1024;

pub use termorcharness_rpc::programs::Origin;

/// The manifest in use on a machine.
#[derive(Debug, Clone)]
pub struct Current {
    pub manifest: Arc<Manifest>,
    pub origin: Origin,
}

struct Known {
    current: Current,
    /// The last attempt online, kept across launches by the cache.
    checked_at_ms: Option<i64>,
}

/// Per data directory: a host and its tests each have theirs.
static KNOWN: LazyLock<Mutex<HashMap<PathBuf, Known>>> = LazyLock::new(Mutex::default);

fn known() -> MutexGuard<'static, HashMap<PathBuf, Known>> {
    KNOWN.lock().unwrap_or_else(|p| p.into_inner())
}

fn embedded() -> Current {
    Current {
        manifest: Arc::new(Manifest::embedded()),
        origin: Origin::Embedded,
    }
}

/// What the data directory keeps (`termorcharness_core::compat::cache`, as the CLI reads it);
/// anything that does not read is the embedded manifest.
fn load(data_dir: &Path) -> Known {
    let cached = cache::read(data_dir);
    if let Some(ignored) = &cached.ignored {
        eprintln!("[termorcharness] {ignored}");
    }
    Known {
        current: cached.manifest.map_or_else(embedded, |manifest| Current {
            manifest: Arc::new(manifest),
            origin: Origin::Cache,
        }),
        checked_at_ms: cached.checked_at_ms,
    }
}

fn with_known<T>(data_dir: &Path, f: impl FnOnce(&mut Known) -> T) -> T {
    let mut known = known();
    let entry = known
        .entry(data_dir.to_path_buf())
        .or_insert_with(|| load(data_dir));
    f(entry)
}

/// The manifest in use, without any request.
pub fn current(data_dir: &Path) -> Current {
    super::validation::apply(
        with_known(data_dir, |known| known.current.clone()),
        data_dir,
    )
}

/// The address to read: `TERMORCHARNESS_COMPAT_URL`, else [`COMPAT_URL`].
fn address() -> Option<String> {
    address_from(std::env::var(URL_ENV).ok().as_deref(), COMPAT_URL)
}

/// `TERMORCHARNESS_COMPAT_URL` first: `off` for no request, another address, or empty for the
/// published one.
fn address_from(variable: Option<&str>, published: Option<&str>) -> Option<String> {
    match variable.map(str::trim) {
        Some("off") => None,
        Some(url) if !url.is_empty() => Some(url.to_owned()),
        _ => published.map(str::to_owned),
    }
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as i64)
}

/// The manifest in use, read online first when an address is set and the last attempt
/// is an hour old. Waits [`TIMEOUT`] at most.
pub fn refresh(data_dir: &Path) -> Current {
    match address() {
        Some(url) => super::validation::apply(
            refresh_from(data_dir, &url, Scheme::Https, now_ms()),
            data_dir,
        ),
        None => current(data_dir),
    }
}

/// [`refresh`] on a thread of its own, when there is an address to read.
pub fn refresh_in_background(data_dir: &Path) {
    if address().is_none() {
        return;
    }
    let data_dir = data_dir.to_path_buf();
    let started = std::thread::Builder::new()
        .name("termorcharness-compat".into())
        .spawn(move || {
            refresh(&data_dir);
        });
    if let Err(error) = started {
        eprintln!("[termorcharness] manifeste de compatibilité non relu : {error}");
    }
}

/// HTTPS, always outside the tests of this module.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Scheme {
    Https,
    /// A local server of a test: plain HTTP on the loopback.
    #[cfg(test)]
    HttpForTests,
}

fn refresh_from(data_dir: &Path, url: &str, scheme: Scheme, now: i64) -> Current {
    if scheme == Scheme::Https && !url.starts_with("https://") {
        eprintln!("[termorcharness] {URL_ENV} ignorée : seule une adresse https:// est lue");
        return current(data_dir);
    }
    // Claimed under the lock: two callers never both request it.
    let due = with_known(data_dir, |known| {
        // A date in the future (a clock set back) does not hold the next attempt.
        let due = known
            .checked_at_ms
            .is_none_or(|at| at > now || now - at >= EVERY_MS);
        if due {
            known.checked_at_ms = Some(now);
        }
        due
    });
    if !due {
        return current(data_dir);
    }
    let fetched = fetch(url, scheme);
    with_known(data_dir, |known| {
        match fetched {
            Ok(manifest) if acceptable(manifest.version, known.current.manifest.version) => {
                known.current = Current {
                    manifest: Arc::new(manifest),
                    origin: Origin::Online,
                };
            }
            Ok(manifest) => eprintln!(
                "[termorcharness] manifeste de compatibilité en ligne ignoré : version {} hors de {}..={}",
                manifest.version,
                known.current.manifest.version,
                Manifest::embedded().version.saturating_add(MAX_LEAD)
            ),
            Err(error) => eprintln!("[termorcharness] manifeste de compatibilité non relu : {error}"),
        }
        let manifest = match known.current.origin {
            Origin::Embedded => None,
            _ => serde_json::to_value(&*known.current.manifest).ok(),
        };
        let file = CacheFile {
            checked_at_ms: now,
            manifest,
        };
        if let Err(error) = write_cache(data_dir, &file) {
            eprintln!("[termorcharness] {CACHE_FILE} non écrit : {error}");
        }
        known.current.clone()
    })
}

fn fetch(url: &str, scheme: Scheme) -> Result<Manifest, String> {
    let client = reqwest::blocking::Client::builder()
        .user_agent("termorcharness-desktop")
        .connect_timeout(TIMEOUT)
        .timeout(TIMEOUT)
        // A redirection to plain HTTP is refused too.
        .https_only(scheme == Scheme::Https)
        .build()
        .map_err(|e| e.to_string())?;
    let response = client
        .get(url)
        .send()
        .and_then(|response| response.error_for_status())
        .map_err(|e| e.to_string())?;
    let mut bytes = Vec::new();
    response
        .take(MAX_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| e.to_string())?;
    if bytes.len() as u64 > MAX_BYTES {
        return Err(format!("réponse de plus de {MAX_BYTES} octets"));
    }
    Manifest::parse(&bytes)
}

/// Written whole or not at all, private to the user.
fn write_cache(data_dir: &Path, file: &CacheFile) -> std::io::Result<()> {
    std::fs::create_dir_all(data_dir)?;
    let path = data_dir.join(CACHE_FILE);
    let partial = path.with_extension(format!("json.{}.tmp", std::process::id()));
    let body = serde_json::to_vec_pretty(file)?;
    let written = (|| {
        let mut out = termorcharness_platform::private_file(
            std::fs::OpenOptions::new()
                .write(true)
                .create(true)
                .truncate(true),
        )
        .open(&partial)?;
        out.write_all(&body)?;
        out.sync_all()?;
        drop(out);
        std::fs::rename(&partial, &path)
    })();
    if written.is_err() {
        let _ = std::fs::remove_file(&partial);
    }
    written
}

#[cfg(test)]
pub(super) fn forget(data_dir: &Path) {
    known().remove(data_dir);
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{json, Value};
    use std::io::BufRead;
    use std::net::TcpListener;
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// A server on the loopback that answers every request with `body`, and counts them.
    fn serve(status: &'static str, body: String) -> (String, Arc<AtomicUsize>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/manifest.json", listener.local_addr().unwrap());
        let hits = Arc::new(AtomicUsize::new(0));
        let counted = Arc::clone(&hits);
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { continue };
                let mut reader = std::io::BufReader::new(stream.try_clone().unwrap());
                let mut line = String::new();
                while reader.read_line(&mut line).is_ok_and(|n| n > 0) && line != "\r\n" {
                    line.clear();
                }
                counted.fetch_add(1, Ordering::SeqCst);
                let answer = format!(
                    "HTTP/1.1 {status}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(answer.as_bytes());
            }
        });
        (url, hits)
    }

    fn manifest(version: u64, codex: &str) -> String {
        json!({ "version": version, "updatedAt": "2026-12-01T00:00:00Z", "compatibility": [
            { "engine": "codex", "termorcharnessRange": ">=0.1.0", "ranges": [{ "range": codex, "status": "broken" }] }
        ]})
        .to_string()
    }

    /// A manifest read online can only narrow (`compat::resolve`): it is told apart from
    /// the embedded one by a version it says is broken.
    fn breaks(current: &Current, version: &str) -> bool {
        current
            .manifest
            .resolve("codex", "Codex", Some(version))
            .status
            == super::super::Status::Broken
    }

    const HOUR: i64 = EVERY_MS;

    #[test]
    fn a_newer_manifest_is_read_once_an_hour_and_kept_private() {
        let dir = tempfile::tempdir().unwrap();
        let (url, hits) = serve("200 OK", manifest(2, ">=0.164.0"));
        let at = 10 * HOUR;
        let read = refresh_from(dir.path(), &url, Scheme::HttpForTests, at);
        assert_eq!(read.origin, Origin::Online);
        assert!(breaks(&read, "0.170.0"));
        assert_eq!(hits.load(Ordering::SeqCst), 1);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let cache = dir.path().join(CACHE_FILE);
            let mode = std::fs::metadata(&cache).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        // Within the hour: no request, the same manifest.
        let again = refresh_from(dir.path(), &url, Scheme::HttpForTests, at + HOUR - 1);
        assert_eq!(
            (again.origin, hits.load(Ordering::SeqCst)),
            (Origin::Online, 1)
        );
        // The next launch reads it from the data directory, and waits its hour too.
        forget(dir.path());
        let relaunched = current(dir.path());
        assert_eq!(relaunched.origin, Origin::Cache);
        assert!(breaks(&relaunched, "0.170.0"));
        refresh_from(dir.path(), &url, Scheme::HttpForTests, at + 30 * 60 * 1000);
        assert_eq!(hits.load(Ordering::SeqCst), 1);
        // A clock set back does not hold the next attempt for ever.
        refresh_from(dir.path(), &url, Scheme::HttpForTests, at - HOUR);
        assert_eq!(hits.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn an_older_or_unreadable_manifest_never_replaces_the_one_known() {
        let dir = tempfile::tempdir().unwrap();
        let (newer, _) = serve("200 OK", manifest(5, ">=0.164.0"));
        let mut at = 0;
        let mut next = || {
            at += HOUR;
            at
        };
        assert_eq!(
            refresh_from(dir.path(), &newer, Scheme::HttpForTests, next()).origin,
            Origin::Online
        );
        for (status, body) in [
            ("200 OK", manifest(4, "=0.1.0")),
            ("200 OK", "pas un manifeste".to_owned()),
            ("200 OK", manifest(9, "~1")),
            ("500 Internal Server Error", manifest(9, "=0.1.0")),
            ("200 OK", " ".repeat(MAX_BYTES as usize + 10)),
        ] {
            let (url, hits) = serve(status, body);
            let kept = refresh_from(dir.path(), &url, Scheme::HttpForTests, next());
            assert_eq!(hits.load(Ordering::SeqCst), 1, "{status}");
            assert_eq!(kept.manifest.version, 5, "{status}");
            assert!(breaks(&kept, "0.170.0"));
        }
        // Nobody answers: nothing blocks, the manifest known stays.
        let gone = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/", gone.local_addr().unwrap());
        drop(gone);
        let kept = refresh_from(dir.path(), &url, Scheme::HttpForTests, next());
        assert_eq!(kept.manifest.version, 5);
        // A revision far past this build's is refused, read online or from the cache:
        // it would hold every later correction off.
        let (url, _) = serve("200 OK", manifest(u64::MAX, "~1"));
        let kept = refresh_from(dir.path(), &url, Scheme::HttpForTests, next());
        assert_eq!(kept.manifest.version, 5);
        let cache = dir.path().join(CACHE_FILE);
        let mut file: Value = serde_json::from_slice(&std::fs::read(&cache).unwrap()).unwrap();
        file["manifest"]["version"] = json!(u64::MAX);
        std::fs::write(&cache, file.to_string()).unwrap();
        forget(dir.path());
        assert_eq!(current(dir.path()).origin, Origin::Embedded);
        let (url, _) = serve("200 OK", manifest(6, "=0.1.0"));
        let corrected = refresh_from(dir.path(), &url, Scheme::HttpForTests, next());
        assert_eq!(corrected.manifest.version, 6);
        // An embedded manifest newer than the cache wins at the next launch.
        let cache = dir.path().join(CACHE_FILE);
        let mut file: Value = serde_json::from_slice(&std::fs::read(&cache).unwrap()).unwrap();
        file["manifest"]["version"] = json!(0);
        std::fs::write(&cache, file.to_string()).unwrap();
        forget(dir.path());
        assert_eq!(current(dir.path()).origin, Origin::Embedded);
    }

    #[test]
    fn only_https_is_read_outside_the_tests() {
        let dir = tempfile::tempdir().unwrap();
        let (url, hits) = serve("200 OK", manifest(7, ">=0.164.0"));
        let read = refresh_from(dir.path(), &url, Scheme::Https, HOUR);
        assert_eq!(read.origin, Origin::Embedded);
        assert_eq!(hits.load(Ordering::SeqCst), 0);
        assert!(!dir.path().join(CACHE_FILE).exists());
        // An https:// address that does not answer fails without a step back.
        let gone = TcpListener::bind("127.0.0.1:0").unwrap();
        let https = format!("https://{}/", gone.local_addr().unwrap());
        drop(gone);
        let read = refresh_from(dir.path(), &https, Scheme::Https, 2 * HOUR);
        assert_eq!(read.origin, Origin::Embedded);
        assert_eq!(hits.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn without_an_address_nothing_is_requested() {
        // The tests of this crate never read the published address.
        assert_eq!(COMPAT_URL, None);
        let published = Some(super::super::PUBLISHED_URL);
        assert_eq!(address_from(None, published).as_deref(), published);
        assert_eq!(address_from(Some(""), published).as_deref(), published);
        assert_eq!(address_from(Some(" off "), published), None);
        assert_eq!(
            address_from(Some("https://exemple.fr/m.json"), published).as_deref(),
            Some("https://exemple.fr/m.json")
        );
        assert!(super::super::PUBLISHED_URL.starts_with("https://"));
        if std::env::var_os(URL_ENV).is_some() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(refresh(dir.path()).origin, Origin::Embedded);
        assert!(!dir.path().join(CACHE_FILE).exists());
    }
}
