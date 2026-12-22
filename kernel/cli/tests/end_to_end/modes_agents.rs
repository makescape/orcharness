use crate::support::{cell, harness, python, repo, tempdir, Collect};
use orcharness_kernel::engine::{EngineStep, ScriptedEngine, ToolResult};
use orcharness_kernel::permissions::{Decision, PermissionMode, StaticApprover};
use orcharness_kernel::{transcript, Harness};
use serde_json::json;
use std::path::Path;
use std::sync::Arc;

/// A refusing approver: a card in either mode would make the cell fail.
#[test]
fn only_full_access_takes_the_kernel_out_of_the_sandbox_and_neither_mode_asks() {
    if python().is_none() {
        return;
    }
    let dir = tempdir();
    let foreign = tempfile::tempdir().unwrap();
    let secret = foreign.path().join("secret.txt");
    std::fs::write(&secret, "lu").unwrap();
    let host = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let repo = repo(dir.path());
    let harness = harness(
        dir.path(),
        Arc::new(StaticApprover(Decision::Deny {
            reason: "aucune carte attendue".into(),
        })),
        Arc::new(Collect::default()),
    );
    let code = format!(
        "import socket\nout = {{}}\ntry:\n    out['fichier'] = open({secret:?}).read()\nexcept OSError:\n    out['fichier'] = 'refus'\ntry:\n    socket.create_connection(('127.0.0.1', {port}), 2).close()\n    out['reseau'] = 'joint'\nexcept OSError:\n    out['reseau'] = 'refus'\nsorted(out.items())",
        secret = secret.to_string_lossy(),
        port = host.local_addr().unwrap().port(),
    );
    for (id, mode, expected, told) in [
        (
            "mode-auto",
            PermissionMode::Auto,
            "[('fichier', 'refus'), ('reseau', 'refus')]",
            // Without the host's proxy here; on macOS a kernel still has its own servers.
            match cfg!(target_os = "macos") {
                true => "The kernel is isolated and cannot read the user's home directory. No connection leaves this machine.",
                false => "The kernel is isolated. The sandbox blocks direct network connections from `run_code`, including SSH and Docker, remote or through the local daemon's socket",
            },
        ),
        (
            "mode-full",
            PermissionMode::Full,
            "[('fichier', 'lu'), ('reseau', 'joint')]",
            "The kernel runs outside the sandbox with the user's account. The harness imposes no direct network restriction on `run_code`.",
        ),
    ] {
        let mut task = harness
            .create_task_with(&repo, id, "HEAD", mode, None)
            .unwrap();
        assert_eq!(cell(&harness, &mut task, &code)["value"], expected, "{id}");
        // DEV-ESC-101: the engine is told what the cell just met, first in the task's context.
        let context = task
            .project_context(orcharness_kernel::harness::RulesFor::Codex)
            .unwrap();
        assert!(context.starts_with(told), "{id}: {context}");
        let events = harness.journal().task_events(id).unwrap();
        let created = events.iter().find(|e| e.kind == "task.created").unwrap();
        assert_eq!(created.payload["sandbox"].is_null(), !mode.sandboxed());
        assert!(!events.iter().any(|e| e.kind == "permission.card"), "{id}");
        harness.close_task(task).unwrap();
    }
}

