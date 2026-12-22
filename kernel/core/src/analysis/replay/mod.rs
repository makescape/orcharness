//! One task replayed event by event. The state of the current turn lives in
//! [`turns`]; what the engines report about themselves in [`engines`].
mod engines;
mod turns;

use super::{Finding, Severity, TaskSummary};
use orcharness_kernel_store::journal::Event;
use orcharness_kernel_store::redact;
use serde_json::Value;
use std::collections::HashMap;
use turns::Turn;

pub(super) fn text<'a>(value: &'a Value, key: &str) -> &'a str {
    value.get(key).and_then(Value::as_str).unwrap_or("")
}

pub(super) fn short(text: &str) -> String {
    const MAX: usize = 300;
    let text = text.trim();
    match text.char_indices().nth(MAX) {
        Some((cut, _)) => format!("{}…", &text[..cut]),
        None => text.to_owned(),
    }
}

pub(super) struct TaskCheck<'a> {
    findings: &'a mut Vec<Finding>,
    summary: TaskSummary,
    turn: Turn,
    tools_checked: bool,
    /// Tool calls made before the Codex tool list was checked.
    unchecked_calls: u32,
    unchecked_first: Option<Event>,
    closed_seen: bool,
    /// Per thread: running totals of all tokens and of cached input tokens.
    codex_tokens: HashMap<String, (u64, u64)>,
    claude_cost: crate::analysis::ClaudeCost,
    /// Cards a human allowed beyond themselves: id → (scope, turn).
    granted: HashMap<String, (String, Option<u32>)>,
    /// The permission mode of the task, as journaled (`ask` before the modes).
    mode: String,
    /// The first source of the task's contamination (`task.tainted`).
    tainted: Option<String>,
    /// Cards of a connection (`net.connect`): a background command raises them whenever it
    /// runs, and they may be answered in a later turn. Each must be by the end.
    connection_cards: HashMap<String, Event>,
}

impl<'a> TaskCheck<'a> {
    pub fn new(task_id: &str, findings: &'a mut Vec<Finding>) -> Self {
        Self {
            findings,
            summary: TaskSummary {
                task_id: task_id.into(),
                ..TaskSummary::default()
            },
            turn: Turn::default(),
            tools_checked: false,
            unchecked_calls: 0,
            unchecked_first: None,
            closed_seen: false,
            codex_tokens: HashMap::new(),
            claude_cost: Default::default(),
            granted: HashMap::new(),
            mode: "ask".into(),
            tainted: None,
            connection_cards: HashMap::new(),
        }
    }

    fn report(&mut self, severity: Severity, code: &'static str, event: &Event, message: String) {
        self.findings.push(Finding {
            severity,
            code,
            task_id: self.summary.task_id.clone(),
            turn: event.turn.or(self.turn.number),
            seq: Some(event.seq),
            message,
        });
    }

    pub fn event(&mut self, event: &Event) {
        if self.summary.first_ms == 0 {
            self.summary.first_ms = event.ts_ms;
        }
        self.summary.last_ms = event.ts_ms;
        let mut redacted = event.payload.clone();
        redact::redact_value(&mut redacted);
        if redacted != event.payload {
            self.report(
                Severity::Error,
                "journal.secret",
                event,
                format!("{}: a secret appears in clear in the journal", event.kind),
            );
        }
        if !self.turn_event(event) {
            self.engine_event(event);
        }
    }

    fn engine_is(&self, name: &str) -> bool {
        self.summary.engine.as_deref() == Some(name)
    }

    pub fn finish(mut self) -> TaskSummary {
        if self.turn.number.is_some() {
            let last = Event {
                seq: 0,
                ts_ms: self.summary.last_ms,
                task_id: self.summary.task_id.clone(),
                turn: self.turn.number,
                kind: String::new(),
                payload: Value::Null,
            };
            self.close_turn(&last, false);
        }
        if let Some(first) = self.unchecked_first.take() {
            let message = format!(
                "{} tool call(s) without a checked Codex tool list (engine.codex.tools)",
                self.unchecked_calls
            );
            self.report(Severity::Error, "engine.tools_unchecked", &first, message);
        }
        let mut cards: Vec<_> = std::mem::take(&mut self.connection_cards)
            .into_iter()
            .collect();
        cards.sort_by_key(|(_, event)| event.seq);
        for (card, event) in cards {
            let message = format!("connection card {card} without a decision");
            self.report(
                Severity::Error,
                "permission.card_unanswered",
                &event,
                message,
            );
        }
        if !self.codex_tokens.is_empty() {
            self.summary.tokens = Some(self.codex_tokens.values().map(|t| t.0).sum());
            self.summary.cached_tokens = Some(self.codex_tokens.values().map(|t| t.1).sum());
        }
        self.summary
    }
}
