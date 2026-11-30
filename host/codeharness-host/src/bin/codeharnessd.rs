//! `codeharnessd`, the harness of this machine out of the window (DEV-ESC-46), with the
//! sandbox of the machine. The window starts its own executable with `--codeharnessd`
//! (`codeharness_host::daemon::local`); this binary is the same daemon, for the tests and
//! a machine without window: `codeharnessd [--data <dossier>]`.
//!
//! Never built with the `host` backend: under `--features server` it only refuses.

fn main() {
    // Whatever started this process, its children take their signals (the kernel's interrupt).
    codeharness_platform::start_with_no_signal_blocked();
    // Children of the daemon are started through it, as from the app.
    codeharness_sandbox::run_launcher_if_asked();
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    if args
        .first()
        .is_some_and(|a| a == codeharness_host::daemon::local::RESET_ARG)
    {
        match codeharness_host::daemon::local::factory_reset_command(&args[1..]) {
            Ok(answer) => println!("{answer}"),
            Err(error) => {
                eprintln!("codeharnessd : {error}");
                std::process::exit(1);
            }
        }
        return;
    }
    if let Err(error) = codeharness_host::daemon::local::run(args) {
        eprintln!("codeharnessd : {error}");
        std::process::exit(1);
    }
}
