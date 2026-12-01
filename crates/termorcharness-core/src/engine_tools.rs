//! The tools termorcharness gives an engine besides `run_code`, the same for every provider:
//! `delegate`, read-only sub-agents, and the worker tools (DEV-ESC-71): `spawn_task`,
//! `wait` and `result`, agents that write, each a task of its own, and `plan_tasks`
//! (DEV-ESC-72), a graph of them the harness starts as their dependencies end. An engine crate lists
//! [`Capabilities::tools`] and serves a call only when [`Capabilities::offers`] its name.
use crate::engine::{delegate_input_schema, Capabilities, DELEGATE_DESCRIPTION, DELEGATE_TOOL};
use serde_json::{json, Value};

/// Starts a worker.
pub const SPAWN_TASK_TOOL: &str = "spawn_task";
/// Waits for workers.
pub const WAIT_TOOL: &str = "wait";
/// Reads what a worker did.
pub const RESULT_TOOL: &str = "result";
/// Declares a plan: workers and their dependencies (DEV-ESC-72).
pub const PLAN_TOOL: &str = "plan_tasks";
pub const SEND_TASK_TOOL: &str = "send_task";
pub const ANSWER_TOOL: &str = "answer";
pub const ASK_COORDINATOR_TOOL: &str = "ask_coordinator";
pub const LIST_WORKER_PROJECTS_TOOL: &str = "list_worker_projects";
pub const PROPOSE_SCHEDULE_TOOL: &str = "propose_schedule";
pub const WORKER_TOOLS: [&str; 6] = [
    SPAWN_TASK_TOOL,
    PLAN_TOOL,
    WAIT_TOOL,
    RESULT_TOOL,
    SEND_TASK_TOOL,
    ANSWER_TOOL,
];

/// Workers of one coordinator working at once, and over its whole life: each one
/// keeps a worktree until the user deletes it.
pub const MAX_RUNNING_WORKERS: usize = 4;
pub const MAX_WORKERS: usize = 8;
/// Longest `wait`, in seconds: the model then decides to wait again or not.
pub const MAX_WAIT_SECS: u64 = 600;

/// Decision guidance applies to both read-only delegation and writing workers.
pub(crate) const ORCHESTRATION_MATRIX: &str = "Choose the smallest justified orchestration: work solo while the diagnosis is open or edits overlap, and provide a reproducible diagnosis or tested fix. Delegate a precise independent question read-only and require a finding with a file, reproduction or test. Use isolated workers only for distinct write scopes, then integrate accepted checkpoints and test their combined candidate. Let the harness advance an authorized fixed plan after its dependencies are accepted. When a discovery changes the work, propose a revision with its evidence, scope and expected proof. A conflict, uncertain attempt or insufficient authority must remain on hold until resolved. State the observable signal, scope and expected evidence for each choice; do not claim independent scopes or successful checks without evidence.";

/// One tool of the engine: what `tools/list` (MCP) or `dynamicTools` (Codex) give it.
#[derive(Debug, Clone, PartialEq)]
pub struct ToolSpec {
    pub name: &'static str,
    pub description: String,
    pub input_schema: Value,
}

