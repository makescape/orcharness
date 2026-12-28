//! macOS: the kernel's process group, read with libproc. `RLIMIT_AS` and
//! `RLIMIT_DATA` cannot be set below a process's virtual size, which is
//! hundreds of GiB for any process there (shared cache): no system cap.
//! Memory is the physical footprint, what Activity Monitor shows (compressed
//! pages included). A process that leaves the group (`setsid`) escapes the
//! count, as it escapes the kill of the group.

use super::{Meter, Usage};
use std::ffi::c_void;
use std::time::Duration;

/// `PROC_PGRP_ONLY` of `libproc.h`.
const PROC_PGRP_ONLY: u32 = 2;

/// `mach_timebase_info_data_t` of `mach/mach_time.h` (libc's is deprecated).
#[repr(C)]
struct Timebase {
    numer: u32,
    denom: u32,
}

extern "C" {
    fn mach_timebase_info(info: *mut Timebase) -> libc::c_int;
}

pub(crate) struct GroupMeter {
    pgid: libc::pid_t,
    /// Mach ticks to nanoseconds: `ri_user_time` counts ticks on Apple silicon.
    numer: u64,
    denom: u64,
}

impl GroupMeter {
    pub(crate) fn new(pid: u32) -> Self {
        let mut timebase = Timebase { numer: 1, denom: 1 };
        // SAFETY: fills the structure we own.
        unsafe { mach_timebase_info(&mut timebase) };
        Self {
            pgid: pid as libc::pid_t,
            numer: u64::from(timebase.numer.max(1)),
            denom: u64::from(timebase.denom.max(1)),
        }
    }

    fn members(&self) -> Vec<libc::pid_t> {
        group_members(self.pgid)
    }
}

/// The processes of a group, zombies included.
pub(crate) fn group_members(pgid: libc::pid_t) -> Vec<libc::pid_t> {
    let mut pids: Vec<libc::pid_t> = vec![0; 64];
    loop {
        let size = (pids.len() * size_of::<libc::pid_t>()) as libc::c_int;
        // SAFETY: the buffer holds `size` bytes; the call writes at most that.
        let bytes = unsafe {
            libc::proc_listpids(
                PROC_PGRP_ONLY,
                pgid as u32,
                pids.as_mut_ptr() as *mut c_void,
                size,
            )
        };
        if bytes <= 0 {
            return Vec::new();
        }
        let count = bytes as usize / size_of::<libc::pid_t>();
        // A full buffer may have cut the list: ask again with more room.
        if count < pids.len() {
            pids.truncate(count);
            pids.retain(|pid| *pid > 0);
            return pids;
        }
        pids = vec![0; pids.len() * 4];
    }
}

impl Meter for GroupMeter {
    fn sample(&mut self) -> Usage {
        let (mut memory, mut ticks) = (0u64, 0u64);
        let members = self.members();
        for pid in &members {
            // SAFETY: zeroed plain data the call fills for `RUSAGE_INFO_V2`.
            let mut info: libc::rusage_info_v2 = unsafe { std::mem::zeroed() };
            let found = unsafe {
                libc::proc_pid_rusage(
                    *pid,
                    libc::RUSAGE_INFO_V2,
                    &mut info as *mut _ as *mut libc::rusage_info_t,
                )
            };
            if found != 0 {
                continue;
            }
            memory += info.ri_phys_footprint;
            ticks += info.ri_user_time
                + info.ri_system_time
                + info.ri_child_user_time
                + info.ri_child_system_time;
        }
        if members.is_empty() {
            return Usage::default();
        }
        let nanos = u128::from(ticks) * u128::from(self.numer) / u128::from(self.denom);
        Usage {
            memory: Some(memory),
            cpu: Some(Duration::from_nanos(nanos.min(u128::from(u64::MAX)) as u64)),
        }
    }

    fn kill(&self) {
        // SAFETY: plain syscall; the group's leader is not reaped while a watch runs.
        unsafe { libc::killpg(self.pgid, libc::SIGKILL) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The test's own process group: memory and CPU read, cheaply enough to
    /// sample every 25 ms.
    #[test]
    fn the_group_of_this_process_is_read() {
        // SAFETY: plain query.
        let pgid = unsafe { libc::getpgrp() };
        let mut meter = GroupMeter::new(pgid as u32);
        assert!(meter
            .members()
            .contains(&(std::process::id() as libc::pid_t)));
        let busy = std::time::Instant::now();
        while busy.elapsed() < Duration::from_millis(200) {
            std::hint::black_box(0u64);
        }
        let usage = meter.sample();
        assert!(usage.memory.unwrap() > 1024 * 1024, "{usage:?}");
        assert!(
            usage.cpu.unwrap() >= Duration::from_millis(100),
            "{usage:?}"
        );
        let started = std::time::Instant::now();
        for _ in 0..100 {
            meter.sample();
        }
        let each = started.elapsed() / 100;
        eprintln!("one sample of the group: {each:?}");
        assert!(each < Duration::from_millis(5), "{each:?}");
    }
}
