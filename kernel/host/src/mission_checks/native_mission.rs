//! Offline acceptance from plan_tasks to the confirmed project image. The
//! worker and reviewer decisions are scripted. Git, RPC, journal, processes,
//! cgroup stop receipts and approved check execution use the Linux host.
use super::*;
use crate::{rpc::dispatch, HarnessHost};
use orcharness_kernel_core::engine::{EngineStep, ScriptedEngine};
use orcharness_kernel_core::flags::{write_file, Flag};
use orcharness_kernel_core::harness::*;
use orcharness_kernel_core::permissions::PermissionMode;
use orcharness_kernel_sandbox::mission_scope::{MissionScope, MissionScopeId};
use orcharness_kernel_store::journal::Journal;
use serde_json::{json, Value};
use std::os::unix::process::ExitStatusExt;
use std::sync::{Arc, Mutex, Weak};

const OWNER: &str = "desk-native-mission";

// Only paths cross a host restart. The parent owns all three temporary
// directories and the delegation even when the child is killed.
#[derive(Clone, Serialize, Deserialize)]
struct Paths {
    repo: PathBuf,
    scratch: PathBuf,
    group: PathBuf,
    data: PathBuf,
}

impl Paths {
    fn new(fixture: &Fixture, group: &DelegatedFixture, data: PathBuf) -> Self {
        fs::create_dir(&data).unwrap();
        write_file(&data, Flag::Missions, Some(true)).unwrap();
        write_file(&data, Flag::PythonEnv, Some(false)).unwrap();
        Self {
            repo: fixture.repo.path().into(),
            scratch: fixture.scratch.path().into(),
            group: group.path.clone(),
            data,
        }
    }
}

struct Native {
    host: Mutex<Weak<Harness>>,
    paths: Paths,
    interrupt_after_report: bool,
    review_stops: Mutex<BTreeMap<String, String>>,
    started: Mutex<Option<Instant>>,
}

impl std::fmt::Debug for Native {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        out.write_str("scripted Linux mission")
    }
}

// The manual worker source is deliberately unreachable from an approved mission.
impl WorkerSource for Native {
    fn home_engine(&self) -> String {
        "scripted".into()
    }
    fn account(&self, _: &str) -> Result<Option<String>, String> {
        Ok(None)
    }
    fn start(&self, _: Task, _: WorkerStart) -> Result<(), String> {
        panic!("manual start")
    }
    fn state(&self, _: &str) -> WorkerState {
        unreachable!()
    }
    fn stop(&self, _: &str) {
        panic!("manual stop")
    }
}

impl Native {
    fn new(paths: Paths, interrupt_after_report: bool) -> Arc<Self> {
        Arc::new(Self {
            paths,
            interrupt_after_report,
            host: Mutex::default(),
            review_stops: Mutex::default(),
            started: Mutex::default(),
        })
    }

    fn check(&self, request: &MissionCheckRequest) -> Result<Vec<MissionCheck>, String> {
        run_checks(
            request,
            &self.paths.repo.join(".git"),
            &self.paths.scratch,
            &self.paths.group,
        )
    }
}

impl MissionExecutor for Native {
    fn certify(&self, plan: &Value) -> Result<MissionBudgetPolicy, String> {
        assert_eq!(plan["permissionMode"], "auto");
        assert_eq!(plan["tasks"].as_array().unwrap().len(), 1);
        assert_eq!(plan["tasks"][0]["engine"], "scripted");
        Ok(MissionBudgetPolicy::Estimated {
            maximum_overrun_micro_dollars: None,
        })
    }

    fn verification_policy(&self, repo: &Path) -> Result<MissionVerificationPolicy, String> {
        assert_eq!(repo, self.paths.repo);
        Ok(MissionVerificationPolicy {
            checks: [(
                "result".into(),
                shell("test ! -e .git && grep -Fxq accepted result.txt"),
            )]
            .into(),
            review_models: [("scripted".into(), "offline".into())].into(),
            ..Default::default()
        })
    }

    fn ceiling(&self, _: &Value, _: &Value) -> Result<MissionAmounts, String> {
        Ok(MissionAmounts {
            tokens: 100,
            micro_dollars: 10,
            active_seconds: 90,
        })
    }

    fn prepare(&self, attempt: &MissionAttempt) -> Result<String, String> {
        let name = &attempt.task_id;
        let scope = MissionScope::create(&self.paths.group, name).map_err(|e| e.to_string())?;
        scope.probe_atomic_launch().map_err(|e| e.to_string())?;
        fs::write(
            self.paths.group.join(name).join("cgroup.subtree_control"),
            "+memory +pids",
        )
        .map_err(|e| e.to_string())?;
        let identity = scope.id().unwrap();
        Ok(format!("{name}:{}:{}", identity.device, identity.inode))
    }

