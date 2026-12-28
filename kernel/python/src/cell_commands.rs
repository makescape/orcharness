//! The commands of an interrupted cell (DEV-INS-327).
//!
//! An interrupt is a `KeyboardInterrupt` in Python: it ends the cell, not the command the
//! cell waited for. `subprocess.run([...])` kills its own child, but `Popen(...).wait()`,
//! `run("a; b", shell=True)` and what such a command started went on after the user's Stop.
//! The harness ends them once the cell's code is over, never before: with its command gone,
//! the cell would go on to its next line.
//!
//! What stays: a program running before the cell, and what it starts since (a server of an
//! earlier cell), and a program in a process group of its own (`start_new_session=True`,
//! what the prompt says of a command meant to outlive its cell).
//!
//! Windows has no process group to read: nothing is ended there.

#[cfg(unix)]
pub(crate) use unix::{after, now, CellCommands};
#[cfg(not(unix))]
pub(crate) use without_groups::{after, now, CellCommands};

#[cfg(not(unix))]
mod without_groups {
    pub(crate) struct CellCommands;

    pub(crate) fn now() -> u64 {
        0
    }

    pub(crate) fn after(_moment: u64) -> u64 {
        0
    }

    impl CellCommands {
        pub(crate) fn of(_first: u32) -> Self {
            Self
        }

        pub(crate) fn stop(&self, _since: u64) {}
    }
}

#[cfg(unix)]
mod unix {
    use std::collections::{HashMap, HashSet};
    use std::time::{Duration, Instant};

    /// Between the SIGTERM a command gets, to clean up (git's `index.lock`), and its SIGKILL.
    const GRACE: Duration = Duration::from_millis(500);
    /// How long the killed are waited for: one may be in an uninterruptible call.
    const KILLED_WAIT: Duration = Duration::from_millis(250);
    const POLL: Duration = Duration::from_millis(20);

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    struct Process {
        pid: libc::pid_t,
        parent: libc::pid_t,
        group: libc::pid_t,
        /// On the clock of [`now`].
        started: u64,
    }

    /// What tells a kernel's own processes from its cells' commands, read once it is ready.
    pub(crate) struct CellCommands {
        /// The launcher, its init and Python: their groups are where a cell's commands run.
        own: HashSet<libc::pid_t>,
        groups: HashSet<libc::pid_t>,
    }

    impl CellCommands {
        /// `first`: the kernel's first process, before any cell.
        pub(crate) fn of(first: u32) -> Self {
            let first = first as libc::pid_t;
            let own = kernel_processes(first, &system::table(first));
            Self {
                groups: own.iter().map(|process| process.group).collect(),
                own: own.iter().map(|process| process.pid).collect(),
            }
        }

        /// Ends what the cell started at `since` left running. The cell's code is over.
        pub(crate) fn stop(&self, since: u64) {
            let grace = Instant::now() + GRACE;
            let mut told = HashSet::new();
            loop {
                let left = left_by_cell(&self.members(), &self.own, since);
                let now = Instant::now();
                if left.is_empty() || now >= grace + KILLED_WAIT {
                    return;
                }
                for pid in left {
                    if now >= grace {
                        signal(pid, libc::SIGKILL);
                    } else if told.insert(pid) {
                        signal(pid, libc::SIGTERM);
                    }
                }
                std::thread::sleep(POLL);
            }
        }

        fn members(&self) -> Vec<Process> {
            let mut members: Vec<Process> = self
                .groups
                .iter()
                .flat_map(|group| system::table(*group))
                .filter(|process| self.groups.contains(&process.group))
                .collect();
            // One table may hold every group (Linux).
            members.sort_by_key(|process| process.pid);
            members.dedup_by_key(|process| process.pid);
            members
        }
    }

