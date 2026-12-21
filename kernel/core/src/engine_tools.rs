//! The tools orcharness gives an engine besides `run_code`, the same for every provider:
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
/// Names of the dynamic tools that manage this task's workers.
pub const WORKER_TOOLS: [&str; 4] = [SPAWN_TASK_TOOL, PLAN_TOOL, WAIT_TOOL, RESULT_TOOL];

/// Workers of one coordinator working at once, and over its whole life: each one
/// keeps a worktree until the user deletes it.
pub const MAX_RUNNING_WORKERS: usize = 4;
/// Maximum workers one coordinator may start over its lifetime.
pub const MAX_WORKERS: usize = 8;
/// Longest `wait`, in seconds: the model then decides to wait again or not.
pub const MAX_WAIT_SECS: u64 = 600;

/// Decision guidance applies to both read-only delegation and writing workers.
pub(crate) const ORCHESTRATION_MATRIX: &str = "Choose the smallest justified orchestration: work solo while the diagnosis is open or edits overlap, and provide a reproducible diagnosis or tested fix. Delegate a precise independent question read-only and require a finding with a file, reproduction or test. Use isolated workers only for distinct write scopes, then integrate accepted checkpoints and test their combined candidate. A conflict, uncertain attempt or insufficient authority must remain on hold until resolved. Do not claim independent scopes or successful checks without evidence.";

/// One tool of the engine: what `tools/list` (MCP) or `dynamicTools` (Codex) give it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolSpec {
    /// Name the model supplies when calling the tool.
    pub name: String,
    /// Description of the tool's purpose and expected use.
    pub description: String,
    /// JSON schema for tool-call arguments.
    pub input_schema: Value,
}

impl Capabilities {
    /// The tools beside `run_code`, in the order the engine lists them: orcharness's,
    /// then the native MCP tools of the task ([`Capabilities::mcp_tools`]).
    pub fn tools(&self) -> Vec<ToolSpec> {
        let mut tools = Vec::new();
        if self.agents {
            tools.push(ToolSpec {
                name: DELEGATE_TOOL.into(),
                description: DELEGATE_DESCRIPTION.to_owned(),
                input_schema: delegate_input_schema(self.agent_engines),
            });
        }
        if self.workers {
            tools.push(ToolSpec {
                name: SPAWN_TASK_TOOL.into(),
                description: SPAWN_TASK_DESCRIPTION.to_owned(),
                input_schema: spawn_task_input_schema(self.agent_engines),
            });
            tools.push(ToolSpec {
                name: PLAN_TOOL.into(),
                description: if self.missions {
                    "Propose a mission for operator review. Include completion criteria, affected paths and a shared budget. This call admits no worker.".into()
                } else {
                    PLAN_DESCRIPTION.replace("{max}", &MAX_WORKERS.to_string())
                },
                input_schema: if self.missions {
                    mission_input_schema(self.agent_engines)
                } else {
                    plan_input_schema(self.agent_engines)
                },
            });
            tools.push(ToolSpec {
                name: WAIT_TOOL.into(),
                description: if self.missions {
                    "Read the current mission state and the reason it is held.".into()
                } else {
                    WAIT_DESCRIPTION.replace("{max}", &MAX_WAIT_SECS.to_string())
                },
                input_schema: wait_input_schema(),
            });
            tools.push(ToolSpec {
                name: RESULT_TOOL.into(),
                description: RESULT_DESCRIPTION.to_owned(),
                input_schema: result_input_schema(),
            });
        }
        tools.extend(self.mcp_tools.iter().cloned());
        tools
    }

    /// Whether a call of `name` is served: `run_code` always, the others when announced.
    /// A call of a tool the engine was not given is refused before the harness sees it.
    pub fn offers(&self, name: &str) -> bool {
        name == "run_code"
            || (self.agents && name == DELEGATE_TOOL)
            || (self.workers && WORKER_TOOLS.contains(&name))
            || self.mcp_tools.iter().any(|tool| tool.name == name)
    }
}

/// Description sent to the model for the background worker tool.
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

/// Added to a coordinator's instructions only when the mission flag is on.
pub(crate) const MISSION_INSTRUCTIONS: &str =
    "Use `plan_tasks` to propose a mission with completion criteria and a budget. A proposal does not start any workers. While its revision is open, `wait` reads its status and `spawn_task` is unavailable. Only the operator can decide on a proposed revision. Report a hold when the harness cannot prove the required isolation and process shutdown.";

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

fn mission_input_schema(engines: &[&str]) -> Value {
    let mut schema = plan_input_schema(engines);
    let node = &mut schema["properties"]["tasks"]["items"];
    node["properties"]["checks"] = json!({"type": "array", "items": {"type": "string"}, "description": "Approved check identifiers only."});
    node["properties"]["verify"] = json!({
        "type": "string", "enum": ["checks", "review"],
        "description": "Use checks with at least one approved check. By default, review also requires an independent verdict on done_when."
    });
    node["properties"]["done_when"] =
        json!({"type": "string", "description": "Observable completion criteria."});
    node["properties"]["touches"] = json!({"type": "array", "items": {"type": "string"}, "description": "Normalized repository-relative paths."});
    node["properties"]["max_attempts"] = json!({"type": "integer", "minimum": 1, "maximum": 3});
    node["required"] = json!(["id", "title", "prompt", "done_when"]);
    schema["properties"]["final_checks"] = json!({"type": "array", "items": {"type": "string"}, "description": "Approved checks of the integrated candidate."});
    schema["properties"]["note"] = json!({"type": "string"});
    schema["properties"]["deadline_secs"] = json!({"type": "integer", "minimum": 1});
    schema["properties"]["unattended"] = json!({"type": "boolean"});
    schema["properties"]["budget"] = json!({
        "type":"object", "required":["tokens","microDollars","activeSeconds"], "additionalProperties": false,
        "properties":{
            "tokens":{"type":"integer","minimum":1},
            "microDollars":{"type":"integer","minimum":1},
            "activeSeconds":{"type":"integer","minimum":1}
        }
    });
    schema["required"] = json!(["tasks", "budget"]);
    schema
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

    fn names(capabilities: &Capabilities) -> Vec<String> {
        capabilities.tools().into_iter().map(|t| t.name).collect()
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
    fn the_worker_tools_come_only_with_workers() {
        assert!(names(&Capabilities::default()).is_empty());
        let delegates = Capabilities {
            agents: true,
            ..Capabilities::default()
        };
        assert_eq!(names(&delegates), ["delegate"]);
        let both = Capabilities {
            workers: true,
            ..delegates.clone()
        };
        assert_eq!(
            names(&both),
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
    fn only_a_mission_plan_offers_checks_or_independent_review() {
        for missions in [false, true] {
            let plan = Capabilities {
                workers: true,
                missions,
                ..Capabilities::default()
            }
            .tools()
            .into_iter()
            .find(|tool| tool.name == PLAN_TOOL)
            .unwrap();
            let node = &plan.input_schema["properties"]["tasks"]["items"];
            let mode = node["properties"].get("verify");
            if missions {
                assert_eq!(mode.unwrap()["enum"], json!(["checks", "review"]));
                assert!(!node["required"]
                    .as_array()
                    .unwrap()
                    .contains(&json!("verify")));
            } else {
                assert!(mode.is_none());
            }
        }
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
