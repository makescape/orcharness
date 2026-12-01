//! `search`: runs `termorcharness.grep` outside a task, on any checkout, to measure it.
//! With `search.index`, waits for the index, then compares every reply with a
//! scan of the same files: a difference is an error.
use crate::cli::Options;
use crate::term::{paint, BOLD, DIM, GREEN, RED};
use std::path::Path;
use std::time::{Duration, Instant};
use termorcharness::flags::Flag;
use termorcharness::git::files;
use termorcharness::search::index::Status;
use termorcharness::search::{
    GrepReply, GrepRequest, IndexConfig, IndexOptions, WorktreeSearch, DEFAULT_MAX_TEXT_BYTES,
};

const INDEX_TIMEOUT: Duration = Duration::from_secs(600);

pub fn search(options: &Options, dir: &str, pattern: &str) -> Result<bool, String> {
    let flags = options.flags()?;
    let checkout = files::checkout(Path::new(dir)).map_err(|e| e.to_string())?;
    let request = GrepRequest::new(pattern);
    request.validate().map_err(|e| e.to_string())?;
    let search = if flags.on(Flag::SearchIndex) {
        let store = options.data_dir().join("index");
        let cookies = store
            .join("cookies")
            .join(format!("cli-{}", std::process::id()));
        let started = Instant::now();
        let search = WorktreeSearch::with_index(
            &checkout.root,
            IndexOptions {
                config: IndexConfig {
                    store,
                    max_text_bytes: DEFAULT_MAX_TEXT_BYTES,
                },
                common_dir: checkout.common_dir.clone(),
                base: checkout.head.clone(),
                cookies: Some(cookies),
            },
        );
        match search.wait_for_index(INDEX_TIMEOUT) {
            Some(Status::Ready(index)) => eprintln!(
                "{}",
                paint(
                    DIM,
                    &format!(
                        "index {} prêt en {} ms · {} fichiers, {} indexés, {} Mio de texte · surveillance {}",
                        &index.meta.commit[..12.min(index.meta.commit.len())],
                        started.elapsed().as_millis(),
                        index.meta.files,
                        index.meta.indexed,
                        index.meta.text_bytes >> 20,
                        if search.watching() { "FSEvents" } else { "git" }
                    )
                )
            ),
            Some(Status::NotReady(state)) => eprintln!(
                "{}",
                paint(RED, &format!("index indisponible : {state:?} ; parcours"))
            ),
            None => unreachable!("with_index always has an index"),
        }
        search
    } else if flags.on(Flag::SearchGrep) {
        WorktreeSearch::new(&checkout.root)
    } else {
        return Err("search a besoin du flag search.grep (ou search.index)".into());
    };

    let repeat = options.repeat.unwrap_or(1);
    let mut same = true;
    for run in 1..=repeat {
        let reply = search.grep(&request).map_err(|e| e.to_string())?;
        if run == 1 {
            if options.json {
                println!(
                    "{}",
                    serde_json::to_string(&reply).map_err(|e| e.to_string())?
                );
            } else {
                print_lines(&reply);
            }
        }
        let mut line = timing(run, &reply);
        if flags.on(Flag::SearchIndex) {
            let scan = search.grep_scan(&request).map_err(|e| e.to_string())?;
            let equal = scan.matches == reply.matches && scan.limit_hit == reply.limit_hit;
            same &= equal;
            line += &format!(
                " · parcours {} ms : {}",
                scan.stats.elapsed_ms,
                if equal {
                    paint(GREEN, "identique")
                } else {
                    paint(RED, "DIFFÉRENT")
                }
            );
        }
        eprintln!("{line}");
    }
    Ok(same)
}

fn print_lines(reply: &GrepReply) {
    for hit in &reply.matches {
        for line in &hit.lines {
            let sep = if line.matched { ':' } else { '-' };
            println!("{}{sep}{}{sep}{}", hit.path, line.number, line.text);
        }
    }
}

fn timing(run: usize, reply: &GrepReply) -> String {
    let stats = &reply.stats;
    let mut line = format!(
        "{} {} ms · {:?} · {} candidat(s) · {} ligne(s) dans {} fichier(s)",
        paint(BOLD, &format!("#{run}")),
        stats.elapsed_ms,
        stats.engine,
        stats.candidates,
        reply.lines,
        reply.files,
    );
    if reply.limit_hit {
        line += " · limite atteinte";
    }
    if stats.skipped > 0 {
        line += &format!(" · {} ignoré(s)", stats.skipped);
    }
    line
}
