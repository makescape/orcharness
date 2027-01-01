use crate::daemon::*;
use orcharness_rpc::methods::{MANAGED_WORKTREE_CHECK, START_MANAGED_WORKTREE};

#[cfg(target_os = "macos")]
mod release;

static SERIAL: Mutex<()> = Mutex::new(());

struct Fixture {
    daemon: Arc<Daemon>,
    writer: Arc<Writer>,
    repo: PathBuf,
    _tmp: tempfile::TempDir,
}

impl Fixture {
    fn open() -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let repo = root.join("repository");
        let data = root.join("data");
        fs::create_dir(&data).unwrap();
        fs::create_dir(&repo).unwrap();
        let writer = Arc::new(Writer::new(Output::Stdio(
            File::create(root.join("answers")).unwrap(),
        )));
        let daemon = Arc::new(Daemon {
            org: Default::default(),
            state: Mutex::new(read_sessions(&data).unwrap()),
            data,
            settled: Condvar::new(),
            ending: AtomicBool::new(false),
        });
        Self {
            daemon,
            writer,
            repo,
            _tmp: tmp,
        }
    }

    fn git(&self, args: &[&str]) {
        let result = crate::changes::git(&self.repo)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .args([
                "-c",
                "user.name=Fixture",
                "-c",
                "user.email=fixture@example.invalid",
            ])
            .args(args)
            .output()
            .unwrap();
        assert!(
            result.status.success(),
            "fixture Git command failed: {args:?}"
        );
    }

    fn project() -> Self {
        let f = Self::open();
        f.git(&["init", "-q"]);
        fs::create_dir(f.repo.join("src")).unwrap();
        fs::write(f.repo.join("src/file"), b"hello\n").unwrap();
        fs::write(f.repo.join(".gitignore"), b"target\n").unwrap();
        f.git(&["add", "src/file", ".gitignore"]);
        f.git(&["commit", "-qm", "seed"]);
        f
    }

    fn probe(&self) -> Value {
        self.daemon
            .request(
                "harness_folder_kind",
                &json!({
                    "folder": self.repo, "managedWorktree":true,
                }),
                &self.writer,
            )
            .unwrap()
    }
}

#[test]
fn managed_worktree_probe_is_explicit_and_never_reserves_a_folder() {
    let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let f = Fixture::open();
    let before = f
        .daemon
        .request("harness_folder_kind", &json!({"folder":f.repo}), &f.writer);
    assert_eq!(before, Ok(json!({"kind":"folder"})));
    assert_eq!(f.probe()["managedWorktreeBlocked"], "noRepository");
    f.git(&["init", "-q"]);
    assert_eq!(f.probe()["managedWorktreeBlocked"], "noCommit");
    let f = Fixture::project();
    let proposal = f.probe();
    assert_eq!(proposal["kind"], "folder");
    let guard = &proposal["managedWorktree"];
    assert_eq!(guard["head"].as_str().unwrap().len(), 40);
    assert_eq!(guard["proof"].as_str().unwrap().len(), 64);
    assert_eq!(f.probe(), proposal);
    assert!(!f.repo.with_extension("worktrees").exists());
    assert!(!f.repo.join(".git/worktrees").exists());
    assert!(!f.repo.join(".git/termorch-apply.lock").exists());
}

#[test]
fn quarantine_reserves_suspended_paths_for_starts_and_readers() {
    let f = Fixture::open();
    let runs = f.daemon.data.join("released");
    fs::create_dir(&runs).unwrap();
    let file = runs.join("session.json");
    let mut record = json!({"taskId":"old","folder":file,
        "managedWorktree":{"release":{"path":f.repo}}});
    fs::write(&file, record.to_string()).unwrap();
    f.reload();
    let start = json!({"taskId":"new","repo":f.repo,"consigne":"go","permissionMode":"plan"});
    let attempt = f.daemon.request("harness_start", &start, &f.writer);
    assert_eq!(attempt, Err(super::refusal("reserved")));
    let other = f.repo.with_file_name("other");
    {
        let state = f.daemon.state.lock().unwrap();
        assert!(state.held_task("old"));
        assert!(state.check_reserved(&f.repo.join("src")).is_err());
        assert!(state.check_reserved(f.repo.parent().unwrap()).is_err());
        assert!(state.check_reserved(&other).is_ok());
    }
    let alias = f.repo.with_file_name("alias");
    os::link(&f.repo, &alias).unwrap();
    let access = f
        .daemon
        .copy_access("harness_catalog", &json!({"folder":alias}));
    assert_eq!(access.err(), Some(super::refusal("reserved")));
    record.as_object_mut().unwrap().remove("folder");
    record["created"] = json!(1);
    fs::write(&file, record.to_string()).unwrap();
    f.reload();
    let state = f.daemon.state.lock().unwrap();
    assert!(state.held_task("old"));
    assert!(state.check_reserved(&f.repo).is_err());
    assert!(state.check_reserved(&other).is_ok());
}

