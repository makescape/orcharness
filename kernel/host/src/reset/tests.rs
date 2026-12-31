use super::*;
use serde_json::json;
use std::sync::{Arc, Mutex};

#[derive(Default)]
struct Fake {
    calls: Mutex<Vec<String>>,
    fail: bool,
}

impl Fake {
    fn call(&self, original: &Path, name: String) -> Result<(), String> {
        assert!(original.is_absolute());
        self.calls.lock().unwrap().push(name);
        if self.fail {
            Err("unavailable (test)".into())
        } else {
            Ok(())
        }
    }
    fn calls(&self) -> Vec<String> {
        self.calls.lock().unwrap().clone()
    }
}

impl Effects for Fake {
    fn logout(&self, original: &Path, account: &str) -> Result<(), String> {
        self.call(original, format!("logout:{account}"))
    }
    fn remove_key(&self, original: &Path, reference: &str) -> Result<(), String> {
        self.call(original, format!("key:{reference}"))
    }
    fn git(&self, common: &Path, _: &Path, _: &BTreeSet<String>) -> Result<(), String> {
        self.call(common, "git".into())
    }
}

fn populated(data: &Path) -> HarnessHost {
    let host = HarnessHost::open(data.to_owned());
    host.ready_ref().unwrap();
    for folder in [
        "claude-home",
        "claude-accounts/work",
        // Where Claude Code keeps a task's sessions: they go with the account's folder.
        "claude-home/projects/-data-worktrees-task",
        "claude-accounts/work/projects/-data-worktrees-task",
        "runtime/python-env/hash/lib",
        "transcripts",
        "worktrees",
        "codex-home",
        "grok-home/default",
        "kernel-state/task-1",
    ] {
        std::fs::create_dir_all(data.join(folder)).unwrap();
        std::fs::write(data.join(folder).join("state"), "disposable").unwrap();
    }
    std::fs::write(data.join("providers.json"), json!({"version":1,"instances":{"claude-work":{"environment":[{"name":"API_KEY","secret":"provider-env-claude-work-api_key"}]}}}).to_string()).unwrap();
    std::fs::write(data.join("secret-identities.json"), json!({"version":1,"identities":[{"name":"registry","hosts":["registry.example.com"],"header":"Authorization: Bearer {secret}"}]}).to_string()).unwrap();
    host
}

fn request(data: &Path) -> FactoryReset {
    FactoryReset {
        data_dir: data.display().to_string(),
    }
}

#[cfg(unix)]
#[test]
fn daemon_drain_timeout_preserves_data_reopens_both_gates_and_can_retry() {
    let root = tempfile::tempdir().unwrap();
    let data = root.path().join("data");
    let host = HarnessHost::open(data.clone());
    let daemon_gate = crate::daemon::gate::Gate::default();
    let work = daemon_gate.enter().unwrap();
    let fake = Fake::default();
    let began = Instant::now();
    let error = host
        .reset_with_client(
            request(&data),
            &fake,
            Duration::from_millis(20),
            None,
            |deadline| daemon_gate.reserve(deadline.saturating_duration_since(Instant::now())),
        )
        .err()
        .unwrap();
    assert_eq!(error, crate::daemon::gate::BUSY);
    assert!(began.elapsed() < Duration::from_secs(5));
    assert!(data.join("journal.sqlite3").exists());
    assert!(fake.calls().is_empty());
    assert!(host.ready_ref().unwrap().reset.enter().is_ok());
    assert!(daemon_gate.enter().is_ok());
    drop(work);
    host.reset_with(request(&data), &fake).unwrap();
    assert!(!data.exists());
}

#[test]
fn populated_reset_joins_sessions_and_jobs_keeps_manifest_until_finish() {
    let root = tempfile::tempdir().unwrap();
    let data = orcharness_kernel_platform::canonicalize(root.path())
        .unwrap()
        .join("data");
    let host = populated(&data);
    let ready = host.ready_ref().unwrap();
    ready.sessions.lock().unwrap().insert(
        "running".into(),
        crate::session::Session::reset_fixture(data.clone(), "running", None),
    );
    let joined = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let stopped = Arc::clone(&joined);
    let before = data.clone();
    let journal = Arc::clone(&ready.harness);
    let late_repo = orcharness_kernel_platform::canonicalize(root.path())
        .unwrap()
        .join("known.git");
    ready
        .reset
        .spawn("fixture", move |machine| {
            while !machine.wait(Duration::from_secs(10)) {}
            assert!(before.exists());
            journal
                .journal()
                .append(
                    "late-task",
                    None,
                    "task.created",
                    json!({"commonDir": late_repo, "gitDir": null, "inPlace":false}),
                )
                .unwrap();
            stopped.store(true, std::sync::atomic::Ordering::Release);
        })
        .unwrap();
    let fake = Fake::default();
    let report = host.reset_with(request(&data), &fake).unwrap();
    assert_eq!(report.phases_done, PHASES);
    assert!(report.leftovers.is_empty(), "{:?}", report.leftovers);
    assert!(joined.load(std::sync::atomic::Ordering::Acquire));
    assert!(!data.exists());
    assert!(!Path::new(&report.quarantine).exists());
    assert!(manifest::read(&data).unwrap().is_some());
    assert_eq!(
        fake.calls(),
        [
            "logout:default",
            "logout:work",
            "key:provider-env-claude-work-api_key",
            "key:secret-identity-registry",
            "git"
        ]
    );
    assert!(host.sessions().unwrap().is_empty());
    assert!(ready
        .harness
        .journal()
        .last_seq()
        .unwrap_err()
        .to_string()
        .contains("closed"));
    assert!(crate::rpc::dispatch(&host, "harness_start", json!({}))
        .unwrap_err()
        .contains("reset"));
    assert!(HarnessHost::open(data.clone())
        .ready_ref()
        .err()
        .unwrap()
        .contains("reset"));
    finish(&data).unwrap();
    assert!(!pending(&data).unwrap());
    finish(&data).unwrap();
}

