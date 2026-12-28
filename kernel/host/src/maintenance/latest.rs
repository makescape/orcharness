//! The last published version of an engine, from where its owner takes it: the
//! installer's own channel first (Claude's native channel, OpenCode's update service,
//! `brew info`), else the npm registry. Over HTTPS within 4 s, kept an hour in memory,
//! and never waited for longer than its caller allows: a lookup that takes longer goes
//! on in the background and fills the cache for the next read. A failure is `None`.
use super::owner::{Os, Owner};
use super::probe::{Probe, SystemProbe};
use super::products::{NativeInstaller, Product};
use std::collections::HashMap;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, LazyLock, Mutex};
use std::time::{Duration, Instant};

/// Longest HTTP request, body included, as T3 Code bounds it.
pub(crate) const LATEST_TIMEOUT: Duration = Duration::from_secs(4);
/// A version read is kept this long.
const FRESH: Duration = Duration::from_secs(60 * 60);
/// A failed lookup is not asked again before this.
const RETRY: Duration = Duration::from_secs(5 * 60);
/// Largest answer read: the `latest` document of an npm package is a few kilobytes.
const MAX_BODY: u64 = 256 * 1024;

const NPM_REGISTRY: &str = "https://registry.npmjs.org";
const CLAUDE_RELEASES: &str = "https://downloads.claude.ai/claude-code-releases";
/// What OpenCode's own installer reads (`opencode.ai/install`).
const OPENCODE_UPDATES: &str = "https://opencode.ai/update/api/latest/cli/npm";

/// Where a last version is read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Source {
    Npm(String),
    /// Claude Code's native channel, `latest` or `stable`.
    Claude(&'static str),
    OpenCode,
    Brew {
        brew: PathBuf,
        name: String,
        cask: bool,
    },
}

impl Source {
    fn key(&self) -> String {
        match self {
            Self::Npm(package) => format!("npm:{package}"),
            Self::Claude(channel) => format!("claude:{channel}"),
            Self::OpenCode => "opencode".into(),
            Self::Brew { brew, name, cask } => format!("brew:{}:{name}:{cask}", brew.display()),
        }
    }
}

/// The base addresses, replaced by a local server in the tests.
#[derive(Debug, Clone)]
pub(crate) struct Endpoints {
    pub npm: String,
    pub claude: String,
    pub opencode: String,
}

impl Default for Endpoints {
    fn default() -> Self {
        Self {
            npm: NPM_REGISTRY.into(),
            claude: CLAUDE_RELEASES.into(),
            opencode: OPENCODE_UPDATES.into(),
        }
    }
}

/// `x.y.z`, digits only, as T3 Code accepts it from any source.
pub(crate) fn valid(text: &str) -> Option<String> {
    let text = text.trim();
    let parts: Vec<&str> = text.split('.').collect();
    (text.len() <= 32
        && parts.len() == 3
        && parts
            .iter()
            .all(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit())))
    .then(|| text.to_owned())
}

/// The first `x.y.z` of what a program prints (`codex-cli 0.164.0`, `2.1.319 (Claude Code)`).
pub(crate) fn semver(text: &str) -> Option<(u64, u64, u64)> {
    text.split(|c: char| c.is_whitespace() || c == '(' || c == ')' || c == ',')
        .find_map(|word| {
            let word = word.trim_start_matches('v');
            let end = word
                .find(|c: char| !c.is_ascii_digit() && c != '.')
                .unwrap_or(word.len());
            let mut parts = word[..end].split('.').map(str::parse::<u64>);
            match (parts.next(), parts.next(), parts.next()) {
                (Some(Ok(a)), Some(Ok(b)), Some(Ok(c))) => Some((a, b, c)),
                _ => None,
            }
        })
}

pub use orcharness_rpc::programs::Advisory;

pub(crate) fn advisory(installed: Option<&str>, latest: Option<&str>) -> Advisory {
    match (installed.and_then(semver), latest.and_then(semver)) {
        (Some(installed), Some(latest)) if installed < latest => Advisory::BehindLatest,
        (Some(_), Some(_)) => Advisory::Current,
        _ => Advisory::Unknown,
    }
}

/// `formulae[0].versions.stable`, or the version of `casks[0]` before its comma.
pub(crate) fn brew_latest(json: &str, cask: bool) -> Option<String> {
    let info: serde_json::Value = serde_json::from_str(json).ok()?;
    let version = match cask {
        false => info.pointer("/formulae/0/versions/stable")?.as_str()?,
        true => info
            .pointer("/casks/0/version")?
            .as_str()?
            .split(',')
            .next()?,
    };
    valid(version)
}

