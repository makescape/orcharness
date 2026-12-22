//! A Unix process-group sentinel shared by the daemon launchers.
use std::ffi::c_int;
use std::os::unix::process::CommandExt;
use std::process::Command;

/// Watches a new process group led by the child and kills it if the harness dies.
pub(crate) fn watch_process_group(command: &mut Command) {
    unsafe extern "C" {
        fn fork() -> i32;
    }
    let harness = std::process::id() as i32;
    // SAFETY: fork in the pre-exec child, which has one thread; the sentinel
    // makes only async-signal-safe calls and never returns (`sentinel`).
    unsafe {
        command.pre_exec(move || match fork() {
            -1 => Err(std::io::Error::last_os_error()),
            0 => sentinel(harness),
            _ => Ok(()),
        });
    }
}

/// The sentinel of `watch_process_group`. Async-signal-safe calls only: it is a fork of a
/// child of a multi-threaded process.
fn sentinel(harness: i32) -> ! {
    unsafe extern "C" {
        fn _exit(status: c_int) -> !;
        fn close(fd: c_int) -> c_int;
        fn getdtablesize() -> c_int;
        fn getpgrp() -> i32;
        fn getppid() -> i32;
        fn kill(pid: i32, signal: c_int) -> c_int;
    }
    // SAFETY: plain system calls on this process's own descriptors and on the
    // two pids it watches; nothing allocates.
    unsafe {
        // Every inherited descriptor closed first: the child's pipes reach
        // their end when the child exits, and `spawn` reads its exec-error
        // pipe to the end.
        for fd in 0..getdtablesize() {
            close(fd);
        }
        let child = getppid();
        let group = getpgrp();
        // Only a group the child leads is ever killed.
        if group != child {
            _exit(0);
        }
        // The harness gone, or gone just after the child (on Linux the
        // parent-death signal can end the child first). An error ends the
        // sentinel alone.
        let gone = match watch::first_exit(child, harness) {
            Some(pid) if pid == harness => true,
            Some(_) => watch::exits_within(harness, 500),
            None => false,
        };
        if gone {
            const SIGKILL: c_int = 9;
            kill(-group, SIGKILL);
        }
        _exit(0)
    }
}

#[cfg(target_os = "macos")]
mod watch {
    use std::ffi::c_int;

    #[repr(C)]
    struct KEvent {
        ident: usize,
        filter: i16,
        flags: u16,
        fflags: u32,
        data: isize,
        udata: *mut std::ffi::c_void,
    }

    #[repr(C)]
    struct TimeSpec {
        seconds: isize,
        nanoseconds: isize,
    }

    unsafe extern "C" {
        fn kqueue() -> c_int;
        fn kevent(
            kq: c_int,
            changes: *const KEvent,
            count: c_int,
            events: *mut KEvent,
            capacity: c_int,
            timeout: *const TimeSpec,
        ) -> c_int;
        fn __error() -> *mut c_int;
    }

    fn exit_of(pid: i32) -> KEvent {
        const EVFILT_PROC: i16 = -5;
        const EV_ADD: u16 = 0x1;
        const EV_ONESHOT: u16 = 0x10;
        const NOTE_EXIT: u32 = 0x8000_0000;
        KEvent {
            ident: pid as usize,
            filter: EVFILT_PROC,
            flags: EV_ADD | EV_ONESHOT,
            fflags: NOTE_EXIT,
            data: 0,
            udata: std::ptr::null_mut(),
        }
    }

    /// Waits on `pids`' exits (`timeout` in ms, `None`: forever). The pid that
    /// exited, or one that was already gone; `None` on a timeout or an error.
    fn wait(pids: &[i32], timeout: Option<i64>) -> Option<i32> {
        // SAFETY: kqueue calls on a queue of this process, valid buffers.
        unsafe {
            let queue = kqueue();
            if queue < 0 {
                return None;
            }
            for &pid in pids {
                // Registering a pid that is already gone fails (ESRCH).
                if kevent(
                    queue,
                    &exit_of(pid),
                    1,
                    std::ptr::null_mut(),
                    0,
                    std::ptr::null(),
                ) < 0
                {
                    return (*__error() == 3).then_some(pid);
                }
            }
            let limit = timeout.map(|ms| TimeSpec {
                seconds: (ms / 1000) as isize,
                nanoseconds: ((ms % 1000) * 1_000_000) as isize,
            });
            let limit = limit
                .as_ref()
                .map_or(std::ptr::null(), |t| t as *const TimeSpec);
            let mut event = exit_of(0);
            loop {
                match kevent(queue, std::ptr::null(), 0, &mut event, 1, limit) {
                    1 => return Some(event.ident as i32),
                    // EINTR: wait again.
                    -1 if *__error() == 4 => {}
                    _ => return None,
                }
            }
        }
    }

    pub fn first_exit(a: i32, b: i32) -> Option<i32> {
        wait(&[a, b], None)
    }

    pub fn exits_within(pid: i32, ms: i64) -> bool {
        wait(&[pid], Some(ms)) == Some(pid)
    }
}

#[cfg(target_os = "linux")]
mod watch {
    use std::ffi::{c_int, c_long, c_short};

    #[repr(C)]
    struct PollFd {
        fd: c_int,
        events: c_short,
        revents: c_short,
    }

    unsafe extern "C" {
        fn syscall(number: c_long, ...) -> c_long;
        fn poll(fds: *mut PollFd, count: u64, timeout: c_int) -> c_int;
        fn __errno_location() -> *mut c_int;
    }

    /// Waits on `pids`' exits (`timeout` in ms, -1: forever) through pidfds
    /// (Linux 5.3). The pid that exited, or one that was already gone; `None`
    /// on a timeout or an error.
    fn wait(pids: &[i32], timeout: c_int) -> Option<i32> {
        const PIDFD_OPEN: c_long = 434;
        const POLLIN: c_short = 1;
        let mut fds = [
            PollFd {
                fd: -1,
                events: POLLIN,
                revents: 0,
            },
            PollFd {
                fd: -1,
                events: POLLIN,
                revents: 0,
            },
        ];
        // SAFETY: pidfd_open and poll on descriptors of this process.
        unsafe {
            for (slot, &pid) in fds.iter_mut().zip(pids) {
                let fd = syscall(PIDFD_OPEN, pid as c_long, 0 as c_long);
                if fd < 0 {
                    return (*__errno_location() == 3).then_some(pid);
                }
                slot.fd = fd as c_int;
            }
            loop {
                match poll(fds.as_mut_ptr(), pids.len() as u64, timeout) {
                    n if n > 0 => {
                        return fds
                            .iter()
                            .zip(pids)
                            .find(|(fd, _)| fd.revents != 0)
                            .map(|(_, &pid)| pid);
                    }
                    // EINTR: wait again.
                    -1 if *__errno_location() == 4 => {}
                    _ => return None,
                }
            }
        }
    }

    pub fn first_exit(a: i32, b: i32) -> Option<i32> {
        wait(&[a, b], -1)
    }

    pub fn exits_within(pid: i32, ms: i64) -> bool {
        wait(&[pid], ms as c_int) == Some(pid)
    }
}