impl Capabilities {
    /// The tools beside `run_code`, in the order the engine lists them.
    pub fn tools(self) -> Vec<ToolSpec> {
        let mut tools = Vec::new();
        if self.agents {
            tools.push(ToolSpec {
                name: DELEGATE_TOOL,
                description: DELEGATE_DESCRIPTION.to_owned(),
                input_schema: delegate_input_schema(self.agent_engines),
            });
        }
        if self.workers {
            let mut spawn_schema = spawn_task_input_schema(self.agent_engines);
            let mut spawn_description = SPAWN_TASK_DESCRIPTION.to_owned();
            if self.cross_project {
                spawn_schema["properties"]["project"] = json!({"type":"string","description":"An authorized project ID from list_worker_projects. Omit base for another project."});
                spawn_description.push_str(" With project, ask the human to launch in an explicitly authorized repository.");
                tools.push(ToolSpec {
                    name: LIST_WORKER_PROJECTS_TOOL,
                    description: "Lists the local projects the human has explicitly allowed you to request for a worker.".into(),
                    input_schema: json!({"type":"object","properties":{},"additionalProperties":false}),
                });
            }
            tools.push(ToolSpec {
                name: SPAWN_TASK_TOOL,
                description: spawn_description,
                input_schema: spawn_schema,
            });
            let mut description = PLAN_DESCRIPTION.replace("{max}", &MAX_WORKERS.to_string());
            let mut input_schema = plan_input_schema(self.agent_engines);
            // Flag `plan.combine`: off, nothing of it reaches the engine.
            if self.combine {
                description = format!("{description} {PLAN_COMBINE_DESCRIPTION}");
                input_schema["properties"]["tasks"]["items"]["properties"]["combine"] =
                    plan_combine_schema();
            }
            if self.plan_revision {
                let task = input_schema["properties"]["tasks"]["items"].clone();
                input_schema["properties"]["revision"] = json!({
                    "type":"object", "additionalProperties":false,
                    "required":["plan","evidence","task","reason","scope","expectedEvidence"],
                    "properties":{
                        "plan":{"type":"string"},
                        "reason":{"type":"string", "maxLength":500},
                        "scope":{"type":"string", "maxLength":500},
                        "expectedEvidence":{"type":"string", "maxLength":500},
                        "evidence":{
                            "type":"object", "additionalProperties":false,
                            "required":["node","checkpoint","intentSeq"],
                            "properties":{
                                "node":{"type":"string"},
                                "checkpoint":{"type":"string"},
                                "intentSeq":{"type":"integer", "minimum":1}
                            }
                        },
                        "task":task
                    }
                });
                input_schema
                    .as_object_mut()
                    .expect("plan schema")
                    .remove("required");
                // The Claude SDK bridge expects a root object and consumes its shape.
                // The harness checks that the two optional branches are exclusive.
                description.push_str(" To propose one additional task, give revision instead of tasks. Copy the accepted evidence from result, include its node in the new task's after list, and explain why the task is needed. The human must approve the proposal.");
            }
            tools.push(ToolSpec {
                name: PLAN_TOOL,
                description,
                input_schema,
            });
            tools.push(ToolSpec {
                name: WAIT_TOOL,
                description: WAIT_DESCRIPTION.replace("{max}", &MAX_WAIT_SECS.to_string()),
                input_schema: wait_input_schema(),
            });
            tools.push(ToolSpec {
                name: RESULT_TOOL,
                description: RESULT_DESCRIPTION.to_owned(),
                input_schema: result_input_schema(),
            });
            if self.schedule_proposals {
                tools.push(ToolSpec {
                    name: PROPOSE_SCHEDULE_TOOL,
                    description: "Asks the human to schedule a fresh session in this project. The machine's local time zone applies. Use draft to propose one of the bound system's schedule drafts.".into(),
                    input_schema: json!({
                        "type":"object","additionalProperties":false,
                        "oneOf":[{"required":["rule","instruction","mode"]},{"required":["draft"]}],
                        "properties":{
                            "rule":{"type":"object","additionalProperties":false,
                                "properties":{"times":{"type":"array","items":{"type":"string","pattern":"^[0-9]{2}:[0-9]{2}$"}},"everyMinutes":{"type":"integer","minimum":15,"maximum":720},"days":{"type":"array","items":{"type":"string","enum":["mon","tue","wed","thu","fri","sat","sun"]}}}},
                            "instruction":{"type":"string","minLength":1},
                            "mode":{"type":"string","enum":["plan","ask","auto"]},
                            "draft":{"type":"string","minLength":1}
                        }
                    }),
                });
            }
        }
        if self.workers && self.mail {
            tools.push(ToolSpec {
                name: ANSWER_TOOL,
                description: "Answers the oldest open content question of your worker (task id or plan node id). Refuses expired or cancelled questions and card ids. Permission cards belong to the user.".into(),
                input_schema: json!({
                    "type": "object", "additionalProperties": false,
                    "required": ["task", "text"],
                    "properties": {"task": {"type": "string"}, "text": {"type": "string", "minLength": 1}}
                }),
            });
            let mut send = ToolSpec {
                name: SEND_TASK_TOOL,
                description: "Sends a message to one of your workers (task id or plan node id), delivered whole at its next turn. A closed worker must be resumed by the user first; a card can only be answered by the user.".into(),
                input_schema: json!({
                    "type": "object", "additionalProperties": false,
                    "required": ["task", "message"],
                    "properties": {
                        "task": {"type": "string"},
                        "message": {"type": "string", "minLength": 1}
                    }
                }),
            };
            if self.review_loop {
                send.input_schema["properties"]["remarks"] = json!({
                    "type": "array", "maxItems": 24, "uniqueItems": true,
                    "items": { "type": "string" },
                    "description": "Pending human remark IDs from result, for a revision request."
                });
                send.description.push_str(" For a revision, synthesize the feedback in message and include the human remark IDs from result.");
            }
            tools.push(send);
        }
        if self.mail && self.ask && !self.workers {
            tools.push(ToolSpec {
                name: ASK_COORDINATOR_TOOL,
                description: "Asks your coordinator a content question and waits for its answer, lending your engine place. Default 120 s, at most 600 s. At most three questions per turn; then end your turn with the question for the user. Never use this for permission cards.".into(),
                input_schema: json!({
                    "type": "object", "additionalProperties": false,
                    "required": ["question"],
                    "properties": {
                        "question": {"type": "string", "minLength": 1},
                        "timeoutSecs": {"type": "integer", "minimum": 1, "maximum": MAX_WAIT_SECS}
                    }
                }),
            });
        }
        tools
    }

