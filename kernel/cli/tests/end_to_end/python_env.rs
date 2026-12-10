//! DEV-ESC-83: a task takes orcharness's Python environment once it is complete, its
//! engine is told what is really there, and `python` in a subprocess is that same
//! interpreter. The environment is made here without pip (no network): only its
//! manifest names a package, which is all the engine's note reads.
use crate::support::{cell, harness_with_flags, python, repo, tempdir, Collect};
use orcharness_kernel::harness::PythonEnvOutcome;
use orcharness_kernel::kernel::python_env::{self, Manifest, Package};
use orcharness_kernel::kernel::{self, Located};
use orcharness_kernel::permissions::{Decision, PermissionMode, StaticApprover};
use orcharness_kernel::sandbox::testing::skip;
use orcharness_kernel::{Harness, HarnessConfig};
use serde_json::json;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;

/// A complete environment of the standard lock on `base`, but with no package
/// installed; `None` once the calling test is skipped.
fn bare_environment(data: &Path, base: &Path) -> Option<(PathBuf, String)> {
    let probe = python_env::probe(base).unwrap();
    if let Err(error) = python_env::check_base(&probe) {
        skip(format_args!("{}: {error}", base.display()));
        return None;
    }
    let fingerprint = python_env::fingerprint(&probe, python_env::LOCK);
    let dir = python_env::root(data).join(&fingerprint);
    let made = Command::new(base)
        .args(["-I", "-m", "venv", "--without-pip"])
        .arg(&dir)
        .status()
        .unwrap();
    assert!(made.success());
    let manifest = Manifest {
        fingerprint: fingerprint.clone(),
        lock_sha256: python_env::lock_sha256(python_env::LOCK),
        base: probe,
        packages: vec![Package {
            name: "orcharnesstest".into(),
            version: "1.0".into(),
        }],
        prepared_at: 0,
        contents: None,
    };
    python_env::seal(&dir, manifest).unwrap();
    Some((python_env::interpreter(&dir), fingerprint))
}

fn created_python(harness: &orcharness_kernel::Harness, task: &str) -> serde_json::Value {
    let events = harness.journal().task_events(task).unwrap();
    let created = events.iter().find(|e| e.kind == "task.created").unwrap();
    created.payload["python"].clone()
}

#[test]
fn a_task_takes_the_prepared_environment_and_its_engine_is_told_so() {
    if python().is_none() {
        return;
    }
    let Some(Located::Machine(base)) = kernel::locate_python() else {
        return skip(
            "the kernel's Python is not the machine's (ORCHARNESS_KERNEL_PYTHON, an activated venv)",
        );
    };
    let dir = tempdir();
    let repo = repo(dir.path());
    let Some((env_python, fingerprint)) = bare_environment(&dir.path().join("data"), &base) else {
        return;
    };
    let sink = Arc::new(Collect::default());

    // Flag off: the machine's Python, and the engine is told it holds no promise.
    let off = harness_with_flags(dir.path(), &["kernel.python_env=off"], sink.clone());
    let task = off.create_task(&repo, "machine", "HEAD").unwrap();
    let python = created_python(&off, "machine");
    assert_eq!(python["source"], "machine");
    assert_eq!(python["executable"], serde_json::json!(base));
    let context = task
        .project_context(orcharness_kernel::harness::RulesFor::Codex)
        .unwrap();
    assert!(context.contains("the machine's Python"), "{context}");
    assert!(!context.contains("orcharnesstest"));
    off.close_task(task).unwrap();
    drop(off);

    let on = harness_with_flags(dir.path(), &[], sink);
    assert_eq!(on.status().python, Some(env_python.display().to_string()));
    let mut task = on.create_task(&repo, "managed", "HEAD").unwrap();
    let python = created_python(&on, "managed");
    assert_eq!(python["source"], "managed");
    assert_eq!(python["env"], fingerprint.as_str());
    let context = task
        .project_context(orcharness_kernel::harness::RulesFor::Codex)
        .unwrap();
    assert!(
        context.contains("with orcharnesstest 1.0 installed"),
        "{context}"
    );
    // `python` on the kernel's PATH is the environment's, as is the kernel itself.
    let outcome = cell(
        &on,
        &mut task,
        "import subprocess, sys\n\
         r = subprocess.run(['python', '-c', 'import sys; print(sys.prefix)'], capture_output=True, text=True)\n\
         (sys.prefix, r.stdout.strip(), r.returncode)",
    );
    let value = outcome["value"].as_str().unwrap_or_default();
    // Windows looks for a bare `python` beside the interpreter that starts it before the
    // PATH, and a venv's interpreter is the machine's: only the kernel itself is the
    // environment's there (docs/agents/kernel-python.md).
    let expected = if cfg!(windows) { 1 } else { 2 };
    assert_eq!(
        value.matches(fingerprint.as_str()).count(),
        expected,
        "{outcome}"
    );
    assert!(value.ends_with(", 0)"), "{outcome}");
    let events = on.journal().task_events("managed").unwrap();
    let started = events.iter().find(|e| e.kind == "kernel.started").unwrap();
    assert_eq!(
        started.payload["executable"],
        env_python.display().to_string()
    );
    on.close_task(task).unwrap();
    python_env::remove(env_python.parent().unwrap().parent().unwrap()).unwrap();
}

