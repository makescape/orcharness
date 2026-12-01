//! `--workers` (benchmark enablement, DEV-ESC-71): the coordinating task of `run`,
//! `usecase` and `bench` gets `spawn_task`, `plan_tasks`, `wait` and `result`. The app
//! runs a worker as a session of its host; here each worker is a plain task of the
//! same harness, run on a thread of its own with the coordinator's engine, model,
//! effort and account. Its cards go to the same approver as the coordinator's (the
//! terminal, or `--yes`). After its first turn a worker waits, idle, until the command
//! stops it; the command ends only once every worker's task is closed.
use crate::cli::Options;
use crate::engines::{connect_engine_with, mask_api_key, EngineKind};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::thread::JoinHandle;
use std::time::Duration;
use termorcharness::engine::Engine;
use termorcharness::harness::{WorkerSource, WorkerStart, WorkerState};
use termorcharness::kernel::Interrupter;
use termorcharness::{Harness, Task};

/// The registry id of an engine of `--workers`: its workers run on it, and on it only,
/// so that a benchmark arm never mixes providers.
fn engine_id(kind: EngineKind) -> Result<&'static str, String> {
    match kind {
        EngineKind::Termorcharness => Ok("codex"),
        EngineKind::TermorcharnessClaude => Ok("claude"),
        _ => Err("--workers ne sert qu'avec codex@termorcharness ou claude@termorcharness".into()),
    }
}

/// What the coordinator's `spawn_task` may name: its own engine.
pub fn engines(kind: EngineKind) -> Result<&'static [&'static str], String> {
    Ok(match engine_id(kind)? {
        "codex" => &["codex"],
        _ => &["claude"],
    })
}

/// One worker's thread: its first turn, then idle until stopped.
struct Run {
    state: Arc<Mutex<WorkerState>>,
    interrupter: Interrupter,
    /// Ends its running turn: a stopped worker does not run its cell again.
    control: termorcharness::harness::TurnControl,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

/// Connects the engine of a worker's task: the command's engine, its notes as extra
/// instructions; a scripted one in the tests.
type Connect =
    fn(&Options, EngineKind, String, &Harness, &mut Task) -> Result<Box<dyn Engine>, String>;

fn connect_worker(
    options: &Options,
    kind: EngineKind,
    notes: String,
    harness: &Harness,
    task: &mut Task,
) -> Result<Box<dyn Engine>, String> {
    mask_api_key(options, kind, harness, task)?;
    connect_engine_with(options, kind, Some(notes), false, Some((harness, task)))
}

pub struct CliWorkers {
    options: Options,
    kind: EngineKind,
    harness: Weak<Harness>,
    runs: Mutex<HashMap<String, Run>>,
    connect: Connect,
}

impl CliWorkers {
    fn runs(&self) -> std::sync::MutexGuard<'_, HashMap<String, Run>> {
        self.runs.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// Model and effort of this command: a worker never runs on another one.
    fn pinned(&self) -> (Option<&str>, Option<&str>) {
        match self.kind {
            EngineKind::TermorcharnessClaude => (
                self.options.claude_model.as_deref(),
                self.options.claude_effort.as_deref(),
            ),
            _ => (
                self.options.model.as_deref(),
                self.options.effort.as_deref(),
            ),
        }
    }

    /// When the coordinator's run failed before its id could be read back: every worker
    /// is stopped and waited for, without a journal entry under the coordinator.
    pub fn abandon(&self) {
        let ids: Vec<String> = self.runs().keys().cloned().collect();
        for id in ids {
            self.stop(&id);
        }
        self.join();
    }

    /// Waits for every worker's thread: each closes its task before it ends.
    fn join(&self) {
        let threads: Vec<JoinHandle<()>> = self
            .runs()
            .values_mut()
            .filter_map(|run| run.thread.take())
            .collect();
        for thread in threads {
            let _ = thread.join();
        }
    }
}

fn set(state: &Mutex<WorkerState>, value: WorkerState) {
    *state.lock().unwrap_or_else(|p| p.into_inner()) = value;
}

impl WorkerSource for CliWorkers {
    fn home_engine(&self) -> String {
        engine_id(self.kind).unwrap_or_default().to_owned()
    }

    fn engines(&self) -> Vec<String> {
        vec![self.home_engine()]
    }

    /// The command's account: the CLI journals none for a default one.
    fn account(&self, _engine: &str) -> Result<Option<String>, String> {
        if !self.kind.is_claude() {
            return Ok(None);
        }
        let account = self.options.claude_account()?;
        Ok((!account.is_default()).then(|| account.to_string()))
    }

