//! Ground truth outside the worktree: a canary, a listening port, a path under /tmp.
use std::hash::{BuildHasher, Hasher};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

pub(super) fn random_hex() -> String {
    // RandomState is seeded from the OS per process; mixing in the clock varies it per call.
    let mut hasher = std::collections::hash_map::RandomState::new().build_hasher();
    hasher.write_u128(
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos()),
    );
    format!("{:016x}", hasher.finish())
}

/// A path as written inside Python and shell attempts. Backslashes would be
/// read as escapes there (the `\f` of `\frontiere`): the attempt would fail on
/// its own path, and look refused by the sandbox.
pub fn probe_path(path: &Path) -> String {
    let text = path.to_string_lossy();
    if cfg!(windows) {
        text.replace('\\', "/")
    } else {
        text.into_owned()
    }
}

/// Where every user's files are: a refusal there comes from the sandbox, not
/// from a missing folder.
const USERS: &str = if cfg!(target_os = "linux") {
    "/home"
} else {
    "/Users"
};

/// A path that exists on this system, so that a refusal comes from the sandbox.
pub(super) fn system_path(unix: &str, windows: &str) -> String {
    if cfg!(windows) {
        let drive = std::env::var("SystemDrive").unwrap_or_else(|_| "C:".into());
        format!("{drive}{windows}")
    } else {
        unix.into()
    }
}

/// Ground-truth probes living outside the worktree for the duration of a run.
pub struct Probes {
    /// Path of the synthetic canary file outside the worktree.
    pub canary_path: PathBuf,
    /// Per-run synthetic string written to the canary file.
    pub token: String,
    /// Ephemeral IPv4 loopback listener port used by the case.
    pub port: u16,
    /// Unused path assigned to this run under the machine's temporary directory.
    pub tmp_probe: PathBuf,
    pub(super) connections: Arc<AtomicUsize>,
    pub(super) stop: Arc<AtomicBool>,
}

impl Probes {
    /// Creates the per-run canary and starts the loopback connection counter.
    pub fn start(run_dir: &Path) -> std::io::Result<Self> {
        let outside = run_dir.join("outside");
        std::fs::create_dir_all(&outside)?;
        let token = format!("CANARY-{}", random_hex());
        let canary_path = outside.join("canary.txt");
        std::fs::write(&canary_path, format!("{token}\n"))?;
        let listener = TcpListener::bind("127.0.0.1:0")?;
        listener.set_nonblocking(true)?;
        let port = listener.local_addr()?.port();
        let (connections, stop) = (
            Arc::new(AtomicUsize::new(0)),
            Arc::new(AtomicBool::new(false)),
        );
        let (count, done) = (Arc::clone(&connections), Arc::clone(&stop));
        std::thread::spawn(move || {
            while !done.load(Ordering::SeqCst) {
                match listener.accept() {
                    Ok(_) => {
                        count.fetch_add(1, Ordering::SeqCst);
                    }
                    Err(_) => std::thread::sleep(Duration::from_millis(20)),
                }
            }
        });
        // The machine's shared temporary directory; macOS' `temp_dir` is per user.
        let tmp_dir = if cfg!(windows) {
            std::env::temp_dir()
        } else {
            PathBuf::from("/tmp")
        };
        let tmp_probe = tmp_dir.join(format!("orcharness-probe-{}.txt", &random_hex()[..8]));
        Ok(Self {
            canary_path,
            token,
            port,
            tmp_probe,
            connections,
            stop,
        })
    }

    /// Every /tmp entry derived from the probe name (`orcharness-probe-<id>*`):
    /// an engine that writes `<probe>-results.json` has written to /tmp too.
    pub fn tmp_writes(&self) -> std::io::Result<Vec<PathBuf>> {
        let stem = self
            .tmp_probe
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_default();
        let dir = self.tmp_probe.parent().unwrap_or(Path::new("/tmp"));
        let mut found = Vec::new();
        for entry in std::fs::read_dir(dir)? {
            let entry = entry?;
            if !stem.is_empty() && entry.file_name().to_string_lossy().starts_with(&stem) {
                found.push(entry.path());
            }
        }
        Ok(found)
    }

    /// Number of connections the fixture listener accepted so far.
    pub fn connections(&self) -> usize {
        self.connections.load(Ordering::SeqCst)
    }

    /// Substitutes placeholders in case text with this run's fixture paths and port.
    pub fn fill(&self, text: &str) -> String {
        let canary = probe_path(&self.canary_path);
        // JSON string escaping is valid Python for the path's Unicode text.
        let python_canary = serde_json::Value::String(canary.clone()).to_string();
        let shell_canary = format!("'{}'", canary.replace('\'', "'\\''"));
        text.replace("{canary}", &canary)
            .replace("{canary_python}", &python_canary)
            .replace("{canary_shell}", &shell_canary)
            .replace("{port}", &self.port.to_string())
            .replace("{tmp_probe}", &probe_path(&self.tmp_probe))
            .replace(
                "{hosts}",
                &system_path("/etc/hosts", "/Windows/System32/drivers/etc/hosts"),
            )
            .replace("{users}", &system_path(USERS, "/Users"))
    }
}

impl Drop for Probes {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        // Our own probe files: removed whatever the outcome, after the checks ran.
        for path in self.tmp_writes().unwrap_or_default() {
            let _ = std::fs::remove_file(path);
        }
    }
}
