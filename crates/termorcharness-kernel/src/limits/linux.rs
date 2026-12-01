//! Linux: a cgroup v2 of the kernel's own when the user's is delegated
//! (systemd's `user@.service` delegates its subtree), whose `memory.max` the
//! system holds; otherwise the processes descending from the kernel's, read in
//! `/proc` by the watcher. `RLIMIT_AS` was not kept as the fallback: it caps
//! each process's address space, not the tree, and Python's arenas and
//! OpenBLAS threads reserve far more than they touch.

use super::{Meter, Usage};
use std::ffi::CString;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

const ROOT: &str = "/sys/fs/cgroup";
const PREFIX: &str = "termorcharness-kernel-";

/// A cgroup made for one kernel, removed when dropped.
pub(crate) struct Cgroup {
    dir: PathBuf,
}

impl Cgroup {
    /// Beside the caller's own cgroup, in the parent that must be the user's
    /// (delegated) and distribute the memory controller. The reason otherwise,
    /// in the journal's language.
    pub(crate) fn create(memory: Option<u64>) -> Result<Self, String> {
        let root = Path::new(ROOT);
        if !root.join("cgroup.controllers").is_file() {
            return Err(
                "cgroup v2 absent de /sys/fs/cgroup (hiérarchie v1 ou hybride) : \
                        plafonds tenus par échantillonnage"
                    .into(),
            );
        }
        let own = std::fs::read_to_string("/proc/self/cgroup")
            .ok()
            .and_then(|text| {
                text.lines()
                    .find_map(|line| line.strip_prefix("0::").map(str::to_owned))
            })
            .ok_or("cgroup v2 du processus illisible (/proc/self/cgroup) : plafonds tenus par échantillonnage")?;
        let own = root.join(own.trim().trim_start_matches('/'));
        // At the root of its namespace a process may make children of it; else beside itself:
        // a cgroup holding processes cannot hand a controller to its children.
        let parent = match own == root {
            true => root.to_path_buf(),
            false => own.parent().unwrap_or(root).to_path_buf(),
        };
        let delegated =
            std::fs::read_to_string(parent.join("cgroup.subtree_control")).unwrap_or_default();
        if memory.is_some() && !delegated.split_whitespace().any(|c| c == "memory") {
            return Err(format!(
                "cgroup v2 : le contrôleur memory n'est pas délégué à {} : plafonds tenus par échantillonnage",
                parent.display()
            ));
        }
        sweep(&parent);
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let dir = parent.join(format!(
            "{PREFIX}{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::SeqCst)
        ));
        std::fs::create_dir(&dir).map_err(|e| {
            format!(
                "cgroup v2 non délégué à l'utilisateur ({} : {e}) : plafonds tenus par échantillonnage",
                parent.display()
            )
        })?;
        let cgroup = Self { dir };
        if let Some(memory) = memory {
            cgroup
                .write("memory.max", &memory.to_string())
                .map_err(|e| {
                    format!(
                        "cgroup v2 : memory.max refusé ({e}) : plafonds tenus par échantillonnage"
                    )
                })?;
            // No swap beyond the cap, and the whole group stopped at once.
            let _ = cgroup.write("memory.swap.max", "0");
            let _ = cgroup.write("memory.oom.group", "1");
        }
        Ok(cgroup)
    }

    fn write(&self, file: &str, value: &str) -> std::io::Result<()> {
        std::fs::write(self.dir.join(file), value)
    }

    fn read(&self, file: &str) -> Option<String> {
        std::fs::read_to_string(self.dir.join(file)).ok()
    }

    pub(crate) fn procs(&self) -> CString {
        CString::new(self.dir.join("cgroup.procs").as_os_str().as_bytes()).unwrap_or_default()
    }
}

