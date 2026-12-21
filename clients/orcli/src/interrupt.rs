//! Ctrl+C caught instead of ending orcli at once, for a command that started work in the
//! daemon and must stop it first: `mcp auth` cancels its login, `-p` stops its turn.
use std::sync::atomic::{AtomicBool, Ordering};

static INTERRUPTED: AtomicBool = AtomicBool::new(false);

#[cfg(unix)]
extern "C" {
    fn signal(signum: i32, handler: usize) -> usize;
}

/// From now on, Ctrl+C sets [`caught`] instead of ending the process, from the C library or
/// the system library std already links (no crate). On Unix a closed terminal (SIGHUP) and
/// `kill` (SIGTERM) too: either would leave the daemon's work running with no one to see it.
pub fn catch() {
    #[cfg(unix)]
    {
        extern "C" fn on_interrupt(_: i32) {
            INTERRUPTED.store(true, Ordering::SeqCst);
        }
        // SIGHUP, SIGINT and SIGTERM: the same numbers on Linux and macOS.
        for number in [1, 2, 15] {
            // SAFETY: the handler only stores to an atomic, which is async-signal-safe.
            unsafe {
                signal(number, on_interrupt as *const () as usize);
            }
        }
    }
    #[cfg(windows)]
    {
        unsafe extern "system" fn on_control(_: u32) -> i32 {
            INTERRUPTED.store(true, Ordering::SeqCst);
            1
        }
        #[link(name = "kernel32")]
        extern "system" {
            fn SetConsoleCtrlHandler(
                handler: Option<unsafe extern "system" fn(u32) -> i32>,
                add: i32,
            ) -> i32;
        }
        // SAFETY: the handler only stores to an atomic; it runs on a thread of its own.
        unsafe {
            SetConsoleCtrlHandler(Some(on_control), 1);
        }
    }
}

/// Whether Ctrl+C (or a signal [`catch`] names) came since [`catch`].
pub fn caught() -> bool {
    INTERRUPTED.load(Ordering::SeqCst)
}

/// A foreground CLI receives Ctrl+C in the terminal's process group. Keep orcli alive
/// until it can restore its screen. The caught handler is reset when the child execs.
/// Linux and macOS alike: `orcharness-bash login` runs in the foreground on both.
#[cfg(unix)]
pub fn with_foreground_child<T>(run: impl FnOnce() -> T) -> T {
    extern "C" fn handle_child_interrupt(_: i32) {}
    struct Restore(usize);
    impl Drop for Restore {
        fn drop(&mut self) {
            if self.0 != usize::MAX {
                // SAFETY: this is the previous handler returned by signal(2).
                unsafe { signal(2, self.0) };
            }
        }
    }
    // SAFETY: the handler has C ABI and performs no operations in signal context.
    let _restore = Restore(unsafe { signal(2, handle_child_interrupt as *const () as usize) });
    run()
}