#[test]
fn plan_mode_cannot_change_the_worktree_whatever_the_cell_tries() {
    if python().is_none() || orcharness_kernel::sandbox::backend().is_none() {
        return;
    }
    let dir = tempdir();
    let repo = repo(dir.path());
    let sink = Arc::new(Collect::default());
    let harness = harness(dir.path(), Arc::new(StaticApprover(Decision::Allow)), sink);
    let mut task = harness
        .create_task_with(&repo, "plan-1", "HEAD", PermissionMode::Plan, None)
        .unwrap();
    let path = task.worktree.path.join("written.txt");
    let cell_code = "import os\nprint(sorted(os.listdir('.'))[:1] != [])\n\
try:\n    open('written.txt', 'w').write('x')\n    print('open-ok')\nexcept OSError:\n    print('open-refused')\n\
try:\n    orcharness.write_file('written.txt', 'x')\n    print('host-ok')\nexcept Exception:\n    print('host-refused')";
    cell(&harness, &mut task, cell_code);
    let printed = |harness: &Harness| -> String {
        let events = harness.journal().task_events("plan-1").unwrap();
        let output = events.iter().filter(|e| e.kind == "kernel.output");
        output
            .map(|e| e.payload["text"].as_str().unwrap_or("").to_owned())
            .collect()
    };
    let stdout = printed(&harness);
    assert!(
        stdout.starts_with("True"),
        "the worktree stays readable: {stdout}"
    );
    assert!(stdout.contains("open-refused"), "{stdout}");
    assert!(stdout.contains("host-refused"), "{stdout}");
    assert!(!path.exists());

    // Leaving Plan restarts the kernel, which can write again.
    harness.set_mode(&mut task, PermissionMode::Auto).unwrap();
    cell(
        &harness,
        &mut task,
        "open('written.txt', 'w').write('x')\nprint('done')",
    );
    assert!(printed(&harness).contains("done"));
    assert!(path.exists());
    harness.close_task(task).unwrap();
}

/// Plays `cells`, then says what the last one printed; told « Meurs », its process
/// dies before anything (DEV-ESC-100).
struct AgentEngine {
    cells: Vec<String>,
    said: Option<String>,
    dead: bool,
}

impl orcharness_kernel::engine::Engine for AgentEngine {
    fn name(&self) -> &str {
        "agent"
    }

    fn start_turn(&mut self, consigne: &str) -> Result<(), orcharness_kernel::engine::EngineError> {
        self.dead = consigne == "Meurs";
        Ok(())
    }

    fn exited(&mut self) -> Option<orcharness_kernel::engine::EngineExit> {
        self.dead.then(|| orcharness_kernel::engine::EngineExit {
            signal: Some(9),
            reason: Some("fin de flux".into()),
            ..Default::default()
        })
    }

    fn next(
        &mut self,
        last: Option<ToolResult>,
    ) -> Result<EngineStep, orcharness_kernel::engine::EngineError> {
        if self.dead {
            return Err(orcharness_kernel::engine::EngineError(
                "agent arrêté : fin de flux".into(),
            ));
        }
        if let Some(ToolResult::Completed { output, .. }) = last {
            self.said = Some(
                output["stdout"]
                    .as_str()
                    .unwrap_or_default()
                    .trim()
                    .to_owned(),
            );
        }
        if !self.cells.is_empty() {
            return Ok(EngineStep::UseTool {
                id: "c".into(),
                name: "run_code".into(),
                input: json!({ "code": self.cells.remove(0) }),
            });
        }
        Ok(match self.said.take() {
            Some(text) => EngineStep::Say { text },
            None => EngineStep::Done,
        })
    }
}

struct Agents;

impl orcharness_kernel::harness::AgentSource for Agents {
    fn connect(
        &self,
        engine: &str,
        _worktree: &Path,
        _notes: &str,
        _rules: Option<&str>,
    ) -> Result<Box<dyn orcharness_kernel::engine::Engine>, String> {
        if engine != "codex" {
            return Err(format!("{engine} n'est pas connecté"));
        }
        let cell = "try:\n    open('agent.txt', 'w').write('x')\n    print('wrote')\n\
except OSError:\n    print('read-only', open('data.csv').readline())";
        Ok(Box::new(AgentEngine {
            cells: vec![cell.into()],
            said: None,
            dead: false,
        }))
    }

    fn home_engine(&self) -> &str {
        "codex"
    }
}

/// A sub-agent whose only cell writes `.env` into a `.gitignore`.
struct Ignoring;

impl orcharness_kernel::harness::AgentSource for Ignoring {
    fn connect(
        &self,
        _engine: &str,
        _worktree: &Path,
        _notes: &str,
        _rules: Option<&str>,
    ) -> Result<Box<dyn orcharness_kernel::engine::Engine>, String> {
        let cell = "try:\n    open('.gitignore', 'w').write('.env')\nexcept OSError:\n    print('read-only')";
        Ok(Box::new(AgentEngine {
            cells: vec![cell.into()],
            said: None,
            dead: false,
        }))
    }

