use super::*;
use std::process::Command;
use termorcharness_sandbox::testing::skip;

fn probe_of(minor: &str, version: &str) -> Probe {
    Probe {
        base: PathBuf::from("/usr/bin/python3"),
        implementation: "cpython".into(),
        version: version.into(),
        minor: minor.into(),
        machine: "arm64".into(),
        in_venv: false,
    }
}

#[test]
fn the_fingerprint_follows_the_lock_and_the_minor_version_not_the_patch() {
    let a = fingerprint(&probe_of("3.14", "3.14.0"), LOCK);
    assert_eq!(a.len(), 16);
    assert_eq!(a, fingerprint(&probe_of("3.14", "3.14.2"), LOCK));
    assert_ne!(a, fingerprint(&probe_of("3.13", "3.13.5"), LOCK));
    assert_ne!(a, fingerprint(&probe_of("3.14", "3.14.0"), "pandas==1\n"));
    let other = Probe {
        base: PathBuf::from("/opt/homebrew/bin/python3.14"),
        ..probe_of("3.14", "3.14.0")
    };
    assert_ne!(a, fingerprint(&other, LOCK));
}

#[test]
fn only_a_recent_cpython_outside_any_venv_bases_an_environment() {
    assert!(check_base(&probe_of("3.14", "3.14.0")).is_ok());
    assert!(check_base(&probe_of("3.11", "3.11.9")).is_ok());
    assert!(matches!(
        check_base(&probe_of("3.9", "3.9.6")),
        Err(EnvError::Unsuited { .. })
    ));
    let pypy = Probe {
        implementation: "pypy".into(),
        ..probe_of("3.11", "3.11.0")
    };
    assert!(check_base(&pypy).is_err());
    let venv = Probe {
        in_venv: true,
        ..probe_of("3.14", "3.14.0")
    };
    assert!(matches!(check_base(&venv), Err(EnvError::NotABase(_))));
}

#[test]
fn the_lock_pins_every_file_and_holds_what_the_model_is_told() {
    for line in LOCK.lines().filter(|l| l.contains("==")) {
        assert!(line.trim_end().ends_with('\\'), "sans empreinte : {line}");
    }
    for requirement in PACKAGES {
        assert!(
            LOCK.lines()
                .any(|l| l.starts_with(&format!("{}==", requirement.dist))),
            "{} absent du verrou",
            requirement.dist
        );
    }
}

/// A Python that may base an environment, or why this test cannot run here.
fn base_python() -> Option<PathBuf> {
    let Some(python) = crate::locate_python() else {
        skip("aucun Python 3 ici");
        return None;
    };
    let python = python.into_path();
    match probe(&python).and_then(|p| check_base(&p)) {
        Ok(()) => Some(python),
        Err(error) => {
            skip(format_args!("{} : {error}", python.display()));
            None
        }
    }
}

