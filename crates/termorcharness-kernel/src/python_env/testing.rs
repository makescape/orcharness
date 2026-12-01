//! For tests, here and in `harness/tests`: an environment made offline, from a
//! pure-Python wheel written on the spot and pinned by its sha256 like the real
//! lock. Nothing is downloaded, nothing of the user's pip is read.

use super::{hex, Index, Recipe, Requirement};
use sha2::{Digest, Sha256};
use std::path::Path;
use std::process::Command;
use std::time::Duration;

/// What [`recipe`] installs.
pub const PACKAGES: &[Requirement] =
    &[Requirement::new("termorcharnesstest", "termorcharnesstest")];

/// A wheel `<name>-1.0` in `dir` whose module says `VALUE = 42`, written by
/// `python`'s zipfile; its sha256.
pub fn wheel(python: &Path, dir: &Path, name: &str) -> String {
    let wheel = dir.join(format!("{name}-1.0-py3-none-any.whl"));
    let info = format!("{name}-1.0.dist-info");
    let files = serde_json::json!([
        [format!("{name}/__init__.py"), "VALUE = 42\n"],
        [
            format!("{info}/METADATA"),
            format!("Metadata-Version: 2.1\nName: {name}\nVersion: 1.0\n")
        ],
        [
            format!("{info}/WHEEL"),
            "Wheel-Version: 1.0\nGenerator: termorcharness-test\nRoot-Is-Purelib: true\nTag: py3-none-any\n"
        ],
        [
            format!("{info}/RECORD"),
            format!("{name}/__init__.py,,\n{info}/METADATA,,\n{info}/WHEEL,,\n{info}/RECORD,,\n")
        ],
    ]);
    let status = Command::new(python)
        .args([
            "-I",
            "-c",
            r"import json, sys, zipfile
with zipfile.ZipFile(sys.argv[1], 'w') as z:
    [z.writestr(name, text) for name, text in json.loads(sys.argv[2])]",
        ])
        .arg(&wheel)
        .arg(files.to_string())
        .status()
        .expect("python pour écrire la roue de test");
    assert!(status.success(), "roue de test non écrite");
    hex(&Sha256::digest(
        std::fs::read(&wheel).expect("roue de test illisible"),
    ))
}

/// The recipe of an environment holding [`PACKAGES`], from a wheel written in
/// `wheels` with `python`.
pub fn recipe(python: &Path, wheels: &Path) -> Recipe<'static> {
    let sha = wheel(python, wheels, "termorcharnesstest");
    with_lock(
        &format!("termorcharnesstest==1.0 \\\n    --hash=sha256:{sha}\n"),
        wheels,
    )
}

/// [`PACKAGES`] from the wheels of `wheels`, pinned by `lock`.
pub fn with_lock(lock: &str, wheels: &Path) -> Recipe<'static> {
    Recipe {
        lock: Box::leak(lock.to_owned().into_boxed_str()),
        packages: PACKAGES,
        index: Index::Wheels(wheels.to_path_buf()),
        timeout: Duration::from_secs(180),
    }
}