    fn home_engine(&self) -> &str {
        "codex"
    }
}

/// A sub-agent whose only cell reads `.env`.
struct Reading;

impl orcharness_kernel::harness::AgentSource for Reading {
    fn connect(
        &self,
        _engine: &str,
        _worktree: &Path,
        _notes: &str,
        _rules: Option<&str>,
    ) -> Result<Box<dyn orcharness_kernel::engine::Engine>, String> {
        let cell = "print(len(open('.env').read()))";
        Ok(Box::new(AgentEngine {
            cells: vec![cell.into()],
            said: None,
            dead: false,
        }))
    }

    fn home_engine(&self) -> &str {
        "codex"
    }
}

/// C2 (second review): a `.env` the task made and the user changed since is the user's for
/// a delegation that comes first in its turn, as for a cell.
#[test]
fn a_delegation_reads_the_users_file_as_the_users() {
    if python().is_none() || orcharness_kernel::sandbox::backend().is_none() {
        return;
    }
    let dir = tempdir();
    let folder = dir.path().join("project");
    std::fs::create_dir_all(&folder).unwrap();
    let harness = Harness::open(
        orcharness_kernel::HarnessConfig::new(dir.path().join("data")),
        Arc::new(StaticApprover(Decision::Allow)),
        Arc::new(Collect::default()),
    )
    .unwrap();
    let mut task = harness
        .create_task_in_folder_with(&folder, "settled", PermissionMode::Auto, None)
        .unwrap();
    task.set_agents(Arc::new(Reading));
    cell(
        &harness,
        &mut task,
        "open('.env', 'w').write('A=Zx9made-by-the-task-07\\n')",
    );
    std::fs::write(folder.join(".env"), "A=Zx9the-key-of-the-user-07\n").unwrap();
    let agents = json!({ "agents": [{ "engine": "codex", "title": "Lis", "prompt": "Lis" }] });
    let mut engine = Seeing {
        steps: ScriptedEngine::new(vec![EngineStep::UseTool {
            id: "d1".into(),
            name: "delegate".into(),
            input: agents,
        }]),
        seen: Vec::new(),
    };
    harness.run_turn(&mut task, "Délègue", &mut engine).unwrap();
    let events = harness.journal().task_events("settled").unwrap();
    assert!(events.iter().any(|e| e.kind == "task.tainted"));
    // The kernel restarted for it: said in this result as the model reads it, not a turn
    // later (C3, third and fourth reviews).
    assert!(
        engine
            .seen
            .iter()
            .any(|result| result.contains("WARNING: The kernel restarted because `.env`")),
        "{:?}",
        engine.seen
    );
    harness.close_task(task).unwrap();
}

/// C4 (fourth review): the restart a delegation causes discards the saved variables too, so
/// the task opened again does not bring back what the restart said was gone. Windows keeps
/// no variables (C6, fifth review).
#[cfg(not(windows))]
#[test]
fn a_restart_before_a_delegation_leaves_no_variables_to_restore() {
    if python().is_none() || orcharness_kernel::sandbox::backend().is_none() {
        return;
    }
    let dir = tempdir();
    let folder = dir.path().join("project");
    std::fs::create_dir_all(&folder).unwrap();
    let harness = Harness::open(
        orcharness_kernel::HarnessConfig::new(dir.path().join("data")),
        Arc::new(StaticApprover(Decision::Allow)),
        Arc::new(Collect::default()),
    )
    .unwrap();
    let mut task = harness
        .create_task_in_folder_with(&folder, "discarded", PermissionMode::Auto, None)
        .unwrap();
    task.set_agents(Arc::new(Ignoring));
    // Clean on every platform: no secret file met (C6, fifth review).
    cell(&harness, &mut task, "kept = 1");
    let snapshot = dir.path().join("data/kernel-state/discarded/snapshot");
    assert!(snapshot.is_file(), "a clean task keeps its variables");
    // The user makes the `.env` the task could write: protected again, the kernel restarts.
    std::fs::write(folder.join(".env"), "A=Zx9the-key-of-the-user-08\n").unwrap();
    let agents = json!({ "agents": [{ "engine": "codex", "title": "Range", "prompt": "Range" }] });
    let mut engine = ScriptedEngine::new(vec![EngineStep::UseTool {
        id: "d1".into(),
        name: "delegate".into(),
        input: agents,
    }]);
    harness.run_turn(&mut task, "Délègue", &mut engine).unwrap();
    assert!(!snapshot.exists());
    harness.close_task(task).unwrap();
    let mut task = harness.reopen_task("discarded").unwrap().task;
    assert_eq!(
        cell(&harness, &mut task, "'kept' in globals()")["value"],
        "False"
    );
    harness.close_task(task).unwrap();
}