/// The update channel of Claude Code: the user's settings, then the machine's managed
/// ones, the last that says one wins; `latest` when none does.
pub(crate) fn claude_channel(files: &[PathBuf]) -> &'static str {
    files
        .iter()
        .rev()
        .find_map(|file| {
            let text = std::fs::read_to_string(file).ok()?;
            let settings: serde_json::Value = serde_json::from_str(&text).ok()?;
            match settings.get("autoUpdatesChannel")?.as_str()? {
                "latest" => Some("latest"),
                "stable" => Some("stable"),
                _ => None,
            }
        })
        .unwrap_or("latest")
}

/// The settings files `claude update` reads its channel from, in order.
pub(crate) fn claude_settings(config_dir: &Path, managed: &Path) -> Vec<PathBuf> {
    let mut files = vec![
        config_dir.join("settings.json"),
        managed.join("managed-settings.json"),
    ];
    let mut drops: Vec<PathBuf> = std::fs::read_dir(managed.join("managed-settings.d"))
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| {
            path.extension().is_some_and(|e| e == "json")
                && path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| !n.starts_with('.'))
        })
        .collect();
    drops.sort();
    files.extend(drops);
    files
}

/// Where this machine keeps Claude Code's managed settings.
fn claude_managed_dir(os: Os) -> PathBuf {
    match os {
        Os::Windows => PathBuf::from(
            std::env::var_os("PROGRAMFILES").unwrap_or_else(|| "C:\\Program Files".into()),
        )
        .join("ClaudeCode"),
        Os::Unix if cfg!(target_os = "macos") => {
            PathBuf::from("/Library/Application Support/ClaudeCode")
        }
        Os::Unix => PathBuf::from("/etc/claude-code"),
    }
}

/// The channel the user's `claude update` follows on this machine.
pub(crate) fn machine_claude_channel() -> &'static str {
    let config = std::env::var_os("CLAUDE_CONFIG_DIR")
        .map(PathBuf::from)
        .or_else(|| orcharness_kernel_platform::home_dir().map(|home| home.join(".claude")));
    let Some(config) = config else {
        return "latest";
    };
    claude_channel(&claude_settings(
        &config,
        &claude_managed_dir(Os::current()),
    ))
}

/// Where the last version of the install of `owner` is read, in order. orcharness's own
/// copy follows orcharness's version, and an absent program has none.
pub(crate) fn sources(
    owner: &Owner,
    product: &Product,
    claude_channel: impl FnOnce() -> &'static str,
) -> Vec<Source> {
    let npm = |package: &str| Source::Npm(package.to_owned());
    let default = || {
        product
            .packages
            .first()
            .map(|p| npm(p))
            .into_iter()
            .collect()
    };
    match owner {
        Owner::Native { native, .. } => match native {
            NativeInstaller::Claude => vec![Source::Claude(claude_channel())],
            NativeInstaller::CodexStandalone => default(),
            NativeInstaller::OpenCode => {
                std::iter::once(Source::OpenCode).chain(default()).collect()
            }
            // Its latest version is said by `grok update` alone.
            NativeInstaller::Grok => Vec::new(),
        },
        Owner::Npm { package, .. }
        | Owner::Bun { package, .. }
        | Owner::Pnpm { package, .. }
        | Owner::Yarn { package, .. } => vec![npm(package)],
        // Homebrew builds on its own schedule: only its channel says what `upgrade` installs.
        Owner::Homebrew {
            brew, name, cask, ..
        } => vec![Source::Brew {
            brew: brew.clone(),
            name: name.clone(),
            cask: *cask,
        }],
        Owner::Manual { .. } => default(),
        Owner::Orcharness { .. } | Owner::Missing => Vec::new(),
    }
}

fn get(url: &str) -> Option<String> {
    let response = reqwest::blocking::Client::builder()
        .user_agent("orcharness-desktop")
        .connect_timeout(LATEST_TIMEOUT)
        .timeout(LATEST_TIMEOUT)
        .build()
        .ok()?
        .get(url)
        .header("accept", "application/json, text/plain")
        .send()
        .ok()?
        .error_for_status()
        .ok()?;
    let mut body = String::new();
    response.take(MAX_BODY).read_to_string(&mut body).ok()?;
    Some(body)
}