#[cfg(unix)]
#[test]
fn purge_preserves_external_symlink_and_hardlink_targets_and_removes_readonly_python() {
    use std::os::unix::fs::{symlink, PermissionsExt};
    let root = tempfile::tempdir().unwrap();
    let data = orcharness_kernel_platform::canonicalize(root.path())
        .unwrap()
        .join("data");
    let host = populated(&data);
    let external = root.path().join("borrowed");
    std::fs::create_dir_all(&external).unwrap();
    std::fs::write(external.join("login"), "keep").unwrap();
    std::fs::set_permissions(
        external.join("login"),
        std::fs::Permissions::from_mode(0o400),
    )
    .unwrap();
    std::fs::create_dir_all(data.join("codex-accounts")).unwrap();
    symlink(&external, data.join("codex-accounts/cli")).unwrap();
    symlink(&external, data.join("claude-accounts/codex-cli")).unwrap();
    symlink(&external, data.join("claude-accounts/cli")).unwrap();
    symlink(&external, data.join("runtime/python-env/hash/outside")).unwrap();
    std::fs::hard_link(
        external.join("login"),
        data.join("runtime/python-env/hash/hardlink"),
    )
    .unwrap();
    for name in [
        "runtime/python-env/hash/lib/state",
        "runtime/python-env/hash/lib",
        "runtime/python-env/hash",
    ] {
        let path = data.join(name);
        let mode = if path.is_dir() { 0o500 } else { 0o400 };
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
    }
    let fake = Fake::default();
    host.reset_with(request(&data), &fake).unwrap();
    assert_eq!(
        std::fs::read_to_string(external.join("login")).unwrap(),
        "keep"
    );
    assert_eq!(
        std::fs::metadata(external.join("login"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o400
    );
    assert!(!fake
        .calls()
        .iter()
        .any(|c| c.ends_with(":cli") || c.ends_with(":codex-cli")));
    assert!(!data.exists());
}

#[test]
fn failed_rename_preserves_all_data_and_resumes_without_repeating_completed_effects() {
    let root = tempfile::tempdir().unwrap();
    let data = orcharness_kernel_platform::canonicalize(root.path())
        .unwrap()
        .join("data");
    let host = populated(&data);
    let manifest = inventory(&data, host.ready_ref().unwrap().harness.journal()).unwrap();
    manifest.write().unwrap();
    std::fs::create_dir(&manifest.quarantine).unwrap();
    std::fs::write(manifest.quarantine.join("occupied"), "keep").unwrap();
    let fake = Fake::default();
    let error = host.reset_with(request(&data), &fake).unwrap_err();
    assert!(error.contains("no content deleted"), "{error}");
    assert_eq!(
        std::fs::read_to_string(data.join("claude-home/state")).unwrap(),
        "disposable"
    );
    assert!(data.join("runtime/python-env/hash/lib/state").exists());
    assert_eq!(
        std::fs::read_to_string(manifest.quarantine.join("occupied")).unwrap(),
        "keep"
    );
    // The same host can retry while its journal and admission remain closed.
    std::fs::remove_file(manifest.quarantine.join("occupied")).unwrap();
    std::fs::remove_dir(&manifest.quarantine).unwrap();
    let calls = fake.calls();
    host.reset_with(request(&data), &fake).unwrap();
    assert_eq!(fake.calls(), calls);
    assert!(!data.exists());
}

#[test]
fn every_crash_boundary_resumes_only_unfinished_phases_and_repeated_resume_is_idle() {
    for boundary in 0..=PHASES.len() {
        let root = tempfile::tempdir().unwrap();
        let data = orcharness_kernel_platform::canonicalize(root.path())
            .unwrap()
            .join("data");
        std::fs::create_dir(&data).unwrap();
        ownership::opening(&data).unwrap();
        std::fs::write(data.join("flags.json"), "disposable").unwrap();
        let mut manifest = Manifest {
            version: 1,
            original: data.clone(),
            quarantine: fs::sibling(&data, ".reset-123"),
            keychain_references: vec!["provider-env-test-token".into()],
            keychain_accounts: [(
                "provider-env-test-token".into(),
                crate::providers::vault::reset_account(&data, "provider-env-test-token"),
            )]
            .into(),
            claude_accounts: vec!["default".into()],
            claude_homes: [("default".into(), data.join("claude-home"))].into(),
            repository_tasks: Default::default(),
            repositories: vec![root.path().join("known.git")],
            phases_done: Vec::new(),
            leftovers: Vec::new(),
        };
        let fake = Fake::default();
        manifest.write().unwrap();
        for phase in PHASES.into_iter().take(boundary) {
            if phase != "gate" && phase != "sessions" {
                effects::run(&mut manifest, phase, &fake).unwrap();
            }
            manifest.mark(phase).unwrap();
        }
        let report = resume_with(&data, &fake).unwrap();
        assert_eq!(report.phases_done, PHASES, "boundary {boundary}");
        assert_eq!(
            fake.calls(),
            ["logout:default", "key:provider-env-test-token", "git"],
            "boundary {boundary}"
        );
        let again = resume_with(&data, &fake).unwrap();
        assert_eq!(again, report);
        assert_eq!(fake.calls().len(), 3);
        assert!(pending(&data).unwrap());
        finish(&data).unwrap();
        assert!(resume_with(&data, &fake).unwrap().phases_done.is_empty());
    }
}

#[test]
fn rename_before_manifest_mark_and_partial_purge_are_recoverable() {
    let root = tempfile::tempdir().unwrap();
    let data = orcharness_kernel_platform::canonicalize(root.path())
        .unwrap()
        .join("data");
    std::fs::create_dir(&data).unwrap();
    ownership::opening(&data).unwrap();
    let mut manifest = Manifest {
        version: 1,
        original: data.clone(),
        quarantine: fs::sibling(&data, ".reset-1"),
        keychain_references: Vec::new(),
        keychain_accounts: Default::default(),
        claude_accounts: Vec::new(),
        claude_homes: Default::default(),
        repository_tasks: Default::default(),
        repositories: Vec::new(),
        phases_done: PHASES[..5].iter().map(|s| (*s).into()).collect(),
        leftovers: Vec::new(),
    };
    manifest.write().unwrap();
    fs::quarantine(&data, &manifest.quarantine).unwrap();
    let report = resume_with(&data, &Fake::default()).unwrap();
    assert_eq!(report.phases_done, PHASES);
    manifest.phases_done = PHASES[..6].iter().map(|s| (*s).into()).collect();
    manifest.write().unwrap();
    assert_eq!(
        resume_with(&data, &Fake::default()).unwrap().phases_done,
        PHASES
    );
}

#[test]
fn concurrent_reset_and_every_rpc_mutation_are_refused_by_the_machine_gate() {
    let root = tempfile::tempdir().unwrap();
    let data = orcharness_kernel_platform::canonicalize(root.path())
        .unwrap()
        .join("data");
    let first = HarnessHost::open(data.clone());
    let second = HarnessHost::open(data.clone());
    let reservation = first.ready_ref().unwrap().reset.reserve().unwrap();
    for method in orcharness_rpc::METHODS
        .iter()
        .filter(|m| m.starts_work && m.name != "harness_factory_reset")
    {
        assert!(
            crate::rpc::dispatch(&second, method.name, json!({}))
                .unwrap_err()
                .contains("reset"),
            "{}",
            method.name
        );
    }
    assert!(second
        .reset_with(request(&data), &Fake::default())
        .unwrap_err()
        .contains("already running"));
    let turn = crate::attachments::Turn {
        runtime: None,
        review: None,
        request_review: false,
        unattended: false,
        attended: false,
        output_schema: None,
        limits: Default::default(),
        consigne: "test".into(),
        attachments: Vec::new(),
        images: Vec::new(),
        model: None,
        permission_mode: None,
    };
    assert!(second.send("new", turn).unwrap_err().contains("reset"));
    let turn = || crate::attachments::Turn {
        runtime: None,
        review: None,
        request_review: false,
        unattended: false,
        attended: false,
        output_schema: None,
        limits: Default::default(),
        consigne: "test".into(),
        attachments: Vec::new(),
        images: Vec::new(),
        model: None,
        permission_mode: None,
    };
    let engine = crate::engines::EngineChoice::parse("codex").unwrap();
    assert!(second
        .start(
            "new".into(),
            &data,
            engine,
            crate::engines::AccountId::default(),
            None,
            crate::workspace::Placement::Worktree,
            orcharness_kernel_core::permissions::PermissionMode::Auto,
            turn(),
            false
        )
        .unwrap_err()
        .contains("reset"));
    assert!(second
        .resume("new".into(), engine, None, None, turn(), false)
        .unwrap_err()
        .contains("reset"));
    assert!(!data.join("worktrees/new").exists());
    drop(reservation);
    assert!(first.ready_ref().unwrap().reset.enter().is_ok());
}

#[test]
fn draining_timeout_reopens_admission_and_names_unfinished_background_jobs() {
    let machine = Arc::new(gate::Machine::default());
    let work = machine.enter().unwrap();
    let reserved = machine.reserve().unwrap();
    assert!(machine.drain(Instant::now()).unwrap_err().contains("calls"));
    drop(reserved);
    assert!(machine.enter().is_ok());
    drop(work);
    let (release, held) = std::sync::mpsc::channel();
    machine
        .spawn("blocked-task", move |_| {
            held.recv().unwrap();
        })
        .unwrap();
    machine.stop();
    assert!(machine
        .join(Instant::now())
        .unwrap_err()
        .contains("blocked-task"));
    release.send(()).unwrap();
    machine
        .join(Instant::now() + Duration::from_secs(2))
        .unwrap();
}

#[test]
fn external_failures_are_named_and_finish_refuses_an_incomplete_manifest() {
    let root = tempfile::tempdir().unwrap();
    let data = orcharness_kernel_platform::canonicalize(root.path())
        .unwrap()
        .join("data");
    let host = populated(&data);
    inventory(&data, host.ready_ref().unwrap().harness.journal())
        .unwrap()
        .write()
        .unwrap();
    assert!(finish(&data).unwrap_err().contains("unfinished"));
    let fake = Fake {
        fail: true,
        ..Fake::default()
    };
    let report = host.reset_with(request(&data), &fake).unwrap();
    assert_eq!(report.leftovers.len(), 4);
    assert!(report
        .leftovers
        .iter()
        .any(|s| s.contains("Claude Code · account work")));
    assert!(report
        .leftovers
        .iter()
        .any(|s| s.contains("keychain · secret-identity-registry")));
}

#[test]
fn another_data_directory_and_tampered_quarantine_are_refused() {
    let root = tempfile::tempdir().unwrap();
    let data = orcharness_kernel_platform::canonicalize(root.path())
        .unwrap()
        .join("data");
    let host = populated(&data);
    let other = root.path().join("other");
    assert!(host
        .reset_with(request(&other), &Fake::default())
        .unwrap_err()
        .contains("not the one this host opened"));
    let mut manifest = inventory(&data, host.ready_ref().unwrap().harness.journal()).unwrap();
    manifest.quarantine = other;
    manifest.write().unwrap();
    assert!(resume_with(&data, &Fake::default())
        .unwrap_err()
        .contains("invalid"));
    assert!(data.join("claude-home/state").exists());
}

#[test]
fn session_timeout_names_the_task_preserves_data_and_reopens_the_gate() {
    let root = tempfile::tempdir().unwrap();
    let data = orcharness_kernel_platform::canonicalize(root.path())
        .unwrap()
        .join("data");
    let host = populated(&data);
    let (release, wait) = std::sync::mpsc::channel();
    host.sessions().unwrap().insert(
        "stuck-task".into(),
        crate::session::Session::reset_fixture(data.clone(), "stuck-task", Some(wait)),
    );
    let fake = Fake::default();
    let error = host
        .reset_with_timeout(request(&data), &fake, Duration::from_millis(50))
        .unwrap_err();
    assert!(error.contains("stuck-task"), "{error}");
    assert!(data.join("claude-home/state").exists());
    assert!(fake.calls().is_empty());
    assert!(host.ready_ref().unwrap().reset.enter().is_ok());
    assert!(host
        .ready_ref()
        .unwrap()
        .harness
        .journal()
        .last_seq()
        .is_ok());
    release.send(()).unwrap();
    host.reset_with(request(&data), &fake).unwrap();
    assert!(!data.exists());
}

#[test]
fn reset_denies_pending_cards_before_joining_sessions() {
    use orcharness_kernel_core::permissions::{Approver, Card, Decision, RequestKind};
    let root = tempfile::tempdir().unwrap();
    let data = orcharness_kernel_platform::canonicalize(root.path())
        .unwrap()
        .join("data");
    let host = populated(&data);
    host.sessions().unwrap().insert(
        "card-task".into(),
        crate::session::Session::reset_fixture(data.clone(), "card-task", None),
    );
    let approver = Arc::clone(&host.ready_ref().unwrap().approver);
    let worker = Arc::clone(&approver);
    let card = std::thread::spawn(move || {
        worker.decide(&Card {
            secret_request: None,
            root: None,
            project: None,
            id: "reset-card".into(),
            task_id: "card-task".into(),
            turn: 1,
            kind: RequestKind::Tool,
            name: "run_code".into(),
            summary: "test".into(),
            input: json!({}),
            groupable: true,
            taint: None,
        })
    });
    let deadline = Instant::now() + Duration::from_secs(2);
    while approver.waiting().is_empty() {
        assert!(Instant::now() < deadline);
        std::thread::yield_now();
    }
    host.reset_with(request(&data), &Fake::default()).unwrap();
    assert!(matches!(
        card.join().unwrap().decision,
        Decision::Deny { .. }
    ));
    assert!(approver.waiting().is_empty());
}

#[test]
fn startup_refreshes_credentials_created_by_a_call_admitted_before_the_crash() {
    let root = tempfile::tempdir().unwrap();
    let data = orcharness_kernel_platform::canonicalize(root.path())
        .unwrap()
        .join("data");
    std::fs::create_dir(&data).unwrap();
    ownership::opening(&data).unwrap();
    let journal =
        orcharness_kernel_store::journal::Journal::open(data.join("journal.sqlite3")).unwrap();
    let mut manifest = inventory(&data, &journal).unwrap();
    manifest.mark("gate").unwrap();
    std::fs::write(data.join("providers.json"), json!({"version":1,"instances":{"late":{"environment":[{"name":"TOKEN","secret":"provider-env-late-token"}]}}}).to_string()).unwrap();
    journal.close().unwrap();
    let fake = Fake::default();
    resume_with(&data, &fake).unwrap();
    assert_eq!(fake.calls(), ["key:provider-env-late-token"]);
    let saved = manifest::read(&data).unwrap().unwrap();
    assert_eq!(
        saved.keychain_accounts["provider-env-late-token"],
        crate::providers::vault::reset_account(&data, "provider-env-late-token")
    );
}

#[test]
fn a_second_real_reset_is_refused_while_the_first_is_logging_out() {
    struct Blocked {
        entered: std::sync::mpsc::Sender<()>,
        release: Mutex<std::sync::mpsc::Receiver<()>>,
    }
    impl Effects for Blocked {
        fn logout(&self, _: &Path, account: &str) -> Result<(), String> {
            if account == "default" {
                self.entered.send(()).unwrap();
                self.release.lock().unwrap().recv().unwrap();
            }
            Ok(())
        }
        fn remove_key(&self, _: &Path, _: &str) -> Result<(), String> {
            Ok(())
        }
        fn git(&self, _: &Path, _: &Path, _: &BTreeSet<String>) -> Result<(), String> {
            Ok(())
        }
    }
    let root = tempfile::tempdir().unwrap();
    let data = orcharness_kernel_platform::canonicalize(root.path())
        .unwrap()
        .join("data");
    let first = populated(&data);
    let (entered, wait) = std::sync::mpsc::channel();
    let (release, held) = std::sync::mpsc::channel();
    let effects = Blocked {
        entered,
        release: Mutex::new(held),
    };
    std::thread::scope(|scope| {
        let reset = scope.spawn(|| first.reset_with(request(&data), &effects));
        wait.recv_timeout(Duration::from_secs(5)).unwrap();
        assert!(first
            .reset_with(request(&data), &Fake::default())
            .unwrap_err()
            .contains("already running"));
        assert!(data.exists());
        release.send(()).unwrap();
        reset.join().unwrap().unwrap();
    });
}

/// 09/12/2026: every host start left `<data>.reset-host-<pid>.lock` beside the data folder and
/// none was ever removed (60 beside orcli's). A start now removes those of gone processes.
#[test]
fn a_host_start_removes_the_lock_files_of_processes_that_are_gone() {
    let root = tempfile::tempdir().unwrap();
    let data = orcharness_kernel_platform::canonicalize(root.path())
        .unwrap()
        .join("data");
    let gone = || {
        let mut child = std::process::Command::new("true").spawn().unwrap();
        child.wait().unwrap();
        child.id()
    };
    let lock = |pid: u32| fs::sibling(&data, &format!(".reset-host-{pid}.lock"));
    let stale = lock(gone());
    std::fs::write(&stale, "").unwrap();
    // Kept: a running process's file, even unlocked, and a file someone holds.
    let mut running = std::process::Command::new("sleep")
        .arg("30")
        .spawn()
        .unwrap();
    let alive = lock(running.id());
    std::fs::write(&alive, "").unwrap();
    let held = lock(gone());
    let holder = std::fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(&held)
        .unwrap();
    holder.try_lock().unwrap();

    let host = HarnessHost::open(data.clone());
    host.ready_ref().unwrap();
    running.kill().unwrap();
    running.wait().unwrap();
    assert!(!stale.exists(), "the lock file of a gone process stayed");
    assert!(alive.exists());
    assert!(held.exists());
    assert!(lock(std::process::id()).exists());
}

#[test]
fn another_live_process_is_refused_before_a_manifest_or_cleanup_is_created() {
    let root = tempfile::tempdir().unwrap();
    let data = orcharness_kernel_platform::canonicalize(root.path())
        .unwrap()
        .join("data");
    let host = populated(&data);
    let path = fs::sibling(&data, ".reset-host-999999.lock");
    let other = std::fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(path)
        .unwrap();
    other.try_lock().unwrap();
    let second = std::fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(fs::sibling(&data, ".reset-host-999998.lock"))
        .unwrap();
    second.try_lock().unwrap();
    let error = host
        .reset_with(request(&data), &Fake::default())
        .unwrap_err();
    assert!(error.contains("2 other orcharness process(es)"), "{error}");
    assert!(!pending(&data).unwrap());
    assert!(data.join("claude-home/state").exists());
    inventory(&data, host.ready_ref().unwrap().harness.journal())
        .unwrap()
        .write()
        .unwrap();
    assert!(resume(&data)
        .unwrap_err()
        .contains("orcharness process(es)"));
}

#[test]
fn protected_personal_directories_cannot_be_data_roots_or_children_of_them() {
    let root = tempfile::tempdir().unwrap();
    let protected = root.path().join("borrowed-home");
    assert!(fs::protect_path(root.path(), &protected).is_err());
    assert!(fs::protect_path(&protected, &protected).is_err());
    assert!(fs::protect_path(&protected.join("child"), &protected).is_err());
    assert!(fs::protect_path(&root.path().join("data"), &protected).is_ok());
}

#[test]
fn orphan_worktrees_are_reported_without_trusting_their_git_pointer() {
    let root = tempfile::tempdir().unwrap();
    let data = orcharness_kernel_platform::canonicalize(root.path())
        .unwrap()
        .join("data");
    let host = populated(&data);
    let orphan = data.join("worktrees/orphan");
    std::fs::create_dir(&orphan).unwrap();
    std::fs::write(orphan.join(".git"), "gitdir: /untrusted\n").unwrap();
    let fake = Fake::default();
    let report = host.reset_with(request(&data), &fake).unwrap();
    assert!(report
        .leftovers
        .iter()
        .any(|s| s.contains("worktree orphan")));
    assert!(!fake.calls().iter().any(|call| call == "git"));
}

#[test]
fn missing_original_and_quarantine_do_not_recreate_data_or_run_external_cleanup() {
    let root = tempfile::tempdir().unwrap();
    let data = orcharness_kernel_platform::canonicalize(root.path())
        .unwrap()
        .join("data");
    std::fs::create_dir(&data).unwrap();
    ownership::opening(&data).unwrap();
    let journal =
        orcharness_kernel_store::journal::Journal::open(data.join("journal.sqlite3")).unwrap();
    inventory(&data, &journal).unwrap().write().unwrap();
    journal.close().unwrap();
    std::fs::remove_dir_all(&data).unwrap();
    let fake = Fake::default();
    assert!(resume_with(&data, &fake).unwrap_err().contains("not found"));
    assert!(fake.calls().is_empty());
    assert!(!data.exists());
    assert!(pending(&data).unwrap());
}

#[test]
fn project_root_is_refused_without_claiming_or_modifying_it() {
    let root = tempfile::tempdir().unwrap();
    let data = root.path().join("project");
    std::fs::create_dir_all(data.join(".git")).unwrap();
    std::fs::write(data.join("Cargo.toml"), "project contents").unwrap();
    let host = HarnessHost::open(data.clone());
    let error =
        crate::rpc::dispatch(&host, "harness_factory_reset", json!({"dataDir":data})).unwrap_err();
    assert!(error.contains("git repository"), "{error}");
    assert_eq!(
        std::fs::read_to_string(data.join("Cargo.toml")).unwrap(),
        "project contents"
    );
    assert!(data.join(".git").is_dir());
    // Opened all the same (an opening is never refused), but never claimed.
    assert!(!data.join(ownership::MARKER).exists());
    assert!(!pending(&fs::original(&data).unwrap()).unwrap());
}

#[test]
fn unknown_entries_are_listed_and_refused_even_in_a_marked_root() {
    let root = tempfile::tempdir().unwrap();
    let data = root.path().join("data");
    let host = HarnessHost::open(data.clone());
    std::fs::write(data.join("personal.txt"), "keep").unwrap();
    std::fs::create_dir(data.join("project")).unwrap();
    let error = host
        .reset_with(request(&data), &Fake::default())
        .unwrap_err();
    assert!(error.contains("personal.txt, project"), "{error}");
    assert_eq!(
        std::fs::read_to_string(data.join("personal.txt")).unwrap(),
        "keep"
    );
    assert!(!pending(&fs::original(&data).unwrap()).unwrap());
    // Unknown entries refuse a reset, never an opening.
    assert!(ownership::opening(&data).is_ok());
}

/// A profile where the user kept a note.
#[test]
fn a_reset_accepts_memory() {
    let root = tempfile::tempdir().unwrap();
    let data = root.path().join("data");
    std::fs::create_dir(&data).unwrap();
    std::fs::write(data.join("flags.json"), r#"{"memory.notes":true}"#).unwrap();
    let host = HarnessHost::open(data.clone());
    let note = json!({ "key": "reset-key", "scope": "user", "text": "answer in French" });
    crate::rpc::dispatch(&host, "harness_memory_add", note).unwrap();
    assert!(data.join("memory/user.json").is_file());
    host.reset_with(request(&data), &Fake::default()).unwrap();
    assert!(!data.exists());
}

/// A setting changed, by this version or by one that was killed as it wrote: nothing of it refuses
/// the reset, by this version or by the one before, which knows no other name than these.
#[test]
fn a_reset_accepts_what_a_changed_flag_leaves() {
    use orcharness_kernel_core::flags::{write_file, Flag};
    let root = tempfile::tempdir().unwrap();
    let data = root.path().join("data");
    std::fs::create_dir(&data).unwrap();
    write_file(&data, Flag::MemoryNotes, Some(false)).unwrap();
    let names = std::fs::read_dir(&data).unwrap();
    let mut names: Vec<_> = names.map(|entry| entry.unwrap().file_name()).collect();
    names.sort();
    assert_eq!(names, ["flags.json", "plan-locks"]);
    std::fs::write(data.join("plan-locks/flags.part"), "{").unwrap();
    std::fs::write(data.join("flags.4242.tmp"), "{").unwrap();
    write_file(&data, Flag::WebAccess, Some(false)).unwrap();
    assert!(!data.join("plan-locks/flags.part").exists());
    let host = HarnessHost::open(data.clone());
    // Another name, or a folder, is nobody's.
    for foreign in ["flags.mine.tmp", "flags.7.tmp"] {
        std::fs::create_dir(data.join(foreign)).unwrap();
        assert!(host.reset_with(request(&data), &Fake::default()).is_err());
        std::fs::remove_dir(data.join(foreign)).unwrap();
    }
    host.reset_with(request(&data), &Fake::default()).unwrap();
    assert!(!data.exists());
}

/// A profile with an extension, whose copy is read-only, and what its servers kept.
#[test]
fn a_reset_accepts_the_two_folders() {
    let root = tempfile::tempdir().unwrap();
    let base = orcharness_kernel_platform::canonicalize(root.path()).unwrap();
    let (data, package) = (base.join("data"), base.join("tools"));
    std::fs::create_dir(&data).unwrap();
    std::fs::write(data.join("flags.json"), r#"{"extensions":true}"#).unwrap();
    std::fs::create_dir_all(package.join("skills/a/scripts")).unwrap();
    std::fs::write(package.join("skills/a/SKILL.md"), "Do a.\n").unwrap();
    std::fs::write(package.join("skills/a/scripts/run"), "x").unwrap();
    let host = HarnessHost::open(data.clone());
    let call = |method: &str, params| crate::rpc::dispatch(&host, method, params).unwrap();
    let source = json!({ "source": { "kind": "folder", "path": package } });
    let review = call("harness_extension_review", source);
    let install = json!({ "reviewId": review["reviewId"], "digest": review["digest"],
        "scope": { "kind": "all" } });
    call("harness_extension_install", install);
    std::fs::create_dir_all(data.join("extension-data/tools")).unwrap();
    std::fs::write(data.join("extension-data/tools/kept"), "x").unwrap();
    host.reset_with(request(&data), &Fake::default()).unwrap();
    assert!(!data.exists());
    assert!(package.join("skills/a/SKILL.md").is_file());
}

/// A profile where the user decided once whether a project may load what it declares.
#[test]
fn a_reset_accepts_a_project_trust_decision() {
    let root = tempfile::tempdir().unwrap();
    let base = orcharness_kernel_platform::canonicalize(root.path()).unwrap();
    let (data, project) = (base.join("data"), base.join("project"));
    std::fs::create_dir(&project).unwrap();
    std::fs::write(
        project.join(".mcp.json"),
        r#"{"mcpServers":{"a":{"command":"a"}}}"#,
    )
    .unwrap();
    let host = HarnessHost::open(data.clone());
    let view = host.project_trust(&project).unwrap();
    let digests: Vec<_> = view.declarations.iter().map(|d| d.sha256.clone()).collect();
    host.trust_project(&project, &digests).unwrap();
    assert!(data.join("trust").is_dir());
    host.reset_with(request(&data), &Fake::default()).unwrap();
    assert!(!data.exists());
    assert!(project.join(".mcp.json").is_file());
}

#[test]
fn legacy_data_is_migrated_only_with_a_journal_and_known_entries() {
    let root = tempfile::tempdir().unwrap();
    let data = root.path().join("data");
    std::fs::create_dir(&data).unwrap();
    std::fs::write(data.join("flags.json"), "{}").unwrap();
    ownership::opening(&data).unwrap();
    assert!(!data.join(ownership::MARKER).exists());
    let journal =
        orcharness_kernel_store::journal::Journal::open(data.join("journal.sqlite3")).unwrap();
    journal.close().unwrap();
    std::fs::write(data.join("keep.txt"), "keep").unwrap();
    // Its journal makes it orcharness's: claimed at opening, whatever else lies there.
    ownership::opening(&data).unwrap();
    assert!(data.join(ownership::MARKER).is_file());
    let host = HarnessHost::open(data.clone());
    host.ready_ref().unwrap();
    // What orcharness did not write keeps the reset from deleting anything.
    let error = host
        .reset_with(request(&data), &Fake::default())
        .unwrap_err();
    assert!(error.contains("keep.txt"), "{error}");
    assert_eq!(
        std::fs::read_to_string(data.join("keep.txt")).unwrap(),
        "keep"
    );
    std::fs::remove_file(data.join("keep.txt")).unwrap();
    host.reset_with(request(&data), &Fake::default()).unwrap();
    assert!(!data.exists());
}

#[test]
fn recursive_cleanup_rechecks_ownership_and_recovers_after_final_marker_unlink() {
    let root = tempfile::tempdir().unwrap();
    let data = root.path().join("data");
    ownership::opening(&data).unwrap();
    let quarantine = root.path().join("data.reset-1");
    std::fs::write(data.join("unknown"), "keep").unwrap();
    assert!(fs::quarantine(&data, &quarantine)
        .unwrap_err()
        .contains("unknown"));
    assert!(!quarantine.exists());
    std::fs::remove_file(data.join("unknown")).unwrap();
    fs::quarantine(&data, &quarantine).unwrap();
    std::fs::write(quarantine.join("unknown"), "keep").unwrap();
    assert!(fs::purge(&quarantine).unwrap_err().contains("unknown"));
    assert!(quarantine.join("unknown").exists());
    std::fs::remove_file(quarantine.join("unknown")).unwrap();
    std::fs::remove_file(quarantine.join(ownership::MARKER)).unwrap();
    fs::purge(&quarantine).unwrap();
    assert!(!quarantine.exists());
}

#[test]
fn rpc_refuses_other_clients_and_exempts_only_the_initiating_connection() {
    let root = tempfile::tempdir().unwrap();
    let data = root.path().join("data");
    let host = HarnessHost::open(data.clone());
    let ready = host.ready_ref().unwrap();
    let initiating = ready.reset.client().unwrap();
    let other = Arc::new(ready.reset.client().unwrap());
    let in_flight = Arc::clone(&other);
    drop(other);
    let error = crate::rpc::dispatch_client(
        &host,
        "harness_factory_reset",
        json!({"dataDir": data}),
        &initiating,
    )
    .unwrap_err();
    assert!(error.contains("1 other client(s)"), "{error}");
    assert!(!pending(&fs::original(&data).unwrap()).unwrap());
    // A direct host call cannot pretend to be the connected initiating client.
    assert!(host
        .factory_reset(request(&data))
        .unwrap_err()
        .contains("2 other client(s)"));
    drop(in_flight);
    let report = crate::rpc::dispatch_client(
        &host,
        "harness_factory_reset",
        json!({"dataDir": data}),
        &initiating,
    )
    .unwrap();
    assert_eq!(report["phasesDone"], json!(PHASES));
    // After the RPC, ordinary work stays closed but recovery may reconnect.
    assert!(ready.reset.client().is_ok());
    assert!(ready.reset.enter().is_err());
}

#[test]
fn rpc_refuses_another_embedded_host_until_it_is_dropped() {
    let root = tempfile::tempdir().unwrap();
    let data = root.path().join("data");
    let host = HarnessHost::open(data.clone());
    let other = HarnessHost::open(data.clone());
    let error =
        crate::rpc::dispatch(&host, "harness_factory_reset", json!({"dataDir":data})).unwrap_err();
    assert!(error.contains("1 other client(s)"), "{error}");
    assert!(!pending(&fs::original(&data).unwrap()).unwrap());
    drop(other);
    host.reset_with(request(&data), &Fake::default()).unwrap();
}

#[test]
fn rpc_resumes_a_manifest_on_its_live_owner_while_offline_recovery_refuses() {
    for boundary in 0..=1 {
        let root = tempfile::tempdir().unwrap();
        let data = root.path().join("data");
        let host = HarnessHost::open(data.clone());
        let ready = host.ready_ref().unwrap();
        let mut manifest = inventory(&ready.reset_data_dir, ready.harness.journal()).unwrap();
        manifest.write().unwrap();
        if boundary == 1 {
            manifest.mark("gate").unwrap();
        }
        assert!(resume(&data).unwrap_err().contains("host is still open"));
        let client = ready.reset.client().unwrap();
        let report = crate::rpc::dispatch_client(
            &host,
            "harness_factory_reset",
            json!({"dataDir": data}),
            &client,
        )
        .unwrap();
        assert_eq!(report["phasesDone"], json!(PHASES));
        assert!(!data.exists());
        let again = crate::rpc::dispatch_client(
            &host,
            "harness_factory_reset",
            json!({"dataDir": data}),
            &client,
        )
        .unwrap();
        assert_eq!(again, report);
    }
}

#[cfg(unix)]
fn cancellable_child(data: &Path, cancelled: impl Fn() -> bool) {
    struct Child(std::process::Child);
    impl Drop for Child {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
    let runtime = data.join("runtime");
    std::fs::create_dir_all(&runtime).unwrap();
    let mut child = Child(
        std::process::Command::new("/bin/sleep")
            .arg("60")
            .spawn()
            .unwrap(),
    );
    std::fs::write(runtime.join("reset-child"), child.0.id().to_string()).unwrap();
    wait_until(cancelled);
    std::fs::write(runtime.join("reset-cancelled"), "cancel requested").unwrap();
    // Model a child whose cancellation/termination has not completed yet.
    wait_until(|| runtime.join("reset-release").exists());
    child.0.kill().unwrap();
    child.0.wait().unwrap();
    std::fs::write(data.join("providers.json"), json!({"version":1,"instances":{"late":{"environment":[{"name":"TOKEN","secret":"provider-env-late-token"}]}}}).to_string()).unwrap();
}

#[cfg(unix)]
fn wait_until(mut ready: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while !ready() {
        assert!(
            Instant::now() < deadline,
            "fixture did not reach its barrier"
        );
        std::thread::sleep(Duration::from_millis(2));
    }
}

#[cfg(unix)]
fn direct_operation_reset(login: bool, times_out: bool) {
    let root = tempfile::tempdir().unwrap();
    let data = root.path().join("data");
    let host = HarnessHost::open(data.clone());
    if login {
        *host.ready_ref().unwrap().reset_login.lock().unwrap() = Some(|data, login| {
            cancellable_child(data, || login.is_cancelled());
            Ok(crate::accounts::LoginEnd::Cancelled)
        });
    }
    let installer = crate::engines::reset_installer(|data, cancelled, _| {
        cancellable_child(data, || {
            cancelled.load(std::sync::atomic::Ordering::Acquire)
        });
        Err("installation cancelled (test)".into())
    });
    let fake = Fake::default();
    std::thread::scope(|scope| {
        let operation = scope.spawn(|| {
            if login {
                assert!(matches!(
                    host.login("claude", &Default::default(), None, |_| {})
                        .unwrap(),
                    crate::accounts::LoginEnd::Cancelled
                ));
            } else {
                assert!(host
                    .install_engine(installer, |_, _| {})
                    .unwrap_err()
                    .contains("cancelled"));
            }
        });
        wait_until(|| {
            std::fs::read_to_string(data.join("runtime/reset-child"))
                .is_ok_and(|pid| !pid.is_empty())
        });
        let pid: libc::pid_t = std::fs::read_to_string(data.join("runtime/reset-child"))
            .unwrap()
            .parse()
            .unwrap();
        let (send, receive) = std::sync::mpsc::channel();
        let (reset_host, reset_data, reset_effects) = (&host, &data, &fake);
        let reset = scope.spawn(move || {
            send.send(reset_host.reset_with_timeout(
                request(reset_data),
                reset_effects,
                if times_out {
                    Duration::from_millis(100)
                } else {
                    Duration::from_secs(10)
                },
            ))
            .unwrap();
        });
        wait_until(|| data.join("runtime/reset-cancelled").exists());
        assert!(data.exists());
        assert!(fake.calls().is_empty());
        assert_eq!(
            unsafe { libc::kill(pid, 0) },
            0,
            "child must still be alive at the barrier"
        );
        if times_out {
            let error = receive
                .recv_timeout(Duration::from_secs(5))
                .unwrap()
                .unwrap_err();
            assert!(error.contains("calls did not finish"), "{error}");
            assert!(data.join("journal.sqlite3").exists());
            assert!(host.ready_ref().unwrap().reset.enter().is_ok());
        } else {
            assert!(
                receive.try_recv().is_err(),
                "reset finished before child termination"
            );
            assert!(host
                .login("claude", &Default::default(), None, |_| {})
                .unwrap_err()
                .contains("reset"));
            assert!(host
                .install_engine(installer, |_, _| {})
                .unwrap_err()
                .contains("reset"));
        }
        std::fs::write(data.join("runtime/reset-release"), "terminate now").unwrap();
        operation.join().unwrap();
        reset.join().unwrap();
        if times_out {
            host.reset_with(request(&data), &fake).unwrap();
        } else {
            receive
                .recv_timeout(Duration::from_secs(5))
                .unwrap()
                .unwrap();
        }
        assert_eq!(unsafe { libc::kill(pid, 0) }, -1, "child was not reaped");
    });
    assert!(!data.exists());
    assert!(fake.calls().contains(&"key:provider-env-late-token".into()));
}

#[cfg(unix)]
#[test]
fn direct_host_login_drains_through_cancellation_and_child_termination() {
    direct_operation_reset(true, false);
    direct_operation_reset(true, true);
}

#[cfg(unix)]
#[test]
fn direct_host_install_drains_through_cancellation_and_child_termination() {
    direct_operation_reset(false, false);
    direct_operation_reset(false, true);
}

#[test]
fn inventory_records_and_merges_exact_tasks_for_each_shared_repository() {
    let root = tempfile::tempdir().unwrap();
    let data = root.path().join("data");
    let host = HarnessHost::open(data.clone());
    let ready = host.ready_ref().unwrap();
    let repository = ready.reset_data_dir.parent().unwrap().join("repo/.git");
    ready
        .harness
        .journal()
        .append(
            "first-task",
            None,
            "task.created",
            json!({"commonDir":repository,"gitDir":null}),
        )
        .unwrap();
    let mut manifest = inventory(&ready.reset_data_dir, ready.harness.journal()).unwrap();
    ready
        .harness
        .journal()
        .append(
            "late-task",
            None,
            "task.created",
            json!({"commonDir":repository,"gitDir":null}),
        )
        .unwrap();
    merge_inventory(
        &mut manifest,
        inventory(&ready.reset_data_dir, ready.harness.journal()).unwrap(),
    );
    manifest.write().unwrap();
    let saved = manifest::read(&ready.reset_data_dir).unwrap().unwrap();
    assert_eq!(
        saved.repository_tasks[&repository],
        ["first-task".into(), "late-task".into()].into()
    );
    let mut invalid = saved;
    invalid
        .repository_tasks
        .get_mut(&repository)
        .unwrap()
        .insert("../other".into());
    assert!(invalid.validate(&ready.reset_data_dir).is_err());
}

#[test]
fn filesystem_root_home_and_invalid_marker_are_never_owned_reset_targets() {
    assert!(ownership::opening(Path::new("/")).is_err());
    if let Some(home) = orcharness_kernel_platform::home_dir() {
        assert!(ownership::opening(&home).is_err());
    }
    let root = tempfile::tempdir().unwrap();
    let data = root.path().join("data");
    ownership::opening(&data).unwrap();
    std::fs::write(data.join(ownership::MARKER), "invalid").unwrap();
    assert!(ownership::opening(&data).is_ok());
    assert!(ownership::verify(&data).unwrap_err().contains("marker"));
    assert!(fs::purge(&data).is_err());
    assert!(data.exists());
}

#[test]
fn preseeded_daemon_sentinels_and_configuration_are_claimed_at_first_host_open() {
    let root = tempfile::tempdir().unwrap();
    let data = root.path().join("data");
    std::fs::create_dir(&data).unwrap();
    std::fs::write(data.join("termorch-kerneld.lock"), "").unwrap();
    std::fs::write(data.join("orcharness-kerneld.log"), "").unwrap();
    std::fs::write(data.join("flags.json"), "{}").unwrap();
    for name in [
        "engine-fallbacks.json",
        "engine-fallbacks.json.illisible",
        "schedules-state.json.illisible",
        "secret-identities.json.illisible",
        "schedules.json.illisible",
    ] {
        std::fs::write(data.join(name), "{}").unwrap();
    }
    let host = HarnessHost::open(data.clone());
    host.ready_ref().unwrap();
    assert!(data.join(ownership::MARKER).exists());
    host.reset_with(request(&data), &Fake::default()).unwrap();
    assert!(!data.exists());
}

#[test]
fn reconnecting_rpc_resumes_after_journals_close_before_sessions_mark() {
    let root = tempfile::tempdir().unwrap();
    let data = root.path().join("data");
    let host = HarnessHost::open(data.clone());
    let ready = host.ready_ref().unwrap();
    let mut manifest = inventory(&ready.reset_data_dir, ready.harness.journal()).unwrap();
    manifest.mark("gate").unwrap();
    let first_client = ready.reset.client().unwrap();
    let mut reserved = ready.reset.reserve_reset(Some(&first_client)).unwrap();
    ready
        .reset
        .drain(Instant::now() + Duration::from_secs(5))
        .unwrap();
    ready.reset.stop();
    ready
        .reset
        .join(Instant::now() + Duration::from_secs(5))
        .unwrap();
    reserved.keep_closed();
    ready.reset.close_journals().unwrap();
    assert!(
        ready.reset.client().is_err(),
        "connection admitted during active reset"
    );
    drop(reserved); // RPC interrupted before manifest.mark("sessions").
    drop(first_client);
    let reconnected = ready.reset.client().unwrap();
    assert!(ready.reset.enter().is_err());
    let report = crate::rpc::dispatch_client(
        &host,
        "harness_factory_reset",
        json!({"dataDir": data}),
        &reconnected,
    )
    .unwrap();
    assert_eq!(report["phasesDone"], json!(PHASES));
    assert!(!data.exists());
}

#[test]
fn reconnecting_rpc_resumes_a_failed_quarantine_with_closed_admission() {
    let root = tempfile::tempdir().unwrap();
    let data = root.path().join("data");
    let host = HarnessHost::open(data.clone());
    let ready = host.ready_ref().unwrap();
    let manifest = inventory(&ready.reset_data_dir, ready.harness.journal()).unwrap();
    manifest.write().unwrap();
    std::fs::create_dir(&manifest.quarantine).unwrap();
    let first_client = ready.reset.client().unwrap();
    assert!(crate::rpc::dispatch_client(
        &host,
        "harness_factory_reset",
        json!({"dataDir":data}),
        &first_client
    )
    .unwrap_err()
    .contains("no content deleted"));
    drop(first_client);
    assert!(ready.reset.enter().is_err());
    std::fs::remove_dir(&manifest.quarantine).unwrap();
    let reconnected = ready.reset.client().unwrap();
    let report = crate::rpc::dispatch_client(
        &host,
        "harness_factory_reset",
        json!({"dataDir": data}),
        &reconnected,
    )
    .unwrap();
    assert_eq!(report["phasesDone"], json!(PHASES));
    assert!(!data.exists());
}

/// A data directory under a parent that cannot be written opened before resets existed:
/// it still opens and works; only a reset of it is refused, saying why.
#[test]
fn a_read_only_parent_still_opens_and_only_refuses_a_reset() {
    use std::os::unix::fs::PermissionsExt;
    let root = tempfile::tempdir().unwrap();
    let parent = root.path().join("locked");
    let data = parent.join("data");
    std::fs::create_dir_all(&data).unwrap();
    std::fs::set_permissions(&parent, std::fs::Permissions::from_mode(0o555)).unwrap();
    let host = HarnessHost::open(data.clone());
    let opened = host.ready_ref().map(drop);
    let refused = host.reset_with(request(&data), &Fake::default());
    std::fs::set_permissions(&parent, std::fs::Permissions::from_mode(0o755)).unwrap();
    opened.unwrap();
    let error = refused.unwrap_err();
    assert!(error.contains("cannot be changed"), "{error}");
    assert!(data.exists());
}

/// Plan declarations and plan commands leave their lock directories at the root: they
/// are orcharness's own, so a reset after using a plan goes through.
#[cfg(feature = "orchestration")]
#[test]
fn a_reset_after_plan_commands_owns_their_lock_directories() {
    let root = tempfile::tempdir().unwrap();
    let data = root.path().join("data");
    let host = HarnessHost::open(data.clone());
    let journal = host.ready_ref().unwrap().harness.journal();
    journal
        .append("desk-plan", None, "task.created", serde_json::json!({}))
        .unwrap();
    journal
        .append(
            "desk-plan",
            Some(1),
            "plan.declared",
            serde_json::json!({"plan":"p1","nodes":[{"id":"a","title":"a","prompt":"work"}]}),
        )
        .unwrap();
    host.plan_control("desk-plan", orcharness_rpc::session::PlanAction::Pause)
        .unwrap();
    assert!(data.join("plan-locks").is_dir() && data.join("plan-control-locks").is_dir());
    host.reset_with(request(&data), &Fake::default()).unwrap();
    assert!(!data.exists());
}