#[test]
fn managed_worktree_requires_the_dedicated_method_and_a_key() {
    let f = Fixture::open();
    let params = json!({"taskId":"fixture", "managedWorktree":{}, "placement":"worktree"});
    let request = |method| f.daemon.request(method, &params, &f.writer);
    assert_eq!(
        request("harness_start").unwrap_err(),
        "Managed worktree: notManaged"
    );
    assert_eq!(
        request(START_MANAGED_WORKTREE).unwrap_err(),
        "Managed worktree: unverified"
    );
    let check = f.daemon.request(
        MANAGED_WORKTREE_CHECK,
        &json!({"taskId":"missing","expectedCreated":1,"expectedCreatedMs":1}),
        &f.writer,
    );
    assert_eq!(check.unwrap_err(), "Unknown Bash session");
    assert!(f.daemon.state.lock().unwrap().sessions.is_empty());
}

impl Fixture {
    fn guard(&self) -> orcharness_rpc::session::ManagedWorktreeGuard {
        let reply = self.probe();
        serde_json::from_value(reply["managedWorktree"].clone())
            .unwrap_or_else(|_| panic!("probe refused: {reply}"))
    }

    fn checkout(&self) -> PathBuf {
        let id = "checked";
        let name = os::uuid().unwrap();
        let plan = super::Plan::prepare(&self.repo, self.guard(), Arc::default()).unwrap();
        let mut started = false;
        let (folder, base, receipt) = plan.create(id, &name, 42, &mut started).unwrap();
        assert!(started);
        let (mut original, _cleanup) = fixture_session("managed-checkout");
        original.origin = self.repo.clone();
        original.folder = folder.clone();
        original.folder_identity = files::fingerprint(&folder);
        original.base = Some(base);
        original.managed = Some(receipt);
        original.runs = self.daemon.data.join(name);
        original.created = 42;
        original.created_ms = 876;
        fs::create_dir(&original.runs).unwrap();
        original.save(id).unwrap();
        self.reload();
        folder
    }

    fn reload(&self) {
        *self.daemon.state.lock().unwrap() = read_sessions(&self.daemon.data).unwrap();
    }

    fn report(&self) -> Value {
        self.daemon
            .request(
                MANAGED_WORKTREE_CHECK,
                &json!({"taskId":"checked","expectedCreated":42,"expectedCreatedMs":876}),
                &self.writer,
            )
            .unwrap()
    }

    fn blocked(&self, why: &str) {
        let report = self.report();
        assert_eq!(report["status"], "blocked", "{report:?}");
        assert_eq!(report["reason"], why);
        assert_eq!(report["files"], 0);
        assert_eq!(report["bytes"], 0);
        assert_eq!(report["paths"], json!([]));
    }

    fn session(&self, edit: impl FnOnce(&mut Session)) {
        let mut state = self.daemon.state.lock().unwrap();
        edit(state.sessions.get_mut("checked").unwrap());
    }

    fn admin(&self, folder: &Path) -> PathBuf {
        self.repo
            .join(".git/worktrees")
            .join(folder.file_name().unwrap())
    }
}

