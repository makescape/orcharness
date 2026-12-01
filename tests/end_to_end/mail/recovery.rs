//! Durable-prefix crash recovery at the worker tool's output and receipt boundary.
use super::*;

struct FinishTaintedThenRead {
    inbox: Arc<Inbox>,
    name: &'static str,
    read: bool,
}
impl Engine for FinishTaintedThenRead {
    fn name(&self) -> &str {
        "scripted"
    }
    fn start_turn(&mut self, _: &str) -> Result<(), EngineError> {
        Ok(())
    }
    fn next(&mut self, last: Option<ToolResult>) -> Result<EngineStep, EngineError> {
        if self.read {
            let Some(ToolResult::Completed { output, .. }) = last else {
                panic!("missing worker output")
            };
            assert!(!output["stdout"]
                .as_str()
                .unwrap()
                .contains("worker-secret-value-123456"));
            return Ok(EngineStep::Done);
        }
        self.read = true;
        let harness = self.inbox.harness.upgrade().unwrap();
        {
            let mut tasks = self.inbox.tasks.lock().unwrap();
            let worker = tasks.get_mut("mail-c-w1").unwrap();
            let secret = termorcharness_core::engine_env::SecretValue::new(
                "worker-secret-value-123456".into(),
            );
            harness
                .add_known_secrets(worker, "WORKER_SECRET", [&secret])
                .unwrap();
            let mut report = ScriptedEngine::new(vec![EngineStep::Say {
                text: "Report: worker-secret-value-123456".into(),
            }]);
            harness
                .run_turn(worker, "Finish with a masked report", &mut report)
                .unwrap();
        }
        let input = if self.name == "wait" {
            json!({"tasks":["api"],"timeout":1})
        } else {
            json!({"task":"api"})
        };
        Ok(tool("read-tainted", self.name, input))
    }
}

#[test]
fn mail_wait_and_result_taint_survives_crash_before_output_and_before_acknowledgement() {
    for name in ["wait", "result"] {
        for crash_after_output in [false, true] {
            let Some((dir, harness, inbox, mut task)) = setup() else {
                return;
            };
            let mut engine = FinishTaintedThenRead {
                inbox: Arc::clone(&inbox),
                name,
                read: false,
            };
            harness
                .run_turn(
                    &mut task,
                    "Read a worker finishing during this turn",
                    &mut engine,
                )
                .unwrap();
            let events = harness.journal().task_events("mail-c").unwrap();
            let taint = events
                .iter()
                .filter(|e| e.kind == "task.tainted")
                .map(|e| e.seq)
                .max()
                .unwrap();
            let output = events
                .iter()
                .find(|e| e.kind == "tool.result" && e.payload["toolId"] == "read-tainted")
                .unwrap();
            let read = events
                .iter()
                .find(|e| e.kind == "mail.read" && e.payload["ids"] == json!(["f-mail-c-w1-1"]))
                .unwrap();
            assert!(taint < output.seq && output.seq < read.seq, "{name}");
            let through = if crash_after_output {
                output.seq
            } else {
                taint
            };
            inbox.close("mail-c-w1");
            harness.close_task(task).unwrap();
            drop(engine);
            drop(inbox);
            drop(harness);
            // Retain exactly the writes durable at the simulated crash boundary.
            let db = rusqlite::Connection::open(dir.path().join("data/journal.sqlite3")).unwrap();
            db.execute("DELETE FROM events_fts WHERE rowid > ?1", [through])
                .unwrap();
            db.execute("DELETE FROM events WHERE seq > ?1", [through])
                .unwrap();
            drop(db);
            let mut config = HarnessConfig::new(dir.path().join("data"));
            config.flags = Flags::load(
                &config.data_dir,
                Some("orchestration.mail,orchestration.wake"),
                &[],
            )
            .unwrap();
            let harness = Harness::open(
                config,
                Arc::new(StaticApprover(Decision::Allow)),
                Arc::new(NullSink),
            )
            .unwrap();
            let reopened = harness.reopen_task("mail-c").unwrap();
            assert!(reopened.task.taint().iter().any(|s| matches!(s, termorcharness_core::taint::TaintSource::Worker { task } if task == "mail-c-w1")));
            assert!(reopened
                .task
                .taint()
                .iter()
                .any(|s| matches!(s, termorcharness_core::taint::TaintSource::Masked { .. })));
            let events = harness.journal().task_events("mail-c").unwrap();
            assert_eq!(
                events
                    .iter()
                    .any(|e| e.kind == "tool.result" && e.payload["toolId"] == "read-tainted"),
                crash_after_output
            );
            assert!(!events.iter().any(|e| e.kind == "mail.read"));
            assert!(harness
                .pending_mail("mail-c")
                .unwrap()
                .iter()
                .any(|m| m.id == "f-mail-c-w1-1"));
            harness.close_task(reopened.task).unwrap();
        }
    }
}