/// A harness whose environment is made offline from local wheels, with pip (as
/// the real one); `None` once the calling test is skipped.
fn prepared_harness(dir: &Path, sink: Arc<Collect>) -> Option<(Harness, PathBuf, PathBuf)> {
    python()?;
    let Some(Located::Machine(base)) = kernel::locate_python() else {
        skip(
            "the kernel's Python is not the machine's (ORCHARNESS_KERNEL_PYTHON, an activated venv)",
        );
        return None;
    };
    if let Err(error) = python_env::probe(&base).and_then(|p| python_env::check_base(&p)) {
        skip(format_args!("{}: {error}", base.display()));
        return None;
    }
    let wheels = dir.join("wheels");
    std::fs::create_dir_all(&wheels).unwrap();
    let mut config = HarnessConfig::new(dir.join("data"));
    config.python_env = python_env::testing::recipe(&base, &wheels);
    python_env::testing::wheel(&base, &wheels, "orcharnessextra");
    let harness = Harness::open(config, Arc::new(StaticApprover(Decision::Allow)), sink).unwrap();
    match harness.prepare_python_env() {
        Ok(PythonEnvOutcome::Ready(prepared)) => {
            assert!(prepared.installed);
            let env = prepared.env.dir.clone();
            Some((harness, env, wheels))
        }
        Ok(PythonEnvOutcome::Skipped(reason)) => panic!("not prepared: {reason}"),
        // A distribution may ship venv without its pip (Debian: python3-venv).
        Err(error) => {
            skip(format_args!("environment not prepared: {error}"));
            None
        }
    }
}

fn python_env_events(harness: &Harness) -> Vec<serde_json::Value> {
    let events = harness.journal().task_events("").unwrap();
    events
        .iter()
        .filter(|e| e.kind == "python.env")
        .map(|e| e.payload.clone())
        .collect()
}

