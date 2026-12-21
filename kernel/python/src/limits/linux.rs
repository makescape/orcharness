//! Linux: a cgroup v2 of the kernel's own when the user's is delegated
//! (systemd's `user@.service` delegates its subtree), whose `memory.max` the
//! system holds; otherwise the processes descending from the kernel's, read in
//! `/proc` by the watcher. `RLIMIT_AS` was not kept as the fallback: it caps
//! each process's address space, not the tree, and Python's arenas and
//! OpenBLAS threads reserve far more than they touch.

use super::{Meter, Usage};
use std::ffi::CString;
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

const ROOT: &str = "/sys/fs/cgroup";
const PREFIX: &str = "orcharness-kernel-";

pub(super) const CGROUP_TASKS: u64 = 512;
/// Without a cgroup: what a kernel may start beyond the tasks its user already runs.
pub(super) const UID_TASKS: u64 = 1024;
pub(super) const FILE_BYTES: u64 = 1024 * 1024 * 1024;

/// A cgroup made for one kernel, removed when dropped.
pub(crate) struct Cgroup {
    dir: PathBuf,
    pub(super) holds_tasks: bool,
    holds_memory: bool,
}

impl Cgroup {
    /// Beside the caller's own cgroup, in the parent that must be the user's
    /// (delegated) and distribute the memory controller. The reason otherwise,
    /// in English.
    pub(crate) fn create(
        memory: Option<u64>,
        cap_tasks: bool,
    ) -> Result<(Self, Option<String>), String> {
        let root = Path::new(ROOT);
        if !root.join("cgroup.controllers").is_file() {
            return Err(
                "cgroup v2 missing from /sys/fs/cgroup (v1 or hybrid hierarchy): \
                        caps held by sampling"
                    .into(),
            );
        }
        let own = std::fs::read_to_string("/proc/self/cgroup")
            .ok()
            .and_then(|text| {
                text.lines()
                    .find_map(|line| line.strip_prefix("0::").map(str::to_owned))
            })
            .ok_or(
                "the process's cgroup v2 is unreadable (/proc/self/cgroup): caps held by sampling",
            )?;
        let own = root.join(own.trim().trim_start_matches('/'));
        // At the root of its namespace a process may make children of it; else beside itself:
        // a cgroup holding processes cannot hand a controller to its children.
        let parent = match own == root {
            true => root.to_path_buf(),
            false => own.parent().unwrap_or(root).to_path_buf(),
        };
        let delegated =
            std::fs::read_to_string(parent.join("cgroup.subtree_control")).unwrap_or_default();
        let delegated = |name| delegated.split_whitespace().any(|c| c == name);
        sweep(&parent);
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let dir = parent.join(format!(
            "{PREFIX}{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::SeqCst)
        ));
        std::fs::create_dir(&dir).map_err(|e| {
            format!(
                "cgroup v2 not delegated to the user ({}: {e}): caps held by sampling",
                parent.display()
            )
        })?;
        let mut cgroup = Self {
            dir,
            holds_tasks: false,
            holds_memory: false,
        };
        cgroup.holds_tasks = cap_tasks
            && delegated("pids")
            && cgroup.write("pids.max", &CGROUP_TASKS.to_string()).is_ok();
        let memory_note = match memory {
            Some(_) if !delegated("memory") => Some(format!(
                "cgroup v2: the memory controller is not delegated to {}: memory held by sampling",
                parent.display()
            )),
            Some(memory) => cgroup
                .write("memory.max", &memory.to_string())
                .err()
                .map(|error| {
                    format!("cgroup v2: memory.max refused ({error}): memory held by sampling")
                }),
            None => None,
        };
        if let Some(reason) = &memory_note {
            if !cgroup.holds_tasks {
                return Err(reason.clone());
            }
        } else if memory.is_some() {
            cgroup.holds_memory = true;
            // No swap beyond the cap, and the whole group stopped at once.
            let _ = cgroup.write("memory.swap.max", "0");
            let _ = cgroup.write("memory.oom.group", "1");
        }
        Ok((cgroup, memory_note))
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

/// The process cap of a kernel without a cgroup. `RLIMIT_NPROC` counts every task of the
/// real user, so a fixed cap refuses the first fork of a kernel on a desktop that already
/// runs more: the cap is taken above what runs when the kernel starts.
pub(super) fn uid_cap() -> u64 {
    running_tasks().saturating_add(UID_TASKS)
}

/// The tasks (threads of every process) of the caller's real user; none when `/proc`
/// cannot be read, which leaves the cap at its strictest.
fn running_tasks() -> u64 {
    // SAFETY: the query reads the caller's real UID.
    let uid = unsafe { libc::getuid() };
    let Ok(processes) = std::fs::read_dir("/proc") else {
        return 0;
    };
    processes
        .flatten()
        .filter(|entry| entry.file_name().as_bytes().iter().all(u8::is_ascii_digit))
        // A process that ended meanwhile has no status left: it counts for nothing.
        .filter_map(|entry| std::fs::read_to_string(entry.path().join("status")).ok())
        .filter_map(|status| tasks_of(&status, uid))
        .sum()
}

/// The threads of a process, from its `/proc/<pid>/status`, when its real user is `uid`.
fn tasks_of(status: &str, uid: libc::uid_t) -> Option<u64> {
    let first = |key: &str| {
        status
            .lines()
            .find_map(|line| line.strip_prefix(key))
            .and_then(|rest| rest.split_whitespace().next())
    };
    (first("Uid:")?.parse() == Ok(uid)).then(|| first("Threads:")?.parse().ok())?
}

/// Tighten both bounds before exec, leaving a stricter inherited limit in effect.
/// `uid_cap`: the process cap when no cgroup holds it ([`uid_cap`]).
pub(super) fn set_child_limits(uid_cap: Option<u64>) -> io::Result<()> {
    let tighten = |resource, ceiling: libc::rlim_t| {
        let mut previous = libc::rlimit {
            rlim_cur: 0,
            rlim_max: 0,
        };
        // SAFETY: the resource is an RLIMIT constant and the buffer is writable.
        if unsafe { libc::getrlimit(resource, &mut previous) } != 0 {
            return Err(io::Error::last_os_error());
        }
        let limit = previous.rlim_cur.min(previous.rlim_max).min(ceiling);
        let bounds = libc::rlimit {
            rlim_cur: limit,
            rlim_max: limit,
        };
        // SAFETY: synchronous call with a valid input buffer. It only lowers limits.
        if unsafe { libc::setrlimit(resource, &bounds) } != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    };
    tighten(libc::RLIMIT_FSIZE, FILE_BYTES as libc::rlim_t)?;
    if let Some(cap) = uid_cap {
        tighten(libc::RLIMIT_NPROC, cap as libc::rlim_t)?;
    }
    Ok(())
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

/// Removes the cgroups of orcharness processes gone without removing theirs.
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
    sampled_memory: Option<TreeMeter>,
}

impl CgroupMeter {
    pub(crate) fn new(cgroup: Cgroup, pid: u32, memory: bool) -> Self {
        let sampled_memory = (memory && !cgroup.holds_memory).then(|| TreeMeter::new(pid));
        Self {
            cgroup,
            pgid: pid as libc::pid_t,
            sampled_memory,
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
            memory: match &mut self.sampled_memory {
                Some(meter) => meter.sample().memory,
                None => self
                    .cgroup
                    .read("memory.current")
                    .and_then(|text| text.trim().parse().ok()),
            },
            cpu: self
                .event("cpu.stat", "usage_usec")
                .map(Duration::from_micros),
        }
    }

    fn holds_memory(&self) -> bool {
        self.cgroup.holds_memory
    }

    fn stopped_for_memory(&mut self) -> bool {
        self.cgroup.holds_memory
            && (self.event("memory.events", "oom_kill").unwrap_or(0) > 0
                || self.event("memory.events", "oom_group_kill").unwrap_or(0) > 0)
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
    use std::os::unix::process::CommandExt;
    use std::process::Command;

    fn check_resource_note(script: &str, required_note: &str, small_process_limit: bool) {
        let temp = tempfile::tempdir().unwrap();
        std::fs::write(temp.path().join("kernel.py"), crate::KERNEL_SOURCE).unwrap();
        let mut command = Command::new("python3");
        command
            .current_dir(temp.path())
            .args(["-I", "-B", "-c", script])
            .env("ORCHARNESS_KERNEL_PROCESS_LIMIT_SCOPE", "uid")
            .env(
                "ORCHARNESS_KERNEL_PROCESS_LIMIT_TASKS",
                UID_TASKS.to_string(),
            );
        // SAFETY: only changes the disposable child's limits before exec.
        unsafe {
            command.pre_exec(move || {
                if small_process_limit {
                    let bounds = libc::rlimit {
                        rlim_cur: 1,
                        rlim_max: 1,
                    };
                    if libc::setrlimit(libc::RLIMIT_NPROC, &raw const bounds) != 0 {
                        return Err(io::Error::last_os_error());
                    }
                }
                set_child_limits(Some(UID_TASKS))
            });
        }
        let output = command.output().unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(String::from_utf8_lossy(&output.stdout).contains(required_note));
    }

    #[test]
    fn a_write_past_the_file_limit_reports_the_bound() {
        check_resource_note(
            r#"
import errno, os, resource, runpy
kernel = runpy.run_path("kernel.py")
limit, hard = resource.getrlimit(resource.RLIMIT_FSIZE)
assert limit == hard
with open("output", "wb", buffering=0) as file:
    os.lseek(file.fileno(), limit, os.SEEK_SET)
    try:
        file.write(b"x")
    except OSError as error:
        assert error.errno == errno.EFBIG
        print(kernel["_format_error"](error))
    else:
        raise AssertionError("write past the limit succeeded")
assert os.stat("output").st_size == 0
"#,
            "File size limit:",
            false,
        );
    }

    #[test]
    fn the_uid_process_fallback_reports_a_refused_child() {
        // SAFETY: the query reads the caller's real UID.
        if unsafe { libc::getuid() } == 0 {
            orcharness_kernel_sandbox::testing::skip("RLIMIT_NPROC does not apply to root");
            return;
        }
        check_resource_note(
            r#"
import errno, os, resource, runpy
kernel = runpy.run_path("kernel.py")
assert resource.getrlimit(resource.RLIMIT_NPROC) == (1, 1)
try:
    child = os.fork()
except OSError as error:
    assert error.errno == errno.EAGAIN
    print(kernel["_format_error"](error))
else:
    if child == 0:
        os._exit(0)
    os.waitpid(child, 0)
    raise AssertionError("a child started beyond RLIMIT_NPROC")
"#,
            "the limit of 1 tasks",
            true,
        );
    }

    #[test]
    fn the_uid_cap_leaves_room_beyond_the_tasks_already_running() {
        // SAFETY: the query reads the caller's real UID.
        let uid = unsafe { libc::getuid() };
        let status = format!("Name:\tx\nUid:\t{uid}\t0\t0\t0\nThreads:\t7\n");
        assert_eq!(tasks_of(&status, uid), Some(7));
        assert_eq!(tasks_of(&status, uid + 1), None);
        assert_eq!(tasks_of("Name:\tx\n", uid), None);

        // Threads of this very process are counted: they share the user's limit.
        let (hold, release) = std::sync::mpsc::channel::<()>();
        let release = std::sync::Arc::new(std::sync::Mutex::new(release));
        let threads: Vec<_> = (0..8)
            .map(|_| {
                let release = std::sync::Arc::clone(&release);
                std::thread::spawn(move || {
                    let _ = release.lock().map(|held| held.recv());
                })
            })
            .collect();
        assert!(uid_cap() > UID_TASKS + 8);
        drop(hold);
        for thread in threads {
            thread.join().unwrap();
        }
    }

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
