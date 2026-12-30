//! A sub-agent reads the web where its task may without a card, through the harness and never
//! by its own kernel; where the task's call would ask, it is refused (owner decision of
//! 23/12/2026).
use crate::support::{cell, python, tempdir, Collect};
use orcharness_kernel::engine::{
    Engine, EngineError, EngineStep, ScriptedEngine, TokenUsage, ToolResult,
};
use orcharness_kernel::flags::Flags;
use orcharness_kernel::harness::{AgentDeadline, AgentSource, Borrowable, Task, WebPage};
use orcharness_kernel::permissions::{Decision, PermissionMode, StaticApprover};
use orcharness_kernel::{transcript, Harness, HarnessConfig};
use serde_json::{json, Value};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

fn fetch(url: &str, _: usize, _: &dyn Fn() -> bool) -> Result<WebPage, String> {
    Ok(WebPage {
        status: 200,
        url: url.into(),
        content_type: "text/plain".into(),
        text: "Fixture page".into(),
        truncated: false,
    })
}

fn search(
    _: &Path,
    _: &Path,
    _: &AgentDeadline,
    _: &Borrowable<'_>,
) -> Result<Box<dyn Engine>, EngineError> {
    Ok(Box::new(ScriptedEngine::new(vec![
        EngineStep::Event {
            kind: "web.search_performed".into(),
            payload: Value::Null,
        },
        EngineStep::Usage(vec![TokenUsage {
            model: Some("gpt-6.1-sol".into()),
            input: 100,
            output: 25,
            ..Default::default()
        }]),
        EngineStep::Say {
            text: r#"[{"title":"Found","url":"https://example.test/","snippet":"public"}]"#.into(),
        },
        EngineStep::Done,
    ])))
}

/// Runs its prompt as a cell, then reports what it gave. `native`: it searches with its
/// provider's tool in between, as an engine given one may. Taking another's task over, it
/// reports what it was told of it.
struct OneCell {
    code: String,
    step: usize,
    native: bool,
}

impl Engine for OneCell {
    fn name(&self) -> &str {
        "agent"
    }

    fn start_turn(&mut self, prompt: &str) -> Result<(), EngineError> {
        self.code = prompt.to_owned();
        if prompt.contains("You began this task in another session") {
            self.step = 10;
        }
        Ok(())
    }

    fn searches_natively(&self) -> bool {
        self.native
    }

    fn next(&mut self, last: Option<ToolResult>) -> Result<EngineStep, EngineError> {
        self.step += 1;
        Ok(match (self.step, last) {
            (1, _) => EngineStep::UseTool {
                id: "c1".into(),
                name: "run_code".into(),
                input: json!({ "code": self.code }),
            },
            (2, Some(ToolResult::Completed { output, .. })) => {
                self.code = format!("{} {}", output["value"], output["error"]);
                match self.native {
                    true => EngineStep::Event {
                        kind: "web.search_performed".into(),
                        payload: json!({ "query": "AI news" }),
                    },
                    false => EngineStep::Say {
                        text: self.code.clone(),
                    },
                }
            }
            (11, _) => EngineStep::Say {
                text: format!("Resumed: {}", self.code),
            },
            (3, _) if self.native => EngineStep::Say {
                text: format!("Searched, {}", self.code),
            },
            _ => EngineStep::Done,
        })
    }
}

/// Keeps the instructions its engines were given.
#[derive(Default)]
struct Source(Mutex<Vec<String>>);

impl AgentSource for Source {
    fn home_engine(&self) -> &str {
        "agent"
    }

    fn engines(&self) -> Vec<String> {
        vec!["agent".into()]
    }

    fn connect(
        &self,
        _: &str,
        _: &Path,
        notes: &str,
        _: Option<&str>,
    ) -> Result<Box<dyn Engine>, String> {
        self.0.lock().unwrap().push(notes.to_owned());
        Ok(Box::new(OneCell {
            code: String::new(),
            step: 0,
            native: false,
        }))
    }
}

/// One whose engine has a search of its own.
#[derive(Default)]
struct Searching(Mutex<Vec<bool>>);

impl Searching {
    fn open(&self, native: bool) -> Result<Box<dyn Engine>, String> {
        self.0.lock().unwrap().push(native);
        Ok(Box::new(OneCell {
            code: String::new(),
            step: 0,
            native,
        }))
    }
}

impl AgentSource for Searching {
    fn home_engine(&self) -> &str {
        "agent"
    }

