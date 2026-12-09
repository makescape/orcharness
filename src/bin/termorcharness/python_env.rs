//! `python-env` and `python-env prepare`: the Python a kernel runs, and termorcharness's own
//! environment for it (DEV-ESC-83), prepared before a bench rather than during a turn.
use crate::cli::Options;
use crate::runs::harness;
use crate::term::{paint, DIM, GREEN};
use termorcharness::harness::{KernelPython, PythonEnvOutcome};

fn show(python: &KernelPython) {
    let source = serde_json::json!(python.source);
    println!(
        "Kernel:    {} ({}{})",
        python.path.display(),
        source.as_str().unwrap_or("?"),
        python
            .version
            .as_ref()
            .map_or(String::new(), |v| format!(", Python {v}"))
    );
    match &python.env {
        Some(env) => println!("Packages:  {}", paint(GREEN, &env.packages_phrase())),
        None => println!(
            "{}",
            paint(
                DIM,
                "Packages:  this interpreter's, with no promise to the model"
            )
        ),
    }
    if let Some(note) = python.note() {
        println!("{}", paint(DIM, &format!("To the model: {note}")));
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
            "Kernel Python environment: checked, or prepared from pypi.org (packages pinned by sha256)..."
        )
    );
    match harness.prepare_python_env().map_err(|e| e.to_string())? {
        PythonEnvOutcome::Ready(prepared) => {
            match (prepared.installed, &prepared.replaced) {
                (true, Some(reason)) => println!(
                    "Rebuilt in {} s ({reason}): {}",
                    prepared.duration.as_secs(),
                    prepared.env.dir.display()
                ),
                (true, None) => println!(
                    "Prepared in {} s: {}",
                    prepared.duration.as_secs(),
                    prepared.env.dir.display()
                ),
                (false, _) => println!("Already ready: {}", prepared.env.dir.display()),
            }
            if let Some(fonts) = prepared.fonts.journal() {
                println!("{}", paint(DIM, &format!("Font cache: {fonts}")));
            }
        }
        PythonEnvOutcome::Skipped(reason) => println!("Nothing to prepare: {reason}"),
    }
    show(&harness.kernel_python().map_err(|e| e.to_string())?);
    Ok(())
}