fn left_in(root: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(root)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

/// Made offline from a local wheel checked against its sha256, found again by
/// its fingerprint, run as a kernel would: `bin` keeps only the interpreters.
#[test]
fn an_environment_is_made_whole_from_checked_wheels_then_found_again() {
    let Some(python) = base_python() else {
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    let (data, wheels) = (dir.path().join("data"), dir.path().join("wheels"));
    std::fs::create_dir_all(&wheels).unwrap();
    let recipe = testing::recipe(&python, &wheels);
    let Some(prepared) = prepared(&data, &python, &recipe) else {
        return;
    };
    assert!(prepared.installed);
    assert_eq!(prepared.replaced, None);
    // No matplotlib in it: no font cache to make.
    assert_eq!(prepared.fonts, Fonts::Unchanged);
    let env = prepared.env;
    assert_eq!(
        env.manifest.packages,
        [Package {
            name: "termorcharnesstest".into(),
            version: "1.0".into()
        }]
    );
    assert_eq!(env.packages_phrase(), "termorcharnesstest 1.0");
    assert_eq!(
        left_in(&root(&data)),
        [".install.lock", env.manifest.fingerprint.as_str()]
    );
    let probe = probe(&python).unwrap();
    assert_eq!(
        find(&data, &probe, recipe.lock),
        Lookup::Ready(Box::new(env.clone()))
    );
    assert_eq!(find(&data, &probe, "autre==1\n"), Lookup::Absent);
    let bin = env.python.parent().unwrap();
    for entry in std::fs::read_dir(bin).unwrap() {
        let name = entry.unwrap().file_name().to_string_lossy().to_lowercase();
        assert!(name.starts_with("python"), "{name} reste dans bin");
    }
    assert!(crate::python::in_environment(&env.python));
    let output = Command::new(&env.python)
        .args([
            "-I",
            "-c",
            "import termorcharnesstest, sys; print(termorcharnesstest.VALUE, sys.prefix)",
        ])
        .output()
        .unwrap();
    let said = String::from_utf8_lossy(&output.stdout);
    assert!(said.starts_with("42 "), "{said}");
    // Already there: nothing is made again.
    let again = prepare(&data, &python, &recipe).unwrap();
    assert!(!again.installed);
    assert_eq!(again.env, env);
    remove(&env.dir).unwrap();
}

/// [`prepare`], or `None` once the calling test is skipped: a distribution may
/// ship venv without its pip (Debian: python3-venv).
fn prepared(data: &Path, python: &Path, recipe: &Recipe) -> Option<Prepared> {
    match prepare(data, python, recipe) {
        Err(EnvError::Venv(error)) => {
            skip(format_args!("venv indisponible : {error}"));
            None
        }
        other => Some(other.unwrap()),
    }
}

fn site(env: &ManagedEnv) -> PathBuf {
    overlay::site_packages(&env.dir).unwrap()
}

/// DEV-ESC-95: read-only once made; a file added by hand (or by a `pip install`
/// outside the sandbox) is seen, the environment is not taken, and the next
/// preparation makes it again and removes the altered one.
#[test]
fn an_altered_environment_is_seen_set_aside_and_made_again() {
    let Some(python) = base_python() else {
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    let (data, wheels) = (dir.path().join("data"), dir.path().join("wheels"));
    std::fs::create_dir_all(&wheels).unwrap();
    let recipe = testing::recipe(&python, &wheels);
    let Some(prepared) = prepared(&data, &python, &recipe) else {
        return;
    };
    let env = prepared.env;
    let probe = probe(&python).unwrap();
    assert_eq!(
        recorded(&data, &probe, recipe.lock),
        Some(env.python.clone())
    );
    let elsewhere = dir.path().join("elsewhere");
    assert_eq!(recorded(&elsewhere, &probe, recipe.lock), None);
    let intruder = site(&env).join("intrus.py");
    #[cfg(unix)]
    {
        let refused = std::fs::write(&intruder, "x = 1\n").unwrap_err();
        assert_eq!(refused.kind(), std::io::ErrorKind::PermissionDenied);
        assert!(std::fs::remove_file(env.dir.join(MANIFEST)).is_err());
    }
    #[cfg(windows)]
    {
        let file = env.dir.join("pyvenv.cfg");
        assert!(std::fs::metadata(&file).unwrap().permissions().readonly());
    }
    // By hand, as a process of the user could after lifting the protection.
    integrity::unlock(&env.dir).unwrap();
    std::fs::write(&intruder, "x = 1\n").unwrap();
    match find(&data, &probe, recipe.lock) {
        Lookup::Altered { dir, reason } => {
            assert_eq!(dir, env.dir);
            assert!(reason.contains("contenu changé"), "{reason}");
        }
        other => panic!("modifié mais pris : {other:?}"),
    }
    // Shown as recorded, without the digest: only `find` lets a kernel take it.
    assert_eq!(
        recorded(&data, &probe, recipe.lock),
        Some(env.python.clone())
    );
    let again = prepare(&data, &python, &recipe).unwrap();
    assert!(again.installed);
    assert!(again.replaced.unwrap().contains("contenu changé"));
    assert!(!intruder.exists());
    assert_eq!(
        find(&data, &probe, recipe.lock),
        Lookup::Ready(Box::new(again.env.clone()))
    );
    assert_eq!(
        left_in(&root(&data)),
        [".install.lock", again.env.manifest.fingerprint.as_str()]
    );
    // Made by a termorcharness older than the check: not taken either.
    integrity::unlock(&again.env.dir).unwrap();
    let mut old = again.env.manifest.clone();
    old.contents = None;
    std::fs::write(
        again.env.dir.join(MANIFEST),
        serde_json::to_string(&old).unwrap(),
    )
    .unwrap();
    assert!(matches!(
        find(&data, &probe, recipe.lock),
        Lookup::Altered { reason, .. } if reason.contains("avant le contrôle")
    ));
    assert_eq!(recorded(&data, &probe, recipe.lock), None);
    remove(&again.env.dir).unwrap();
}

#[cfg(unix)]
#[test]
fn a_writable_root_after_a_font_refresh_is_rebuilt() {
    let Some(python) = base_python() else {
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    let (data, wheels) = (dir.path().join("data"), dir.path().join("wheels"));
    std::fs::create_dir(&wheels).unwrap();
    let recipe = testing::recipe(&python, &wheels);
    let Some(prepared) = prepared(&data, &python, &recipe) else {
        return;
    };
    let env = prepared.env;
    let probe = probe(&python).unwrap();
    // Simulate a process exit after opening the root, while the contents
    // recorded by the manifest are still intact.
    std::mem::forget(integrity::WritableRoot::open(&env.dir).unwrap());
    assert_eq!(
        env.manifest.contents,
        Some(integrity::digest(&env.dir).unwrap())
    );
    assert!(
        matches!(find(&data, &probe, recipe.lock), Lookup::Altered { reason, .. }
        if reason.contains("inscriptible"))
    );
    let rebuilt = prepare(&data, &python, &recipe).unwrap();
    assert!(rebuilt.installed);
    assert!(matches!(find(&data, &probe, recipe.lock), Lookup::Ready(_)));
    assert!(integrity::root_is_sealed(&env.dir).unwrap());
    remove(&env.dir).unwrap();
}

/// DEV-ESC-95: a kernel in full access runs the task's own environment, which
/// sees the shared packages; `pip install` there lands in the task's, never in
/// the shared one, and a shared package is not removed from it.
#[test]
fn a_task_installs_into_its_own_environment_never_the_shared_one() {
    let Some(python) = base_python() else {
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    let (data, wheels) = (dir.path().join("data"), dir.path().join("wheels"));
    std::fs::create_dir_all(&wheels).unwrap();
    let recipe = testing::recipe(&python, &wheels);
    testing::wheel(&python, &wheels, "termorcharnessextra");
    let Some(prepared) = prepared(&data, &python, &recipe) else {
        return;
    };
    let env = prepared.env;
    let task = TaskEnv {
        shared: env.dir.clone(),
        own: dir.path().join("scratch").join("python-env"),
    };
    let own = task.own_python().unwrap();
    assert_eq!(task.own_python().unwrap(), own);
    assert!(own.starts_with(&task.own));
    let work = dir.path().join("work");
    std::fs::create_dir_all(&work).unwrap();
    let pip = |args: &[&str]| {
        let mut command = process::clean_command(&own, Some(&work));
        command
            .args([
                "-I",
                "-m",
                "pip",
                "--disable-pip-version-check",
                "--no-cache-dir",
            ])
            .args(args);
        process::run(command, Duration::from_secs(120))
    };
    pip(&[
        "install",
        "--no-index",
        "--find-links",
        wheels.to_str().unwrap(),
        "termorcharnessextra",
    ])
    .unwrap();
    // Asked to remove a shared package, pip leaves it: outside its environment.
    let _ = pip(&["uninstall", "-y", "termorcharnesstest"]);
    let imports = |python: &Path, module: &str| {
        Command::new(python)
            .args(["-I", "-c", &format!("import {module}")])
            .stderr(std::process::Stdio::null())
            .status()
            .unwrap()
            .success()
    };
    assert!(imports(&own, "termorcharnesstest"));
    assert!(imports(&own, "termorcharnessextra"));
    assert!(imports(&env.python, "termorcharnesstest"));
    assert!(!imports(&env.python, "termorcharnessextra"));
    let probe = probe(&python).unwrap();
    assert_eq!(
        find(&data, &probe, recipe.lock),
        Lookup::Ready(Box::new(env.clone()))
    );
    remove(&env.dir).unwrap();
}

/// A file whose sha256 is not the lock's is refused, and nothing is left half
/// made: no environment, no `.part`.
#[test]
fn a_wheel_that_does_not_match_the_lock_leaves_nothing_behind() {
    let Some(python) = base_python() else {
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    let (data, wheels) = (dir.path().join("data"), dir.path().join("wheels"));
    std::fs::create_dir_all(&wheels).unwrap();
    testing::wheel(&python, &wheels, "termorcharnesstest");
    let recipe = testing::with_lock(
        &format!(
            "termorcharnesstest==1.0 \\\n    --hash=sha256:{}\n",
            "0".repeat(64)
        ),
        &wheels,
    );
    match prepare(&data, &python, &recipe) {
        Err(EnvError::Venv(error)) => return skip(format_args!("venv indisponible : {error}")),
        Err(EnvError::Install(error)) => assert!(error.contains("hash"), "{error}"),
        other => panic!("installé malgré une empreinte fausse : {other:?}"),
    }
    assert_eq!(left_in(&root(&data)), [".install.lock"]);
    assert_eq!(
        find(&data, &probe(&python).unwrap(), recipe.lock),
        Lookup::Absent
    );
}

/// The real installation, from pypi.org (network, ~1 min): run by hand,
/// `cargo test -p termorcharness-kernel the_real_lock -- --ignored --nocapture`.
#[test]
#[ignore = "réseau : télécharge les paquets du verrou depuis pypi.org"]
fn the_real_lock_installs_from_pypi_and_imports() {
    let Some(python) = base_python() else {
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    let prepared = prepare(dir.path(), &python, &Recipe::standard()).unwrap();
    eprintln!(
        "{} en {:?} : {}",
        prepared.env.dir.display(),
        prepared.duration,
        prepared.env.packages_phrase()
    );
    let names: Vec<&str> = prepared
        .env
        .manifest
        .packages
        .iter()
        .map(|p| p.name.as_str())
        .collect();
    assert_eq!(
        names,
        ["pandas", "numpy", "matplotlib", "pillow", "python-dotenv"]
    );
    for name in ["python", "python3"] {
        assert!(prepared.env.python.with_file_name(name).exists() || cfg!(windows));
    }
    // DEV-ESC-96: matplotlib's font cache made with it, ready to copy.
    assert_eq!(prepared.fonts, Fonts::Made);
    let cache = fonts::fresh_cache(&prepared.env.dir).expect("a cache to copy");
    let name = cache.file_name().unwrap().to_string_lossy().into_owned();
    assert!(name.starts_with("fontlist-v"), "{name}");
    assert!(cache.is_file());
    remove(&prepared.env.dir).unwrap();
}