#[test]
fn mail_compaction_retains_the_earliest_kept_turns_mail_from_the_complete_journal() {
    struct Summary {
        inputs: Arc<Mutex<Vec<String>>>,
        actor: ScriptedEngine,
    }
    impl Engine for Summary {
        fn name(&self) -> &str {
            "summary"
        }
        fn start_turn(&mut self, prompt: &str) -> Result<(), EngineError> {
            self.inputs.lock().unwrap().push(prompt.into());
            self.actor.start_turn(prompt)
        }
        fn next(&mut self, last: Option<ToolResult>) -> Result<EngineStep, EngineError> {
            self.actor.next(last)
        }
    }
    struct Compacting {
        summary_inputs: Arc<Mutex<Vec<String>>>,
        prompt: String,
    }
    impl Engine for Compacting {
        fn name(&self) -> &str {
            "compacting"
        }
        fn supports_runtime(&self) -> bool {
            true
        }
        fn runtime_session(&self) -> Option<String> {
            Some("mail-compaction-session".into())
        }
        fn reset_context(&mut self) -> Result<(), EngineError> {
            Ok(())
        }
        fn start_turn(&mut self, prompt: &str) -> Result<(), EngineError> {
            self.prompt = prompt.into();
            Ok(())
        }
        fn next(&mut self, _: Option<ToolResult>) -> Result<EngineStep, EngineError> {
            Ok(EngineStep::Done)
        }
        fn auxiliary(&self, _: &str) -> Result<Box<dyn Engine>, EngineError> {
            Ok(Box::new(Summary {
                inputs: Arc::clone(&self.summary_inputs),
                actor: ScriptedEngine::new(vec![EngineStep::Say {
                    text: "Summary of old exchanges".into(),
                }]),
            }))
        }
    }
    let Some((_dir, harness, inbox, mut coordinator)) = setup() else {
        return;
    };
    let mut engine = Compacting {
        summary_inputs: Arc::default(),
        prompt: String::new(),
    };
    {
        let mut tasks = inbox.tasks.lock().unwrap();
        let worker = tasks.get_mut("mail-c-w1").unwrap();
        harness
            .configure_runtime(
                worker,
                termorcharness::harness::RuntimeOptions {
                    context: true,
                    ..Default::default()
                },
            )
            .unwrap();
        harness
            .run_turn(worker, "Old exchange to summarize", &mut engine)
            .unwrap();
    }
    send(&harness, &mut coordinator, "EARLIEST_RETAINED_MAIL");
    {
        let mut tasks = inbox.tasks.lock().unwrap();
        let worker = tasks.get_mut("mail-c-w1").unwrap();
        harness
            .run_turn(worker, "Earliest retained human request", &mut engine)
            .unwrap();
        harness
            .run_turn(worker, "Latest retained human request", &mut engine)
            .unwrap();
        harness.request_compaction(worker).unwrap();
        harness
            .run_turn(worker, "Continue after compaction", &mut engine)
            .unwrap();
    }
    let inputs = engine.summary_inputs.lock().unwrap();
    assert_eq!(inputs.len(), 1);
    assert!(inputs[0].contains("Old exchange to summarize"));
    assert!(!inputs[0].contains("EARLIEST_RETAINED_MAIL"));
    let events = harness.journal().task_events("mail-c-w1").unwrap();
    let compacted = events
        .iter()
        .find(|e| e.kind == "runtime.compacted")
        .unwrap();
    let retained = compacted.payload["recent"].as_str().unwrap();
    assert!(retained.contains("EARLIEST_RETAINED_MAIL"), "{retained}");
    assert!(retained.contains("Messages from your coordinator"));
    assert!(retained.contains("Earliest retained human request"));
    assert!(engine.prompt.contains("EARLIEST_RETAINED_MAIL"));
    inbox.close("mail-c-w1");
    harness.close_task(coordinator).unwrap();
}
