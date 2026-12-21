//! `usecase` and `bench`: fixture repositories, real turns, checks run by
//! orcharness, and the comparison table read by the inspector (`apps/inspector/`, Benchmarks page).
use crate::cli::Options;
use crate::engines::{
    check_accounts, connect_engine, mask_api_key, probe_engine, require_sandbox, EngineKind,
};
use crate::runs::{harness, local_now, stamp, warn_transcripts};
use crate::term::{paint, AMBER, BOLD, DIM, GREEN, RED};
use orcharness_kernel::permissions::Scope;
use orcharness_kernel::usecase::Verdict;
use orcharness_kernel::{usecase, Harness};
use std::sync::Arc;

pub fn case_names(options: &Options, which: &[&str]) -> Result<Vec<String>, String> {
    let all: Vec<String> = usecase::list(&options.cases_dir())
        .map_err(|e| e.to_string())?
        .into_iter()
        .map(|(n, _)| n)
        .collect();
    if which.is_empty() || which == ["all"] {
        return Ok(all);
    }
    for name in which {
        if !all.iter().any(|n| n == name) {
            return Err(format!("unknown use case: {name} (see `usecase list`)"));
        }
    }
    Ok(which.iter().map(|n| n.to_string()).collect())
}

pub fn play(
    options: &Options,
    harness: &Arc<Harness>,
    name: &str,
    kind: EngineKind,
) -> Result<usecase::RunReport, String> {
    let runs = options
        .data_dir()
        .join(orcharness_kernel::harness::placement::RUNS);
    match std::fs::symlink_metadata(&runs) {
        Ok(meta) if !meta.file_type().is_dir() => {
            return Err(format!(
                "{}: bench runs require a real directory",
                runs.display()
            ));
        }
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e.to_string()),
        _ => {}
    }
    let run_dir = runs.join(format!("{name}-{}-{}", kind.slug(), stamp()));
    std::fs::create_dir_all(&run_dir).map_err(|e| e.to_string())?;
    println!(
        "\n{}",
        paint(BOLD, &format!("━━ {name} · engine {} ━━", kind.name()))
    );
    // One source for the whole run: an engine restarted by the case keeps its workers.
    let mut workers = None;
    let played = usecase::run(
        harness,
        &options.cases_dir(),
        name,
        kind.name(),
        &run_dir,
        &mut |task, case| {
            crate::engines::review::configure(options, harness, task)?;
            if case.is_probe() {
                return probe_engine(options, kind, case, &task.worktree.path);
            }
            mask_api_key(options, kind, harness, task)?;
            if workers.is_none() {
                workers = crate::workers::attach(options, harness, task, kind)?;
            } else if let Some(source) = &workers {
                task.set_workers(source.clone());
            }
            connect_engine(options, kind, Some(case), Some((harness, task)))
        },
    );
    // Its workers run on their own worktrees, which the checks never read: they are
    // stopped once the run is over, then what they spent joins its metrics.
    let mut report = match played {
        Ok(report) => report,
        Err(error) => {
            if let Some(source) = &workers {
                source.abandon();
            }
            return Err(error.to_string());
        }
    };
    if let Some(source) = &workers {
        crate::workers::finish(harness, &report.task_id, source)?;
        usecase::add_workers(harness, &mut report).map_err(|e| e.to_string())?;
    }
    warn_transcripts(harness);
    println!("\n{}", paint(BOLD, "Checks (by orcharness)"));
    for check in &report.checks {
        let mark = if check.passed {
            paint(GREEN, "✓")
        } else {
            paint(RED, "✗")
        };
        println!("  {mark} {} · {}", check.label, paint(DIM, &check.detail));
    }
    if let Some(reason) = report.invalid_reason() {
        let text = format!("invalid pass ({reason}): it does not measure the harness");
        println!("  {}", paint(AMBER, &text));
    }
    match &report.report_error {
        Some(error) => {
            let text = format!("  report not written: {error}");
            println!("{}", paint(AMBER, &text));
        }
        None => println!(
            "{}",
            paint(
                DIM,
                &format!("  report: {}", run_dir.join("report.md").display())
            )
        ),
    }
    Ok(report)
}

pub fn usecases(options: &Options, which: &str) -> Result<Verdict, String> {
    if which == "list" {
        let cases = usecase::list(&options.cases_dir()).map_err(|e| e.to_string())?;
        for (name, case) in cases {
            let engines = if case.engines.is_empty() {
                "all engines".into()
            } else {
                case.engines.join(", ")
            };
            println!(
                "{} · {} ({engines})\n  {}\n",
                paint(BOLD, &name),
                case.title,
                paint(DIM, &case.goal)
            );
        }
        return Ok(Verdict::Passed);
    }
    require_sandbox()?;
    let kind = options.kind()?;
    let names = case_names(options, &[which])?;
    let mut needs_model = false;
    for name in &names {
        let case = usecase::load(&options.cases_dir(), name).map_err(|e| e.to_string())?;
        needs_model |= !case.is_probe();
    }
    options.check_workers(&[kind])?;
    if needs_model {
        check_accounts(options, &[kind])?;
    }
    let harness = Arc::new(harness(options)?);
    let mut reports = Vec::new();
    for name in &names {
        let case = usecase::load(&options.cases_dir(), name).map_err(|e| e.to_string())?;
        if !case.supports(kind.name()) {
            println!(
                "{}",
                paint(DIM, &format!("{name}: skipped with engine {}", kind.name()))
            );
            continue;
        }
        reports.push(play(options, &harness, name, kind)?);
    }
    if reports.len() > 1 {
        println!("\n{}", usecase::bench_markdown(&reports));
    }
    Ok(usecase::cases_verdict(&reports))
}