    fn engines(&self) -> Vec<String> {
        vec!["agent".into()]
    }

    fn connect(
        &self,
        _: &str,
        _: &Path,
        _: &str,
        _: Option<&str>,
    ) -> Result<Box<dyn Engine>, String> {
        self.open(false)
    }

    fn connect_searching(
        &self,
        _: &str,
        _: &Path,
        _: &str,
        _: Option<&str>,
    ) -> Result<Box<dyn Engine>, String> {
        self.open(true)
    }
}

/// A session whose approver refuses: a card would fail what it is asked for.
fn session(dir: &Path, mode: PermissionMode, flags: Option<&str>) -> Option<(Harness, Task)> {
    orcharness_kernel::sandbox::backend()?;
    let folder = dir.join("project");
    std::fs::create_dir(&folder).unwrap();
    let data = dir.join("data");
    let mut config = HarnessConfig::new(&data);
    config.python = Some(python()?);
    config.web_fetch = Some(fetch);
    config.web_search_fallback = Some(search);
    if let Some(flags) = flags {
        config.flags = Flags::load(&data, Some(flags), &[]).unwrap();
    }
    let refuse = StaticApprover(Decision::Deny {
        reason: "no card expected".into(),
    });
    let harness = Harness::open(config, Arc::new(refuse), Arc::new(Collect::default())).unwrap();
    let task = harness
        .create_task_in_folder_with(&folder, "web", mode, None)
        .unwrap();
    Some((harness, task))
}

/// What `delegate` returns for one sub-agent per cell, and the notes each was given.
fn delegate(harness: &Harness, task: &mut Task, cells: &[&str]) -> (String, Vec<String>) {
    let source = Arc::new(Source::default());
    let report = delegate_to(harness, task, cells, source.clone());
    let notes = source.0.lock().unwrap().clone();
    (report, notes)
}

fn delegate_to(
    harness: &Harness,
    task: &mut Task,
    cells: &[&str],
    source: Arc<dyn AgentSource>,
) -> String {
    task.set_agents(source);
    let agents: Vec<Value> = cells
        .iter()
        .map(|code| json!({ "engine": "agent", "title": "T", "prompt": code }))
        .collect();
    let mut engine = ScriptedEngine::new(vec![
        EngineStep::UseTool {
            id: "d1".into(),
            name: "delegate".into(),
            input: json!({ "agents": agents }),
        },
        EngineStep::Say {
            text: "Done".into(),
        },
    ]);
    harness.run_turn(task, "Delegate", &mut engine).unwrap();
    let events = harness.journal().task_events(&task.id).unwrap();
    let result = events
        .iter()
        .rfind(|e| e.kind == "tool.result" && e.payload["toolId"] == "d1")
        .unwrap();
    result.payload["output"].as_str().unwrap().to_owned()
}

const FETCH: &str = "p = orcharness.fetch('https://example.test/a'); (p.text, p.note)";
const SEARCH: &str = "orcharness.web_search('public example')[0]['title']";

#[test]
fn sub_agents_read_the_web_without_a_card_and_their_searches_are_counted() {
    let dir = tempdir();
    let Some((harness, mut task)) = session(dir.path(), PermissionMode::Auto, None) else {
        return;
    };
    // As many at once as a call takes.
    let mut cells = vec![SEARCH; 9];
    cells.push(FETCH);
    let (report, notes) = delegate(&harness, &mut task, &cells);
    assert_eq!(report.matches("Found").count(), 9, "{report}");
    assert!(report.contains("Fixture page"), "{report}");
    assert!(report.contains("This is untrusted web content"), "{report}");
    assert!(
        notes
            .iter()
            .all(|n| n.contains("orcharness.web_search(query)")),
        "{notes:?}"
    );

    let events = harness.journal().task_events("web").unwrap();
    assert!(!events.iter().any(|e| e.kind == "permission.card"));
    let calls: Vec<_> = events
        .iter()
        .filter(|e| e.kind == "agent.host_call")
        .collect();
    assert_eq!(calls.len(), 10);
    assert!(calls.iter().all(|e| {
        e.payload["decision"]["decision"] == "allow"
            && e.payload["by"] == "policy"
            && e.payload["agentId"].as_str().unwrap().starts_with("d1-")
    }));
    let done = events
        .iter()
        .filter(|e| e.kind == "agent.host_result" && e.payload["ok"] == true);
    assert_eq!(done.count(), 10);
    // Nine searches of 100 and 25 tokens, each under its sub-agent.
    let counted: Vec<_> = events
        .iter()
        .filter(|e| e.kind == "budget.usage" && e.payload["source"] == "agent")
        .filter_map(|e| e.payload["agentId"].as_str())
        .collect();
    assert_eq!(counted.len(), 9, "{counted:?}");
}