    fn launch(&self, attempt: &MissionAttempt, definition: &Value) -> Result<(), String> {
        assert_eq!(definition["id"], "first");
        assert!(self
            .started
            .lock()
            .unwrap()
            .replace(Instant::now())
            .is_none());
        let harness = self.host.lock().unwrap().upgrade().unwrap();
        let mut task = harness
            .create_task_with(
                &self.paths.repo,
                &attempt.task_id,
                &attempt.base,
                PermissionMode::Auto,
                None,
            )
            .map_err(|e| e.to_string())?;
        let command_spec = shell("printf 'accepted\\n' > result.txt");
        let deadline = Instant::now() + Duration::from_secs(command_spec.timeout_seconds);
        let bwrap = containment::trusted_bwrap().unwrap();
        let (mut command, filter) =
            containment::offline_command(bwrap, &command_spec, deadline).unwrap();
        command
            .arg("--bind")
            .arg(&task.worktree.path)
            .args(["/work", "--chdir", "/work", "--remount-ro", "/", "--"])
            .args(&command_spec.argv);
        let (status, _) = containment::run_scoped(
            command,
            &filter,
            &self.paths.group.join(&attempt.task_id),
            &command_spec,
            deadline,
            None,
            None,
        )
        .map_err(|e| e.to_string())?;
        assert!(status.success());
        let name = harness.mission_report_tool(&task.id).unwrap().unwrap().name;
        let mut worker = ScriptedEngine::new(vec![EngineStep::UseTool {
            id: "declare".into(),
            name,
            input: json!({"outcome":"succeeded","summary":"One result",
                "changed_files":["result.txt"],"problems":[]}),
        }]);
        let turn = harness
            .run_turn(&mut task, "Write one result", &mut worker)
            .map_err(|e| e.to_string())?;
        assert_eq!(turn.executed, 1);
        assert_eq!(turn.denied, 0);
        if self.interrupt_after_report {
            // Only the child waits here. EOF also stops it if its parent exits.
            fs::write(self.paths.scratch.join("reported"), b"").unwrap();
            let _ = std::io::Read::read(&mut std::io::stdin(), &mut [0]);
            panic!("the child must be killed before returning from launch");
        }
        harness.close_task(task).map_err(|e| e.to_string())
    }

    fn poll(&self, _: &MissionAttempt) -> MissionReport {
        MissionReport::Unknown
    }
    fn continue_attempt(&self, _: &MissionAttempt, _: &MissionContinuation) -> Result<(), String> {
        Err("the single scripted turn cannot continue".into())
    }
    fn active_ms(&self, _: &MissionAttempt) -> Option<u64> {
        self.started
            .lock()
            .unwrap()
            .map(|t| t.elapsed().as_millis() as u64)
    }
    fn stop(&self, attempt: &MissionAttempt) -> Result<MissionStopProof, String> {
        let mut parts = attempt.domain.split(':');
        assert_eq!(parts.next(), Some(attempt.task_id.as_str()));
        let id = MissionScopeId {
            device: parts.next().unwrap().parse().unwrap(),
            inode: parts.next().unwrap().parse().unwrap(),
        };
        assert!(parts.next().is_none());
        let scope = MissionScope::reopen(&self.paths.group, &attempt.task_id, id)
            .map_err(|e| e.to_string())?;
        let sealed = scope
            .seal_and_stop(Duration::from_secs(2))
            .map_err(|e| e.to_string())?;
        let domain = format!("{}:{}:{}", attempt.task_id, sealed.device, sealed.inode);
        Ok(MissionStopProof {
            receipt: format!("sealed:{domain}"),
            domain,
        })
    }
    fn freeze(&self, attempt: &MissionAttempt) -> Result<MissionCheckpoint, String> {
        assert!(!self.paths.group.join(&attempt.task_id).exists());
        let worker = orcharness_kernel_git::Worktree::reopen(
            &self.paths.repo,
            &self.paths.data.join("worktrees").join(&attempt.task_id),
            &attempt.task_id,
            &attempt.base,
        )
        .map_err(|e| e.to_string())?;
        let commit = worker
            .freeze_now("frozen", &self.paths.scratch)
            .map_err(|e| e.to_string())?;
        Ok(MissionCheckpoint {
            base: attempt.base.clone(),
            commit,
            changed_paths: vec![],
        })
    }
    fn run_checks(
        &self,
        _: &MissionAttempt,
        request: &MissionCheckRequest,
    ) -> Result<Vec<MissionCheck>, String> {
        assert_eq!(request.definitions.keys().collect::<Vec<_>>(), ["result"]);
        self.check(request)
    }
    fn review(
        &self,
        _: &MissionAttempt,
        request: &MissionReviewRequest,
    ) -> Result<MissionReviewPoll, String> {
        assert_eq!(request.reviewer.provider, "scripted");
        assert_eq!(
            request.objectives[0].done_when,
            "result.txt contains accepted"
        );
        assert_eq!(request.diff.changed_paths, ["result.txt"]);
        assert_eq!(request.checks.len(), 1);
        assert!(request.checks[0].passed);
        let reviewer = MissionCheckRequest {
            binding: request.binding.clone(),
            definitions: [(
                "read".into(),
                shell("test ! -e .git && grep -Fxq accepted result.txt && ! touch changed"),
            )]
            .into(),
        };
        let proof = self.check(&reviewer)?.remove(0);
        assert!(proof.passed);
        self.review_stops
            .lock()
            .unwrap()
            .insert(request.binding.operation_id.clone(), proof.stop_receipt);
        Ok(MissionReviewPoll::Active {
            binding: request.binding.clone(),
            reviewer: request.reviewer.clone(),
            session: format!("independent-{}", request.binding.operation_id),
            progress: 1,
            submission: Some(Box::new(EngineStep::UseTool {
                id: "vote".into(),
                name: request.verdict_tool().name,
                input: json!({"verdict":"pass","findings":[]}),
            })),
        })
    }
    fn stop_review(&self, binding: &MissionEvidenceBinding) -> Result<String, String> {
        self.review_stops
            .lock()
            .unwrap()
            .get(&binding.operation_id)
            .cloned()
            .ok_or("missing stop proof".into())
    }
    fn stage_candidate(
        &self,
        _: &MissionAttempt,
        parent: &str,
        checkpoint: &MissionCheckpoint,
        tree: &str,
    ) -> Result<String, String> {
        assert_eq!(parent, checkpoint.base);
        assert_eq!(
            git(
                &self.paths.repo,
                &["rev-parse", &format!("{}^{{tree}}", checkpoint.commit)]
            ),
            tree
        );
        Ok(checkpoint.commit.clone())
    }
    fn usage(&self, attempt: &MissionAttempt) -> Option<(String, MissionAmounts)> {
        Some((
            format!("used-{}", attempt.task_id),
            MissionAmounts {
                tokens: 0,
                micro_dollars: 0,
                active_seconds: self.active_ms(attempt)?.div_ceil(1000),
            },
        ))
    }
}