#[test]
fn managed_worktree_reopens_a_detached_copy_and_never_records_a_check() {
    let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let f = Fixture::project();
    fs::write(f.repo.join("src/file"), "uncommitted original").unwrap();
    fs::write(f.repo.join("local"), "private").unwrap();
    let folder = f.checkout();
    assert!(!folder.join("local").exists());
    assert_eq!(fs::read(folder.join("src/file")).unwrap(), b"hello\n");
    let file = f.daemon.state.lock().unwrap().sessions["checked"]
        .runs
        .join("session.json");
    let before = fs::read(&file).unwrap();
    for _ in 0..2 {
        assert_eq!(
            f.report(),
            json!({
                "taskId":"checked","created":42,"createdMs":876,"status":"verified",
                "files":2,"bytes":13,"paths":[]
            })
        );
        let journal = journal(
            &f.daemon.state.lock().unwrap(),
            &json!({"taskId":"checked"}),
        )
        .unwrap();
        assert_eq!(journal[0]["payload"]["managedWorktree"], true);
        assert_eq!(journal[0]["payload"]["worktree"], json!(folder));
        assert_eq!(journal[0]["payload"]["inPlace"], false);
        assert_eq!(fs::read(&file).unwrap(), before);
        f.reload();
    }
    assert_eq!(
        fs::read(f.repo.join("src/file")).unwrap(),
        b"uncommitted original"
    );
    assert_eq!(fs::read(f.repo.join("local")).unwrap(), b"private");
    let lock = super::Dir::root(&f.repo.join(".git"))
        .unwrap()
        .project_lock(false)
        .unwrap();
    f.blocked("busy");
    drop(lock);
    f.session(|s| s.state = "closed");
    assert_eq!(f.report()["status"], "verified");
    f.session(|s| s.state = "running");
    f.blocked("busy");
}

#[test]
fn managed_worktree_rejects_stale_heads_unsafe_settings_and_unsupported_trees_before_checkout() {
    let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let f = Fixture::project();
    let guard = f.guard();
    f.git(&["commit", "--allow-empty", "-qm", "next"]);
    assert!(matches!(
        super::Plan::prepare(&f.repo, guard, Arc::default()),
        Err("changed")
    ));
    f.git(&["config", "filter.example.clean", "not-a-real-program"]);
    assert_eq!(f.probe()["managedWorktreeBlocked"], "transforms");
    f.git(&["config", "--remove-section", "filter.example"]);
    fs::write(f.repo.join(".git/MERGE_HEAD"), "open").unwrap();
    assert_eq!(f.probe()["managedWorktreeBlocked"], "gitOperation");
    fs::remove_file(f.repo.join(".git/MERGE_HEAD")).unwrap();
    let attributes = f.repo.join(".gitattributes");
    fs::write(&attributes, b"*.txt text\n").unwrap();
    f.git(&["add", ".gitattributes"]);
    f.git(&["commit", "-qm", "attributes"]);
    assert_eq!(f.probe()["managedWorktreeBlocked"], "transforms");
    fs::remove_file(attributes).unwrap();
    os::link(Path::new("src/file"), &f.repo.join("alias")).unwrap();
    f.git(&["add", "-A"]);
    f.git(&["commit", "-qm", "link"]);
    assert_eq!(f.probe()["managedWorktreeBlocked"], "special");
    assert!(!f.repo.with_extension("worktrees").exists());
}

#[test]
fn managed_worktree_inventory_refuses_ignored_hidden_partial_and_extra_files() {
    let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let f = Fixture::project();
    let folder = f.checkout();
    let path = folder.join("src/file");
    let generated = folder.join("target");
    fs::create_dir(&generated).unwrap();
    f.blocked("untracked");
    fs::write(generated.join(".env"), b"unpublished\n").unwrap();
    f.blocked("untracked");
    assert_eq!(fs::read(generated.join(".env")).unwrap(), b"unpublished\n");
    fs::remove_file(generated.join(".env")).unwrap();
    fs::remove_dir(generated).unwrap();
    fs::write(&path, b"other\n").unwrap();
    f.blocked("modified");
    fs::remove_file(&path).unwrap();
    f.blocked("modified");
    os::link(&f.repo.join("src/file"), &path).unwrap();
    f.blocked("special");
    fs::remove_file(&path).unwrap();
    fs::hard_link(f.repo.join("src/file"), &path).unwrap();
    f.blocked("special");
    fs::remove_file(&path).unwrap();
    fs::write(&path, b"hello\n").unwrap();
    assert_eq!(f.report()["status"], "verified");
    os::set_executable(&path).unwrap();
    f.blocked("modified");
}