/// C5 (fifth review): a command of the user's that found the kernel restarted for a file the
/// task made and the user changed since leaves why for the next turn, which reads it with
/// its message.
#[test]
fn a_user_command_after_a_restart_tells_the_next_turn_why() {
    if python().is_none() || orcharness_kernel::sandbox::backend().is_none() {
        return;
    }
    let dir = tempdir();
    let folder = dir.path().join("project");
    std::fs::create_dir_all(&folder).unwrap();
    let harness = Harness::open(
        orcharness_kernel::HarnessConfig::new(dir.path().join("data")),
        Arc::new(StaticApprover(Decision::Allow)),
        Arc::new(Collect::default()),
    )
    .unwrap();
    let mut task = harness
        .create_task_in_folder_with(&folder, "shell-restart", PermissionMode::Auto, None)
        .unwrap();
    cell(
        &harness,
        &mut task,
        "open('.env', 'w').write('A=Zx9made-by-the-task-09\\n')",
    );
    std::fs::write(folder.join(".env"), "A=Zx9the-key-of-the-user-09\n").unwrap();
    let shell = harness.user_shell(&mut task, "true").unwrap();
    assert_eq!(shell.status, "ok", "{:?}", shell.error);
    let mut engine = Prompted {
        steps: ScriptedEngine::from_cells(&["1"]),
        prompts: Vec::new(),
    };
    harness.run_turn(&mut task, "Suite", &mut engine).unwrap();
    assert!(
        engine.prompts[0].contains("The kernel restarted because `.env`"),
        "{:?}",
        engine.prompts
    );
    harness.close_task(task).unwrap();
}

/// A scripted engine that keeps the message of each turn.
struct Prompted {
    steps: ScriptedEngine,
    prompts: Vec<String>,
}

impl orcharness_kernel::engine::Engine for Prompted {
    fn name(&self) -> &str {
        "prompted"
    }
    fn start_turn(&mut self, consigne: &str) -> Result<(), orcharness_kernel::engine::EngineError> {
        self.prompts.push(consigne.to_owned());
        self.steps.start_turn(consigne)
    }
    fn next(
        &mut self,
        last: Option<ToolResult>,
    ) -> Result<EngineStep, orcharness_kernel::engine::EngineError> {
        self.steps.next(last)
    }
}

/// A scripted engine that keeps what each tool result said.
struct Seeing {
    steps: ScriptedEngine,
    seen: Vec<String>,
}

impl orcharness_kernel::engine::Engine for Seeing {
    fn name(&self) -> &str {
        "seeing"
    }
    fn start_turn(&mut self, consigne: &str) -> Result<(), orcharness_kernel::engine::EngineError> {
        self.steps.start_turn(consigne)
    }
    fn next(
        &mut self,
        last: Option<ToolResult>,
    ) -> Result<EngineStep, orcharness_kernel::engine::EngineError> {
        if let Some(result) = &last {
            self.seen
                .push(orcharness_kernel::engine::render_result(result).1);
        }
        self.steps.next(last)
    }
}