#[test]
#[ignore = "requires a delegated Linux cgroup and unprivileged bubblewrap"]
fn native_approved_mission_reaches_the_project_only_after_confirmation() {
    let dir = tempfile::tempdir().unwrap();
    let fixture = Fixture::new("sha1");
    let group = delegated_fixture();
    let paths = Paths::new(&fixture, &group, dir.path().join("data"));
    drive(Native::new(paths, false));
    assert_eq!(
        git(fixture.repo.path(), &["rev-parse", "HEAD"]),
        fixture.checkpoint
    );
    group.assert_empty();
}

fn drive(executor: Arc<Native>) {
    let host =
        HarnessHost::open_with_mission_executor(executor.paths.data.clone(), executor.clone());
    let harness = &host.ready_ref().unwrap().harness;
    *executor.host.lock().unwrap() = Arc::downgrade(harness);
    let repo = &executor.paths.repo;
    let mut coordinator = harness
        .create_task_with(repo, OWNER, "HEAD", PermissionMode::Auto, None)
        .unwrap();
    assert!(coordinator.set_workers(executor.clone()));
    let mut plan = ScriptedEngine::new(vec![EngineStep::UseTool {
        name: "plan_tasks".into(),
        id: "first-plan".into(),
        input: json!({
            "tasks":[{"id":"first","title":"Result","prompt":"Write one result","engine":"scripted",
            "done_when":"result.txt contains accepted","touches":["result.txt"],"checks":["result"]}],
            "budget":{"tokens":200,"microDollars":20,"activeSeconds":120},"final_checks":["result"]
        }),
    }]);
    let turn = harness
        .run_turn(&mut coordinator, "One result", &mut plan)
        .unwrap();
    assert_eq!(turn.executed, 1);
    let draft = dispatch(&host, "harness_mission_state", json!({"taskId":OWNER})).unwrap();
    assert_eq!(draft["state"], "awaiting_approval");
    assert!(executor.started.lock().unwrap().is_none());
    let decision = |action: &str, confirmation: Value| {
        dispatch(&host,"harness_mission_decide",json!({
        "taskId":OWNER,"decision":{"operator":"script","action":action,"revision":draft["revision"],
        "idempotencyKey":action,"confirmation":confirmation}
    })).unwrap()
    };
    assert_eq!(decision("approve", Value::Null)["approved"], true);
    let verified = wait_for_verification(&host);
    let trial = &verified["execution"]["trials"][0];
    assert!(trial["proof"]["receipt"]
        .as_str()
        .unwrap()
        .starts_with("sealed:mission-"));
    assert_eq!(trial["verification"]["review"]["verdict"], "pass");
    assert_eq!(
        verified["execution"]["integrated"]["first"]["finalReview"]["verdict"],
        "pass"
    );
    assert_eq!(verified["execution"]["ledger"]["reservations"], json!({}));
    assert_eq!(executor.review_stops.lock().unwrap().len(), 2);
    assert!(!repo.join("result.txt").exists());
    let preview = decision("prepare_apply", Value::Null);
    let confirmation = preview["application"]["previewDigest"].clone();
    assert!(!repo.join("result.txt").exists());
    let applied = decision("apply", confirmation.clone());
    assert_eq!(applied["state"], "applied");
    assert_eq!(decision("apply", confirmation), applied);
    assert_eq!(
        fs::read_to_string(repo.join("result.txt")).unwrap(),
        "accepted\n"
    );
    assert_eq!(
        fs::read_to_string(repo.join("src/exported.txt")).unwrap(),
        "mutable checkout\n"
    );
    harness.close_task(coordinator).unwrap();
}

