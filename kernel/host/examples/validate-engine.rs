//! Validate one registered driver's installed CLI, without a paid model call.
fn main() -> Result<(), String> {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    if args.len() != 3 {
        return Err("usage: validate-engine <engine> <program> <data-folder>".into());
    }
    let id = args[0].to_str().ok_or("engine identifier unreadable")?;
    let engine = orcharness_kernel_host::engines::EngineChoice::parse(id)?;
    orcharness_kernel_host::compat::validation::runner::run(
        engine,
        std::path::Path::new(&args[1]),
        std::path::Path::new(&args[2]),
    )
}