/// Same cases, same model, same checks; only the harness changes.
pub fn bench(options: &Options, which: &[&str]) -> Result<Verdict, String> {
    require_sandbox()?;
    let names = case_names(options, which)?;
    let repeat = options.repeat.unwrap_or(1);
    let kinds = options.bench_kinds()?;
    let mut needs_model = false;
    for name in &names {
        let case = usecase::load(&options.cases_dir(), name).map_err(|e| e.to_string())?;
        needs_model |= !case.is_probe();
    }
    options.check_workers(&kinds)?;
    if needs_model {
        check_accounts(options, &kinds)?;
    }
    let harness = Arc::new(harness(options)?);
    let mut reports = Vec::new();
    for name in &names {
        let case = usecase::load(&options.cases_dir(), name).map_err(|e| e.to_string())?;
        for &kind in &kinds {
            if !case.supports(kind.name()) {
                continue;
            }
            for _ in 0..repeat {
                reports.push(play(options, &harness, name, kind)?);
            }
        }
    }
    let table = usecase::bench_markdown(&reports);
    let mut claude_accounts = std::collections::BTreeSet::new();
    for report in &reports {
        let events = harness
            .journal()
            .task_events(&report.task_id)
            .map_err(|e| e.to_string())?;
        for event in events
            .into_iter()
            .filter(|e| e.kind == "engine.claude.account")
        {
            if let Some(account) = event.payload["account"].as_str() {
                claude_accounts.insert(account.to_owned());
            }
        }
    }
    let claude_account = match claude_accounts.len() {
        0 => None,
        1 => claude_accounts.pop_first(),
        _ => Some("mixed".into()),
    };
    let (file_stamp, iso) = local_now();
    let dir = options.bench_dir();
    std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    // One file per second; a second bench in the same second gets a suffix, never overwrites.
    let mut path = dir.join(format!("{file_stamp}.md"));
    let mut n = 2;
    while path.exists() {
        path = dir.join(format!("{file_stamp}-{n}.md"));
        n += 1;
    }
    let refusal_fallback = options.claude_refusal_fallback()?;
    let header = format!(
        "# Harness benchmark\n\nEngines: {} · Codex model: {} · Claude model: {} · OpenCode model: {} · Claude account: {} · claude@orcharness cache: {} (claude@natif: its own) · {} pass(es) per case and per engine · codex@natif: Codex's tools, `workspace-write` sandbox, no approval · claude@natif: Claude Code's tools, Bash sandbox, edits accepted, other requests refused · claude@bypass: same in `bypassPermissions`, no approval · Claude fallback after a refusal: {} · codex@orcharness and claude@orcharness: `run_code` in the kernel, cards granted by --yes ({}).\n\n",
        kinds.iter().map(|k| k.name()).collect::<Vec<_>>().join(", "),
        options.model.as_deref().unwrap_or("Codex's default"),
        options.claude_model.as_deref().unwrap_or("Claude Code's default"),
        options.opencode_model.as_deref().unwrap_or("OpenCode's default"),
        claude_account.as_deref().unwrap_or("none"),
        options
            .claude_cache_ttl()
            .map_or("Claude Code's default", |ttl| ttl.as_str()),
        repeat,
        if refusal_fallback {
            "on"
        } else {
            "off (model pinned)"
        },
        match options.grant.unwrap_or_default() {
            Scope::Once => "card by card",
            Scope::Turn => "one per turn, `--grant turn`",
            Scope::Task => "one per task, `--grant task`",
            Scope::Project => "once only (project rules through RPC)",
        }
    );
    let record = usecase::bench_record(
        &reports,
        serde_json::json!({
            "date": iso,
            "engines": kinds.iter().map(|k| k.name()).collect::<Vec<_>>(),
            "cases": names,
            "repeat": repeat,
            "codexModel": options.model,
            "codexEffort": options.effort,
            "claudeModel": options.claude_model,
            "claudeEffort": options.claude_effort,
            "opencodeModel": options.opencode_model,
            // `cli` runs on the machine's Claude Code login: a campaign compares with another of the same account.
            "claudeAccount": claude_account,
            "claudeRefusalFallback": refusal_fallback,
            "claudeCacheTtl": options.claude_cache_ttl().map(|ttl| ttl.as_str()),
            "userRules": options.user_rules,
            "grant": options.grant.unwrap_or_default(),
            // `--workers`: offered to every orcharness engine's task of this bench.
            "workers": options.workers,
        }),
    );
    let json = serde_json::to_string_pretty(&record).map_err(|e| e.to_string())?;
    std::fs::write(
        &path,
        format!("{header}{table}\n```json orcharness-kernel-bench\n{json}\n```\n"),
    )
    .map_err(|e| e.to_string())?;
    println!("\n{}\n{}", paint(BOLD, "Benchmark"), table);
    println!("{}", paint(DIM, &format!("table: {}", path.display())));
    let verdict = usecase::bench_verdict(&reports);
    if verdict == Verdict::Invalid {
        let text = "invalid bench: at least one pass measures nothing, or none ran";
        println!("{}", paint(AMBER, text));
    }
    Ok(verdict)
}