    /// Whether a call of `name` is served: `run_code` always, the others when announced.
    /// A call of a tool the engine was not given is refused before the harness sees it.
    pub fn offers(self, name: &str) -> bool {
        name == "run_code"
            || (self.agents && name == DELEGATE_TOOL)
            || (self.workers
                && WORKER_TOOLS.contains(&name)
                && (!matches!(name, SEND_TASK_TOOL | ANSWER_TOOL) || self.mail))
            || (self.mail && self.ask && !self.workers && name == ASK_COORDINATOR_TOOL)
            || (self.workers && self.cross_project && name == LIST_WORKER_PROJECTS_TOOL)
            || (self.workers && self.schedule_proposals && name == PROPOSE_SCHEDULE_TOOL)
    }
}

pub const SPAWN_TASK_DESCRIPTION: &str = "Starts a worker: another agent that changes files in its own copy of \
this repository (a git worktree started from `base`, by default your working directory as it is now). It works in \
the background, as a session the user sees, and this call returns its task id at once. Nothing it writes reaches the \
project unless the user applies it.";

const PLAN_DESCRIPTION: &str = "Declares a plan: workers to run, each with an `id`, its `prompt` and the ids of the \
tasks it comes `after`. A task starts as a worker (as with `spawn_task`, from your working directory as it is then) \
once every task it comes after is done; tasks without `after` start at once, at most 4 working together and {max} \
workers in all. The plan is kept, and carries on after a restart. Then call `wait`: the next tasks start while you \
wait. A task starts once, never twice: one that failed or was stopped waits until the user resumes its session, and \
the tasks after it wait too. One plan at a time.";

/// Added to [`PLAN_DESCRIPTION`] when nodes may combine (flag `plan.combine`).
const PLAN_COMBINE_DESCRIPTION: &str = "A task with `after` may set `combine`: its worker then starts from your \
working directory with the changes of the tasks it comes after already applied, in the order of the plan, to bring \
them together, run the tests, fix what does not fit and leave one change to apply. If those changes conflict, the \
task fails and names the files, and the tasks after it do not start.";

/// The `combine` property of a node of `plan_tasks`, when nodes may combine.
fn plan_combine_schema() -> Value {
    json!({ "type": "boolean", "description": "Start from the changes of every task in `after`, already applied. Needs `after`." })
}

const WAIT_DESCRIPTION: &str = "Waits until the named workers (all of yours by default) stop working: their turn is \
done or failed, they were stopped, or they wait for an approval that only the user gives, in the worker's session. \
While you wait, the tasks of your plan start as those they come after are done. Returns the state of each worker, \
then of the plan. At most {max} s: call it again if some still work.";

