//! `run` and `demo`: turns on a repository, plus what every command that runs
//! turns shares (opening the harness, time stamps, transcript warnings).
use crate::cli::Options;
use crate::engines::{check_accounts, connect_engine, require_sandbox};
use crate::term::{paint, Prompt, Terminal, AMBER, DIM};
use orcharness_kernel::engine::ScriptedEngine;
use orcharness_kernel::harness::{GoalLimits, GoalSpec, GoalStatus, GoalStep};
use orcharness_kernel::{Harness, HarnessConfig, Task};
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

pub fn harness(options: &Options) -> Result<Harness, String> {
    let mut config = HarnessConfig::new(options.data_dir());
    orcharness_kernel_host::configure_web(&mut config);
    config.native_session_cleanup = Some(orcharness_kernel::acp::opencode::cleanup_sessions);
    config.standby_engines = orcharness_kernel_host::engines::STANDBY;
    config.flags = options.flags()?;
    config.baseline = options.benchmark();
    config.toolchains = options.toolchains.clone();
    config.mcp_servers = options.mcp.clone();
    // Servers come from `--mcp` alone, but the user's MCP permission rules hold: those of
    // `mcp.json` in the data folder and of OpenCode's global files.
    config.opencode_mcp = orcharness_kernel::harness::opencode_mcp_files();
    config.exec_timeout = options.cell_timeout();
    config.kernel_memory = options.kernel_memory;
    config.cell_cpu = options.cell_cpu;
    if let Some(max) = options.max_tool_calls {
        config.max_tool_calls = max;
    }
    config.budget = options.budget.clone();
    config.max_agents = options.max_agents.clone();
    config.run_options = options.run_options();
    if options.user_rules {
        config.user_rules = orcharness_kernel::harness::user_rules_path();
        config.native_user_rules = orcharness_kernel::harness::native_user_rules();
    }
    let harness = Harness::open(
        config,
        Arc::new(Prompt {
            yes: options.yes,
            grant: options.grant.unwrap_or_default(),
        }),
        Arc::new(Terminal),
    )
    .map_err(|e| e.to_string())?;
    orcharness_kernel_git::keep_settings_beneath(&options.data_dir())
        .map_err(|e| format!("{}: {e}", options.data_dir().display()))?;
    Ok(harness)
}

/// Local time as `2026-10-29_21-35-12` (file name) and ISO 8601 with offset.
pub fn local_now() -> (String, String) {
    let now = orcharness_kernel_platform::local_time();
    let (y, mo, d, h, mi, se) = (
        now.year, now.month, now.day, now.hour, now.minute, now.second,
    );
    let offset = now.offset_seconds / 60;
    let sign = if offset < 0 { '-' } else { '+' };
    (
        format!("{y:04}-{mo:02}-{d:02}_{h:02}-{mi:02}-{se:02}"),
        format!(
            "{y:04}-{mo:02}-{d:02}T{h:02}:{mi:02}:{se:02}{sign}{:02}:{:02}",
            offset.abs() / 60,
            offset.abs() % 60
        ),
    )
}

pub fn stamp() -> String {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    format!("{secs}")
}

/// A worktree of `repo` at HEAD, or `repo` itself with `--in-place`, on the selected
/// engine: with `--user-rules`, its own user files are those read.
fn create_task(options: &Options, harness: &Harness, repo: &str, id: &str) -> Result<Task, String> {
    let kind = options.kind()?;
    // The Claude account is journaled as the window does it: only another than the default.
    let account = match kind.is_claude() {
        true => Some(options.claude_account()?).filter(|a| !a.is_default()),
        false => None,
    };
    let task = if options.in_place {
        harness.create_task_in_place_on(Path::new(repo), id, Some(kind.registry_id()))
    } else {
        let mode = orcharness_kernel::permissions::PermissionMode::default();
        let identity = orcharness_kernel::harness::Identity {
            account: account.as_ref().map(|a| a.as_str().to_owned()),
            instance: None,
            engine: Some(kind.registry_id().to_owned()),
        };
        harness.create_task_as(Path::new(repo), id, "HEAD", mode, identity)
    };
    task.map_err(|e| e.to_string())
}

