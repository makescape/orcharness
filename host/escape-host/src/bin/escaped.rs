//! `escaped`, the harness of this machine out of the window (DEV-ESC-46), with the
//! sandbox of the machine. The window starts its own executable with `--escaped`
//! (`escape_host::daemon::local`); this binary is the same daemon, for the tests and
//! a machine without window: `escaped [--data <dossier>]`.
//!
//! Never built with the `host` backend: under `--features server` it only refuses.

fn main() {
    // Children of the daemon are started through it, as from the app.
    escape_sandbox::run_launcher_if_asked();
    if let Err(error) = escape_host::daemon::local::run(std::env::args_os().skip(1)) {
        eprintln!("escaped : {error}");
        std::process::exit(1);
    }
}
