//! What the engines report: checked tool lists, usage, model changes,
//! refusals and limits of the provider.
use super::{short, text, TaskCheck};
use crate::analysis::Severity;
use crate::engine::DELEGATE_TOOL;
use crate::engine_tools::WORKER_TOOLS;
use escape_store::journal::Event;
use serde_json::Value;

/// The tool every escape session of Claude Code has.
const RUN_CODE_TOOL: &str = "run_code";

impl TaskCheck<'_> {
    pub(super) fn engine_event(&mut self, event: &Event) {
        let payload = &event.payload;
        match event.kind.as_str() {
            "engine.codex.tools" => self.tools_checked = true,
            "engine.codex.usage" => {
                let thread = text(payload, "threadId").to_owned();
                let count = |field: &str| {
                    payload
                        .pointer(&format!("/tokenUsage/total/{field}"))
                        .and_then(Value::as_u64)
                        .unwrap_or(0)
                };
                let (total, cached) = (count("totalTokens"), count("cachedInputTokens"));
                let entry = self.codex_tokens.entry(thread).or_default();
                *entry = (entry.0.max(total), entry.1.max(cached));
            }
            "engine.claude.usage" => {
                self.claude_cost.add(payload);
                self.summary.cost_usd = self.claude_cost.total();
            }
            "engine.claude.init" if self.engine_is("escape-claude") => {
                let tools: Vec<&str> = payload
                    .get("tools")
                    .and_then(Value::as_array)
                    .map(|t| t.iter().filter_map(Value::as_str).collect())
                    .unwrap_or_default();
                // Only the harness's own tools, `run_code` among them: `delegate` in a session
                // that delegates, the worker tools in one given workers (the engine refuses a
                // turn that lists another before it starts, `check_init`). The server is
                // `kernel` since DEV-ESC-60 (07/11/2026); older journals say `escape`.
                fn own(tool: &str) -> Option<&str> {
                    tool.strip_prefix("mcp__kernel__")
                        .or_else(|| tool.strip_prefix("mcp__escape__"))
                }
                let known = |name: &str| {
                    name == RUN_CODE_TOOL || name == DELEGATE_TOOL || WORKER_TOOLS.contains(&name)
                };
                let expected = tools.iter().all(|tool| own(tool).is_some_and(known))
                    && tools.iter().any(|tool| own(tool) == Some(RUN_CODE_TOOL));
                if !expected {
                    self.report(
                        Severity::Error,
                        "engine.tools_unexpected",
                        event,
                        format!(
                            "Claude Code expose {tools:?} : un outil hors de ceux du harnais, ou pas run_code"
                        ),
                    );
                }
            }
            "engine.claude.model" if !payload["previous"].is_null() => {
                let message = format!(
                    "modèle changé en cours de session : {} → {}",
                    text(payload, "previous"),
                    text(payload, "model")
                );
                self.report(Severity::Warning, "engine.model_changed", event, message);
            }
            "engine.codex.model.rerouted" => {
                let message = format!(
                    "modèle redirigé par Codex : {}",
                    short(&payload.to_string())
                );
                self.report(Severity::Warning, "engine.model_changed", event, message);
            }
            "engine.claude.refusal" => {
                let message = format!(
                    "refus du fournisseur ({}) sur {}",
                    text(payload, "category"),
                    text(payload, "originalModel")
                );
                self.report(Severity::Warning, "engine.refusal", event, message);
            }
            "engine.claude.rate_limit" => {
                let status = payload
                    .pointer("/rate_limit_info/status")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                if !status.is_empty() && status != "allowed" {
                    let message = format!("limite d'abonnement : {status}");
                    self.report(Severity::Warning, "engine.rate_limit", event, message);
                }
            }
            "engine.codex.warning" | "engine.codex.error" | "engine.codex.configWarning" => {
                let message = format!("Codex : {}", short(text(payload, "message")));
                self.report(Severity::Warning, "engine.warning", event, message);
            }
            "engine.codex.declined" | "engine.claude.declined" => {
                let method = text(payload, "method");
                let method = if method.is_empty() {
                    text(payload, "subtype")
                } else {
                    method
                };
                let message = format!("demande du moteur refusée par escape : {method}");
                self.report(Severity::Info, "engine.declined", event, message);
            }
            _ => {}
        }
    }
}