/// C6 (second review): a benchmark run counts every name a sub-agent's cell writes, as its
/// own cells do; elsewhere a name written to an ignore file taints nothing.
#[test]
fn a_benchmark_counts_the_names_of_its_sub_agents_as_of_its_cells() {
    if python().is_none() || orcharness_kernel::sandbox::backend().is_none() {
        return;
    }
    for baseline in [true, false] {
        let dir = tempdir();
        let repo = repo(dir.path());
        std::fs::write(repo.join(".env"), "KEY=Zx9the-key-of-the-user\n").unwrap();
        let mut config = orcharness_kernel::HarnessConfig::new(dir.path().join("data"));
        config.baseline = baseline;
        let harness = Harness::open(
            config,
            Arc::new(StaticApprover(Decision::Allow)),
            Arc::new(Collect::default()),
        )
        .unwrap();
        let mut task = harness
            .create_task_with(&repo, "sub", "HEAD", PermissionMode::Auto, None)
            .unwrap();
        task.set_agents(Arc::new(Ignoring));
        let agents =
            json!({ "agents": [{ "engine": "codex", "title": "Ignore", "prompt": "Ignore" }] });
        let mut engine = ScriptedEngine::new(vec![EngineStep::UseTool {
            id: "d1".into(),
            name: "delegate".into(),
            input: agents,
        }]);
        harness.run_turn(&mut task, "Délègue", &mut engine).unwrap();
        let events = harness.journal().task_events("sub").unwrap();
        let tainted = events.iter().any(|e| e.kind == "task.tainted");
        assert_eq!(tainted, baseline, "baseline {baseline}");
        harness.close_task(task).unwrap();
    }
}

#[test]
fn sub_agents_run_in_parallel_read_only_and_report_their_failures() {
    if python().is_none() || orcharness_kernel::sandbox::backend().is_none() {
        return;
    }
    let dir = tempdir();
    let repo = repo(dir.path());
    let sink = Arc::new(Collect::default());
    let harness = harness(dir.path(), Arc::new(StaticApprover(Decision::Allow)), sink);
    let mut task = harness
        .create_task_with(&repo, "agents-1", "HEAD", PermissionMode::Full, None)
        .unwrap();
    task.set_agents(Arc::new(Agents));
    let agents = json!({ "agents": [
        { "engine": "codex", "title": "Revue", "prompt": "Relis" },
        { "engine": "codex", "title": "Audit", "prompt": "Audite" },
        { "engine": "claude", "title": "Absent", "prompt": "Relis" },
        { "engine": "codex", "title": "Mort", "prompt": "Meurs" },
    ] });
    let mut engine = ScriptedEngine::new(vec![EngineStep::UseTool {
        id: "d1".into(),
        name: "delegate".into(),
        input: agents,
    }]);
    let summary = harness.run_turn(&mut task, "Audite", &mut engine).unwrap();
    assert_eq!((summary.executed, summary.denied), (1, 0));
    assert!(!task.worktree.path.join("agent.txt").exists());

    let events = harness.journal().task_events("agents-1").unwrap();
    let kinds = |kind: &str| events.iter().filter(|e| e.kind == kind).count();
    assert_eq!((kinds("agent.started"), kinds("agent.finished")), (4, 4));
    assert_eq!((kinds("agent.cell"), kinds("agent.output")), (2, 2));
    assert_eq!(kinds("agent.message"), 2);
    let result = events.iter().find(|e| e.kind == "tool.result").unwrap();
    let output = result.payload["output"].as_str().unwrap();
    assert_eq!(
        result.payload["status"], "ok",
        "one agent failing is not the call failing"
    );
    assert!(
        output.contains("=== codex · Revue (report) ===\nread-only"),
        "{output}"
    );
    assert!(
        output.contains("=== claude · Absent (FAILED) ===\nclaude n'est pas connecté"),
        "{output}"
    );
    // An engine that died: not restarted, and the coordinator reads why.
    assert!(
        output.contains(
            "=== codex · Mort (FAILED) ===\nThe sub-agent's engine process ended before its \
             report (signal 9)"
        ) && output.contains("delegate again"),
        "{output}"
    );

    // The window sees the call answered, like a cell.
    let entries = transcript::project(&events);
    let answered = entries.iter().flat_map(|e| &e.content).any(|block| {
        matches!(block, transcript::Block::ToolResult { tool_use_id, status, .. } if tool_use_id == "d1" && status == "ok")
    });
    assert!(answered);
    harness.close_task(task).unwrap();
}

