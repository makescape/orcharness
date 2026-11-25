//! The launcher of Windows (AppContainer) and Linux (Landlock, seccomp,
//! namespaces), `sandbox-exec` of their own. The desktop app and the CLI are
//! their own launcher; this binary serves the test binaries, which cannot be.
#[cfg(windows)]
fn main() {
    let code = codeharness_sandbox::appcontainer::launch(std::env::args_os().skip(1));
    std::process::exit(code as i32);
}

#[cfg(target_os = "linux")]
fn main() {
    std::process::exit(codeharness_sandbox::launch(std::env::args_os().skip(1)));
}

#[cfg(not(any(windows, target_os = "linux")))]
fn main() {
    eprintln!("codeharness-sandbox-launch : Windows et Linux uniquement");
    std::process::exit(125);
}
