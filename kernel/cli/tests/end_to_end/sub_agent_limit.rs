//! DEV-ESC-117: a sub-agent that keeps acting after its limit of cells is stopped at a
//! hard bound, whatever kind of action it repeats; its coordinator's turn goes on with
//! what it said.
use crate::support::{harness, repo, tempdir, Collect};
use orcharness_kernel::engine::{Engine, EngineError, EngineStep, ScriptedEngine, ToolResult};
use orcharness_kernel::harness::AgentSource;
use orcharness_kernel::permissions::{Decision, StaticApprover};
use serde_json::json;
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

/// Says something once, then acts without end: a refused tool call, or a request for a
/// native permission, never a cell (no kernel needed).
struct Endless {
    calls: Arc<AtomicUsize>,
    native: bool,
}

impl Engine for Endless {
    fn name(&self) -> &str {
        "endless"
    }

    fn start_turn(&mut self, _prompt: &str) -> Result<(), EngineError> {
        Ok(())
    }

    fn next(&mut self, _last: Option<ToolResult>) -> Result<EngineStep, EngineError> {
        let n = self.calls.fetch_add(1, Ordering::SeqCst);
        if n == 0 {
            return Ok(EngineStep::Say {
                text: "Rapport partiel".into(),
            });
        }
        assert!(n < 1000, "the sub-agent was never stopped");
        Ok(match self.native {
            true => EngineStep::NativePermission {
                id: format!("p{n}"),
                name: "bash".into(),
                input: json!({}),
                exit: false,
            },
            false => EngineStep::UseTool {
                id: format!("t{n}"),
                name: "run_code".into(),
                input: json!({}),
            },
        })
    }
}

struct Source {
    calls: Arc<AtomicUsize>,
    native: bool,
}

impl AgentSource for Source {
    fn home_engine(&self) -> &str {
        "endless"
    }

    fn engines(&self) -> Vec<String> {
        vec!["endless".into()]
    }

    fn connect(
        &self,
        _engine: &str,
        _: &Path,
        _: &str,
        _: Option<&str>,
    ) -> Result<Box<dyn Engine>, String> {
        Ok(Box::new(Endless {
            calls: Arc::clone(&self.calls),
            native: self.native,
        }))
    }
}

#[test]
fn a_sub_agent_that_keeps_acting_is_stopped_at_a_hard_bound() {
    for native in [false, true] {
        let dir = tempdir();
        let repo = repo(dir.path());
        let h = harness(
            dir.path(),
            Arc::new(StaticApprover(Decision::Allow)),
            Arc::new(Collect::default()),
        );
        let id = format!("limit-{native}");
        let mut task = h.create_task(&repo, &id, "HEAD").unwrap();
        let calls = Arc::new(AtomicUsize::new(0));
        task.set_agents(Arc::new(Source {
            calls: Arc::clone(&calls),
            native,
        }));
        let mut engine = ScriptedEngine::new(vec![
            EngineStep::UseTool {
                id: "d1".into(),
                name: "delegate".into(),
                input: json!({ "agents": [{ "engine": "endless", "title": "T", "prompt": "P" }] }),
            },
            EngineStep::Say {
                text: "Suite du tour".into(),
            },
        ]);
        h.run_turn(&mut task, "Délègue", &mut engine).unwrap();
        // One word, then 60 cells and 5 refusals past them, then stopped.
        assert_eq!(calls.load(Ordering::SeqCst), 1 + 66, "native: {native}");
        let events = h.journal().task_events(&id).unwrap();
        let finished = events
            .iter()
            .find(|e| e.kind == "agent.finished")
            .expect("agent.finished");
        assert_eq!(finished.payload["ok"], false);
        assert_eq!(finished.payload["reason"], "cell_limit");
        let text = finished.payload["text"].as_str().unwrap();
        assert!(text.starts_with("Rapport partiel"), "{text}");
        assert!(
            events
                .iter()
                .any(|e| e.kind == "engine.message" && e.payload["text"] == "Suite du tour"),
            "the coordinator's turn went on"
        );
        h.close_task(task).unwrap();
    }
}