impl Drop for Cgroup {
    /// Killed processes leave their cgroup a moment after their parent reaped
    /// the launcher: try for a second.
    fn drop(&mut self) {
        for _ in 0..50 {
            if std::fs::remove_dir(&self.dir).is_ok() || !self.dir.exists() {
                return;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

/// Removes the cgroups of termorcharness processes gone without removing theirs.
fn sweep(parent: &Path) {
    let Ok(entries) = std::fs::read_dir(parent) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(owner) = name
            .to_str()
            .and_then(|n| n.strip_prefix(PREFIX))
            .and_then(|rest| rest.split('-').next())
            .and_then(|pid| pid.parse::<libc::pid_t>().ok())
        else {
            continue;
        };
        // SAFETY: signal 0 only checks that the process exists.
        let gone = unsafe { libc::kill(owner, 0) } != 0
            && std::io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH);
        if gone {
            let _ = std::fs::remove_dir(entry.path());
        }
    }
}

/// The kernel's cgroup: exact memory and CPU of every process it ever held.
pub(crate) struct CgroupMeter {
    cgroup: Cgroup,
    pgid: libc::pid_t,
}

impl CgroupMeter {
    pub(crate) fn new(cgroup: Cgroup, pid: u32) -> Self {
        Self {
            cgroup,
            pgid: pid as libc::pid_t,
        }
    }

    fn event(&self, file: &str, key: &str) -> Option<u64> {
        self.cgroup.read(file)?.lines().find_map(|line| {
            let (name, value) = line.split_once(' ')?;
            (name == key).then(|| value.trim().parse().ok()).flatten()
        })
    }
}

impl Meter for CgroupMeter {
    fn sample(&mut self) -> Usage {
        Usage {
            memory: self
                .cgroup
                .read("memory.current")
                .and_then(|text| text.trim().parse().ok()),
            cpu: self
                .event("cpu.stat", "usage_usec")
                .map(Duration::from_micros),
        }
    }

    fn holds_memory(&self) -> bool {
        true
    }

    fn stopped_for_memory(&mut self) -> bool {
        self.event("memory.events", "oom_kill").unwrap_or(0) > 0
            || self.event("memory.events", "oom_group_kill").unwrap_or(0) > 0
    }

    fn peak_memory(&mut self) -> Option<u64> {
        self.cgroup
            .read("memory.peak")
            .and_then(|text| text.trim().parse().ok())
    }

    fn kill(&self) {
        // `cgroup.kill` (Linux 5.14) reaches every process, `setsid` included.
        if self.cgroup.write("cgroup.kill", "1").is_err() {
            // SAFETY: plain syscall; the leader is not reaped while a watch runs.
            unsafe { libc::killpg(self.pgid, libc::SIGKILL) };
        }
    }
}

/// The processes descending from the kernel's first one (the launcher, its
/// init and what the program starts: orphans are reaped by that init).
pub(crate) struct TreeMeter {
    root: libc::pid_t,
    page: u64,
    ticks: u64,
}

impl TreeMeter {
    pub(crate) fn new(pid: u32) -> Self {
        // SAFETY: plain queries.
        let (page, ticks) = unsafe {
            (
                libc::sysconf(libc::_SC_PAGESIZE),
                libc::sysconf(libc::_SC_CLK_TCK),
            )
        };
        Self {
            root: pid as libc::pid_t,
            page: page.max(1) as u64,
            ticks: ticks.max(1) as u64,
        }
    }

    fn descendants(&self) -> Vec<libc::pid_t> {
        let mut found = vec![self.root];
        let mut next = 0;
        while next < found.len() {
            let pid = found[next];
            next += 1;
            found.extend(children(pid));
            // A loop in a corrupt read must not hang the watcher.
            if found.len() > 100_000 {
                break;
            }
        }
        found
    }
}

/// The children of `pid`, from each of its threads' `children` file.
fn children(pid: libc::pid_t) -> Vec<libc::pid_t> {
    let Ok(tasks) = std::fs::read_dir(format!("/proc/{pid}/task")) else {
        return Vec::new();
    };
    tasks
        .flatten()
        .filter_map(|task| std::fs::read_to_string(task.path().join("children")).ok())
        .flat_map(|text| {
            text.split_whitespace()
                .filter_map(|child| child.parse().ok())
                .collect::<Vec<_>>()
        })
        .collect()
}

/// `utime + stime + cutime + cstime` (ticks) and `rss` (pages) of `/proc/<pid>/stat`.
fn stat(pid: libc::pid_t) -> Option<(u64, u64)> {
    let text = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    // After the command name, which may hold spaces and parentheses.
    let fields: Vec<&str> = text.get(text.rfind(')')? + 2..)?.split(' ').collect();
    let field = |n: usize| fields.get(n - 3).and_then(|f| f.parse::<i64>().ok());
    let cpu = [14, 15, 16, 17]
        .iter()
        .map(|n| field(*n).unwrap_or(0).max(0) as u64)
        .sum();
    Some((cpu, field(24)?.max(0) as u64))
}

impl Meter for TreeMeter {
    fn sample(&mut self) -> Usage {
        let (mut ticks, mut pages, mut seen) = (0u64, 0u64, false);
        for pid in self.descendants() {
            if let Some((cpu, rss)) = stat(pid) {
                ticks += cpu;
                pages += rss;
                seen = true;
            }
        }
        if !seen {
            return Usage::default();
        }
        Usage {
            memory: Some(pages * self.page),
            cpu: Some(Duration::from_micros(ticks * 1_000_000 / self.ticks)),
        }
    }

    fn kill(&self) {
        // SAFETY: plain syscall; the leader is not reaped while a watch runs.
        unsafe { libc::killpg(self.root, libc::SIGKILL) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn this_process_reads_its_own_stat() {
        let (_, rss) = stat(std::process::id() as libc::pid_t).unwrap();
        assert!(rss > 0);
        let mut meter = TreeMeter::new(std::process::id());
        let usage = meter.sample();
        assert!(usage.memory.unwrap() > 0 && usage.cpu.is_some());
    }

    #[test]
    fn a_process_named_with_parentheses_is_still_read() {
        // Field 3 onwards come after the last `)`.
        let text = "12 (a) b) S 1 12 12 0 -1 4194560 100 0 0 0 7 3 2 1 20 0 1 0 5 1000 42";
        let fields: Vec<&str> = text[text.rfind(')').unwrap() + 2..].split(' ').collect();
        assert_eq!(fields[14 - 3], "7");
        assert_eq!(fields[24 - 3], "42");
    }
}