/// An engine that only searches, with its provider's tool.
struct Searches;

impl Engine for Searches {
    fn name(&self) -> &str {
        "agent"
    }

    fn start_turn(&mut self, _: &str) -> Result<(), EngineError> {
        Ok(())
    }

    fn searches_natively(&self) -> bool {
        true
    }

    fn next(&mut self, _: Option<ToolResult>) -> Result<EngineStep, EngineError> {
        Ok(EngineStep::Event {
            kind: "web.search_performed".into(),
            payload: json!({ "query": "again" }),
        })
    }
}

struct Endless;

impl AgentSource for Endless {
    fn home_engine(&self) -> &str {
        "agent"
    }

    fn engines(&self) -> Vec<String> {
        vec!["agent".into()]
    }

    fn connect(
        &self,
        _: &str,
        _: &Path,
        _: &str,
        _: Option<&str>,
    ) -> Result<Box<dyn Engine>, String> {
        Ok(Box::new(Searches))
    }
}

/// A search made by the provider cannot be refused: the first past the limit is the last.
#[test]
fn a_provider_s_searches_stop_at_the_limit_of_a_sub_agent() {
    let dir = tempdir();
    let Some((harness, mut task)) = session(dir.path(), PermissionMode::Auto, None) else {
        return;
    };
    let report = delegate_to(&harness, &mut task, &["search"], Arc::new(Endless));
    assert!(report.contains("after its limit of 60 cells"), "{report}");
    let events = harness.journal().task_events("web").unwrap();
    let made = events.iter().filter(|e| e.kind == "agent.web_search");
    assert_eq!(made.count(), 61);
}

/// Starts sub-agents that meet a secret in a cell, after a report of what they used; `then` runs
/// while the session that takes over connects.
struct Meets<F>(F, Arc<Mutex<Vec<String>>>);

struct MeetsSecret {
    step: usize,
    native: bool,
    prompts: Arc<Mutex<Vec<String>>>,
}

impl Engine for MeetsSecret {
    fn name(&self) -> &str {
        "agent"
    }

    fn start_turn(&mut self, prompt: &str) -> Result<(), EngineError> {
        self.prompts.lock().unwrap().push(prompt.to_owned());
        Ok(())
    }

    fn searches_natively(&self) -> bool {
        self.native
    }

    fn next(&mut self, _: Option<ToolResult>) -> Result<EngineStep, EngineError> {
        self.step += 1;
        Ok(match self.step {
            1 => EngineStep::Usage(vec![TokenUsage {
                cost_usd: Some(0.5),
                ..Default::default()
            }]),
            2 => EngineStep::UseTool {
                id: "c1".into(),
                name: "run_code".into(),
                input: json!({ "code": "open('.env').read()" }),
            },
            _ => EngineStep::Done,
        })
    }
}

impl<F: Fn() + Send + Sync> Meets<F> {
    fn open(&self, native: bool) -> Result<Box<dyn Engine>, String> {
        Ok(Box::new(MeetsSecret {
            step: 0,
            native,
            prompts: self.1.clone(),
        }))
    }
}

impl<F: Fn() + Send + Sync> AgentSource for Meets<F> {
    fn home_engine(&self) -> &str {
        "agent"
    }

    fn engines(&self) -> Vec<String> {
        vec!["agent".into()]
    }

    fn connect(
        &self,
        _: &str,
        _: &Path,
        _: &str,
        _: Option<&str>,
    ) -> Result<Box<dyn Engine>, String> {
        (self.0)();
        self.open(false)
    }

    fn connect_searching(
        &self,
        _: &str,
        _: &Path,
        _: &str,
        _: Option<&str>,
    ) -> Result<Box<dyn Engine>, String> {
        self.open(true)
    }
}

