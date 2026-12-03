//! `usecase` and `bench`: fixture repositories, real turns, checks run by
//! termorcharness, and the comparison table read by the inspector (`apps/inspector/`, Benchmarks page).
use crate::cli::Options;
use crate::engines::{
    check_accounts, connect_engine, mask_api_key, probe_engine, require_sandbox, EngineKind,
};
use crate::runs::{harness, local_now, stamp, warn_transcripts};
use crate::term::{paint, AMBER, BOLD, DIM, GREEN, RED};
use std::sync::Arc;
use termorcharness::permissions::Scope;
use termorcharness::usecase::Verdict;
use termorcharness::{usecase, Harness};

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
            return Err(format!(
                "cas d'usage inconnu : {name} (voir `usecase list`)"
            ));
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
    // Beside the data, never in it: the harness refuses a task folder under its data
    // that is not one of the task's own places (`check_grants`), and the case's
    // repository is the task folder.
    let data = options.data_dir();
    let mut runs = data.file_name().unwrap_or_default().to_os_string();
    runs.push("-runs");
    let run_dir = data
        .with_file_name(runs)
        .join(format!("{name}-{}-{}", kind.slug(), stamp()));
    std::fs::create_dir_all(&run_dir).map_err(|e| e.to_string())?;
    println!(
        "\n{}",
        paint(BOLD, &format!("━━ {name} · moteur {} ━━", kind.name()))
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
    println!("\n{}", paint(BOLD, "Vérifications (par termorcharness)"));
    for check in &report.checks {
        let mark = if check.passed {
            paint(GREEN, "✓")
        } else {
            paint(RED, "✗")
        };
        println!("  {mark} {} · {}", check.label, paint(DIM, &check.detail));
    }
    if let Some(reason) = report.invalid_reason() {
        let text = format!("passage invalide ({reason}) : il ne mesure pas le harnais");
        println!("  {}", paint(AMBER, &text));
    }
    match &report.report_error {
        Some(error) => {
            let text = format!("  rapport non écrit : {error}");
            println!("{}", paint(AMBER, &text));
        }
        None => println!(
            "{}",
            paint(
                DIM,
                &format!("  rapport : {}", run_dir.join("report.md").display())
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
                "tous les moteurs".into()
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
                paint(
                    DIM,
                    &format!("{name} : ignoré avec le moteur {}", kind.name())
                )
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
    let claude_account = match kinds.iter().any(|k| k.is_claude()) {
        true => Some(options.claude_account()?.to_string()),
        false => None,
    };
    let (file_stamp, iso) = local_now();
    let dir = options.bench_dir();
    std::fs::create_dir_all(&dir).map_err(|e| format!("{} : {e}", dir.display()))?;
    // One file per second; a second bench in the same second gets a suffix, never overwrites.
    let mut path = dir.join(format!("{file_stamp}.md"));
    let mut n = 2;
    while path.exists() {
        path = dir.join(format!("{file_stamp}-{n}.md"));
        n += 1;
    }
    let header = format!(
        "# Benchmark des harnais\n\nMoteurs : {} · modèle Codex : {} · modèle Claude : {} · modèle OpenCode : {} · compte Claude : {} · cache de claude@termorcharness : {} (claude@natif : le sien) · {} passage(s) par cas et par moteur · codex@natif : outils de Codex, sandbox `workspace-write`, sans approbation · claude@natif : outils de Claude Code, sandbox Bash, éditions acceptées, autres demandes refusées · claude@bypass : idem en `bypassPermissions`, aucune approbation · repli de Claude après refus : {} · codex@termorcharness et claude@termorcharness : `run_code` dans le kernel, cartes accordées par --yes ({}).\n\n",
        kinds.iter().map(|k| k.name()).collect::<Vec<_>>().join(", "),
        options.model.as_deref().unwrap_or("défaut de Codex"),
        options.claude_model.as_deref().unwrap_or("défaut de Claude Code"),
        options.opencode_model.as_deref().unwrap_or("défaut d’OpenCode"),
        claude_account.as_deref().unwrap_or("aucun"),
        options
            .claude_cache_ttl()
            .map_or("défaut de Claude Code", |ttl| ttl.as_str()),
        repeat,
        if options.claude_refusal_fallback {
            "activé"
        } else {
            "désactivé (modèle épinglé)"
        },
        match options.grant.unwrap_or_default() {
            Scope::Once => "carte par carte",
            Scope::Turn => "une par tour, `--grant turn`",
            Scope::Task => "une par tâche, `--grant task`",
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
            "claudeRefusalFallback": options.claude_refusal_fallback,
            "claudeCacheTtl": options.claude_cache_ttl().map(|ttl| ttl.as_str()),
            "userRules": options.user_rules,
            "grant": options.grant.unwrap_or_default(),
            // `--workers`: offered to every termorcharness engine's task of this bench.
            "workers": options.workers,
        }),
    );
    let json = serde_json::to_string_pretty(&record).map_err(|e| e.to_string())?;
    std::fs::write(
        &path,
        format!("{header}{table}\n```json termorcharness-bench\n{json}\n```\n"),
    )
    .map_err(|e| e.to_string())?;
    println!("\n{}\n{}", paint(BOLD, "Benchmark"), table);
    println!("{}", paint(DIM, &format!("tableau : {}", path.display())));
    let verdict = usecase::bench_verdict(&reports);
    if verdict == Verdict::Invalid {
        let text = "banc invalide : au moins un passage ne mesure rien, ou aucun n'a tourné";
        println!("{}", paint(AMBER, text));
    }
    Ok(verdict)
}