fn wait_for_verification(host: &HarnessHost) -> Value {
    let end = Instant::now() + Duration::from_secs(20);
    loop {
        let view = dispatch(host, "harness_mission_state", json!({"taskId":OWNER})).unwrap();
        if view["state"] != "running" {
            assert_eq!(view["state"], "verified", "{}", view["execution"]["trials"]);
            return view;
        }
        assert!(
            Instant::now() < end,
            "host did not advance an approved revision: {}",
            view["execution"]["trials"]
        );
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
#[ignore = "requires a delegated Linux cgroup and unprivileged bubblewrap"]
fn native_report_survives_the_loss_of_the_entire_host() {
    const CHILD: &str = "ORCHARNESS_TEST_INTERRUPTED_MISSION";
    if let Ok(paths) = std::env::var(CHILD) {
        drive(Native::new(serde_json::from_str(&paths).unwrap(), true));
        panic!("host reached application before the interruption");
    }

    let dir = tempfile::tempdir().unwrap();
    let fixture = Fixture::new("sha1");
    let group = delegated_fixture();
    let paths = Paths::new(&fixture, &group, dir.path().join("data"));
    let started = Instant::now();
    let mut child = Command::new(std::env::current_exe().unwrap())
        .args([
            "--ignored",
            "--exact",
            std::thread::current().name().unwrap(),
        ])
        .env(CHILD, serde_json::to_string(&paths).unwrap())
        .stdin(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let marker = paths.scratch.join("reported");
    while !marker.exists() && started.elapsed() < Duration::from_secs(20) {
        assert_eq!(
            child.try_wait().unwrap(),
            None,
            "host exited without a report"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    child.kill().unwrap();
    assert_eq!(child.wait().unwrap().signal(), Some(libc::SIGKILL));
    assert!(marker.exists(), "host failed to record the report");

    // Nothing from the first process remains in memory. Confirm the precise
    // cut before letting a second host start its first reconciliation.
    let journal = Journal::open_query_only(paths.data.join("journal.sqlite3")).unwrap();
    let launches = journal
        .task_kinds(&[OWNER], &["mission.execution"])
        .unwrap();
    let trial = &launches.last().unwrap().payload["trials"][0];
    assert_eq!(trial["phase"], "launched");
    assert!(trial["checkpoint"].is_null());
    let id = trial["attempt"]["taskId"].as_str().unwrap();
    assert!(paths.group.join(id).is_dir());
    let reports = journal
        .task_kinds(&[id], &["mission.worker_report"])
        .unwrap();
    assert_eq!(reports.len(), 1);
    assert!(reports[0].seq > launches.last().unwrap().seq);
    drop(journal);

    // Bound the entire fixture from process startup, including the outage.
    // A second launch would also fail the executor's single-start assertion.
    let executor = Native::new(paths.clone(), false);
    *executor.started.lock().unwrap() = Some(started);
    let host = HarnessHost::open_with_mission_executor(paths.data, executor.clone());
    let verified = wait_for_verification(&host);
    let trials = verified["execution"]["trials"].as_array().unwrap();
    assert_eq!(trials.len(), 1);
    assert_eq!(trials[0]["attempt"], trial["attempt"]);
    assert_eq!(trials[0]["phase"], "integrated");
    assert_eq!(trials[0]["proof"]["domain"], trial["attempt"]["domain"]);
    assert_eq!(trials[0]["report_seq"], reports[0].seq);
    assert_eq!(executor.review_stops.lock().unwrap().len(), 2);
    assert_eq!(verified["execution"]["ledger"]["reservations"], json!({}));
    assert!(!paths.repo.join("result.txt").exists());
    group.assert_empty();
}