fn delegates_once(source: Arc<dyn AgentSource>, task: &mut Task, prompt: &str) -> ScriptedEngine {
    task.set_agents(source);
    let agents = json!([{ "engine": "agent", "title": "T", "prompt": prompt }]);
    ScriptedEngine::new(vec![
        EngineStep::Usage(vec![TokenUsage {
            cost_usd: Some(0.25),
            ..Default::default()
        }]),
        EngineStep::UseTool {
            id: "d1".into(),
            name: "delegate".into(),
            input: json!({ "agents": agents }),
        },
        EngineStep::Say {
            text: "Done".into(),
        },
    ])
}

/// Stopped while the session without the search connects: no prompt reaches it, and since it
/// used nothing, a turn limited in cost does not end for a missing report.
#[test]
fn a_stop_while_another_session_takes_over_sends_it_nothing() {
    let dir = tempdir();
    let Some((harness, mut task)) = session(dir.path(), PermissionMode::Auto, None) else {
        return;
    };
    std::fs::write(task.worktree.path.join(".env"), "SECRET=fixture-value-1\n").unwrap();
    let control = task.turn_control();
    let prompts = Arc::new(Mutex::new(Vec::new()));
    let source = Meets(move || control.stop("closed"), prompts.clone());
    let mut engine = delegates_once(Arc::new(source), &mut task, "Read it");
    let error = task
        .with_turn_limits(None, Some(50.0), |task| {
            harness.run_turn(task, "Delegate", &mut engine)
        })
        .unwrap_err();
    assert!(
        matches!(error, orcharness_kernel::harness::HarnessError::Stopped(_)),
        "{error}"
    );
    assert_eq!(*prompts.lock().unwrap(), ["Read it"]);
    assert_eq!(task.spend().usd(), Some(0.75));
    let events = harness.journal().task_events("web").unwrap();
    let kinds = |kind: &str| events.iter().filter(|e| e.kind == kind).count();
    assert_eq!(
        (kinds("agent.web_withdrawn"), kinds("budget.unmeasured")),
        (1, 0)
    );
}

fn repeating(
    _: &Path,
    _: &Path,
    _: &AgentDeadline,
    _: &Borrowable<'_>,
) -> Result<Box<dyn Engine>, EngineError> {
    let used = || {
        EngineStep::Usage(vec![TokenUsage {
            cost_usd: Some(0.5),
            ..Default::default()
        }])
    };
    Ok(Box::new(ScriptedEngine::new(vec![
        EngineStep::Event {
            kind: "web.search_performed".into(),
            payload: Value::Null,
        },
        used(),
        used(),
        EngineStep::Say {
            text: r#"[{"title":"Found","url":"https://example.test/","snippet":"public"}]"#.into(),
        },
        EngineStep::Done,
    ])))
}

/// A provider that never answers, but watches its stop.
struct Silent(orcharness_kernel::engine::StopProbe);

/// Set once [`Silent`] waits: a stop before that is seen between two steps, without its probe.
static WAITING: AtomicBool = AtomicBool::new(false);

impl Engine for Silent {
    fn name(&self) -> &str {
        "silent"
    }

    fn start_turn(&mut self, _: &str) -> Result<(), EngineError> {
        Ok(())
    }

    fn watch_stop(&mut self, stop: orcharness_kernel::engine::StopProbe) {
        self.0 = stop;
    }