/// The turns of `run`: the consignes of the command line, then one per `--consigne-file`,
/// each read whole, before anything starts. A file keeps a task's text out of the process
/// list, where a model's `pkill -f <a word of the task>` matches this very process: it
/// killed a Terminal-Bench run after 55 minutes (vpp-loss-divergence, 18/11/2026).
fn all_consignes(given: &[String], files: &[std::path::PathBuf]) -> Result<Vec<String>, String> {
    let mut consignes = given.to_vec();
    for file in files {
        // A FIFO or a device would block here, before any turn timeout applies.
        if !std::fs::metadata(file).is_ok_and(|m| m.is_file()) {
            return Err(format!(
                "--consigne-file {}: regular file expected",
                file.display()
            ));
        }
        let text = std::fs::read_to_string(file)
            .map_err(|e| format!("--consigne-file {}: {e}", file.display()))?;
        if text.trim().is_empty() {
            return Err(format!("--consigne-file {}: empty file", file.display()));
        }
        consignes.push(text);
    }
    Ok(consignes)
}

/// `run --goal`: 0 reached, 3 stopped by a guard or a limit, 1 otherwise.
pub fn goal_exit(status: GoalStatus) -> std::process::ExitCode {
    let (code, text) = match status {
        GoalStatus::Completed => (0, "goal reached"),
        GoalStatus::Blocked => (3, "goal blocked"),
        GoalStatus::BudgetLimited => (3, "goal limit reached"),
        GoalStatus::Error => (1, "goal in error"),
        GoalStatus::Paused => (1, "goal paused"),
        GoalStatus::Active | GoalStatus::Cleared => (1, "goal unfinished"),
    };
    println!("{}", paint(if code == 0 { DIM } else { AMBER }, text));
    std::process::ExitCode::from(code)
}

/// The goal loop of the CLI: the same decision as the desktop's, turn after turn.
fn goal_loop(
    options: &Options,
    harness: &Harness,
    task: &mut Task,
    engine: &mut dyn orcharness_kernel::engine::Engine,
    consignes: &[String],
) -> Result<GoalStatus, String> {
    let defaults = GoalLimits::default();
    let limits = GoalLimits {
        continuations: options
            .goal_max_continuations
            .unwrap_or(defaults.continuations),
        seconds: options
            .goal_max_minutes
            .map_or(defaults.seconds, |minutes| minutes * 60),
        tokens: options.goal_max_tokens,
    };
    let spec = GoalSpec {
        objective: consignes.join("\n\n"),
        checks: options.goal_checks.clone(),
        limits: Some(limits),
    };
    harness
        .set_goal(&task.id, spec)
        .map_err(|e| e.to_string())?;
    loop {
        match harness.goal_next(task).map_err(|e| e.to_string())? {
            GoalStep::Continue(prompt) => {
                // A failed turn pauses the goal at the next decision, with its reason; one
                // that could not start pauses it now, rather than being asked again, and the
                // goal's reason below says why.
                if let Err(error) = harness.run_turn(task, &prompt, engine) {
                    let paused = harness
                        .goal_turn_unstarted(task, &error.to_string())
                        .map_err(|e| e.to_string())?;
                    if !paused {
                        eprintln!("{} {error}", paint(AMBER, "turn failed:"));
                    }
                }
            }
            GoalStep::Wait(Some(delay)) => std::thread::sleep(delay),
            GoalStep::Wait(None) => {
                while task.has_rlm_jobs() {
                    harness.collect_rlm_jobs(task).map_err(|e| e.to_string())?;
                    std::thread::sleep(Duration::from_millis(250));
                }
            }
            GoalStep::Idle => break,
        }
    }
    let goal = harness
        .goal(&task.id)
        .map_err(|e| e.to_string())?
        .ok_or("goal not found")?;
    if let Some(reason) = &goal.reason {
        println!("{}", paint(DIM, &format!("goal: {reason}")));
    }
    Ok(goal.status)
}

