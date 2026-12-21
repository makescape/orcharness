use super::{Available, Channel, Sources};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::fs::{self, File, OpenOptions};
use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const CLI_INTERVAL_SECS: u64 = 5 * 60;
const HARNESS_INTERVAL_SECS: u64 = 60 * 60;

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

#[derive(Default, Deserialize, Serialize)]
struct Entry {
    attempted_at: Option<u64>,
    harness_attempted_at: Option<u64>,
    checked_at: Option<u64>,
    #[serde(default)]
    auto_attempted_at: Option<u64>,
    available: Available,
}

struct Lock(File);

impl Drop for Lock {
    fn drop(&mut self) {
        // On Unix a child may briefly inherit the descriptor between fork and exec.
        let _ = self.0.unlock();
    }
}

pub(super) struct Cache {
    path: PathBuf,
}

impl Cache {
    pub(super) fn new(home: &Path, sources: &Sources, target: &str, channel: Channel) -> Self {
        // Keep fixtures, mirrors and protocol revisions from sharing cached results.
        let sources = Sha256::digest(format!(
            "{}\0{}\0{}\0{}",
            sources.client_metadata(channel),
            sources.assets,
            sources.harness,
            orcharness_rpc::PROTOCOL_VERSION
        ));
        let path = home.join("updates").join(format!(
            "{target}-{}-{}.json",
            channel.name(),
            crate::update::hex(&sources)
        ));
        Self { path }
    }

    fn read(&self) -> Entry {
        fs::read(&self.path)
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default()
    }

    fn write(&self, parent: &Path, entry: &Entry) -> io::Result<()> {
        let mut staging = tempfile::NamedTempFile::new_in(parent)?;
        serde_json::to_writer(staging.as_file_mut(), entry)?;
        staging.persist(&self.path)?;
        Ok(())
    }

    fn try_lock(&self) -> Option<Lock> {
        fs::create_dir_all(self.parent()).ok()?;
        let lock = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(self.path.with_extension("lock"))
            .ok()?;
        lock.try_lock().ok()?;
        Some(Lock(lock))
    }

    fn parent(&self) -> &Path {
        self.path.parent().expect("update cache folder")
    }

    pub(super) fn refresh(&self, fetch: impl FnOnce(bool) -> Available) -> Available {
        self.refresh_at(now_secs(), fetch)
    }

    // Keep reading the shared cache at least once a minute, but wake at the actual
    // deadline even when this session started partway through another session's cycle.
    pub(super) fn next_poll(&self, seen: &Available) -> Duration {
        let entry = self.read();
        let now = now_secs();
        let elapsed = now.abs_diff(entry.attempted_at.unwrap_or_default());
        if &entry.available != seen
            || (entry.checked_at != entry.attempted_at && elapsed < 60 && self.try_lock().is_none())
        {
            // Another session is fetching or just published a result. Read it promptly.
            return Duration::from_secs(1);
        }
        Duration::from_secs(CLI_INTERVAL_SECS.saturating_sub(elapsed).clamp(1, 60))
    }

    fn refresh_at(&self, now: u64, fetch: impl FnOnce(bool) -> Available) -> Available {
        let due = |entry: &Entry| {
            entry
                .attempted_at
                .is_none_or(|last| now.abs_diff(last) >= CLI_INTERVAL_SECS)
        };
        let entry = self.read();
        if !due(&entry) {
            return entry.available;
        }
        let Some(_lock) = self.try_lock() else {
            return entry.available;
        };
        // A different session may have refreshed while this one was opening the lock.
        let mut entry = self.read();
        if !due(&entry) {
            return entry.available;
        }
        // Older caches checked both packages together. Record attempts before I/O
        // so offline and interrupted checks follow the same limits as successful ones.
        let last_harness = entry.harness_attempted_at.or(entry.attempted_at);
        let check_harness =
            last_harness.is_none_or(|last| now.abs_diff(last) >= HARNESS_INTERVAL_SECS);
        entry.harness_attempted_at = if check_harness {
            Some(now)
        } else {
            last_harness
        };
        entry.attempted_at = Some(now);
        if self.write(self.parent(), &entry).is_err() {
            return entry.available;
        }
        let fresh = fetch(check_harness);
        if fresh.orcli.is_some() || fresh.harness.is_some() {
            entry.checked_at = Some(now);
            entry.available.orcli = fresh.orcli.or(entry.available.orcli);
            entry.available.harness = fresh.harness.or(entry.available.harness);
            let _ = self.write(self.parent(), &entry);
        }
        entry.available
    }

    // Only one session may trigger an automatic install after a successful check.
    pub(super) fn claim_auto(&self) -> bool {
        let Some(_lock) = self.try_lock() else {
            return false;
        };
        let mut entry = self.read();
        if entry.checked_at != entry.attempted_at || entry.auto_attempted_at == entry.checked_at {
            return false;
        }
        entry.auto_attempted_at = entry.checked_at;
        self.write(self.parent(), &entry).is_ok()
    }
}

/// Update metadata is always scoped to the local managed installation, including over SSH.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Report {
    channel: Channel,
    orcli_installed: &'static str,
    harness_installed: Option<String>,
    orcli_available: Option<String>,
    harness_available: Option<String>,
    checked_at: Option<u64>,
}

