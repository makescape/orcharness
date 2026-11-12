//! What a native engine's own tools show the harness: the events of their calls.
use super::super::{Harness, HarnessError, Task};
use crate::engine::NativeToolFacts;
use crate::taint::TaintSource;
use serde_json::{json, Value};

impl Harness {
    /// Journals an event of a native tool as `engine.<kind>`. What it may have shown
    /// the model taints the task first ([`native_tool_sources`]), so the next exit of
    /// the same turn already meets [`crate::taint::guard`]. A call that may leave the
    /// machine is marked (`nativeExit`, with the taint label once the task is
    /// tainted): in Full access no request reaches the harness, and this mark is
    /// what `journal check` reads (`taint.exit_full_access`).
    pub(super) fn native_tool(
        &self,
        task: &mut Task,
        turn: u32,
        kind: &str,
        mut payload: Value,
        tool: &NativeToolFacts,
    ) -> Result<(), HarnessError> {
        for source in self.native_tool_sources(&task.id, &payload, tool) {
            self.taint(&task.id, turn, &mut task.taint, source, &tool.id)?;
        }
        if tool.called && tool.exit {
            if !payload.is_object() {
                payload = json!({ "data": payload });
            }
            payload["nativeExit"] = json!(true);
            payload["nativeTool"] = json!(tool.name);
            let sources = task.taint.sources();
            if !sources.is_empty() {
                payload["taint"] = json!(crate::taint::card_label(sources));
            }
        }
        self.record(&task.id, Some(turn), &format!("engine.{kind}"), payload)
            .map(drop)
    }

    /// What an event of a native tool taints: a file marked secret its call names
    /// ([`crate::taint::native_tool_files`]), a secret the redaction would remove
    /// from it, or a known value it holds. The driver forwards the tool's result to
    /// the model as it is: the journal's copy is redacted and masked, the model's
    /// was not.
    pub(in crate::harness) fn native_tool_sources(
        &self,
        task_id: &str,
        payload: &Value,
        tool: &NativeToolFacts,
    ) -> Vec<TaintSource> {
        let mut sources: Vec<TaintSource> = crate::taint::native_tool_files(tool)
            .into_iter()
            .map(|path| TaintSource::File { path })
            .collect();
        if crate::taint::value_holds_secret(payload) {
            sources.push(TaintSource::redacted("native", Some(&tool.name)));
        }
        if let Some(values) = self.secret_values(task_id) {
            for hit in values.find_in_value(payload) {
                sources.push(TaintSource::masked("native", Some(&tool.name), &hit));
            }
        }
        sources
    }
}