#[test]
fn managed_worktree_requires_the_original_registry_project_and_task() {
    let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let f = Fixture::project();
    let folder = f.checkout();
    let stale = json!({"taskId":"checked","expectedCreated":42,"expectedCreatedMs":875});
    assert_eq!(
        f.daemon
            .request(MANAGED_WORKTREE_CHECK, &stale, &f.writer)
            .unwrap_err(),
        "Managed worktree: changed"
    );
    let admin = f.admin(&folder);
    let aside = f._tmp.path().join("aside");
    for path in [&admin, &folder] {
        let target = if path == &admin { "gitdir" } else { ".git" };
        let bytes = fs::read(path.join(target)).unwrap();
        fs::rename(path, &aside).unwrap();
        fs::create_dir(path).unwrap();
        fs::write(path.join(target), &bytes).unwrap();
        f.blocked("changed");
        f.session(|session| {
            assert!(super::check_identity("checked", session, &f.daemon.data).is_err());
        });
        for method in [
            "harness_session_folder",
            "harness_changes",
            "harness_list_dir",
        ] {
            let request = json!({"taskId":"checked","verified":true,"path":""});
            assert!(
                f.daemon.request(method, &request, &f.writer).is_err(),
                "{method}"
            );
        }
        let result = f.daemon.request(
            "harness_delete",
            &json!({"taskId":"checked","discardWorktree":true}),
            &f.writer,
        );
        assert!(result.is_err());
        assert_eq!(fs::read(path.join(target)).unwrap(), bytes);
        fs::remove_file(path.join(target)).unwrap();
        fs::remove_dir(path).unwrap();
        fs::rename(&aside, path).unwrap();
    }
    fs::rename(&f.repo, &aside).unwrap();
    fs::create_dir(&f.repo).unwrap();
    f.blocked("noRepository");
    fs::remove_dir(&f.repo).unwrap();
    fs::rename(&aside, &f.repo).unwrap();
    assert_eq!(f.report()["status"], "verified");
    let (mut shared, _cleanup) = fixture_session("managed-shared");
    shared.folder = folder;
    f.daemon
        .state
        .lock()
        .unwrap()
        .sessions
        .insert("shared".into(), shared);
    f.blocked("shared");
    f.daemon.state.lock().unwrap().sessions.remove("shared");
    f.session(|s| s.managed = None);
    f.blocked("notManaged");
}

#[test]
fn managed_worktree_refuses_a_dirty_index_even_when_the_bytes_match() {
    let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let f = Fixture::project();
    let folder = f.checkout();
    let root = folder.to_str().unwrap();
    f.git(&["-C", root, "update-index", "--skip-worktree", "src/file"]);
    f.blocked("index");
    f.git(&["-C", root, "update-index", "--no-skip-worktree", "src/file"]);
    f.git(&["-C", root, "update-index", "--assume-unchanged", "src/file"]);
    f.blocked("index");
    f.git(&[
        "-C",
        root,
        "update-index",
        "--no-assume-unchanged",
        "src/file",
    ]);
    fs::write(folder.join("src/file"), "for the index").unwrap();
    f.git(&["-C", root, "add", "src/file"]);
    fs::write(folder.join("src/file"), "hello\n").unwrap();
    f.blocked("index");
    f.git(&["-C", root, "add", "src/file"]);
    assert_eq!(f.report()["status"], "verified");
    fs::write(f.admin(&folder).join("MERGE_HEAD"), b"open").unwrap();
    f.blocked("gitOperation");
}