/// DEV-ESC-95: in full access, `pip install` lands in the task's own environment;
/// the shared one is unchanged, still taken, and another task does not see it.
#[test]
fn a_package_installed_in_full_access_stays_in_its_task() {
    let dir = tempdir();
    let repo = repo(dir.path());
    let sink = Arc::new(Collect::default());
    let Some((harness, env, wheels)) = prepared_harness(dir.path(), sink) else {
        return;
    };
    let mut full = harness
        .create_task_with(&repo, "full", "HEAD", PermissionMode::Full, None)
        .unwrap();
    let context = full
        .project_context(orcharness_kernel::harness::RulesFor::Codex)
        .unwrap();
    assert!(
        context.contains("with orcharnesstest 1.0 installed"),
        "{context}"
    );
    assert!(context.contains("`python -m pip install` adds a package for this task only"));
    // `--isolated --no-cache-dir`: nothing of the user's pip is read or written.
    let install = format!(
        "import subprocess, sys\n\
         r = subprocess.run([sys.executable, '-m', 'pip', 'install', '--isolated', '--no-cache-dir', \
         '--disable-pip-version-check', '--no-index', '--find-links', {wheels:?}, 'orcharnessextra'], \
         capture_output=True, text=True)\n\
         import orcharnessextra\n\
         (r.returncode, orcharnessextra.VALUE, sys.prefix)",
        wheels = wheels.to_str().unwrap(),
    );
    let outcome = cell(&harness, &mut full, &install);
    let value = outcome["value"].as_str().unwrap_or_default();
    assert!(value.starts_with("(0, 42, "), "{outcome}");
    assert!(value.contains("python-env"), "{outcome}");
    let events = harness.journal().task_events("full").unwrap();
    let started = events.iter().find(|e| e.kind == "kernel.started").unwrap();
    let executable = started.payload["executable"].as_str().unwrap();
    assert!(
        Path::new(executable).starts_with(dir.path().join("data").join("scratch").join("full")),
        "{executable}"
    );
    harness.close_task(full).unwrap();

    // Unchanged: still taken, and a task in the sandbox does not see the package.
    let python = harness.kernel_python().unwrap();
    assert_eq!(json!(python.source), "managed");
    let mut auto = harness
        .create_task_with(&repo, "auto", "HEAD", PermissionMode::Auto, None)
        .unwrap();
    let outcome = cell(
        &harness,
        &mut auto,
        "import importlib.util, orcharnesstest\n\
         (orcharnesstest.VALUE, importlib.util.find_spec('orcharnessextra') is None)",
    );
    assert_eq!(outcome["value"], "(42, True)", "{outcome}");
    harness.close_task(auto).unwrap();
    assert!(python_env_events(&harness)
        .iter()
        .all(|e| e["outcome"] != "altered"));
    python_env::remove(&env).unwrap();
}

/// DEV-ESC-95: an environment changed by hand is not taken (the machine's Python
/// meanwhile), journaled, and made again out of any turn.
#[test]
fn an_environment_changed_by_hand_is_discarded_and_made_again() {
    let dir = tempdir();
    let repo = repo(dir.path());
    let sink = Arc::new(Collect::default());
    let Some((harness, env, _)) = prepared_harness(dir.path(), sink) else {
        return;
    };
    // Windows has `Lib\site-packages`, and would open `Lib` under the name `lib`.
    let site = std::fs::read_dir(env.join(if cfg!(windows) { "no-lib" } else { "lib" }))
        .map(|mut entries| {
            entries
                .next()
                .unwrap()
                .unwrap()
                .path()
                .join("site-packages")
        })
        .unwrap_or_else(|_| env.join("Lib").join("site-packages"));
    // As a user's process could, once the protection is lifted.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&site, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    std::fs::write(site.join("intrus.py"), "x = 1\n").unwrap();

    harness.create_task(&repo, "after", "HEAD").unwrap();
    let python = created_python(&harness, "after");
    assert_eq!(python["source"], "machine");
    let altered: Vec<_> = python_env_events(&harness)
        .into_iter()
        .filter(|e| e["outcome"] == "altered")
        .collect();
    assert_eq!(altered.len(), 1);
    assert!(altered[0]["reason"]
        .as_str()
        .unwrap()
        .contains("content changed"));
    // Once per process: the next task does not journal it again.
    harness.create_task(&repo, "after2", "HEAD").unwrap();

    // Made again on its own thread; this waits for it under the installation
    // lock, then for its journal entry, written once the lock is released.
    harness.prepare_python_env().unwrap();
    assert!(!site.join("intrus.py").exists());
    let replaced = |events: &[serde_json::Value]| {
        events
            .iter()
            .any(|e| e["outcome"] == "installed" && e["replaced"].is_string())
    };
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    while !replaced(&python_env_events(&harness)) && std::time::Instant::now() < deadline {
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    let events = python_env_events(&harness);
    assert_eq!(
        events.iter().filter(|e| e["outcome"] == "altered").count(),
        1
    );
    let installed: Vec<_> = events
        .iter()
        .filter(|e| e["outcome"] == "installed")
        .collect();
    assert_eq!(installed.len(), 2, "{events:?}");
    assert!(installed[1]["replaced"]
        .as_str()
        .unwrap()
        .contains("content changed"));
    harness.create_task(&repo, "rebuilt", "HEAD").unwrap();
    assert_eq!(created_python(&harness, "rebuilt")["source"], "managed");
    python_env::remove(&env).unwrap();
}
