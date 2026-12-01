//! `python-env` and `python-env prepare`: the Python a kernel runs, and termorcharness's own
//! environment for it (DEV-ESC-83), prepared before a bench rather than during a turn.
use crate::cli::Options;
use crate::runs::harness;
use crate::term::{paint, DIM, GREEN};
use termorcharness::harness::{KernelPython, PythonEnvOutcome};

fn show(python: &KernelPython) {
    let source = serde_json::json!(python.source);
    println!(
        "Kernel   : {} ({}{})",
        python.path.display(),
        source.as_str().unwrap_or("?"),
        python
            .version
            .as_ref()
            .map_or(String::new(), |v| format!(", Python {v}"))
    );
    match &python.env {
        Some(env) => println!("Paquets  : {}", paint(GREEN, &env.packages_phrase())),
        None => println!(
            "{}",
            paint(
                DIM,
                "Paquets  : ceux de cet interpréteur, sans promesse au modèle"
            )
        ),
    }
    if let Some(note) = python.note() {
        println!("{}", paint(DIM, &format!("Au modèle : {note}")));
    }
}

pub fn status(options: &Options) -> Result<(), String> {
    let harness = harness(options)?;
    show(&harness.kernel_python().map_err(|e| e.to_string())?);
    Ok(())
}

/// Downloads and installs once (about 30 s), then says what kernels take.
pub fn prepare(options: &Options) -> Result<(), String> {
    let harness = harness(options)?;
    println!(
        "{}",
        paint(
            DIM,
            "Environnement Python du kernel : vérifié, ou préparé depuis pypi.org (paquets épinglés par sha256)…"
        )
    );
    match harness.prepare_python_env().map_err(|e| e.to_string())? {
        PythonEnvOutcome::Ready(prepared) => {
            match (prepared.installed, &prepared.replaced) {
                (true, Some(reason)) => println!(
                    "Refait en {} s ({reason}) : {}",
                    prepared.duration.as_secs(),
                    prepared.env.dir.display()
                ),
                (true, None) => println!(
                    "Préparé en {} s : {}",
                    prepared.duration.as_secs(),
                    prepared.env.dir.display()
                ),
                (false, _) => println!("Déjà prêt : {}", prepared.env.dir.display()),
            }
            if let Some(fonts) = prepared.fonts.journal() {
                println!("{}", paint(DIM, &format!("Cache de polices : {fonts}")));
            }
        }
        PythonEnvOutcome::Skipped(reason) => println!("Rien à préparer : {reason}"),
    }
    show(&harness.kernel_python().map_err(|e| e.to_string())?);
    Ok(())
}