fn json_version(body: &str) -> Option<String> {
    let value: serde_json::Value = serde_json::from_str(body).ok()?;
    valid(value.get("version")?.as_str()?)
}

/// Reads `source` now, blocking up to its timeout.
pub(crate) fn fetch(source: &Source, endpoints: &Endpoints, probe: &dyn Probe) -> Option<String> {
    match source {
        Source::Npm(package) => {
            let name = package.replace('/', "%2F");
            json_version(&get(&format!("{}/{name}/latest", endpoints.npm))?)
        }
        Source::Claude(channel) => valid(&get(&format!("{}/{channel}", endpoints.claude))?),
        Source::OpenCode => json_version(&get(&endpoints.opencode)?),
        Source::Brew { brew, name, cask } => {
            brew_latest(&probe.output(brew, &["info", "--json=v2", name])?, *cask)
        }
    }
}

/// Reads a source; given to [`Latest`] so the tests count the reads.
pub(crate) type Fetcher = Arc<dyn Fn(&Source) -> Option<String> + Send + Sync>;

struct Slot {
    value: Option<String>,
    read_at: Option<Instant>,
    pending: bool,
}

impl Slot {
    fn fresh(&self, now: Instant) -> bool {
        let keep = if self.value.is_some() { FRESH } else { RETRY };
        self.read_at.is_some_and(|at| now.duration_since(at) < keep)
    }
}

/// The versions read, one lookup at a time per source.
pub(crate) struct Latest {
    slots: Mutex<HashMap<String, Slot>>,
    changed: Condvar,
    fetch: Fetcher,
}

/// The versions of this process, read from the network and the machine's Homebrew.
pub(crate) static LATEST: LazyLock<Arc<Latest>> = LazyLock::new(|| {
    #[cfg(not(test))]
    let endpoints = Endpoints::default();
    // The tests of the host never reach the network: a closed local port refuses at once.
    #[cfg(test)]
    let endpoints = Endpoints {
        npm: "http://127.0.0.1:9".into(),
        claude: "http://127.0.0.1:9".into(),
        opencode: "http://127.0.0.1:9".into(),
    };
    Latest::new(Arc::new(move |source| {
        fetch(source, &endpoints, &SystemProbe::new())
    }))
});

impl Latest {
    pub(crate) fn new(fetch: Fetcher) -> Arc<Self> {
        Arc::new(Self {
            slots: Mutex::default(),
            changed: Condvar::new(),
            fetch,
        })
    }

    /// The last version of the first source that has one, waiting until `deadline` at
    /// most; past it, what was read before (stale or `None`), the lookup going on.
    pub(crate) fn of(self: &Arc<Self>, sources: &[Source], wait: Duration) -> Option<String> {
        let deadline = Instant::now() + wait;
        sources.iter().find_map(|source| self.one(source, deadline))
    }

    fn one(self: &Arc<Self>, source: &Source, deadline: Instant) -> Option<String> {
        let key = source.key();
        let mut slots = self.slots.lock().unwrap_or_else(|p| p.into_inner());
        loop {
            let now = Instant::now();
            let slot = slots.entry(key.clone()).or_insert(Slot {
                value: None,
                read_at: None,
                pending: false,
            });
            if slot.fresh(now) {
                return slot.value.clone();
            }
            if !slot.pending {
                slot.pending = true;
                let (latest, source, key) = (Arc::clone(self), source.clone(), key.clone());
                std::thread::spawn(move || {
                    let value = (latest.fetch)(&source);
                    let mut slots = latest.slots.lock().unwrap_or_else(|p| p.into_inner());
                    slots.insert(
                        key,
                        Slot {
                            value,
                            read_at: Some(Instant::now()),
                            pending: false,
                        },
                    );
                    latest.changed.notify_all();
                });
            }
            let left = deadline.saturating_duration_since(now);
            if left.is_zero() {
                return slot.value.clone();
            }
            slots = self
                .changed
                .wait_timeout(slots, left)
                .unwrap_or_else(|p| p.into_inner())
                .0;
        }
    }

    /// Forgets what was read of these sources: after an update, the next read asks again.
    pub(crate) fn forget(&self, sources: &[Source]) {
        let mut slots = self.slots.lock().unwrap_or_else(|p| p.into_inner());
        for source in sources {
            if let Some(slot) = slots.get_mut(&source.key()) {
                slot.read_at = None;
            }
        }
    }
}

#[cfg(test)]
#[path = "latest_tests.rs"]
mod tests;
