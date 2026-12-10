//! `termorch-kerneld`, the harness of this machine out of the window (DEV-ESC-46), with the
//! sandbox of the machine. The window starts its own executable with `--termorch-kerneld`
//! (`termorch_kernel_host::daemon::local`); this binary is the same daemon, for the tests and
//! a machine without window: `termorch-kerneld [--data <dossier>]`.
//!
//! Never built with the `host` backend: under `--features server` it only refuses.
//!
//! `termorch-kerneld --rpc-protocol`, the flag anywhere among the arguments, prints the RPC
//! protocol it speaks and exits, touching no data folder, lock, log or network: what a client
//! checks a candidate package with.

use termorch_kernel_host::daemon::local;

fn main() {
    // Whatever started this process, its children take their signals (the kernel's interrupt).
    termorch_kernel_platform::start_with_no_signal_blocked();
    // Children of the daemon are started through it, as from the app. First: the arguments
    // of a launched program are never the daemon's, `--rpc-protocol` among them.
    termorch_kernel_sandbox::run_launcher_if_asked();
    // Then, before any work, in any position: this flag reads nothing and writes nothing
    // (`local::RPC_PROTOCOL_ARG`).
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    if local::rpc_protocol_asked(&args) {
        local::print_rpc_protocol();
        return;
    }
    if args
        .first()
        .is_some_and(|a| a == termorch_kernel_host::daemon::local::RESET_ARG)
    {
        match termorch_kernel_host::daemon::local::factory_reset_command(&args[1..]) {
            Ok(answer) => println!("{answer}"),
            Err(error) => {
                eprintln!("termorch-kerneld: {error}");
                std::process::exit(1);
            }
        }
        return;
    }
    if let Err(error) = termorch_kernel_host::daemon::local::run(args) {
        eprintln!("termorch-kerneld: {error}");
        std::process::exit(1);
    }
}