const RESULT_DESCRIPTION: &str =
    "Returns what a worker did: its last report, its checkpoints and the diff from \
its base to its last checkpoint.";

/// Added to the instructions of a task that can run workers; `{engines}` names the engines.
pub(crate) const WORKERS_INSTRUCTIONS: &str = "The `spawn_task`, `plan_tasks`, `wait` and `result` tools run \
workers: agents that write, each in its own copy of the repository (a git worktree), as separate sessions the user \
sees and can answer. Use them when the user asks for workers or when a change has distinct writing scopes: give each worker a \
`prompt` that stands on its own (it does not see this conversation), then `wait` for them and read each `result` \
(report and diff) before you report. When some parts must wait for others, declare them all at once with \
`plan_tasks` rather than starting them one by one. A worker runs on the engine you name ({engines}), on yours by default, or as a \
declared `agent` allowed to write. At most 4 work at once and 8 in all, and a worker cannot start workers. You cannot \
approve what a worker asks: when `wait` says one waits for the user, tell the user. What workers change stays in \
their worktrees until the user applies it to the project.";

/// Note for a worker, ahead of the instructions of its task.
pub const WORKER_NOTE: &str = "You are a worker: a coordinating agent gave you this task and reads your report \
and your diff. You work in your own git worktree, a copy of the repository: change there the files the task needs. \
Nothing you write reaches the project until a human applies it. Work on your own, without asking questions, and end \
with a report that stands on its own: what you changed, with `file:line` references, what you verified, and what is \
left.";

/// Input schema of `spawn_task`; `engines` are those of [`Capabilities::agent_engines`].
pub fn spawn_task_input_schema(engines: &[&str]) -> Value {
    json!({
        "type": "object",
        "properties": {
            "agent": { "type": "string", "description": "A declared agent allowed to write, by its name: it brings its model and instructions. Give this, an `engine`, or neither for your own engine." },
            "engine": { "type": "string", "enum": engines, "description": "Which model runs the worker, when no declared agent fits." },
            "title": { "type": "string", "description": "A few words shown to the user." },
            "prompt": { "type": "string", "description": "The whole task: what to change, where, and how to check it." },
            "model": { "type": "string", "description": "Model of that engine, when the user names one. Omit for the engine's default, or the agent's." },
            "base": { "type": "string", "description": "A commit of the repository to start from. Omit to start from your working directory as it is now." },
        },
        "required": ["title", "prompt"],
        "additionalProperties": false,
    })
}

/// Input schema of `plan_tasks`; `engines` are those of [`Capabilities::agent_engines`].
pub fn plan_input_schema(engines: &[&str]) -> Value {
    json!({
        "type": "object",
        "properties": {
            "tasks": {
                "type": "array",
                "minItems": 1,
                "maxItems": MAX_WORKERS,
                "items": {
                    "type": "object",
                    "properties": {
                        "id": { "type": "string", "description": "Short and unique in the plan: letters, digits, `-` or `_`." },
                        "title": { "type": "string", "description": "A few words shown to the user." },
                        "prompt": { "type": "string", "description": "The whole task: what to change, where, and how to check it." },
                        "after": { "type": "array", "items": { "type": "string" }, "description": "Ids of the tasks that must be done before this one starts." },
                        "agent": { "type": "string", "description": "A declared agent allowed to write, by its name. Give this, an `engine`, or neither for your own engine." },
                        "engine": { "type": "string", "enum": engines, "description": "Which model runs this task, when no declared agent fits." },
                        "model": { "type": "string", "description": "Model of that engine, when the user names one." },
                    },
                    "required": ["id", "title", "prompt"],
                    "additionalProperties": false,
                },
            },
        },
        "required": ["tasks"],
        "additionalProperties": false,
    })
}

fn wait_input_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "tasks": { "type": "array", "items": { "type": "string" }, "description": "Task ids of `spawn_task`. Omit for all your workers." },
            "timeout": { "type": "integer", "minimum": 1, "maximum": MAX_WAIT_SECS, "description": "Seconds to wait at most." },
        },
        "additionalProperties": false,
    })
}