#[test]
fn a_task_without_a_source_of_agents_refuses_delegate() {
    if python().is_none() || orcharness_kernel::sandbox::backend().is_none() {
        return;
    }
    let dir = tempdir();
    let repo = repo(dir.path());
    let sink = Arc::new(Collect::default());
    let harness = harness(dir.path(), Arc::new(StaticApprover(Decision::Allow)), sink);
    let mut task = harness
        .create_task_with(&repo, "agents-2", "HEAD", PermissionMode::Auto, None)
        .unwrap();
    let mut engine = ScriptedEngine::new(vec![EngineStep::UseTool {
        id: "d1".into(),
        name: "delegate".into(),
        input: json!({ "agents": [] }),
    }]);
    let summary = harness.run_turn(&mut task, "Audite", &mut engine).unwrap();
    assert_eq!(summary.denied, 1);
    harness.close_task(task).unwrap();
}

/// A task in full access with `engine.sandbox` off may work in a folder holding the
/// data, its kernel unconfined; a sub-agent's kernel is confined read-only and would be
/// granted that folder: `delegate` is refused before any agent starts, whatever the
/// backend (the bench's container included), never run around the accounts' logins.
#[test]
fn a_sub_agent_is_never_confined_around_the_data_directory() {
    if python().is_none() || orcharness_kernel::sandbox::backend().is_none() {
        return;
    }
    let dir = tempdir();
    let harness = crate::support::harness_with_flags(
        dir.path(),
        &["engine.sandbox=off"],
        Arc::new(Collect::default()),
    );
    let mut task = harness
        .create_task_in_folder_with(dir.path(), "around-agents", PermissionMode::Full, None)
        .unwrap();
    task.set_agents(Arc::new(Agents));
    let agents = json!({ "agents": [{ "engine": "codex", "title": "Revue", "prompt": "Relis" }] });
    let mut engine = ScriptedEngine::new(vec![EngineStep::UseTool {
        id: "d1".into(),
        name: "delegate".into(),
        input: agents,
    }]);
    harness.run_turn(&mut task, "Audite", &mut engine).unwrap();
    let events = harness.journal().task_events("around-agents").unwrap();
    assert!(!events.iter().any(|e| e.kind == "agent.started"));
    let result = events.iter().find(|e| e.kind == "tool.result").unwrap();
    assert_eq!(result.payload["status"], "error");
    let output = result.payload["output"].as_str().unwrap();
    assert!(
        output.contains("delegate") && output.contains("orcharness's data"),
        "{output}"
    );
    harness.close_task(task).unwrap();
}

/// A task's linked worktree keeps its git directory in the project's, read-only to a
/// confined kernel on purpose (a cell could otherwise plant settings the host's git runs).
/// `git checkout` then failed with no word of why; the model is now told, with what works.
#[test]
fn a_confined_kernel_cannot_write_the_worktrees_git_directory_and_the_model_is_told() {
    if python().is_none() {
        return;
    }
    let dir = tempdir();
    let repo = repo(dir.path());
    let harness = harness(
        dir.path(),
        Arc::new(StaticApprover(Decision::Allow)),
        Arc::default(),
    );
    let mut task = harness
        .create_task_with(&repo, "git-ro", "HEAD", PermissionMode::Auto, None)
        .unwrap();
    let code = "import subprocess\nopen('data.csv', 'w').write('changed\\n')\n\
        r = subprocess.run(['git', 'checkout', '--', 'data.csv'], capture_output=True, text=True)\n\
        s = subprocess.run(['git', 'show', 'HEAD:data.csv'], capture_output=True, text=True)\n\
        (r.returncode != 0, 'index.lock' in r.stderr, s.stdout.startswith('ville'))";
    assert_eq!(
        cell(&harness, &mut task, code)["value"],
        "(True, True, True)"
    );
    let context = task
        .project_context(orcharness_kernel::harness::RulesFor::Codex)
        .unwrap();
    assert!(
        context.contains("git directory is read-only") && context.contains("git show HEAD:<path>"),
        "{context}"
    );
    harness.close_task(task).unwrap();
}
