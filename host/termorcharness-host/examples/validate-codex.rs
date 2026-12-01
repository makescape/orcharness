//! Compatibility wrapper for the initial Codex-only validation command.
fn main() -> Result<(), String> {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    if args.len() != 2 {
        return Err("usage: validate-codex <programme-codex> <dossier-de-données>".into());
    }
    termorcharness_host::compat::validation::runner::run(
        termorcharness_host::engines::EngineChoice::parse("codex")?,
        std::path::Path::new(&args[0]),
        std::path::Path::new(&args[1]),
    )
}