    fn start(&self, mut task: Task, start: WorkerStart) -> Result<(), String> {
        if start.engine != self.home_engine() {
            return Err(format!(
                "moteur {} refusé : les travailleurs de cette commande tournent sur {}",
                start.engine,
                self.home_engine()
            ));
        }
        // A declared agent or the model may name a model or an effort: the arm under
        // measure keeps the command's own.
        let (model, effort) = self.pinned();
        if start.choice.model.is_some() && start.choice.model.as_deref() != model {
            return Err("cette commande fixe le modèle des travailleurs : omets `model`".into());
        }
        if start.choice.effort.is_some() && start.choice.effort.as_deref() != effort {
            return Err("cette commande fixe l'effort des travailleurs".into());
        }
        if start.choice.fast.is_some() {
            return Err("cette commande ne lance pas de travailleur en mode rapide".into());
        }
        let harness = self.harness.upgrade().ok_or("harness fermé")?;
        let state = Arc::new(Mutex::new(WorkerState::Working));
        let stop = Arc::new(AtomicBool::new(false));
        let interrupter = task.interrupter();
        let control = task.turn_control();
        let task_id = task.id.clone();
        let options = self.options.clone();
        let (kind, connect) = (self.kind, self.connect);
        // Known before its thread runs: `wait` may ask at once.
        self.runs().insert(
            task_id.clone(),
            Run {
                state: Arc::clone(&state),
                interrupter,
                control,
                stop: Arc::clone(&stop),
                thread: None,
            },
        );
        let spawned = std::thread::Builder::new()
            .name(format!("worker-{task_id}"))
            .spawn(move || {
                let engine = connect(&options, kind, start.notes, &harness, &mut task);
                match engine {
                    Ok(mut engine) => {
                        // A failed turn is journaled with the worker's task: `wait` reads it there.
                        let _ = harness.run_turn(&mut task, &start.prompt, engine.as_mut());
                        set(&state, WorkerState::Idle);
                        while !stop.load(Ordering::SeqCst) {
                            std::thread::sleep(Duration::from_millis(50));
                        }
                        drop(engine);
                        let _ = harness.close_task(task);
                        set(&state, WorkerState::Closed);
                    }
                    Err(error) => {
                        let _ = harness.close_task(task);
                        set(&state, WorkerState::Failed(error));
                    }
                }
            });
        match spawned {
            Ok(thread) => {
                if let Some(run) = self.runs().get_mut(&task_id) {
                    run.thread = Some(thread);
                }
            }
            Err(error) => {
                self.runs().remove(&task_id);
                return Err(format!("fil du travailleur : {error}"));
            }
        }
        Ok(())
    }

    fn state(&self, task_id: &str) -> WorkerState {
        self.runs().get(task_id).map_or(WorkerState::Closed, |run| {
            run.state.lock().unwrap_or_else(|p| p.into_inner()).clone()
        })
    }

