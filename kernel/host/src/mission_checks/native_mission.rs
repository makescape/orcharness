//! Offline acceptance from plan_tasks to the confirmed project image. The
//! worker and reviewer decisions are scripted. Git, RPC, journal, processes,
//! cgroup stop receipts and approved check execution use the Linux host.
use super::*;
use crate::{rpc::dispatch, HarnessHost};
use orcharness_kernel_core::engine::{EngineStep, ScriptedEngine};
use orcharness_kernel_core::flags::{write_file, Flag};
use orcharness_kernel_core::harness::*;
use orcharness_kernel_core::permissions::PermissionMode;
use orcharness_kernel_sandbox::mission_scope::MissionScope;
use serde_json::{json, Value};
use std::sync::{Arc, Mutex, Weak};

const OWNER: &str = "desk-native-mission";

struct Native {
    host: Mutex<Weak<Harness>>,
    fixture: Fixture,
    group: DelegatedFixture,
    worker: Mutex<Option<orcharness_kernel_git::Worktree>>,
    domain: Mutex<Option<MissionScope>>,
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
    fn check(&self, request: &MissionCheckRequest) -> Result<Vec<MissionCheck>, String> {
        run_checks(
            request,
            &self.fixture.repo.path().join(".git"),
            self.fixture.scratch.path(),
            &self.group.path,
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
        assert_eq!(repo, self.fixture.repo.path());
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
        let scope = MissionScope::create(&self.group.path, name).map_err(|e| e.to_string())?;
        scope.probe_atomic_launch().map_err(|e| e.to_string())?;
        fs::write(
            self.group.path.join(name).join("cgroup.subtree_control"),
            "+memory +pids",
        )
        .map_err(|e| e.to_string())?;
        let identity = scope.id().unwrap();
        *self.domain.lock().unwrap() = Some(scope);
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
                self.fixture.repo.path(),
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
            &self.group.path.join(&attempt.task_id),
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
        *self.worker.lock().unwrap() = Some(task.worktree.clone());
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
        let scope = self
            .domain
            .lock()
            .unwrap()
            .take()
            .ok_or("no worker scope")?;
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
        assert!(!self.group.path.join(&attempt.task_id).exists());
        let worker = self
            .worker
            .lock()
            .unwrap()
            .clone()
            .ok_or("no worker checkout")?;
        let commit = worker
            .freeze_now("frozen", self.fixture.scratch.path())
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
                self.fixture.repo.path(),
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
    let data = dir.path().join("data");
    fs::create_dir(&data).unwrap();
    write_file(&data, Flag::Missions, Some(true)).unwrap();
    write_file(&data, Flag::PythonEnv, Some(false)).unwrap();
    let executor = Arc::new(Native {
        fixture: Fixture::new("sha1"),
        group: delegated_fixture(),
        host: Mutex::default(),
        worker: Mutex::default(),
        domain: Mutex::default(),
        review_stops: Mutex::default(),
        started: Mutex::default(),
    });
    let host = HarnessHost::open_with_mission_executor(data, executor.clone());
    let harness = &host.ready_ref().unwrap().harness;
    *executor.host.lock().unwrap() = Arc::downgrade(harness);
    let repo = executor.fixture.repo.path();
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
    let state = || dispatch(&host, "harness_mission_state", json!({"taskId":OWNER})).unwrap();
    let draft = state();
    assert_eq!(draft["state"], "awaiting_approval");
    assert!(executor.started.lock().unwrap().is_none());
    let decision = |action: &str, confirmation: Value| {
        dispatch(&host,"harness_mission_decide",json!({
        "taskId":OWNER,"decision":{"operator":"script","action":action,"revision":draft["revision"],
        "idempotencyKey":action,"confirmation":confirmation}
    })).unwrap()
    };
    assert_eq!(decision("approve", Value::Null)["approved"], true);
    let end = Instant::now() + Duration::from_secs(20);
    let verified = loop {
        let view = state();
        if view["state"] != "running" {
            break view;
        }
        assert!(
            Instant::now() < end,
            "host did not advance an approved revision: {}",
            view["execution"]["trials"]
        );
        std::thread::sleep(Duration::from_millis(20));
    };
    assert_eq!(
        verified["state"], "verified",
        "{}",
        verified["execution"]["trials"]
    );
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
    assert_eq!(
        git(repo, &["rev-parse", "HEAD"]),
        executor.fixture.checkpoint
    );
    executor.group.assert_empty();
    harness.close_task(coordinator).unwrap();
}