    /// The start of a cell, strictly after `moment`, the end of the one before. Linux dates a
    /// process to 10 ms: within the same tick, a server the earlier cell just started would
    /// pass for this one's. Between two calls of a model, there is nothing to wait for.
    pub(crate) fn after(moment: u64) -> u64 {
        loop {
            let now = now();
            if now > moment {
                return now;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    fn signal(pid: libc::pid_t, signal: libc::c_int) {
        // SAFETY: plain syscall on a pid just read in the kernel's group.
        unsafe { libc::kill(pid, signal) };
    }

    /// `first` and what descends from it.
    fn kernel_processes(first: libc::pid_t, table: &[Process]) -> Vec<Process> {
        let mut own: Vec<Process> = table.iter().filter(|p| p.pid == first).copied().collect();
        let mut next = 0;
        while next < own.len() {
            let parent = own[next].pid;
            next += 1;
            for process in table.iter().filter(|p| p.parent == parent) {
                if !own.iter().any(|known| known.pid == process.pid) {
                    own.push(*process);
                }
            }
        }
        own
    }

    /// The members of the kernel's groups that a cell started since `since`: not the kernel's
    /// `own`, nor a program that ran before the cell, nor what such a program started.
    /// An orphan's parent is no longer known: only its own age speaks for it.
    fn left_by_cell(
        members: &[Process],
        own: &HashSet<libc::pid_t>,
        since: u64,
    ) -> Vec<libc::pid_t> {
        let by_pid: HashMap<libc::pid_t, &Process> = members.iter().map(|p| (p.pid, p)).collect();
        let of_an_earlier_program = |process: &Process| {
            let mut seen = HashSet::new();
            let mut at = Some(process);
            while let Some(process) = at.filter(|p| !own.contains(&p.pid) && seen.insert(p.pid)) {
                if process.started < since {
                    return true;
                }
                at = by_pid.get(&process.parent).copied();
            }
            false
        };
        members
            .iter()
            .filter(|process| !own.contains(&process.pid) && !of_an_earlier_program(process))
            .map(|process| process.pid)
            .collect()
    }

    pub(crate) use system::now;

    /// libproc: Mach's ticks, which no change of the date moves. Zombies are not listed.
    #[cfg(target_os = "macos")]
    mod system {
        use super::Process;
        use std::ffi::c_void;

        extern "C" {
            /// Of `mach/mach_time.h` (libc's is deprecated).
            fn mach_absolute_time() -> u64;
        }

        pub(crate) fn now() -> u64 {
            // SAFETY: plain query.
            unsafe { mach_absolute_time() }
        }

        /// The processes of `group`.
        pub(super) fn table(group: libc::pid_t) -> Vec<Process> {
            crate::limits::group_members(group)
                .into_iter()
                .filter_map(read)
                .collect()
        }

        fn read(pid: libc::pid_t) -> Option<Process> {
            // SAFETY: zeroed plain data the call fills.
            let mut info: libc::proc_bsdinfo = unsafe { std::mem::zeroed() };
            let size = size_of::<libc::proc_bsdinfo>() as libc::c_int;
            // SAFETY: the buffer holds `size` bytes.
            let read = unsafe {
                libc::proc_pidinfo(
                    pid,
                    libc::PROC_PIDTBSDINFO,
                    0,
                    (&raw mut info).cast::<c_void>(),
                    size,
                )
            };
            // SAFETY: zeroed plain data the call fills for `RUSAGE_INFO_V2`.
            let mut usage: libc::rusage_info_v2 = unsafe { std::mem::zeroed() };
            let dated = unsafe {
                libc::proc_pid_rusage(
                    pid,
                    libc::RUSAGE_INFO_V2,
                    (&raw mut usage).cast::<libc::rusage_info_t>(),
                )
            };
            (read == size && dated == 0).then_some(Process {
                pid,
                parent: info.pbi_ppid as libc::pid_t,
                group: info.pbi_pgid as libc::pid_t,
                started: usage.ri_proc_start_abstime,
            })
        }
    }

    /// `/proc`: the ticks since the boot, the clock of `starttime`.
    #[cfg(not(target_os = "macos"))]
    mod system {
        use super::Process;

        pub(crate) fn now() -> u64 {
            // SAFETY: plain query, then a structure we own that the call fills.
            let (ticks, at) = unsafe {
                let mut at: libc::timespec = std::mem::zeroed();
                libc::clock_gettime(libc::CLOCK_BOOTTIME, &mut at);
                (libc::sysconf(libc::_SC_CLK_TCK).max(1) as u64, at)
            };
            at.tv_sec as u64 * ticks + at.tv_nsec as u64 * ticks / 1_000_000_000
        }

        /// Every process: a kernel's group is not its first process's own (the launcher's
        /// init leads another), and an orphan may have left its descent.
        pub(super) fn table(_group: libc::pid_t) -> Vec<Process> {
            let Ok(entries) = std::fs::read_dir("/proc") else {
                return Vec::new();
            };
            entries
                .flatten()
                .filter_map(|entry| entry.file_name().to_str()?.parse().ok())
                .filter_map(|pid: libc::pid_t| {
                    parse(
                        pid,
                        &std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?,
                    )
                })
                .collect()
        }

        /// `None` for a process that ended and waits to be reaped.
        pub(super) fn parse(pid: libc::pid_t, stat: &str) -> Option<Process> {
            // After the command name, which may hold spaces and parentheses: `state` (3).
            let fields: Vec<&str> = stat.get(stat.rfind(')')? + 2..)?.split(' ').collect();
            let field = |n: usize| fields.get(n - 3).copied();
            if matches!(field(3)?, "Z" | "X") {
                return None;
            }
            Some(Process {
                pid,
                parent: field(4)?.parse().ok()?,
                group: field(5)?.parse().ok()?,
                started: field(22)?.parse().ok()?,
            })
        }

        #[cfg(test)]
        mod tests {
            use super::*;

            #[test]
            fn a_stat_line_is_read_past_a_name_with_parentheses() {
                let line = |state| {
                    format!("12 (a) b)) {state} 7 9 9 0 -1 0 0 0 0 0 1 2 3 4 20 0 1 0 5150 1 2")
                };
                let read = parse(12, &line('S')).unwrap();
                assert_eq!((read.parent, read.group, read.started), (7, 9, 5150));
                assert_eq!(parse(12, &line('Z')), None);
            }
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        fn process(pid: libc::pid_t, parent: libc::pid_t, started: u64) -> Process {
            Process {
                pid,
                parent,
                group: 10,
                started,
            }
        }

        #[test]
        fn only_what_the_cell_started_is_left_by_it() {
            let own = HashSet::from([10, 11]);
            let members = [
                process(10, 1, 5),
                process(11, 10, 6),
                // A server of an earlier cell, and the worker it started during this one.
                process(20, 11, 50),
                process(21, 20, 120),
                process(22, 21, 121),
                // This cell's shell, its command, and an orphan of a shell already gone.
                process(30, 11, 100),
                process(31, 30, 101),
                process(32, 1, 110),
                // An orphan of an earlier cell.
                process(33, 1, 60),
            ];
            assert_eq!(left_by_cell(&members, &own, 100), [30, 31, 32]);
        }

        #[test]
        fn a_loop_in_a_torn_read_ends() {
            let members = [process(30, 31, 100), process(31, 30, 100)];
            assert_eq!(left_by_cell(&members, &HashSet::new(), 100), [30, 31]);
        }

        #[test]
        fn the_first_process_brings_its_descent_and_nothing_else() {
            let table = [
                process(12, 11, 7),
                process(10, 1, 5),
                process(11, 10, 6),
                process(40, 1, 6),
            ];
            let mut own: Vec<_> = kernel_processes(10, &table).iter().map(|p| p.pid).collect();
            own.sort();
            assert_eq!(own, [10, 11, 12]);
        }

        #[test]
        fn this_process_is_read_on_the_clock_of_now() {
            // SAFETY: plain queries.
            let (pid, group) = unsafe { (libc::getpid(), libc::getpgrp()) };
            let table = system::table(group);
            let read = table.iter().find(|p| p.pid == pid).expect("this process");
            assert_eq!(read.group, group);
            assert!(read.started > 0 && read.started <= now(), "{read:?}");
        }
    }
}
