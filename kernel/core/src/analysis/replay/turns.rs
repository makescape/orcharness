//! Life of a turn: consigne, tool requests, cards and decisions, cells, checkpoint.
use super::{short, text, TaskCheck};
use crate::analysis::{Finding, Severity};
use crate::taint::{TaintSource, EXITS};
use orcharness_kernel_store::journal::Event;
use serde_json::Value;
use std::collections::{HashMap, HashSet};

/// Tool id of the request waiting for its decision, then for its execution.
#[derive(Default)]
pub(super) struct Turn {
    pub(super) number: Option<u32>,
    pending_tool: Option<String>,
    decided: HashMap<String, bool>,
    open_cells: HashSet<String>,
    open_cards: HashMap<String, i64>,
    checkpoint: bool,
}

impl TaskCheck<'_> {
    /// `false`: not an event of the harness loop.
    pub(super) fn turn_event(&mut self, event: &Event) -> bool {
        let payload = &event.payload;
        if event.kind.starts_with("engine.") && payload["nativeExit"] == true {
            self.check_native_call(event);
            return false;
        }
        match event.kind.as_str() {
            "task.created" => {
                self.mode = text(payload, "permissionMode").to_owned();
                if self.mode.is_empty() {
                    self.mode = "ask".into();
                }
                self.summary.flags = payload.get("flags").cloned();
                self.summary.orcharness_version = payload
                    .get("orcharnessVersion")
                    .or_else(|| payload.get("termorchVersion"))
                    .and_then(Value::as_str)
                    .map(str::to_owned);
            }
            "task.mode_changed" => self.mode = text(payload, "to").to_owned(),
            "task.tainted" => {
                if self.tainted.is_none() {
                    let source = serde_json::from_value::<TaintSource>(payload["source"].clone());
                    self.tainted = Some(source.map_or_else(|_| "?".into(), |s| s.label()));
                }
            }
            "task.closed" => {
                self.summary.closed = true;
                self.closed_seen = true;
            }
            // Open again after a close or a stop: later turns are those of an open task.
            "task.reopened" => {
                self.summary.closed = false;
                self.closed_seen = false;
            }
            // An engine process that ended by itself (DEV-ESC-100); a stop for a cap is
            // orcharness's own doing. The next turn started a new one, or said why not.
            "task.engine_exited" if payload["cap"] != Value::Bool(true) => {
                self.report(
                    Severity::Warning,
                    "engine.exited",
                    event,
                    format!(
                        "engine process {} ended by itself during the session",
                        text(payload, "engine")
                    ),
                );
            }
            "task.engine_restart_refused" => {
                self.report(
                    Severity::Warning,
                    "engine.restart_refused",
                    event,
                    format!(
                        "engine {} not restarted: too many restarts in a short time",
                        text(payload, "engine")
                    ),
                );
            }
            // Written on reopening for a turn the stopped app never ended: its open
            // cells and cards were cut off with it, which this warning already says.
            "turn.interrupted" => {
                let number = event.turn.or(self.turn.number).unwrap_or(0);
                self.report(
                    Severity::Warning,
                    "turn.interrupted",
                    event,
                    format!("turn {number} interrupted by the app stopping, then resumed"),
                );
                self.turn = Turn::default();
                // The app stopped: no command is left to answer for.
                self.connection_cards.clear();
            }
            "turn.started" => {
                self.close_turn(event, true);
                self.summary.turns += 1;
                self.turn.number = event.turn;
                if self.summary.engine.is_none() {
                    self.summary.engine =
                        Some(text(payload, "engine").to_owned()).filter(|e| !e.is_empty());
                }
            }
            "turn.finished" => {
                if !self.turn.checkpoint {
                    self.report(
                        Severity::Error,
                        "turn.no_checkpoint",
                        event,
                        "turn finished without a checkpoint".into(),
                    );
                }
                self.end_turn(event);
            }
            "turn.failed" => {
                self.summary.turns_failed += 1;
                let message = format!("turn failed: {}", short(text(payload, "error")));
                self.report(Severity::Error, "turn.failed", event, message);
                self.end_turn(event);
            }
            "checkpoint.created" => self.turn.checkpoint = true,
            "tool.requested" => {
                let id = text(payload, "toolId").to_owned();
                if self.engine_is("orcharness") && !self.tools_checked {
                    self.unchecked_calls += 1;
                    if self.unchecked_first.is_none() {
                        self.unchecked_first = Some(event.clone());
                    }
                }
                self.turn.pending_tool = Some(id);
            }
            "permission.card" => {
                self.summary.cards += 1;
                let id = text(payload, "id").to_owned();
                // Answered whenever it is, in a later turn too: reconciled by the end.
                if text(payload, "name") == "net.connect" {
                    self.connection_cards.insert(id, event.clone());
                } else {
                    self.turn.open_cards.insert(id, event.seq);
                }
            }
            "permission.decided" => {
                let allow = payload
                    .pointer("/decision/decision")
                    .and_then(Value::as_str)
                    == Some("allow");
                if let Some(card) = payload.get("cardId").and_then(Value::as_str) {
                    self.turn.open_cards.remove(card);
                    self.connection_cards.remove(card);
                    let scope = text(payload, "scope");
                    if allow && matches!(scope, "turn" | "task") {
                        self.granted
                            .insert(card.to_owned(), (scope.to_owned(), event.turn));
                    }
                }
                if text(payload, "by") == "grant" {
                    self.check_grant(event);
                }
                if allow {
                    self.check_exit(event);
                }
                // Host calls are decided during the cell; only a tool waiting
                // for its decision takes this one. A connection of a background command
                // is decided whenever it comes, and is never the tool's.
                let waiting = match payload.get("connection") {
                    Some(_) => None,
                    None => self.turn.pending_tool.take(),
                };
                if let Some(tool) = waiting {
                    if !self.turn.open_cells.contains(&tool) {
                        if !allow {
                            self.summary.tools_denied += 1;
                        }
                        self.turn.decided.insert(tool, allow);
                    }
                }
            }
            "kernel.exec" => {
                let id = text(payload, "toolId").to_owned();
                if self.turn.decided.get(&id) != Some(&true) {
                    self.report(
                        Severity::Error,
                        "kernel.exec_without_decision",
                        event,
                        format!("cell {id} run without a journaled \"allow\" decision"),
                    );
                }
                self.summary.tools_executed += 1;
                self.turn.open_cells.insert(id);
            }
            "kernel.result" => {
                self.turn.open_cells.remove(text(payload, "toolId"));
            }
            // Refusals the policy decision did not count.
            "tool.denied" => {
                if text(payload, "source") == "engine"
                    || self.turn.decided.get(text(payload, "toolId")) == Some(&true)
                {
                    self.summary.tools_denied += 1;
                }
            }
            "kernel.started" if payload.get("stateLost") == Some(&Value::Bool(true)) => {
                self.summary.kernel_restarts += 1;
                self.report(
                    Severity::Warning,
                    "kernel.restarted",
                    event,
                    "kernel restarted: the Python state of the earlier cells is lost".into(),
                );
            }
            "kernel.files" if payload.get("error").is_some() => {
                let error = payload["error"].as_str().unwrap_or("?").to_owned();
                self.report(
                    Severity::Warning,
                    "kernel.files_unknown",
                    event,
                    format!("files changed by the cell unknown: {error}"),
                );
            }
            "kernel.files" => {}
            _ => return false,
        }
        true
    }

    /// A decision taken by a grant must point to a card a human allowed in
    /// this task with that scope; a `turn` grant only covers its own turn.
    fn check_grant(&mut self, event: &Event) {
        let grant = event.payload.get("grant").cloned().unwrap_or(Value::Null);
        let card = text(&grant, "cardId");
        let problem = match self.granted.get(card) {
            None => Some(format!("grouped grant without a granted card: \"{card}\"")),
            Some((scope, _)) if scope != text(&grant, "scope") => Some(format!(
                "grant of {card} used with the scope \"{}\" instead of \"{scope}\"",
                text(&grant, "scope")
            )),
            Some((scope, turn)) if scope == "turn" && *turn != event.turn => Some(format!(
                "grant of {card}, limited to its turn, used in another turn"
            )),
            Some(_) => None,
        };
        if let Some(message) = problem {
            self.report(Severity::Error, "permission.grant_unknown", event, message);
        }
    }

    /// After a `task.tainted`, a request that leaves the machine takes a card:
    /// allowed by the rules or by a grant, it left without one. Full access
    /// asks for nothing by design, so there it is only a warning. A native
    /// action is an exit when its decision says so (`nativeExit`): a journal
    /// written before that mark has none, and checks as it did.
    fn check_exit(&mut self, event: &Event) {
        let key = text(&event.payload, "key");
        let Some(source) = self.tainted.clone() else {
            return;
        };
        let native = event.payload["nativeExit"] == true;
        if key.is_empty() || !(native || EXITS.contains(&key)) {
            return;
        }
        let by = text(&event.payload, "by");
        // Docker's card covers its turn on purpose, contamination included, until the task
        // meets another secret file: `check_grant` judges what that grant covers. What the
        // engine's classifier let through (`engine`) is Docker as T3 Code runs it.
        if key == "host:command.docker" && matches!(by, "grant" | "engine") {
            return;
        }
        if self.mode == "full" {
            let message =
                format!("{key} without a card after taint by {source}, in Full access ({by})");
            self.report(Severity::Warning, "taint.exit_full_access", event, message);
        } else {
            let message = format!("{key} without a card after taint by {source} ({by})");
            self.report(Severity::Error, "taint.exit_without_card", event, message);
        }
    }

    /// A native call that may leave the machine, as the engine ran it. In Full
    /// access its engine asks nothing: this call is the only trace of the exit,
    /// a warning once the task is tainted. In the other modes the engine asks
    /// first, and that decision is what [`Self::check_exit`] judges.
    fn check_native_call(&mut self, event: &Event) {
        let Some(source) = self.tainted.clone() else {
            return;
        };
        if self.mode != "full" {
            return;
        }
        let tool = text(&event.payload, "nativeTool");
        let message =
            format!("native tool {tool} without a card after taint by {source}, in Full access");
        self.report(Severity::Warning, "taint.exit_full_access", event, message);
    }

    /// Normal end of a turn: everything opened in it must be closed.
    fn end_turn(&mut self, event: &Event) {
        let cells: Vec<String> = self.turn.open_cells.drain().collect();
        for cell in cells {
            self.report(
                Severity::Error,
                "kernel.exec_without_result",
                event,
                format!("cell {cell} without a journaled result"),
            );
        }
        let cards: Vec<String> = self.turn.open_cards.drain().map(|(id, _)| id).collect();
        for card in cards {
            self.report(
                Severity::Error,
                "permission.card_unanswered",
                event,
                format!("card {card} without a decision"),
            );
        }
        self.turn = Turn::default();
    }

    /// A turn still open when the next one starts (`interrupted`) or when the
    /// task ends: the process stopped mid-turn.
    pub(super) fn close_turn(&mut self, event: &Event, interrupted: bool) {
        let Some(number) = self.turn.number else {
            return;
        };
        let message = if interrupted {
            format!("turn {number} without a journaled end: another turn started")
        } else {
            format!("turn {number} without a journaled end: process stopped mid-turn?")
        };
        let severity = if interrupted || self.closed_seen {
            Severity::Error
        } else {
            Severity::Warning
        };
        self.findings.push(Finding {
            severity,
            code: "turn.unfinished",
            task_id: self.summary.task_id.clone(),
            turn: Some(number),
            seq: Some(event.seq),
            message,
        });
        self.turn = Turn::default();
    }
}
