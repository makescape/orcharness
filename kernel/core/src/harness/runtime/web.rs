//! A single auxiliary inference with no kernel, counted as a sub-agent of the turn.
//! A sub-agent's own search is counted with that sub-agent.
use crate::engine::{Engine, EngineError, EngineStep, TokenUsage};
use crate::harness::budget::Spend;
use crate::harness::host::TurnHandler;
use crate::harness::web::MAX_SEARCH_RESPONSE;
use crate::harness::{AgentDeadline, HarnessError};
use serde_json::{json, Value};

/// Whom an auxiliary inference is journaled and counted for: a cell of the task, or one of
/// its sub-agents.
pub(in crate::harness) trait Auxiliary {
    /// `false`: the journal is unavailable.
    fn note(&mut self, kind: &str, payload: Value) -> bool;
    /// `None`: the engine gave no complete report of what it used.
    fn count(&mut self, engine: &str, usage: Option<Vec<TokenUsage>>) -> Result<(), HarnessError>;
    /// What must stop the turn once the call has returned.
    fn fail(&mut self, error: HarnessError);
}

impl Auxiliary for TurnHandler<'_> {
    fn note(&mut self, kind: &str, payload: Value) -> bool {
        self.record(kind, payload)
    }

    fn count(&mut self, engine: &str, usage: Option<Vec<TokenUsage>>) -> Result<(), HarnessError> {
        let measured = usage.is_some();
        let stop = self.harness.count_agents(
            &self.task_id,
            self.spend,
            self.turn,
            &self.tool_id,
            &[(engine.to_owned(), engine.to_owned(), usage)],
        )?;
        match stop {
            Some(stop) if measured => Err(stop),
            _ => Ok(()),
        }
    }

    fn fail(&mut self, error: HarnessError) {
        self.failure.get_or_insert(error);
    }
}

impl dyn Auxiliary + '_ {
    pub(in crate::harness) fn web_inference(
        &mut self,
        engine: &mut dyn Engine,
        prompt: &str,
        deadline: &AgentDeadline,
        interrupted: &dyn Fn() -> bool,
    ) -> Result<String, String> {
        let name = engine.id().to_owned();
        if !self.note(
            "runtime.auxiliary_started",
            json!({"role": "web_search", "engine": name, "version": engine.cli_version()}),
        ) {
            return Err("journal unavailable: web search refused".into());
        }
        let mut meter = Spend::default();
        let mut answer = None;
        let mut searched = false;
        let mut started = false;
        let mut usage_complete = false;
        let mut report_usage = |report: &[TokenUsage]| -> Result<(), HarnessError> {
            let delta = meter.report(report);
            // The same report twice: nothing more was used, and nothing is missing.
            match delta.is_empty() {
                true => Ok(()),
                false => self.count(&name, Some(delta)),
            }
        };
        let result = (|| -> Result<(), HarnessError> {
            deadline.remaining().map_err(EngineError)?;
            if interrupted() {
                return Err(EngineError("web search interrupted".into()).into());
            }
            started = true;
            engine.start_turn(prompt)?;
            loop {
                let step = engine.next_guarded(None, &mut || {
                    deadline.remaining().map_err(EngineError)?;
                    if interrupted() {
                        return Err(EngineError("web search interrupted".into()));
                    }
                    Ok(())
                })?;
                match step {
                    EngineStep::Usage(report) => report_usage(&report)?,
                    EngineStep::Done => {
                        usage_complete = true;
                        return Ok(());
                    }
                    EngineStep::Say { text } if text.len() <= MAX_SEARCH_RESPONSE => {
                        answer = Some(text)
                    }
                    EngineStep::Say { .. } => {
                        return Err(EngineError("web search response too large".into()).into())
                    }
                    EngineStep::Event { kind, .. } if kind == "web.search_performed" => {
                        searched = true
                    }
                    EngineStep::Event { .. } | EngineStep::Delta { .. } => {}
                    _ => {
                        return Err(
                            EngineError("unexpected tool request during web search".into()).into(),
                        )
                    }
                }
            }
        })();
        let receipt_error = if let Err(error) = &result {
            if started {
                let receipt = engine.stop_with_usage(&error.to_string());
                usage_complete = receipt.complete;
                report_usage(&receipt.report).err()
            } else {
                None
            }
        } else {
            None
        };
        let measured = meter.measured() && usage_complete;
        let metering = if started && !measured {
            self.count(&name, None)
        } else {
            Ok(())
        };
        let result = result.and(metering);
        let ok = result.is_ok() && searched && measured && answer.is_some();
        self.note(
            "runtime.auxiliary_finished",
            json!({
                "role":"web_search", "engine":name, "ok":ok, "measured":measured,
            }),
        );
        if let Some(error) = receipt_error {
            self.fail(error);
        }
        if let Err(error) = result {
            if matches!(error, HarnessError::Engine(_)) {
                return Err(error.to_string());
            }
            self.fail(error);
            return Err("could not update the task budget for web search".into());
        }
        if !measured {
            return Err("the web search engine did not report complete usage".into());
        }
        if !searched {
            return Err("the engine did not perform a native web search".into());
        }
        answer.ok_or("web search returned no answer".into())
    }
}