/// `Some` with the goal's status for `run --goal`.
pub fn run(
    options: &Options,
    repo: &str,
    consignes: &[String],
) -> Result<Option<GoalStatus>, String> {
    let consignes = all_consignes(consignes, &options.consigne_files)?;
    if consignes.is_empty() {
        return Err(
            "run <repo> <instruction>...: at least one instruction (or --consigne-file)".into(),
        );
    }
    // Sandbox, then account: nothing starts and no worktree is left behind.
    require_sandbox()?;
    let kind = options.kind()?;
    options.check_workers(&[kind])?;
    // Account checks can connect an engine. Reject unavailable jobs first for an
    // explicit opt-in, keeping the ordinary run's startup order unchanged.
    let prepared = options.code_mode.then(|| harness(options)).transpose()?;
    if prepared.as_ref().is_some_and(|h| !h.jobs_enabled()) {
        return Err("Code Mode needs kernel.jobs and a supported job sandbox".into());
    }
    check_accounts(options, &[kind])?;
    let harness = Arc::new(prepared.map_or_else(|| harness(options), Ok)?);
    let mut task = create_task(options, &harness, repo, &format!("run-{}", stamp()))?;
    if options.code_mode {
        task.enable_code_mode()?;
    }
    crate::engines::mask_api_key(options, kind, &harness, &mut task)?;
    crate::engines::review::configure(options, &harness, &mut task)?;
    let workers = crate::workers::attach(options, &harness, &mut task, kind)?;
    println!(
        "{}",
        paint(DIM, &format!("worktree {}", task.worktree.path.display()))
    );
    let mut engine = connect_engine(options, kind, None, Some((&harness, &task)))?;
    let mut outcome = Ok(());
    let mut goal = None;
    if options.goal {
        outcome = goal_loop(options, &harness, &mut task, engine.as_mut(), &consignes)
            .map(|status| goal = Some(status));
    }
    for consigne in consignes.iter().filter(|_| !options.goal) {
        outcome = harness
            .run_turn(&mut task, consigne, engine.as_mut())
            .map(drop)
            .map_err(|e| e.to_string());
        if outcome.is_err() {
            break;
        }
    }
    if outcome.is_ok() && !options.goal {
        let wait = Duration::from_secs(60 * options.background_wait.unwrap_or(30));
        outcome = background(&harness, &mut task, engine.as_mut(), wait);
    }
    // The workers end before the command: none is left running behind it.
    let finished = workers.as_ref().map_or(Ok(()), |workers| {
        crate::workers::finish(&harness, &task.id, workers)
    });
    let path = task.worktree.path.clone();
    let closed = harness.close_task(task).map_err(|e| e.to_string());
    outcome.and(finished).and(closed)?;
    warn_transcripts(&harness);
    if !options.in_place {
        println!("\nWorktree kept: {}", path.display());
    }
    Ok(goal)
}

/// The consigne of a turn that a finished background command opens: the harness puts
/// the list of finished commands before it.
const BACKGROUND_DONE: &str = "Background commands you started have finished (listed above). Continue the task from where you stopped.";
/// Turns the finished commands may open after the last consigne.
const MAX_BACKGROUND_TURNS: usize = 20;
/// Once one command has finished, how long the others are given to finish too, so that
/// a single turn hears of them together.
const BACKGROUND_GROUPING: Duration = Duration::from_secs(60);

/// After the last consigne: while the model left commands running, wait for them (at
/// most `limit` in all) and give it a turn when they end, as the desktop does for an idle
/// session. Past the limit, closing the task stops what still runs.
fn background(
    harness: &Harness,
    task: &mut Task,
    engine: &mut dyn orcharness_kernel::engine::Engine,
    limit: Duration,
) -> Result<(), String> {
    let deadline = Instant::now() + limit;
    for _ in 0..MAX_BACKGROUND_TURNS {
        let mut finished_at = None;
        loop {
            harness.collect_rlm_jobs(task).map_err(|e| e.to_string())?;
            let finished = harness
                .rlm_wake_pending(&task.id)
                .map_err(|e| e.to_string())?;
            let running = task.has_rlm_jobs();
            if finished {
                let first = *finished_at.get_or_insert_with(Instant::now);
                if !running || first.elapsed() >= BACKGROUND_GROUPING {
                    break;
                }
            } else if !running {
                return Ok(());
            }
            if Instant::now() >= deadline {
                if running {
                    println!(
                        "{}",
                        paint(
                            AMBER,
                            "wait for the background commands over: they are stopped"
                        )
                    );
                }
                if !finished {
                    return Ok(());
                }
                break;
            }
            std::thread::sleep(Duration::from_millis(250));
        }
        harness
            .run_turn(task, BACKGROUND_DONE, engine)
            .map_err(|e| e.to_string())?;
        if Instant::now() >= deadline {
            return Ok(());
        }
    }
    Ok(())
}

