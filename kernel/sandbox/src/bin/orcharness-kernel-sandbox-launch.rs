//! The launcher of Windows (AppContainer) and Linux (Landlock, seccomp,
//! namespaces), `sandbox-exec` of their own. The desktop app and the CLI are
//! their own launcher; this binary serves the test binaries, which cannot be.
#[cfg(windows)]
fn main() {
    let code = orcharness_kernel_sandbox::appcontainer::launch(std::env::args_os().skip(1));
    std::process::exit(code as i32);
}

#[cfg(target_os = "linux")]
fn main() {
    // As the daemon and the CLI, which are their own launcher: a signal blocked by whoever
    // started this one would never be passed on to the program.
    orcharness_kernel_platform::start_with_no_signal_blocked();
    std::process::exit(orcharness_kernel_sandbox::launch(
        std::env::args_os().skip(1),
    ));
}

#[cfg(not(any(windows, target_os = "linux")))]
fn main() {
    eprintln!("orcharness-kernel-sandbox-launch: Windows and Linux only");
    std::process::exit(125);
}
