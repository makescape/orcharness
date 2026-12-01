//! Events reported by the engines themselves: reasoning, the tools they ran
//! in native modes, refusals, model changes and limits. Stateless.
//!
//! An ACP agent journals under its own id (`engine.opencode.reasoning`), which this
//! crate does not know: [`acp`] reads them by their last segment.
use super::emit::{capped, flat_text, str_of, Emit};
use crate::transcript::model::{Block, Entry, Executor, Role};
use serde_json::{json, Value};

pub(super) fn project(emit: &Emit) -> Vec<Entry> {
    let p = &emit.event.payload;
    match emit.event.kind.as_str() {
        "engine.claude.reasoning" | "engine.codex.reasoning" => {
            let text = match emit.event.kind.as_str() {
                "engine.codex.reasoning" => flat_text(&p["summary"]),
                _ => str_of(p, "text").to_owned(),
            };
            if text.trim().is_empty() {
                return Vec::new();
            }
            vec![emit.entry(
                Role::Assistant,
                vec![Block::Reasoning {
                    text: capped(&text),
                }],
            )]
        }
        "engine.claude.thinking_resumed" => {
            vec![emit.notice("Raisonnement repris après une coupure.".into())]
        }
        "engine.claude.tool" => vec![tool_use(
            emit,
            str_of(p, "id"),
            str_of(p, "name"),
            p.get("input").cloned().unwrap_or(Value::Null),
        )],
        "engine.claude.tool_result" => {
            let status = if p["isError"] == true { "error" } else { "ok" };
            let output = flat_text(&p["content"]);
            vec![emit.result(str_of(p, "toolUseId"), status, &output, None)]
        }
        "engine.opencode.native_tool" => {
            let data = &p["data"];
            match str_of(p, "event") {
                "session.tool.input.started" => vec![tool_use(
                    emit,
                    str_of(data, "id"),
                    str_of(data, "name"),
                    Value::Null,
                )],
                "session.tool.called" => vec![tool_use(
                    emit,
                    str_of(data, "id"),
                    str_of(data, "name"),
                    data["input"].clone(),
                )],
                "session.tool.success" => {
                    vec![emit.result(str_of(data, "id"), "ok", &flat_text(&data["content"]), None)]
                }
                "session.tool.failed" => vec![emit.result(
                    str_of(data, "id"),
                    "error",
                    &flat_text(&data["content"]),
                    Some(flat_text(&data["error"])),
                )],
                _ => Vec::new(),
            }
        }
        "engine.opencode.error" => vec![emit.notice(flat_text(p))],
        "engine.opencode.interrupted" => vec![emit.notice("Tour interrompu".into())],
        "engine.opencode.form" => vec![emit.notice(str_of(p, "title").into())],
        "engine.opencode.form_answered" => {
            if p["answer"].is_null() {
                vec![emit.notice("Question ignorée".into())]
            } else {
                vec![emit.entry(
                    Role::User,
                    vec![Block::Text {
                        text: flat_text(&p["answer"]),
                    }],
                )]
            }
        }
        "engine.codex.item" => codex_item(emit),
        "engine.claude.declined" | "engine.codex.declined" => vec![emit.notice(
            format!(
                "engine asked for {} {}: declined, only run_code is allowed",
                str_of(p, "subtype"),
                p.get("tool")
                    .or_else(|| p.get("method"))
                    .map(flat_text)
                    .unwrap_or_default()
            )
            .trim_end()
            .to_owned(),
        )],
        "engine.claude.refusal" => vec![emit.notice(format!(
            "model {} refused ({})",
            str_of(p, "originalModel"),
            p.get("category")
                .and_then(Value::as_str)
                .unwrap_or("no category")
        ))],
        // The engine's first answer names its model (`previous` null): not a change, so
        // not a notice. Same rule as the analysis replay (`engine.model_changed`).
        "engine.claude.model" if !p["previous"].is_null() => vec![emit.notice(format!(
            "model is now {} (was {})",
            flat_text(&p["model"]),
            flat_text(&p["previous"])
        ))],
        // The engine's own compaction, not the harness's (`runtime.compacted`).
        kind @ ("engine.claude.compacted"
        | "engine.claude.compaction_failed"
        | "engine.codex.compacted") => compaction(&kind["engine.".len()..], p)
            .map(|text| vec![emit.notice(text)])
            .unwrap_or_default(),
        // An auxiliary session's events stay out of the thread, except its compactions: they
        // say which session's context the engine compacted.
        "runtime.auxiliary_event" => compaction(str_of(p, "kind"), &p["payload"])
            .map(|text| {
                let role = match str_of(p, "role") {
                    "review" => "Relecteur".to_owned(),
                    "summary" => "Résumé du contexte".to_owned(),
                    other => format!("Session auxiliaire {other}"),
                };
                vec![emit.notice(format!("{role} · {text}"))]
            })
            .unwrap_or_default(),
        "engine.codex.error" => vec![emit.notice(flat_text(&p["error"]))],
        "engine.codex.warning" => vec![emit.notice(capped(&flat_text(&p["message"])))],
        // Only the limits that stopped or slowed the engine.
        "engine.claude.rate_limit" if p["rate_limit_info"]["status"] != "allowed" => {
            let info = &p["rate_limit_info"];
            vec![emit.notice(format!(
                "rate limit {}: {}",
                str_of(info, "rateLimitType"),
                str_of(info, "status")
            ))]
        }
        // A message the user sent during the turn, injected into it: the user's, in place.
        "engine.steered" => {
            let mut entries = vec![emit.text(Role::User, str_of(p, "text"))];
            if p["images"]
                .as_array()
                .is_some_and(|images| !images.is_empty())
            {
                let labels: Vec<&str> = p["images"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(|image| str_of(image, "label"))
                    .collect();
                entries.push(emit.notice(format!("Images jointes : {}.", labels.join(", "))));
            }
            entries
        }
        // The images the user joined to the turn's message, by their labels.
        "engine.user_images" => {
            let labels: Vec<&str> = p["images"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|image| str_of(image, "label"))
                .collect();
            vec![emit.notice(format!("Images jointes : {}.", labels.join(", ")))]
        }
        // A quota window of Codex past one of Claude Code's warning thresholds.
        "engine.codex.rate_limits" => p["windows"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|window| {
                emit.notice(format!(
                    "Quota {} utilisé à {} % (seuil d’alerte : {} %).",
                    str_of(window, "limit"),
                    flat_text(&window["usedPercent"]),
                    flat_text(&window["threshold"])
                ))
            })
            .collect(),
        // A relay after a refused turn (`quota_fallback` with a cause): what was decided,
        // as `relay key=value … · reason` for a window to say in its words.
        kind if kind.ends_with(".quota_fallback") && !p["cause"].is_null() => {
            vec![emit.notice(relay_notice(p))]
        }
        kind => acp(emit, kind),
    }
}

/// `relay decision=wait from=claude to=- limit=seven_day resets=<ms> due=<ms> · <reason>`:
/// `-` for what is unknown. The values never hold a space: ids, window names, numbers.
pub(super) fn relay_notice(p: &Value) -> String {
    let word = |value: &Value| match value {
        Value::String(text) if !text.is_empty() => text.replace(char::is_whitespace, "_"),
        Value::Number(number) => number.to_string(),
        _ => "-".into(),
    };
    let resets = if p["resetsAtMs"].is_null() {
        &p["window"]["resetsAtMs"]
    } else {
        &p["resetsAtMs"]
    };
    format!(
        "relay decision={} from={} to={} limit={} resets={} due={} · {}",
        word(&p["decision"]),
        word(&p["from"]),
        word(&p["to"]),
        word(&p["cause"]["refusal"]["limit"]),
        word(resets),
        word(&p["dueMs"]),
        str_of(p, "reason")
    )
}

/// The notice of an engine compaction, by the engine event's kind without `engine.`
/// (as an auxiliary session journals it); `None` for any other event.
fn compaction(kind: &str, p: &Value) -> Option<String> {
    Some(match kind {
        "claude.compacted" => claude_compaction(p),
        "claude.compaction_failed" => match p["error"].as_str().filter(|e| !e.trim().is_empty()) {
            Some(error) => format!(
                "Échec de la compaction du contexte par Claude Code : {}",
                capped(error)
            ),
            None => "Échec de la compaction du contexte par Claude Code.".into(),
        },
        "codex.compacted" => "Contexte compacté par Codex.".into(),
        _ => return None,
    })
}

/// `Contexte compacté par Claude Code (automatique) : 181000 → 42000 jetons.`, with only
/// what the boundary said: no trigger, no size after, or neither.
fn claude_compaction(p: &Value) -> String {
    let trigger = match p["trigger"].as_str() {
        Some("auto") => " (automatique)",
        Some("manual") => " (manuelle)",
        _ => "",
    };
    let sizes = match (p["preTokens"].as_u64(), p["postTokens"].as_u64()) {
        (Some(pre), Some(post)) => format!(" : {pre} → {post} jetons"),
        (Some(pre), None) => format!(" : {pre} jetons avant"),
        _ => String::new(),
    };
    format!("Contexte compacté par Claude Code{trigger}{sizes}.")
}

/// `engine.<agent>.<what>` of an ACP agent (DEV-ESC-69): its reasoning, a refusal and
/// a permission termorcharness declined. Its own tool calls stay out: the one that does the
/// work is the `run_code` cell, already in the thread, and any other stops the session.
fn acp(emit: &Emit, kind: &str) -> Vec<Entry> {
    let Some(what) = kind
        .strip_prefix("engine.")
        .and_then(|rest| rest.split_once('.'))
        .filter(|(agent, _)| !matches!(*agent, "codex" | "claude"))
        .map(|(_, what)| what)
    else {
        return Vec::new();
    };
    let p = &emit.event.payload;
    match what {
        "reasoning" => {
            let text = str_of(p, "text");
            if text.trim().is_empty() {
                return Vec::new();
            }
            vec![emit.entry(
                Role::Assistant,
                vec![Block::Reasoning { text: capped(text) }],
            )]
        }
        "refusal" => vec![emit.notice(format!("model refused ({})", str_of(p, "stopReason")))],
        // `allow_once` is the card of the cell that does the work: nothing to say.
        "permission" if !str_of(p, "answer").starts_with("allow") => {
            let what = [str_of(p, "kind"), str_of(p, "title")]
                .into_iter()
                .filter(|part| !part.is_empty())
                .collect::<Vec<_>>()
                .join(" ");
            let what = if what.is_empty() {
                "a tool".into()
            } else {
                what
            };
            vec![emit.notice(format!(
                "engine asked for permission {what}: declined, only run_code is allowed"
            ))]
        }
        _ => Vec::new(),
    }
}

fn tool_use(emit: &Emit, id: &str, name: &str, input: Value) -> Entry {
    emit.entry(
        Role::Assistant,
        vec![Block::ToolUse {
            id: id.into(),
            name: name.into(),
            input,
            executor: Executor::Engine,
        }],
    )
}

/// A command or a patch run by Codex itself: its call and its result.
fn codex_item(emit: &Emit) -> Vec<Entry> {
    let p = &emit.event.payload;
    let item = &p["item"];
    let id = str_of(item, "id");
    let (name, input, output) = match str_of(p, "type") {
        "commandExecution" => (
            "shell",
            json!({ "command": item["command"] }),
            flat_text(&item["aggregatedOutput"]),
        ),
        "fileChange" => (
            "apply_patch",
            json!({ "changes": item["changes"] }),
            String::new(),
        ),
        other => {
            let other = if other.is_empty() { "?" } else { other };
            return vec![emit.notice(format!("Codex item {other}"))];
        }
    };
    let status = match (item["exitCode"].as_i64(), str_of(item, "status")) {
        (Some(0), _) | (None, "completed") | (None, "") => "ok",
        _ => "error",
    };
    vec![
        tool_use(emit, id, name, input),
        emit.result(id, status, &output, None),
    ]
}

#[cfg(test)]
mod tests {
    use crate::journal::Journal;
    use crate::transcript::model::{Block, Executor, Role};
    use crate::transcript::project;
    use serde_json::json;
    use std::path::Path;

    fn journal(dir: &Path) -> Journal {
        Journal::open(dir.join("journal.sqlite3")).unwrap()
    }

    #[test]
    fn engine_tools_are_kept_with_their_results() {
        let dir = tempfile::tempdir().unwrap();
        let journal = journal(dir.path());
        let add = |kind: &str, payload| {
            journal.append("t", Some(1), kind, payload).unwrap();
        };
        add(
            "engine.claude.tool",
            json!({ "id": "u1", "name": "Bash", "input": { "command": "ls" } }),
        );
        add(
            "engine.claude.tool_result",
            json!({ "toolUseId": "u1", "isError": true, "content": [{ "type": "text", "text": "non" }] }),
        );
        add(
            "engine.codex.item",
            json!({ "type": "commandExecution", "item": { "id": "i1", "command": "ls", "exitCode": 2, "aggregatedOutput": "x" } }),
        );
        add(
            "engine.claude.rate_limit",
            json!({ "rate_limit_info": { "status": "allowed", "rateLimitType": "five_hour" } }),
        );
        add(
            "engine.claude.rate_limit",
            json!({ "rate_limit_info": { "status": "rejected", "rateLimitType": "five_hour" } }),
        );
        add(
            "engine.codex.warning",
            json!({ "message": "Code Mode is unavailable" }),
        );
        // The first model an engine names is no change; a later different one is.
        add(
            "engine.claude.model",
            json!({ "model": "claude-sonnet-5-5", "previous": null, "parent": null }),
        );
        add(
            "engine.claude.model",
            json!({ "model": "claude-opus-5-5", "previous": "claude-sonnet-5-5", "parent": null }),
        );
        let entries = project(&journal.task_events("t").unwrap());
        assert_eq!(entries.len(), 7);
        assert_eq!(
            entries[6].content[0],
            Block::Notice {
                kind: "engine.claude.model".into(),
                text: "model is now claude-opus-5-5 (was claude-sonnet-5-5)".into()
            }
        );
        assert_eq!(
            entries[4].content[0],
            Block::Notice {
                kind: "engine.claude.rate_limit".into(),
                text: "rate limit five_hour: rejected".into()
            }
        );
        assert!(
            matches!(&entries[5].content[0], Block::Notice { text, .. } if text == "Code Mode is unavailable")
        );
        assert!(matches!(
            &entries[0].content[0],
            Block::ToolUse { executor: Executor::Engine, name, .. } if name == "Bash"
        ));
        assert!(matches!(
            &entries[1].content[0],
            Block::ToolResult { status, output, .. } if status == "error" && output == "non"
        ));
        assert!(matches!(
            &entries[3].content[0],
            Block::ToolResult { status, tool_use_id, .. } if status == "error" && tool_use_id == "i1"
        ));
    }

    #[test]
    fn the_images_joined_to_a_message_are_a_notice_of_their_labels() {
        let dir = tempfile::tempdir().unwrap();
        let journal = journal(dir.path());
        let image =
            |label: &str| json!({ "sha256": "ab", "mimeType": "image/png", "label": label });
        journal
            .append(
                "t",
                Some(1),
                "engine.user_images",
                json!({ "images": [image("capture.png"), image("image 2")] }),
            )
            .unwrap();
        let entries = project(&journal.task_events("t").unwrap());
        assert_eq!(
            entries[0].content[0],
            Block::Notice {
                kind: "engine.user_images".into(),
                text: "Images jointes : capture.png, image 2.".into()
            }
        );
    }

    #[test]
    fn a_message_steered_into_a_turn_is_the_user_s_in_place() {
        let dir = tempfile::tempdir().unwrap();
        let journal = journal(dir.path());
        journal
            .append(
                "t",
                Some(1),
                "engine.steered",
                json!({ "text": "Et vérifie le README", "images": [] }),
            )
            .unwrap();
        let entries = project(&journal.task_events("t").unwrap());
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].role, Role::User);
        assert_eq!(
            entries[0].content[0],
            Block::Text {
                text: "Et vérifie le README".into()
            }
        );
    }

    #[test]
    fn a_codex_quota_warning_is_a_notice_per_window_crossed() {
        let dir = tempfile::tempdir().unwrap();
        let journal = journal(dir.path());
        journal
            .append(
                "t",
                Some(1),
                "engine.codex.rate_limits",
                json!({ "windows": [{
                    "limit": "codex-secondary", "usedPercent": 85, "threshold": 75,
                    "windowDurationMins": 10080, "resetsAt": 1_800_500_000,
                }] }),
            )
            .unwrap();
        let entries = project(&journal.task_events("t").unwrap());
        assert_eq!(entries.len(), 1);
        assert_eq!(
            entries[0].content[0],
            Block::Notice {
                kind: "engine.codex.rate_limits".into(),
                text: "Quota codex-secondary utilisé à 85 % (seuil d’alerte : 75 %).".into()
            }
        );
    }

    #[test]
    fn an_engine_compaction_is_a_notice_with_what_the_engine_said() {
        let dir = tempfile::tempdir().unwrap();
        let journal = journal(dir.path());
        let add = |kind: &str, payload| {
            journal.append("t", Some(1), kind, payload).unwrap();
        };
        add(
            "engine.claude.compacted",
            json!({ "trigger": "auto", "preTokens": 181000, "postTokens": 42000, "durationMs": 9100 }),
        );
        add(
            "engine.claude.compacted",
            json!({ "trigger": "manual", "preTokens": 90000, "postTokens": null, "durationMs": null }),
        );
        add(
            "engine.claude.compacted",
            json!({ "trigger": null, "preTokens": null, "postTokens": null, "durationMs": null }),
        );
        add(
            "engine.claude.compaction_failed",
            json!({ "error": "trop long" }),
        );
        add("engine.claude.compaction_failed", json!({ "error": null }));
        add(
            "engine.codex.compacted",
            json!({ "id": "cc-1", "turnId": "U1" }),
        );
        let notices: Vec<_> = project(&journal.task_events("t").unwrap())
            .into_iter()
            .map(|entry| match &entry.content[0] {
                Block::Notice { text, .. } => text.clone(),
                other => panic!("{other:?}"),
            })
            .collect();
        assert_eq!(
            notices,
            [
                "Contexte compacté par Claude Code (automatique) : 181000 → 42000 jetons.",
                "Contexte compacté par Claude Code (manuelle) : 90000 jetons avant.",
                "Contexte compacté par Claude Code.",
                "Échec de la compaction du contexte par Claude Code : trop long",
                "Échec de la compaction du contexte par Claude Code.",
                "Contexte compacté par Codex.",
            ]
        );
    }

    #[test]
    fn an_auxiliary_session_compaction_is_a_notice_that_names_its_role() {
        let dir = tempfile::tempdir().unwrap();
        let journal = journal(dir.path());
        let add = |payload| {
            journal
                .append("t", Some(1), "runtime.auxiliary_event", payload)
                .unwrap();
        };
        add(json!({ "role": "review", "kind": "claude.compacted",
            "payload": { "trigger": "auto", "preTokens": 150000, "postTokens": 30000, "durationMs": 5000 } }));
        add(
            json!({ "role": "summary", "kind": "codex.compacted", "payload": { "id": "cc-2", "turnId": "U2" } }),
        );
        add(
            json!({ "role": "review", "kind": "claude.compaction_failed", "payload": { "error": "trop long" } }),
        );
        add(json!({ "role": "other", "kind": "codex.compacted", "payload": { "id": "cc-3" } }));
        // Every other event of an auxiliary session stays out of the thread.
        add(
            json!({ "role": "review", "kind": "claude.reasoning", "payload": { "text": "secret" } }),
        );
        let notices: Vec<_> = project(&journal.task_events("t").unwrap())
            .into_iter()
            .map(|entry| match &entry.content[0] {
                Block::Notice { text, .. } => text.clone(),
                other => panic!("{other:?}"),
            })
            .collect();
        assert_eq!(
            notices,
            [
                "Relecteur · Contexte compacté par Claude Code (automatique) : 150000 → 30000 jetons.",
                "Résumé du contexte · Contexte compacté par Codex.",
                "Relecteur · Échec de la compaction du contexte par Claude Code : trop long",
                "Session auxiliaire other · Contexte compacté par Codex.",
            ]
        );
    }

    #[test]
    fn a_relay_decision_is_a_notice_and_a_dispatch_decision_is_not() {
        let dir = tempfile::tempdir().unwrap();
        let journal = journal(dir.path());
        let add = |kind: &str, payload| {
            journal.append("t", Some(2), kind, payload).unwrap();
        };
        // Before a dispatch: said by `task.engine_changed`, not here.
        add(
            "engine.claude.quota_fallback",
            json!({ "decision": "switch", "from": "claude", "to": "codex", "reason": "r" }),
        );
        add(
            "engine.claude.quota_fallback",
            json!({
                "decision": "wait", "from": "claude", "to": null, "dueMs": 1_800_000_030_000_i64,
                "resetsAtMs": 1_800_000_000_000_i64,
                "reason": "quota de claude épuisé, aucune instance de secours disponible : attente",
                "cause": { "failedSeq": 7, "refusal": { "kind": "quota", "limit": "seven_day" } },
            }),
        );
        add(
            "engine.scripted.quota_fallback",
            json!({
                "decision": "switch", "from": "scripted", "to": "scripted-b",
                "window": { "limit": "seven_day", "resetsAtMs": null },
                "reason": "quota de scripted épuisé : bascule sur scripted-b",
                "cause": { "failedSeq": 9, "refusal": { "kind": "quota", "limit": "seven_day" } },
            }),
        );
        let entries = project(&journal.task_events("t").unwrap());
        assert_eq!(entries.len(), 2);
        assert_eq!(
            entries[0].content[0],
            Block::Notice {
                kind: "engine.claude.quota_fallback".into(),
                text: "relay decision=wait from=claude to=- limit=seven_day resets=1800000000000 \
                    due=1800000030000 · quota de claude épuisé, aucune instance de secours disponible : attente"
                    .into()
            }
        );
        assert_eq!(
            entries[1].content[0],
            Block::Notice {
                kind: "engine.scripted.quota_fallback".into(),
                text: "relay decision=switch from=scripted to=scripted-b limit=seven_day resets=- \
                    due=- · quota de scripted épuisé : bascule sur scripted-b"
                    .into()
            }
        );
    }

    #[test]
    fn an_acp_agent_shows_its_reasoning_refusals_and_declined_permissions() {
        let dir = tempfile::tempdir().unwrap();
        let journal = journal(dir.path());
        let add = |kind: &str, payload| {
            journal.append("t", Some(1), kind, payload).unwrap();
        };
        add(
            "engine.opencode.reasoning",
            json!({ "text": "Je lis le CSV." }),
        );
        add("engine.opencode.reasoning", json!({ "text": "  " }));
        add(
            "engine.opencode.tool",
            json!({ "toolCallId": "c1", "title": "kernel_run_code", "kind": "other" }),
        );
        add(
            "engine.opencode.permission",
            json!({ "toolCallId": "c1", "title": "kernel_run_code", "kind": "other", "answer": "allow_once" }),
        );
        add(
            "engine.opencode.permission",
            json!({ "toolCallId": "c2", "title": "https://example.com", "kind": "fetch", "answer": "reject_once" }),
        );
        add(
            "engine.opencode.refusal",
            json!({ "stopReason": "refusal" }),
        );
        add("engine.opencode.usage", json!({ "measured": false }));
        add("engine.opencode.context", json!({ "measured": false }));
        // Codex and Claude keep their own reading: no second entry for them.
        add(
            "engine.codex.permission",
            json!({ "answer": "reject_once" }),
        );
        let entries = project(&journal.task_events("t").unwrap());
        assert_eq!(entries.len(), 3, "{entries:?}");
        assert_eq!(
            entries[0].content[0],
            Block::Reasoning {
                text: "Je lis le CSV.".into()
            }
        );
        assert!(matches!(
            &entries[1].content[0],
            Block::Notice { kind, text } if kind == "engine.opencode.permission"
                && text == "engine asked for permission fetch https://example.com: declined, only run_code is allowed"
        ));
        assert!(matches!(
            &entries[2].content[0],
            Block::Notice { text, .. } if text == "model refused (refusal)"
        ));
    }
}
