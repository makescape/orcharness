//! `flags`, `flags set`: feature flags, their value and where it comes from.
use crate::cli::Options;
use crate::term::{paint, BOLD, DIM, GREEN};
use termorcharness::flags::{self, Flag, FLAGS};

pub fn list(options: &Options) -> Result<(), String> {
    let flags = options.flags()?;
    let path = options.data_dir().join(flags::FLAGS_FILE);
    println!("{}", paint(DIM, &format!("Fichier : {}", path.display())));
    for spec in FLAGS {
        let on = flags.on(spec.flag);
        let state = if on {
            paint(GREEN, "on ")
        } else {
            paint(DIM, "off")
        };
        let source = format!("{:?}", flags.source(spec.flag)).to_lowercase();
        println!(
            "{state} {}  {}",
            paint(BOLD, spec.name),
            paint(
                DIM,
                &format!("{source} · {:?} · {}", spec.stage, spec.block).to_lowercase()
            )
        );
        println!("    {}", spec.summary);
    }
    Ok(())
}

pub fn set(options: &Options, name: &str, value: &str) -> Result<(), String> {
    let flag = Flag::parse(name).map_err(|e| e.to_string())?;
    let on = match value {
        "on" => Some(true),
        "off" => Some(false),
        "default" => None,
        _ => {
            return Err(format!(
                "flags set {name} : on, off ou default, pas {value}"
            ))
        }
    };
    flags::write_file(&options.data_dir(), flag, on).map_err(|e| e.to_string())?;
    list(options)
}
