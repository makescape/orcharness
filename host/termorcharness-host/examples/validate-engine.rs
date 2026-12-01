//! Validate one registered driver's installed CLI, without a paid model call.
fn main() -> Result<(), String> {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    if args.len() != 3 {
        return Err("usage: validate-engine <moteur> <programme> <dossier-de-données>".into());
    }
    let id = args[0].to_str().ok_or("identifiant de moteur illisible")?;
    let engine = termorcharness_host::engines::EngineChoice::parse(id)?;
    termorcharness_host::compat::validation::runner::run(
        engine,
        std::path::Path::new(&args[1]),
        std::path::Path::new(&args[2]),
    )
}