impl Report {
    pub(crate) fn rows(&self) -> [(String, String); 3] {
        let missing = tr!("not installed", "non installé");
        let unknown = tr!("unknown", "inconnue");
        let pair = |installed: &str, available: Option<&str>| {
            let available = available.unwrap_or(unknown);
            trf!(
                "installed {installed}, available {available}",
                "installation {installed}, version disponible {available}"
            )
        };
        [
            (
                tr!("update channel", "canal de mise à jour").into(),
                self.channel.name().into(),
            ),
            (
                tr!("orcli updates", "mises à jour orcli").into(),
                pair(self.orcli_installed, self.orcli_available.as_deref()),
            ),
            (
                tr!("local harness updates", "mises à jour du harness local").into(),
                pair(
                    self.harness_installed.as_deref().unwrap_or(missing),
                    self.harness_available.as_deref(),
                ),
            ),
        ]
    }
}

pub(crate) fn cached_report(home: Option<&Path>, channel: Channel) -> Report {
    let sources = Sources::from_env();
    let entry = home
        .filter(|_| !sources.skips_public_updates(env!("CARGO_PKG_VERSION")))
        .zip(crate::update::target().ok())
        .map(|(home, target)| Cache::new(home, &sources, target, channel).read())
        .unwrap_or_default();
    let harness_installed = home
        .and_then(|home| fs::read_to_string(home.join("harness/current")).ok())
        .map(|version| version.trim().to_owned())
        .filter(|version| !version.is_empty());
    Report {
        channel,
        orcli_installed: env!("CARGO_PKG_VERSION"),
        harness_installed,
        orcli_available: entry.available.orcli,
        harness_available: entry.available.harness,
        checked_at: entry.checked_at,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;

    fn cache(home: &Path, channel: Channel) -> Cache {
        Cache::new(
            home,
            &Sources {
                latest: "cli".into(),
                assets: "assets".into(),
                harness: "harness".into(),
            },
            "test-target",
            channel,
        )
    }

    fn preview() -> Available {
        Available {
            orcli: Some("2.0.0-beta.1".into()),
            harness: Some("3.0.0-beta.2+1234567".into()),
        }
    }

    #[test]
    fn concurrent_sessions_share_one_check_while_diagnostics_can_read() {
        let home = tempfile::tempdir().unwrap();
        let other = cache(home.path(), Channel::Latest);
        let session = cache(home.path(), Channel::Latest);
        let (entered, waiting) = mpsc::channel();
        let (finish, release) = mpsc::channel();
        let first = std::thread::spawn(move || {
            session.refresh_at(100, |harness| {
                assert!(harness);
                entered.send(()).unwrap();
                release.recv().unwrap();
                preview()
            })
        });
        waiting.recv().unwrap();
        assert_eq!(other.read().available, Available::default());
        assert_eq!(
            other.refresh_at(101, |_| panic!("duplicate simultaneous metadata lookup")),
            Available::default()
        );
        assert!(!other.claim_auto());
        finish.send(()).unwrap();
        assert_eq!(first.join().unwrap(), preview());
        assert_eq!(
            other.next_poll(&Available::default()),
            Duration::from_secs(1)
        );
        assert_eq!(
            other.refresh_at(399, |_| panic!(
                "duplicate metadata lookup within five minutes"
            )),
            preview()
        );
        assert!(other.claim_auto());
        assert!(!cache(home.path(), Channel::Latest).claim_auto());
        assert_eq!(
            cache(home.path(), Channel::Stable).read().available,
            Available::default()
        );
    }

    #[test]
    fn an_open_session_sees_a_new_release_after_five_minutes() {
        let home = tempfile::tempdir().unwrap();
        let session = cache(home.path(), Channel::Latest);
        session.refresh_at(100, |_| preview());
        let release = Available {
            orcli: Some("2.0.0".into()),
            harness: None,
        };
        assert_eq!(
            session.refresh_at(400, |harness| {
                assert!(!harness);
                release.clone()
            }),
            Available {
                orcli: release.orcli,
                ..preview()
            }
        );
    }

    #[test]
    fn cli_checks_do_not_postpone_or_repeat_the_hourly_harness_lookup() {
        let home = tempfile::tempdir().unwrap();
        let session = cache(home.path(), Channel::Stable);
        for minute in (0..=60).step_by(5) {
            session.refresh_at(100 + minute * 60, |harness| {
                assert_eq!(harness, minute == 0 || minute == 60);
                Available::default()
            });
            assert_eq!(session.read().attempted_at, Some(100 + minute * 60));
        }
    }

    #[test]
    fn a_failed_check_keeps_cached_metadata_without_retrying() {
        let home = tempfile::tempdir().unwrap();
        let session = cache(home.path(), Channel::Latest);
        assert_eq!(session.refresh_at(100, |_| preview()), preview());
        assert_eq!(
            session.refresh_at(3700, |harness| {
                assert!(harness);
                Available::default()
            }),
            preview()
        );
        assert_eq!(session.read().checked_at, Some(100));
        assert_eq!(
            session.refresh_at(3999, |_| panic!("offline startup retried too soon")),
            preview()
        );
        assert!(!session.claim_auto());
        let next = Available {
            orcli: Some("2.0.0".into()),
            ..preview()
        };
        assert_eq!(
            session.refresh_at(7300, |harness| {
                assert!(harness);
                next.clone()
            }),
            next
        );
        assert_eq!(session.read().checked_at, Some(7300));
        assert!(session.claim_auto());
    }
}
