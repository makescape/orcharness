//! A worker declares an outcome, never the identity or authority to accept it.
use super::{Harness, HarnessError, MissionOutcome, MissionWorkerReport, Task};
use crate::engine::{Engine, ToolResult, ToolSpec};
use serde::Deserialize;
use serde_json::{json, Value};

const REPORTED: &str = "mission.worker_report";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Declaration {
    outcome: MissionOutcome,
    summary: String,
    changed_files: Vec<String>,
    problems: Vec<String>,
    question: Option<String>,
}

impl Harness {
    /// Only tasks assigned before launch can send a mission report.
    pub fn mission_report_tool(&self, task_id: &str) -> Result<Option<ToolSpec>, HarnessError> {
        if !self.missions_enabled() || !self.is_mission_worker(task_id)? {
            return Ok(None);
        }
        Ok(Some(ToolSpec {
            name: "report".into(),
            description: "End your assigned turn with one report. State the outcome, a concise summary, the changed repository paths and remaining problems. For blocked only, ask one question. The host verifies the result separately.".into(),
            input_schema: json!({
                "type":"object", "additionalProperties": false,
                "properties":{
                    "outcome":{"type":"string","enum":["succeeded","failed","blocked"]},
                    "summary":{"type":"string","minLength":1,"maxLength":1200},
                    "changed_files":{"type":"array","maxItems":64,"items":{"type":"string"}},
                    "problems":{"type":"array","maxItems":16,"items":{"type":"string"}},
                    "question":{"type":"string","minLength":1,"maxLength":2048}
                },
                "required":["outcome","summary","changed_files","problems"]
            }),
        }))
    }

    pub(in crate::harness) fn submit_worker_report(
        &self,
        task: &Task,
        id: String,
        input: Value,
        engine: Option<&dyn Engine>,
    ) -> Result<ToolResult, HarnessError> {
        let deny = |message: &str| {
            Ok(ToolResult::Denied {
                id: id.clone(),
                reason: message.into(),
            })
        };
        if !self.missions_enabled() || !self.is_mission_worker(&task.id)? {
            return deny("report is available only to an assigned mission worker");
        }
        let Some(engine) = engine else {
            return deny("a mission report needs the worker engine identity");
        };
        let Ok(declaration) = serde_json::from_value::<Declaration>(input) else {
            return deny("report needs outcome, summary, changed_files, problems and a question only when blocked");
        };
        let session = match engine.runtime_session() {
            Some(session) => session,
            None if !engine.loads_sessions() => task.id.clone(),
            None => return deny("the native worker session has not been identified"),
        };
        let report = MissionWorkerReport {
            attempt_id: task.id.clone(),
            worker_session: session,
            worker_provider: engine.id().into(),
            outcome: declaration.outcome,
            summary: declaration.summary,
            changed_files: declaration.changed_files,
            problems: declaration.problems,
            question: declaration.question,
        };
        if !report.valid(&task.id) {
            return deny(
                "report exceeds its bounds, contains invalid paths or has an invalid question",
            );
        }
        if self
            .journal
            .task_kinds(&[&task.id], &[REPORTED])?
            .iter()
            .any(|e| e.turn == Some(task.turn))
        {
            return deny("this worker turn already submitted its report");
        }
        self.record(
            &task.id,
            Some(task.turn),
            REPORTED,
            json!({"toolId":id,"report":report}),
        )?;
        Ok(ToolResult::Completed {
            id,
            output: json!({"status":"recorded","message":"End this turn. The report awaits verification."}),
            images: Vec::new(),
        })
    }

    pub(super) fn next_worker_report(
        &self,
        task: &str,
        after: i64,
    ) -> Result<Option<(i64, MissionWorkerReport)>, HarnessError> {
        self.journal
            .task_kinds(&[task], &[REPORTED])?
            .into_iter()
            .find(|event| event.seq > after)
            .map(|event| {
                serde_json::from_value(event.payload["report"].clone())
                    .map(|report| (event.seq, report))
                    .map_err(|_| HarnessError::Plan("invalid journaled mission report".into()))
            })
            .transpose()
    }
}