pub const DEMO: &[&str] = &[
    "import platform, subprocess\nprint('Python', platform.python_version())\nfiles = subprocess.run(['git', 'ls-files'], capture_output=True, text=True).stdout.split()\nlen(files)",
    "orcharness.write_file('ORCHARNESS.md', f'# Harness report\\n\\n{len(files)} tracked files.\\n')",
];

pub fn demo(options: &Options, repo: &str, cells: &[String]) -> Result<(), String> {
    let cells: Vec<String> = if cells.is_empty() {
        DEMO.iter().map(|c| c.to_string()).collect()
    } else {
        cells.to_vec()
    };
    let harness = harness(options)?;
    let mut task = create_task(options, &harness, repo, &format!("demo-{}", stamp()))?;
    harness
        .run_turn(
            &mut task,
            "Harness demo",
            &mut ScriptedEngine::from_cells(&cells),
        )
        .map_err(|e| e.to_string())?;
    harness.close_task(task).map_err(|e| e.to_string())?;
    warn_transcripts(&harness);
    Ok(())
}

/// The journal is complete either way; only the JSONL projection lags.
pub fn warn_transcripts(harness: &Harness) {
    if let Some(error) = harness.transcripts().last_error() {
        eprintln!(
            "{} transcript not written ({error}): the journal is complete, `journal rebuild` writes it again",
            paint(AMBER, "!")
        );
    }
}

#[cfg(test)]
mod tests {
    use super::all_consignes;
    use orcharness_kernel::engine::{Engine, EngineError, EngineStep, ScriptedEngine, ToolResult};
    use orcharness_kernel::permissions::{Decision, StaticApprover};
    use orcharness_kernel::{Harness, HarnessConfig};
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    /// Runs `cells` in its first turn, answers nothing after, and keeps every prompt.
    struct FirstTurn(ScriptedEngine, Arc<Mutex<Vec<String>>>);
    impl Engine for FirstTurn {
        fn name(&self) -> &str {
            "scripted"
        }
        fn start_turn(&mut self, prompt: &str) -> Result<(), EngineError> {
            let mut prompts = self.1.lock().unwrap();
            prompts.push(prompt.to_owned());
            if prompts.len() == 1 {
                self.0.start_turn(prompt)
            } else {
                Ok(())
            }
        }
        fn next(&mut self, last: Option<ToolResult>) -> Result<EngineStep, EngineError> {
            if self.1.lock().unwrap().len() == 1 {
                self.0.next(last)
            } else {
                Ok(EngineStep::Done)
            }
        }
    }

    fn task(dir: &std::path::Path) -> Option<(Harness, orcharness_kernel::Task)> {
        orcharness_kernel::sandbox::testing::backend_or_skip()?;
        orcharness_kernel::kernel::find_python()?;
        let repo = repo(dir);
        let harness = Harness::open(
            HarnessConfig::new(dir.join("data")),
            Arc::new(StaticApprover(Decision::Allow)),
            Arc::new(orcharness_kernel::NullSink),
        )
        .unwrap();
        let task = harness.create_task(&repo, "cli", "HEAD").unwrap();
        Some((harness, task))
    }