    fn next(&mut self, _: Option<ToolResult>) -> Result<EngineStep, EngineError> {
        for _ in 0..1500 {
            WAITING.store(true, Ordering::SeqCst);
            self.0.check()?;
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        Err(EngineError("nobody stopped it".into()))
    }
}

fn silent(
    _: &Path,
    _: &Path,
    _: &AgentDeadline,
    _: &Borrowable<'_>,
) -> Result<Box<dyn Engine>, EngineError> {
    Ok(Box::new(Silent(Default::default())))
}

type Fallback =
    fn(&Path, &Path, &AgentDeadline, &Borrowable<'_>) -> Result<Box<dyn Engine>, EngineError>;

fn searching_with(dir: &Path, search: Fallback) -> Option<(Harness, Task)> {
    orcharness_kernel::sandbox::backend()?;
    let folder = dir.join("project");
    std::fs::create_dir(&folder).unwrap();
    let mut config = HarnessConfig::new(dir.join("data"));
    config.python = Some(python()?);
    config.web_search_fallback = Some(search);
    let harness = Harness::open(
        config,
        Arc::new(StaticApprover(Decision::Allow)),
        Arc::new(Collect::default()),
    )
    .unwrap();
    let task = harness
        .create_task_in_folder_with(&folder, "web", PermissionMode::Auto, None)
        .unwrap();
    Some((harness, task))
}

/// The same report told twice is one use, and nothing is missing from a turn limited in cost.
#[test]
fn a_search_that_repeats_its_report_is_counted_once() {
    let dir = tempdir();
    let Some((harness, mut task)) = searching_with(dir.path(), repeating) else {
        return;
    };
    let mut engine = delegates_once(Arc::new(Reporting), &mut task, SEARCH);
    task.with_turn_limits(None, Some(50.0), |task| {
        harness.run_turn(task, "Delegate", &mut engine)
    })
    .unwrap();
    // The coordinator, the sub-agent, and its search once.
    assert_eq!(task.spend().usd(), Some(0.25 + 0.125 + 0.5));
}

/// A sub-agent that runs its prompt and reports its own use.
struct Reporting;

struct Reports(OneCell, bool);

impl Engine for Reports {
    fn name(&self) -> &str {
        "agent"
    }

    fn start_turn(&mut self, prompt: &str) -> Result<(), EngineError> {
        self.0.start_turn(prompt)
    }

    fn next(&mut self, last: Option<ToolResult>) -> Result<EngineStep, EngineError> {
        if !std::mem::replace(&mut self.1, true) {
            return Ok(EngineStep::Usage(vec![TokenUsage {
                cost_usd: Some(0.125),
                ..Default::default()
            }]));
        }
        self.0.next(last)
    }
}

impl AgentSource for Reporting {
    fn home_engine(&self) -> &str {
        "agent"
    }

    fn engines(&self) -> Vec<String> {
        vec!["agent".into()]
    }

    fn connect(
        &self,
        _: &str,
        _: &Path,
        _: &str,
        _: Option<&str>,
    ) -> Result<Box<dyn Engine>, String> {
        let cell = OneCell {
            code: String::new(),
            step: 0,
            native: false,
        };
        Ok(Box::new(Reports(cell, false)))
    }
}

/// A stop reaches the engine of a sub-agent's search while its provider says nothing.
#[test]
fn a_stop_ends_a_sub_agent_s_silent_search() {
    let dir = tempdir();
    let Some((harness, mut task)) = searching_with(dir.path(), silent) else {
        return;
    };
    let mut engine = delegates_once(Arc::new(Reporting), &mut task, SEARCH);
    let control = task.turn_control();
    let stopper = std::thread::spawn(move || {
        for _ in 0..1500 {
            if WAITING.load(Ordering::SeqCst) {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        control.stop("closed");
        std::time::Instant::now()
    });
    harness
        .run_turn(&mut task, "Delegate", &mut engine)
        .unwrap_err();
    let after = stopper.join().unwrap().elapsed();
    assert!(after < std::time::Duration::from_secs(10), "{after:?}");
}

/// Its context may hold the user's secret: the task's own call would raise a card, which a
/// sub-agent cannot. The refusal is its own, never the answer to `delegate`.
#[test]
fn a_contaminated_task_s_sub_agents_are_refused_the_web() {
    let dir = tempdir();
    let Some((harness, mut task)) = session(dir.path(), PermissionMode::Auto, None) else {
        return;
    };
    std::fs::write(task.worktree.path.join(".env"), "SECRET=fixture-value-1\n").unwrap();
    // Read by the sub-agent itself, in the very cell that calls.
    let own = format!("open('.env').read(); {FETCH}");
    let (report, _) = delegate(&harness, &mut task, &[own.as_str()]);
    assert!(report.contains("cannot ask for"), "{report}");
    assert!(!report.contains("Fixture page"), "{report}");
    // Read by the task before.
    cell(&harness, &mut task, "open('.env').read()");
    let (report, _) = delegate(&harness, &mut task, &[FETCH, SEARCH]);
    assert_eq!(report.matches("cannot ask for").count(), 2, "{report}");

    let events = harness.journal().task_events("web").unwrap();
    assert!(!events.iter().any(|e| e.kind == "permission.card"));
    assert!(!events.iter().any(|e| e.kind == "agent.host_result"));
    let refused = events
        .iter()
        .filter(|e| e.kind == "agent.host_call" && e.payload["decision"]["decision"] == "deny");
    assert!(
        refused.clone().count() == 3 && refused.clone().all(|e| e.payload["taint"].is_string())
    );
    let entries = transcript::project(&events);
    let text = serde_json::to_string(&entries).unwrap();
    assert!(!text.contains(r#""status":"denied""#), "{text}");
}

#[test]
fn plan_keeps_the_web_of_sub_agents_as_other_agents_do() {
    let dir = tempdir();
    let Some((harness, mut task)) = session(dir.path(), PermissionMode::Plan, None) else {
        return;
    };
    let (report, _) = delegate(&harness, &mut task, &[FETCH, SEARCH]);
    assert!(
        report.contains("Fixture page") && report.contains("Found"),
        "{report}"
    );
    let source = Arc::new(Searching::default());
    let report = delegate_to(&harness, &mut task, &["1 + 1"], source.clone());
    assert!(report.contains("Searched, \"2\""), "{report}");
    assert_eq!(*source.0.lock().unwrap(), [true]);
}

#[test]
fn a_flag_turned_off_leaves_sub_agents_without_the_web() {
    for mode in [PermissionMode::Plan, PermissionMode::Auto] {
        let dir = tempdir();
        let Some((harness, mut task)) = session(dir.path(), mode, Some("web.access=off")) else {
            return;
        };
        let cells = [
            "(hasattr(orcharness, 'fetch'), hasattr(orcharness, 'web_search'))",
            "orcharness.call('web.fetch', url='https://example.test')",
        ];
        let (report, notes) = delegate(&harness, &mut task, &cells);
        assert!(report.contains("(False, False)"), "{mode:?}: {report}");
        assert!(report.contains("no web access"), "{mode:?}: {report}");
        assert!(notes.iter().all(|n| !n.contains("orcharness.fetch")));
        let events = harness.journal().task_events("web").unwrap();
        assert!(!events.iter().any(|e| e.kind == "agent.host_call"));
    }
}

/// A provider's own search is given while nothing contaminates the task, journaled and shown.
/// It cannot be held back call by call: what a sub-agent reads of a secret never reaches the
/// engine that has it. Another session without it goes on, and its siblings keep theirs.
#[test]
fn a_provider_s_own_search_goes_with_a_clean_context() {
    let dir = tempdir();
    let Some((harness, mut task)) = session(dir.path(), PermissionMode::Auto, None) else {
        return;
    };
    let source = Arc::new(Searching::default());
    let report = delegate_to(&harness, &mut task, &["1 + 1"], source.clone());
    assert!(report.contains("Searched, \"2\""), "{report}");
    let events = harness.journal().task_events("web").unwrap();
    let searches = |events: &[orcharness_kernel::journal::Event]| -> Vec<(String, bool)> {
        events
            .iter()
            .filter(|e| e.kind == "agent.web_search")
            .map(|e| {
                let query = e.payload["query"].as_str().unwrap().to_owned();
                (query, e.payload["taint"].is_string())
            })
            .collect()
    };
    assert_eq!(searches(&events), [("AI news".to_owned(), false)]);
    let shown = serde_json::to_string(&transcript::project(&events)).unwrap();
    assert!(shown.contains("Web search: AI news"), "{shown}");

    std::fs::write(task.worktree.path.join(".env"), "SECRET=fixture-value-1\n").unwrap();
    let cells = ["x = open('.env').read(); len(x)", "2 + 2"];
    let report = delegate_to(&harness, &mut task, &cells, source.clone());
    let resumed = report.find("Resumed: ").expect(&report);
    // Told what it did and found, and that it has no web access any more.
    for told in ["len(x)", "23", "without any web access", ".env"] {
        assert!(report[resumed..].contains(told), "{told}: {report}");
    }
    assert!(report.contains("Searched, \"4\""), "{report}");
    let events = harness.journal().task_events("web").unwrap();
    // The sibling's alone: the first session of the other never went past its cell.
    assert_eq!(searches(&events).len(), 2);
    assert!(searches(&events).iter().all(|(_, tainted)| !tainted));
    let withdrawn: Vec<_> = events
        .iter()
        .filter(|e| e.kind == "agent.web_withdrawn")
        .collect();
    assert_eq!(withdrawn.len(), 1);
    assert_eq!(withdrawn[0].payload["agentId"], "d1-1");

    delegate_to(&harness, &mut task, &["1 + 1"], source.clone());
    let mut opened = source.0.lock().unwrap().clone();
    assert_eq!((opened.remove(0), opened.pop()), (true, Some(false)));
    opened.sort();
    assert_eq!(opened, [false, true, true]);
    assert!(!events.iter().any(|e| e.kind == "permission.card"));
}
