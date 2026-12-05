//! Live view of the committed events of a turn, one line or block per event.
use super::{indent, paint, AMBER, BOLD, DIM, GREEN, RED};
use serde_json::Value;
use termorcharness::journal::Event;
use termorcharness::EventSink;

pub struct Terminal;

impl EventSink for Terminal {
    fn publish(&self, event: &Event) {
        let p = &event.payload;
        let text = |key: &str| {
            p.get(key)
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned()
        };
        let line = match event.kind.as_str() {
            "turn.started" => format!("\n{} {}", paint(BOLD, "▌ Tour"), text("consigne")),
            "engine.message" | "engine.plan" => {
                format!("{}\n{}", paint(BOLD, "◆ agent"), indent(&text("text"), 60))
            }
            "engine.codex.reasoning" => paint(
                DIM,
                &format!(
                    "  … {}",
                    p["summary"]
                        .to_string()
                        .chars()
                        .take(200)
                        .collect::<String>()
                ),
            ),
            "engine.codex.declined" => paint(
                RED,
                &format!(
                    "  ✗ Codex a demandé {} : refusé (seul run_code est permis)",
                    text("method")
                ),
            ),
            "engine.codex.error" => paint(RED, &format!("  ! erreur Codex : {}", p["error"])),
            "tool.requested" => format!(
                "{}\n{}",
                paint(BOLD, "▸ run_code"),
                paint(
                    DIM,
                    &indent(p["input"]["code"].as_str().unwrap_or_default(), 14)
                )
            ),
            "kernel.started" => paint(
                DIM,
                &format!(
                    "  kernel Python {} (pid {}){}",
                    text("python"),
                    p["pid"],
                    if p["stateLost"] == true {
                        " · état perdu"
                    } else {
                        ""
                    }
                ),
            ),
            "kernel.output" => indent(&text("text"), 30),
            "kernel.result" => {
                let outcome = &p["outcome"];
                let status = outcome["status"].as_str().unwrap_or("?");
                let mut line = paint(
                    if status == "ok" { GREEN } else { RED },
                    &format!("  = {status} · {} ms", outcome["durationMs"]),
                );
                if let Some(value) = outcome["value"].as_str() {
                    line += &format!("\n{}", indent(value, 12));
                }
                if let Some(error) = outcome["error"].as_str() {
                    line += &format!("\n{}", paint(RED, &indent(error, 12)));
                }
                line
            }
            "host.result" => {
                let path = p["result"]["path"]
                    .as_str()
                    .map(|s| format!(" {s}"))
                    .unwrap_or_default();
                let summary = &p["summary"];
                if p["ok"] == true && p["method"] == "search.grep" && summary.is_object() {
                    let stats = &summary["stats"];
                    let mut line = format!(
                        "  ↳ {} : {} ligne(s) dans {} fichier(s) · {} · {} candidat(s) · {} ms",
                        text("method"),
                        summary["lines"],
                        summary["files"],
                        stats["engine"].as_str().unwrap_or("?"),
                        stats["candidates"],
                        stats["elapsedMs"]
                    );
                    if summary["limitHit"] == true {
                        line += " · limite atteinte";
                    }
                    paint(GREEN, &line)
                } else if p["ok"] == true {
                    paint(GREEN, &format!("  ↳ {}{path} : ok", text("method")))
                } else {
                    paint(
                        AMBER,
                        &format!("  ↳ {} : refusé · {}", text("method"), text("error")),
                    )
                }
            }
            "checkpoint.created" => {
                let files: Vec<String> = p["changes"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(|c| {
                        format!(
                            "{} {}",
                            c["status"].as_str().unwrap_or(""),
                            c["path"].as_str().unwrap_or("")
                        )
                    })
                    .collect();
                paint(
                    DIM,
                    &format!(
                        "  checkpoint {} · {}",
                        &text("commit")[..12.min(text("commit").len())],
                        if files.is_empty() {
                            "aucun changement".into()
                        } else {
                            files.join(", ")
                        }
                    ),
                )
            }
            "engine.codex.item" => {
                let item = &p["item"];
                match p["type"].as_str() {
                    Some("commandExecution") => {
                        let command = item["command"]
                            .as_str()
                            .map(str::to_owned)
                            .unwrap_or_else(|| item["command"].to_string());
                        let exit = item["exitCode"]
                            .as_i64()
                            .map_or("?".into(), |c| c.to_string());
                        let output = item["aggregatedOutput"].as_str().unwrap_or_default();
                        format!(
                            "{}\n{}\n{}",
                            paint(BOLD, "▸ commande Codex"),
                            paint(DIM, &indent(&command, 6)),
                            paint(
                                if exit == "0" { GREEN } else { RED },
                                &format!("  = exit {exit}\n{}", indent(output, 8))
                            )
                        )
                    }
                    Some("fileChange") => {
                        let paths: Vec<String> = item["changes"]
                            .as_array()
                            .into_iter()
                            .flatten()
                            .filter_map(|c| c["path"].as_str().map(str::to_owned))
                            .collect();
                        format!("{} {}", paint(BOLD, "▸ patch Codex"), paths.join(", "))
                    }
                    other => paint(DIM, &format!("  · item Codex {}", other.unwrap_or("?"))),
                }
            }
            "engine.codex.trace" => {
                let params = p["params"].to_string();
                paint(
                    DIM,
                    &format!(
                        "  · trace {} {}",
                        text("method"),
                        params.chars().take(300).collect::<String>()
                    ),
                )
            }
            "engine.claude.init" => {
                let tools: Vec<&str> = p["tools"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str)
                    .collect();
                paint(
                    DIM,
                    &format!(
                        "  Claude Code {} · {} · {} outil(s) : {}",
                        p["version"].as_str().unwrap_or("?"),
                        p["model"].as_str().unwrap_or("?"),
                        tools.len(),
                        tools.join(", ").chars().take(300).collect::<String>()
                    ),
                )
            }
            "engine.claude.refusal" => paint(
                AMBER,
                &format!(
                    "  ! refus du modèle {} ({}){}",
                    p["originalModel"].as_str().unwrap_or("?"),
                    p["category"].as_str().unwrap_or("sans catégorie"),
                    match p["fallbackModel"].as_str() {
                        Some(to) if p["fallback"] == true => format!(", repli sur {to}"),
                        _ => String::new(),
                    }
                ),
            ),
            "engine.claude.reasoning" => paint(
                DIM,
                &format!("  … {}", text("text").chars().take(200).collect::<String>()),
            ),
            "engine.claude.declined" => paint(
                RED,
                &format!(
                    "  ✗ Claude a demandé {} {} : refusé (seul run_code est permis)",
                    text("subtype"),
                    p["tool"].as_str().unwrap_or_default()
                ),
            ),
            "engine.claude.tool" => {
                let input = &p["input"];
                let shown = input["command"]
                    .as_str()
                    .or_else(|| input["file_path"].as_str())
                    .or_else(|| input["pattern"].as_str())
                    .map(str::to_owned)
                    .unwrap_or_else(|| input.to_string());
                format!(
                    "{}
{}",
                    paint(BOLD, &format!("▸ {} (Claude Code)", text("name"))),
                    paint(DIM, &indent(&shown, 6))
                )
            }
            "engine.claude.tool_result" => {
                let content = match &p["content"] {
                    Value::String(text) => text.clone(),
                    other => other
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter_map(|b| b["text"].as_str())
                        .collect::<Vec<_>>()
                        .join("\n"),
                };
                let failed = p["isError"] == true;
                paint(
                    if failed { RED } else { GREEN },
                    &format!(
                        "  = {}\n{}",
                        if failed { "erreur" } else { "ok" },
                        indent(&content, 8)
                    ),
                )
            }
            "turn.failed" => paint(RED, &format!("✗ tour en échec : {}", text("error"))),
            // Journaled, not shown: cards are asked by Prompt, the rest is noise in a terminal.
            _ => return,
        };
        println!("{line}");
    }
}
