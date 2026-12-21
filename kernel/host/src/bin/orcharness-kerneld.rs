//! `orcharness-kerneld`, the harness of this machine out of the window (DEV-ESC-46), with the
//! sandbox of the machine. The window starts its own executable with `--orcharness-kerneld`
//! (`orcharness_kernel_host::daemon::local`); this binary is the same daemon, for the tests and
//! a machine without window: `orcharness-kerneld [--data <dossier>]`.
//!
//! Never built with the `host` backend: under `--features server` it only refuses.
//!
//! `orcharness-kerneld --rpc-protocol`, the flag anywhere among the arguments, prints the RPC
//! protocol it speaks and exits, touching no data folder, lock, log or network: what a client
//! checks a candidate package with.

use orcharness_kernel_host::daemon::local;

fn main() {
    // Whatever started this process, its children take their signals (the kernel's interrupt).
    orcharness_kernel_platform::start_with_no_signal_blocked();
    // Children of the daemon are started through it, as from the app. First: the arguments
    // of a launched program are never the daemon's, `--rpc-protocol` among them.
    orcharness_kernel_sandbox::run_launcher_if_asked();
    // Then, before any work, in any position: this flag reads nothing and writes nothing
    // (`local::RPC_PROTOCOL_ARG`).
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    if local::rpc_protocol_asked(&args) {
        local::print_rpc_protocol();
        return;
    }
    if matches!(args.as_slice(), [arg] if arg == "--version") {
        println!("orcharness-kerneld {}", env!("CARGO_PKG_VERSION"));
        return;
    }
    if args
        .first()
        .is_some_and(|a| a == orcharness_kernel_host::daemon::local::RESET_ARG)
    {
        match orcharness_kernel_host::daemon::local::factory_reset_command(&args[1..]) {
            Ok(answer) => println!("{answer}"),
            Err(error) => {
                eprintln!("orcharness-kerneld: {error}");
                std::process::exit(1);
            }
        }
        return;
    }
    if let Err(error) = orcharness_kernel_host::daemon::local::run(args) {
        eprintln!("orcharness-kerneld: {error}");
        std::process::exit(1);
    }
}