fn result_input_schema() -> Value {
    json!({
        "type": "object",
        "properties": { "task": { "type": "string", "description": "Task id of `spawn_task`." } },
        "required": ["task"],
        "additionalProperties": false,
    })
}

/// Everything of this module the model reads, for the checks of what it reads.
#[cfg(test)]
pub(crate) fn texts_for_the_model() -> Vec<String> {
    let all = Capabilities {
        agents: true,
        workers: true,
        combine: true,
        mail: true,
        agent_engines: &["codex", "claude"],
        ..Capabilities::default()
    };
    let mut texts = vec![
        WORKER_NOTE.to_owned(),
        WORKERS_INSTRUCTIONS.replace(
            "{engines}",
            &crate::engine::engine_choices(all.agent_engines),
        ),
    ];
    for tool in all.tools() {
        texts.push(tool.description);
        texts.push(tool.input_schema.to_string());
    }
    texts
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(capabilities: Capabilities) -> Vec<&'static str> {
        capabilities.tools().iter().map(|t| t.name).collect()
    }

    #[test]
    fn decision_matrix_reaches_coordinators_with_delegation() {
        for capabilities in [
            Capabilities {
                agents: true,
                ..Capabilities::default()
            },
            Capabilities {
                workers: true,
                ..Capabilities::default()
            },
        ] {
            assert!(capabilities.instructions().contains(ORCHESTRATION_MATRIX));
        }
        assert!(!Capabilities::default()
            .instructions()
            .contains(ORCHESTRATION_MATRIX));
    }

    #[test]
    fn plan_revision_changes_only_the_opted_in_plan_tool_schema() {
        let flags = |env| crate::flags::Flags::load(std::path::Path::new("."), env, &[]).unwrap();
        let plans = |flags: crate::flags::Flags| {
            Capabilities {
                workers: true,
                ..Capabilities::from_flags(&flags)
            }
            .tools()
            .into_iter()
            .find(|tool| tool.name == PLAN_TOOL)
            .unwrap()
        };
        let baseline = plans(flags(None));
        assert_eq!(plans(flags(Some("plan.revision"))), baseline);
        assert_eq!(plans(flags(Some("plan.auto-advance"))), baseline);
        let revised = plans(flags(Some("plan.revision,plan.auto-advance")));
        assert_eq!(revised.input_schema["type"], "object");
        assert!(revised.input_schema.get("oneOf").is_none());
        assert_eq!(
            revised.input_schema["properties"]["revision"]["required"],
            json!([
                "plan",
                "evidence",
                "task",
                "reason",
                "scope",
                "expectedEvidence"
            ])
        );
    }

    #[test]
    fn the_worker_tools_come_only_with_workers() {
        assert!(names(Capabilities::default()).is_empty());
        let delegates = Capabilities {
            agents: true,
            ..Capabilities::default()
        };
        assert_eq!(names(delegates), ["delegate"]);
        let both = Capabilities {
            workers: true,
            ..delegates
        };
        assert_eq!(
            names(both),
            ["delegate", "spawn_task", "plan_tasks", "wait", "result"]
        );
        assert!(both
            .instructions()
            .contains("`spawn_task`, `plan_tasks`, `wait` and `result`"));
        assert!(!delegates.instructions().contains("spawn_task"));
        // A tool not announced is not served.
        assert!(delegates.offers("run_code") && delegates.offers("delegate"));
        assert!(!delegates.offers("spawn_task") && !delegates.offers("wait"));
        assert!(both.offers("result") && both.offers("plan_tasks") && !both.offers("rm"));
        assert!(!delegates.offers("plan_tasks"));
    }

    #[test]
    fn a_wait_is_bounded_in_its_schema_and_its_description() {
        let all = Capabilities {
            workers: true,
            ..Capabilities::default()
        };
        let wait = all
            .tools()
            .into_iter()
            .find(|t| t.name == WAIT_TOOL)
            .unwrap();
        assert!(wait.description.contains("At most 600 s"));
        assert_eq!(wait.input_schema["properties"]["timeout"]["maximum"], 600);
    }
}