#[test]
fn managed_worktree_admission_lives_across_restart_and_binds_the_original_method() {
    let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let f = Fixture::project();
    let guard = f.guard();
    let folder = f.checkout();
    let params = json!({"taskId":"checked","idempotencyKey":"same-start","repo":f.repo,
        "placement":"worktree","managedWorktree":guard,"permissionMode":"plan","consigne":"first"});
    let request = admission::Asked::read(START_MANAGED_WORKTREE, &params)
        .unwrap()
        .unwrap();
    {
        let mut state = f.daemon.state.lock().unwrap();
        let name = state.sessions["checked"]
            .runs
            .file_name()
            .unwrap()
            .to_str()
            .unwrap()
            .to_owned();
        state.starts.admit(&request, "checked", &name).unwrap();
    }
    f.reload();
    let call = |method, params: &Value| f.daemon.request(method, params, &f.writer);
    let status = call(
        "harness_start_admission",
        &json!({"idempotencyKey":"same-start"}),
    )
    .unwrap();
    assert_eq!(status["admitted"], true);
    assert_eq!(status["taskId"], "checked");
    // A replay does not start again, even if the project HEAD has changed.
    f.git(&["commit", "--allow-empty", "-qm", "later"]);
    let response = call(START_MANAGED_WORKTREE, &params).unwrap();
    assert_eq!(response["managedWorktree"], true);
    let mut different = params.clone();
    different["consigne"] = json!("another");
    assert_eq!(
        call(START_MANAGED_WORKTREE, &different).unwrap_err(),
        admission::USED
    );
    let mut ordinary = params.clone();
    ordinary.as_object_mut().unwrap().remove("managedWorktree");
    assert_eq!(
        call("harness_start", &ordinary).unwrap_err(),
        admission::USED
    );
    assert_eq!(
        call("harness_start", &params).unwrap_err(),
        "Managed worktree: notManaged"
    );
    assert_eq!(fs::read_dir(folder.parent().unwrap()).unwrap().count(), 1);
    assert_eq!(f.report()["status"], "verified");
}

#[test]
fn managed_worktree_interrupted_start_keeps_the_checkout_and_does_not_repeat() {
    let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let f = Fixture::project();
    let guard = f.guard();
    let name = os::uuid().unwrap();
    let params = json!({"taskId":"started","idempotencyKey":"interrupted","repo":f.repo,
        "placement":"worktree","managedWorktree":guard,"permissionMode":"plan","consigne":"first"});
    let request = admission::Asked::read(START_MANAGED_WORKTREE, &params)
        .unwrap()
        .unwrap();
    let plan = super::Plan::prepare(&f.repo, guard, Arc::default()).unwrap();
    f.daemon
        .state
        .lock()
        .unwrap()
        .starts
        .admit(&request, "started", &name)
        .unwrap();
    let runs = f.daemon.data.join(&name);
    fs::create_dir(&runs).unwrap();
    let mut started = false;
    let (folder, _, _) = plan.create("started", &name, 19, &mut started).unwrap();
    assert!(started);
    fs::write(folder.join("local"), "keep").unwrap();
    // Simulate process loss before the first session record could be saved.
    assert!(!runs.join(PLACING).exists());
    f.reload();
    let call = |method, params: &Value| f.daemon.request(method, params, &f.writer);
    let status = call(
        "harness_start_admission",
        &json!({"idempotencyKey":"interrupted"}),
    )
    .unwrap();
    assert_eq!(status["state"], "interrupted");
    assert_eq!(status["turnStarted"], false);
    assert!(
        call(START_MANAGED_WORKTREE, &params)
            .unwrap_err()
            .contains("admitted")
    );
    assert_eq!(fs::read(folder.join("local")).unwrap(), b"keep");
    assert_eq!(fs::read_dir(folder.parent().unwrap()).unwrap().count(), 1);
}

#[test]
fn managed_worktree_refuses_an_unavailable_blob_and_the_restoration_limit() {
    let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let f = Fixture::project();
    let _folder = f.checkout();
    let output = crate::changes::git(&f.repo)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .args(["rev-parse", "HEAD:src/file"])
        .output()
        .unwrap();
    let id = std::str::from_utf8(&output.stdout).unwrap().trim();
    let blob = f.repo.join(".git/objects").join(&id[..2]).join(&id[2..]);
    let saved = f._tmp.path().join("blob");
    fs::rename(&blob, &saved).unwrap();
    f.blocked("unavailable");
    fs::rename(saved, &blob).unwrap();
    assert_eq!(f.report()["status"], "verified");
    File::create(f.repo.join("large"))
        .unwrap()
        .set_len((16 << 20) + 1)
        .unwrap();
    f.git(&["add", "large"]);
    f.git(&["commit", "-qm", "large"]);
    assert_eq!(f.probe()["managedWorktreeBlocked"], "tooLarge");
    // A later commit in the project does not replace the detached copy's base.
    assert_eq!(f.report()["status"], "verified");
}