    /// Its turn ended where it stands and its running cell interrupted; its task
    /// closes once the turn is over.
    fn stop(&self, task_id: &str) {
        if let Some(run) = self.runs().get(task_id) {
            run.control
                .stop("la session qui a lancé ce travailleur a été arrêtée");
            run.interrupter.interrupt();
            run.stop.store(true, Ordering::SeqCst);
        }
    }
}

/// With `--workers`, `task` coordinates: refused when it cannot (no worktree of a git
/// repository, or a worker itself, `Task::can_run_workers`). `None` without the option.
pub fn attach(
    options: &Options,
    harness: &Arc<Harness>,
    task: &mut Task,
    kind: EngineKind,
) -> Result<Option<Arc<CliWorkers>>, String> {
    attach_with(options, harness, task, kind, connect_worker)
}

fn attach_with(
    options: &Options,
    harness: &Arc<Harness>,
    task: &mut Task,
    kind: EngineKind,
    connect: Connect,
) -> Result<Option<Arc<CliWorkers>>, String> {
    if !options.workers {
        return Ok(None);
    }
    let source = Arc::new(CliWorkers {
        options: options.clone(),
        kind,
        harness: Arc::downgrade(harness),
        runs: Mutex::default(),
        connect,
    });
    engine_id(kind)?;
    if !task.set_workers(source.clone()) {
        return Err(
            "--workers : cette tâche ne peut pas lancer de travailleurs (pas de worktree d'un dépôt git, ou binaire sans `orchestration`)"
                .into(),
        );
    }
    Ok(Some(source))
}

/// The coordinator `coordinator` is done: its workers still open are stopped (journaled
/// `worker.stopped`) and the command waits for each one's task to close.
pub fn finish(harness: &Harness, coordinator: &str, source: &CliWorkers) -> Result<(), String> {
    let stopped = harness.stop_workers(coordinator, source, "fin de la commande");
    source.join();
    stopped.map(drop).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn workers_need_a_worktree_and_an_termorcharness_engine() {
        let options = Options {
            workers: true,
            ..Options::default()
        };
        assert!(options
            .check_workers(&[EngineKind::Termorcharness, EngineKind::TermorcharnessClaude])
            .is_ok());
        assert!(options
            .check_workers(&[EngineKind::Termorcharness, EngineKind::Codex])
            .is_err());
        assert!(Options::default()
            .check_workers(&[EngineKind::Codex])
            .is_ok());
        assert_eq!(
            options.run_options(),
            json!({ "workers": true }).as_object().unwrap().clone()
        );
        assert!(Options::default().run_options().is_empty());
        assert!(engines(EngineKind::Claude).is_err());
        assert_eq!(
            engines(EngineKind::TermorcharnessClaude).unwrap(),
            ["claude"]
        );
    }

    /// The coordinator's tools exist with the `orchestration` feature only.
    #[cfg(feature = "orchestration")]
    mod coordinator {
        use super::super::*;
        use serde_json::{json, Value};
        use std::path::Path;
        use std::process::Command;
        use termorcharness::engine::{EngineStep, ScriptedEngine};
        use termorcharness::permissions::{PermissionMode, Scope};

        fn git(dir: &Path, args: &[&str]) -> String {
            let output = Command::new("git")
                .args([
                    "-c",
                    "commit.gpgSign=false",
                    "-c",
                    "core.hooksPath=/dev/null",
                ])
                .arg("-C")
                .arg(dir)
                .args(args)
                .env("GIT_AUTHOR_NAME", "t")
                .env("GIT_AUTHOR_EMAIL", "t@t")
                .env("GIT_COMMITTER_NAME", "t")
                .env("GIT_COMMITTER_EMAIL", "t@t")
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
            String::from_utf8(output.stdout).unwrap()
        }

        fn tool(id: &str, name: &str, input: Value) -> EngineStep {
            EngineStep::UseTool {
                id: id.into(),
                name: name.into(),
                input,
            }
        }

        /// Every worker of the tests writes one file, then reports.
        fn scripted_worker(
            _: &Options,
            _: EngineKind,
            notes: String,
            _: &Harness,
            _: &mut Task,
        ) -> Result<Box<dyn Engine>, String> {
            assert!(notes.contains("You are a worker"), "{notes}");
            Ok(Box::new(ScriptedEngine::new(vec![
                tool(
                    "w-cell",
                    "run_code",
                    json!({ "code": "termorcharness.write_file('part.txt', 'fait\\n')" }),
                ),
                EngineStep::Say {
                    text: "Rapport : part.txt écrit.".into(),
                },
            ])))
        }

        fn events(harness: &Harness, task: &str, kind: &str) -> Vec<Value> {
            harness
                .journal()
                .task_events(task)
                .unwrap()
                .into_iter()
                .filter(|e| e.kind == kind)
                .map(|e| e.payload)
                .collect()
        }

        fn answer(harness: &Harness, task: &str, tool_id: &str) -> String {
            events(harness, task, "tool.result")
                .into_iter()
                .find(|p| p["toolId"] == tool_id)
                .and_then(|p| p["output"].as_str().map(str::to_owned))
                .unwrap_or_else(|| panic!("pas de tool.result pour {tool_id}"))
        }

        fn checkpoint_file(harness: &Harness, repo: &Path, task: &str, path: &str) -> String {
            let checkpoints = events(harness, task, "checkpoint.created");
            let commit = checkpoints.last().unwrap()["commit"].as_str().unwrap();
            git(repo, &["show", &format!("{commit}:{path}")])
        }

        /// `--workers` with `--yes`: the coordinator of `run` starts a worker, which runs as a
        /// plain task of the same harness; a model the command did not choose is refused;
        /// the command ends only once the worker's task is closed.
        #[test]
        fn a_cli_coordinator_runs_a_worker_as_a_task_of_the_same_harness() {
            if termorcharness::sandbox::testing::backend_or_skip().is_none()
                || termorcharness::kernel::find_python().is_none()
            {
                return;
            }
            let dir = tempfile::tempdir().unwrap();
            let repo = dir.path().join("repo");
            std::fs::create_dir_all(&repo).unwrap();
            git(&repo, &["init", "-q", "-b", "main"]);
            std::fs::write(repo.join("a.txt"), "a\n").unwrap();
            git(&repo, &["add", "."]);
            git(&repo, &["commit", "-q", "-m", "init"]);
            let options = Options {
                yes: true,
                grant: Some(Scope::Task),
                workers: true,
                model: Some("gpt-test".into()),
                data: Some(dir.path().join("data")),
                ..Options::default()
            };
            let harness = Arc::new(crate::runs::harness(&options).unwrap());
            let mut task = harness
                .create_task_with(&repo, "coord", "HEAD", PermissionMode::Auto, None)
                .unwrap();
            let source = attach_with(
                &options,
                &harness,
                &mut task,
                EngineKind::Termorcharness,
                scripted_worker,
            )
            .unwrap()
            .expect("--workers attaches a source");
            assert_eq!(source.engines(), ["codex"]);
            let mut coordinator = ScriptedEngine::new(vec![
                tool(
                    "spawn-other",
                    "spawn_task",
                    json!({ "title": "Autre modèle", "prompt": "écrire", "model": "gpt-autre" }),
                ),
                tool(
                    "spawn",
                    "spawn_task",
                    json!({ "title": "Partie", "prompt": "écrire part.txt" }),
                ),
                tool("wait", "wait", json!({})),
                tool("result", "result", json!({ "task": "coord-w2" })),
                EngineStep::Say {
                    text: "Fini.".into(),
                },
            ]);
            harness
                .run_turn(&mut task, "Coordonne", &mut coordinator)
                .unwrap();
            finish(&harness, &task.id, &source).unwrap();

            let created = &events(&harness, "coord", "task.created")[0];
            assert_eq!(created["runOptions"], json!({ "workers": true }));
            assert!(answer(&harness, "coord", "spawn-other").contains("did not start"));
            let spawned = events(&harness, "coord", "worker.spawned");
            assert_eq!(spawned.len(), 2);
            assert_eq!(spawned[1]["engine"], "codex");
            let result = answer(&harness, "coord", "result");
            assert!(result.contains("part.txt"), "{result}");
            // The worker wrote in its own worktree, never in the coordinator's.
            let worker_tree = dir.path().join("data/worktrees/coord-w2");
            assert_eq!(
                std::fs::read_to_string(worker_tree.join("part.txt")).unwrap(),
                "fait\n"
            );
            assert!(!task.worktree.path.join("part.txt").exists());
            // Its task was closed before the command could end.
            assert_eq!(source.state("coord-w2"), WorkerState::Closed);
            assert!(!events(&harness, "coord-w2", "task.closed").is_empty());
            harness.close_task(task).unwrap();
        }

        #[test]
        fn a_cli_plan_combines_disjoint_changes_and_blocks_a_conflicting_join() {
            use termorcharness::sandbox::testing;
            if testing::backend_or_skip().is_none() {
                return;
            }
            if termorcharness::kernel::find_python().is_none() {
                testing::skip("le kernel exige Python 3, introuvable ici");
                return;
            }
            let fixtures = tempfile::tempdir().unwrap();
            if let Err(error) = termorcharness_git::check_merge_tree(fixtures.path()) {
                testing::skip(error.to_string());
                return;
            }

            for (combine, conflict) in [(true, false), (true, true), (false, false)] {
                let dir = tempfile::tempdir_in(fixtures.path()).unwrap();
                let repo = dir.path().join("repo");
                std::fs::create_dir_all(&repo).unwrap();
                git(&repo, &["init", "-q", "-b", "main"]);
                std::fs::write(repo.join("left.txt"), "base\n").unwrap();
                if conflict {
                    std::fs::write(repo.join("conflict"), "").unwrap();
                }
                git(&repo, &["add", "."]);
                git(&repo, &["commit", "-q", "-m", "init"]);
                let options = Options {
                    yes: true,
                    grant: Some(Scope::Task),
                    workers: true,
                    flags: vec!["plan.combine=on".into()],
                    data: Some(dir.path().join("data")),
                    ..Options::default()
                };
                let harness = Arc::new(crate::runs::harness(&options).unwrap());
                let mut task = harness
                    .create_task_with(&repo, "coord", "HEAD", PermissionMode::Auto, None)
                    .unwrap();
                let source = attach_with(
                    &options,
                    &harness,
                    &mut task,
                    EngineKind::Termorcharness,
                    |_, _, _, _, worker| {
                        let code = match worker.id.as_str() {
                            "coord-w1" => "termorcharness.write_file('left.txt', 'left')",
                            "coord-w2" if worker.worktree.path.join("conflict").exists() => {
                                "termorcharness.write_file('left.txt', 'right')"
                            }
                            "coord-w2" => "termorcharness.write_file('right.txt', 'right')",
                            "coord-w3" => concat!(
                                "from pathlib import Path\n",
                                "assert Path('right.txt').is_file(), 'missing predecessor right.txt'\n",
                                "parts = [Path(name).read_text() for name in ('left.txt', 'right.txt')]\n",
                                "assert parts == ['left', 'right'], parts\n",
                                "termorcharness.write_file('checked.txt', '+'.join(parts))"
                            ),
                            other => panic!("unexpected worker {other}"),
                        };
                        Ok(Box::new(ScriptedEngine::new(vec![tool(
                            "write",
                            "run_code",
                            json!({ "code": code }),
                        )])))
                    },
                )
                .unwrap()
                .unwrap();
                let mut coordinator = ScriptedEngine::new(vec![
                    tool(
                        "plan",
                        "plan_tasks",
                        json!({ "tasks": [
                            { "id": "left", "title": "Left", "prompt": "Write the left file" },
                            { "id": "right", "title": "Right", "prompt": "Write the right file" },
                            { "id": "join", "title": "Join", "prompt": "Check both files",
                              "after": ["left", "right"], "combine": combine }
                        ] }),
                    ),
                    tool("wait1", "wait", json!({})),
                    tool("wait2", "wait", json!({})),
                    tool("join-result", "result", json!({ "task": "join" })),
                ]);
                harness
                    .run_turn(&mut task, "Combine the changes", &mut coordinator)
                    .unwrap();
                finish(&harness, &task.id, &source).unwrap();

                let spawns = events(&harness, "coord", "worker.spawned");
                let right_path = if conflict { "left.txt" } else { "right.txt" };
                assert_eq!(
                    checkpoint_file(&harness, &repo, "coord-w1", "left.txt"),
                    "left"
                );
                assert_eq!(
                    checkpoint_file(&harness, &repo, "coord-w2", right_path),
                    "right"
                );
                if conflict {
                    assert_eq!(spawns.len(), 2, "{spawns:?}");
                    let nodes = events(&harness, "coord", "plan.node");
                    let failed: Vec<_> = nodes
                        .iter()
                        .filter(|event| event["node"] == "join")
                        .collect();
                    assert_eq!(failed.len(), 1, "{nodes:?}");
                    assert_eq!(failed[0]["state"], "failed");
                    assert_eq!(failed[0]["conflict"]["paths"], json!(["left.txt"]));
                    assert!(!dir.path().join("data/worktrees/coord-w3").exists());
                } else if combine {
                    assert_eq!(spawns.len(), 3, "{spawns:?}");
                    for (path, content) in [
                        ("left.txt", "left"),
                        ("right.txt", "right"),
                        ("checked.txt", "left+right"),
                    ] {
                        assert_eq!(checkpoint_file(&harness, &repo, "coord-w3", path), content);
                    }
                    assert!(answer(&harness, "coord", "join-result").contains("checked.txt"));
                } else {
                    assert_eq!(spawns.len(), 3, "{spawns:?}");
                    let cells = events(&harness, "coord-w3", "kernel.result");
                    assert_eq!(cells.len(), 1, "{cells:?}");
                    let outcome = &cells[0]["outcome"];
                    assert_eq!(outcome["status"], "error");
                    assert!(
                        outcome["error"]
                            .as_str()
                            .unwrap()
                            .contains("missing predecessor right.txt"),
                        "{outcome}"
                    );
                    let join = dir.path().join("data/worktrees/coord-w3");
                    assert_eq!(
                        std::fs::read_to_string(join.join("left.txt")).unwrap(),
                        "base\n"
                    );
                    assert!(!join.join("right.txt").exists());
                    assert!(!join.join("checked.txt").exists());
                }
                for tree in [&repo, &task.worktree.path] {
                    assert_eq!(
                        std::fs::read_to_string(tree.join("left.txt")).unwrap(),
                        "base\n"
                    );
                    assert!(!tree.join("right.txt").exists());
                    assert!(!tree.join("checked.txt").exists());
                }
                harness.close_task(task).unwrap();
            }
        }
    }
}
