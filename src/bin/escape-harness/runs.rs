//! `run` and `demo`: turns on a repository, plus what every command that runs
//! turns shares (opening the harness, time stamps, transcript warnings).
use crate::cli::Options;
use crate::engines::{check_accounts, connect_engine, require_sandbox};
use crate::term::{paint, Prompt, Terminal, AMBER, DIM};
use escape_harness::engine::ScriptedEngine;
use escape_harness::{Harness, HarnessConfig, Task};
use std::path::Path;
use std::sync::Arc;

pub fn harness(options: &Options) -> Result<Harness, String> {
    let mut config = HarnessConfig::new(options.data_dir());
    config.flags = options.flags()?;
    config.toolchains = options.toolchains.clone();
    config.mcp_servers = options.mcp.clone();
    config.exec_timeout = options.cell_timeout();
    config.kernel_memory = options.kernel_memory;
    config.cell_cpu = options.cell_cpu;
    if let Some(max) = options.max_tool_calls {
        config.max_tool_calls = max;
    }
    config.budget = options.budget.clone();
    config.max_agents = options.max_agents.clone();
    config.run_options = options.run_options();
    Harness::open(
        config,
        Arc::new(Prompt {
            yes: options.yes,
            grant: options.grant.unwrap_or_default(),
        }),
        Arc::new(Terminal),
    )
    .map_err(|e| e.to_string())
}

/// Local time as `2026-10-29_21-35-12` (file name) and ISO 8601 with offset.
pub fn local_now() -> (String, String) {
    let now = escape_platform::local_time();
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

/// A worktree of `repo` at HEAD, or `repo` itself with `--in-place`.
fn create_task(options: &Options, harness: &Harness, repo: &str, id: &str) -> Result<Task, String> {
    // The Claude account is journaled as the window does it: only another than the default.
    let account = match options.kind()?.is_claude() {
        true => Some(options.claude_account()?).filter(|a| !a.is_default()),
        false => None,
    };
    let task = if options.in_place {
        harness.create_task_in_place(Path::new(repo), id)
    } else {
        let mode = escape_harness::permissions::PermissionMode::default();
        let account = account.as_ref().map(|a| a.as_str());
        harness.create_task_with(Path::new(repo), id, "HEAD", mode, account)
    };
    task.map_err(|e| e.to_string())
}

pub fn run(options: &Options, repo: &str, consignes: &[String]) -> Result<(), String> {
    if consignes.is_empty() {
        return Err("run <dépôt> <consigne>… : au moins une consigne".into());
    }
    // Sandbox, then account: nothing starts and no worktree is left behind.
    require_sandbox()?;
    let kind = options.kind()?;
    options.check_workers(&[kind])?;
    check_accounts(options, &[kind])?;
    let harness = Arc::new(harness(options)?);
    let mut task = create_task(options, &harness, repo, &format!("run-{}", stamp()))?;
    crate::engines::mask_api_key(options, kind, &harness, &mut task)?;
    crate::engines::review::configure(options, &harness, &mut task)?;
    let workers = crate::workers::attach(options, &harness, &mut task, kind)?;
    println!(
        "{}",
        paint(DIM, &format!("worktree {}", task.worktree.path.display()))
    );
    let mut engine = connect_engine(options, kind, None, Some((&harness, &task)))?;
    let mut outcome = Ok(());
    for consigne in consignes {
        outcome = harness
            .run_turn(&mut task, consigne, engine.as_mut())
            .map(drop)
            .map_err(|e| e.to_string());
        if outcome.is_err() {
            break;
        }
    }
    // The workers end before the command: none is left running behind it.
    if let Some(workers) = &workers {
        crate::workers::finish(&harness, &task.id, workers)?;
    }
    outcome?;
    let path = task.worktree.path.clone();
    harness.close_task(task).map_err(|e| e.to_string())?;
    warn_transcripts(&harness);
    if !options.in_place {
        println!("\nWorktree gardé : {}", path.display());
    }
    Ok(())
}

pub const DEMO: &[&str] = &[
    "import platform, subprocess\nprint('Python', platform.python_version())\nfiles = subprocess.run(['git', 'ls-files'], capture_output=True, text=True).stdout.split()\nlen(files)",
    "escape.write_file('ESCAPE_HARNESS.md', f'# Rapport harness\\n\\n{len(files)} fichiers suivis.\\n')",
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
            "Démo harness",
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
            "{} transcription non écrite ({error}) : le journal est complet, `journal rebuild` la refait",
            paint(AMBER, "!")
        );
    }
}