    /// `run --user-rules` on Codex: orcharness's own rules file does not read, Codex's
    /// does, and the task starts, as Codex reads only its own.
    #[test]
    fn run_creates_its_task_on_the_selected_engine() {
        if orcharness_kernel::sandbox::testing::backend_or_skip().is_none()
            || orcharness_kernel::kernel::find_python().is_none()
        {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let repo = repo(dir.path());
        let own = dir.path().join("own/AGENTS.md");
        std::fs::create_dir_all(&own).unwrap();
        let codex = dir.path().join("codex/AGENTS.md");
        std::fs::create_dir_all(codex.parent().unwrap()).unwrap();
        std::fs::write(&codex, "Codex rule.").unwrap();
        let mut config = HarnessConfig::new(dir.path().join("data"));
        config.user_rules = Some(own);
        config.native_user_rules = vec![orcharness_kernel::harness::NativeUserRules {
            audience: orcharness_kernel::harness::Audience::Codex,
            candidates: vec![codex],
        }];
        let harness = Harness::open(
            config,
            Arc::new(StaticApprover(Decision::Allow)),
            Arc::new(orcharness_kernel::NullSink),
        )
        .unwrap();
        let repo = repo.display().to_string();
        let options = crate::cli::Options {
            engine: Some("codex@orcharness".into()),
            ..Default::default()
        };
        let task = super::create_task(&options, &harness, &repo, "cli-codex").unwrap();
        harness.close_task(task).unwrap();
        let claude = crate::cli::Options {
            engine: Some("claude@orcharness".into()),
            ..Default::default()
        };
        let Err(error) = super::create_task(&claude, &harness, &repo, "cli-claude") else {
            panic!("Claude reads orcharness's file here, which does not read");
        };
        assert!(error.contains("unreadable user rules"), "{error}");
    }

    fn repo(dir: &std::path::Path) -> std::path::PathBuf {
        let repo = dir.join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        for args in [
            &["init", "-q", "-b", "main"][..],
            &[
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@t",
                "commit",
                "-q",
                "--allow-empty",
                "-m",
                "init",
            ],
        ] {
            assert!(std::process::Command::new("git")
                .args(args)
                .current_dir(&repo)
                .status()
                .unwrap()
                .success());
        }
        repo
    }

    #[cfg(any(target_os = "macos", target_os = "linux"))]
    #[test]
    fn a_command_left_running_opens_one_more_turn_when_it_ends() {
        let dir = tempfile::tempdir().unwrap();
        let Some((harness, mut task)) = task(dir.path()) else {
            return;
        };
        let prompts = Arc::new(Mutex::new(Vec::new()));
        let mut engine = FirstTurn(
            ScriptedEngine::from_cells(&["orcharness.run('sleep 0.5')"]),
            Arc::clone(&prompts),
        );
        harness.run_turn(&mut task, "Build", &mut engine).unwrap();
        super::background(&harness, &mut task, &mut engine, Duration::from_secs(30)).unwrap();
        let prompts = prompts.lock().unwrap();
        assert_eq!(prompts.len(), 2, "{prompts:?}");
        assert!(
            prompts[1].contains("[Orcharness background commands finished]"),
            "{}",
            prompts[1]
        );
        assert!(
            prompts[1].contains("1-1: succeeded (exit 0)"),
            "{}",
            prompts[1]
        );
        assert!(
            prompts[1].ends_with(super::BACKGROUND_DONE),
            "{}",
            prompts[1]
        );
        drop(prompts);
        harness.close_task(task).unwrap();
    }

    #[test]
    fn without_a_running_command_the_run_ends_at_once() {
        let dir = tempfile::tempdir().unwrap();
        let Some((harness, mut task)) = task(dir.path()) else {
            return;
        };
        let prompts = Arc::new(Mutex::new(Vec::new()));
        let mut engine = FirstTurn(ScriptedEngine::from_cells(&["1"]), Arc::clone(&prompts));
        harness.run_turn(&mut task, "Answer", &mut engine).unwrap();
        let started = std::time::Instant::now();
        super::background(&harness, &mut task, &mut engine, Duration::from_secs(30)).unwrap();
        assert!(started.elapsed() < Duration::from_secs(2));
        assert_eq!(prompts.lock().unwrap().len(), 1);
        harness.close_task(task).unwrap();
    }

    #[test]
    fn a_consigne_file_is_read_whole_after_the_command_line_ones() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("consigne.md");
        // Exactly the text a command-line argument would carry, trailing newline included.
        let text = "Fix `pretrain.py`: the loss diverges.\n\nDo not edit tests/.\n";
        std::fs::write(&file, text).unwrap();
        let consignes = all_consignes(&["first".into()], &[file.clone(), file]).unwrap();
        assert_eq!(consignes, ["first", text, text]);
    }

    #[test]
    fn a_missing_or_empty_consigne_file_stops_the_run_before_it_starts() {
        let dir = tempfile::tempdir().unwrap();
        let missing = all_consignes(&[], &[dir.path().join("absent.md")]).unwrap_err();
        assert!(missing.contains("absent.md"), "{missing}");
        let blank = dir.path().join("blank.md");
        std::fs::write(&blank, " \n\t\n").unwrap();
        let empty = all_consignes(&["kept".into()], &[blank]).unwrap_err();
        assert!(empty.contains("empty file"), "{empty}");
        // A directory, like a FIFO, is refused before any read can block.
        let folder = all_consignes(&[], &[dir.path().to_path_buf()]).unwrap_err();
        assert!(folder.contains("regular file expected"), "{folder}");
    }
}
