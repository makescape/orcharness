//! The worker a model names in `result` or `wait`: by its task id, or by the id of the
//! plan node it was started for. After `plan_tasks` a model names what it declared
//! (`tests`, `api`), not the task ids it has not read yet; refusing them cost it one
//! call per node. A task id always wins; a node id is taken only when it names one
//! started worker, and the refusal says which task each node has.
use super::WorkerRecord;
use crate::harness::PlanView;

/// The record of the worker `name` designates, or what to tell the model.
pub(in crate::harness) fn named<'a>(
    tool: &str,
    name: &str,
    workers: &'a [WorkerRecord],
    plans: &[PlanView],
) -> Result<&'a WorkerRecord, String> {
    if let Some(record) = workers.iter().find(|w| w.task == name) {
        return Ok(record);
    }
    let nodes: Vec<(&PlanView, &crate::harness::NodeView)> = plans
        .iter()
        .flat_map(|plan| plan.nodes.iter().map(move |node| (plan, node)))
        .filter(|(_, node)| node.node.id == name)
        .collect();
    match nodes.as_slice() {
        [] => Err(unknown(tool, name, workers, plans)),
        [(plan, node)] => match &node.task {
            Some(task) => workers.iter().find(|w| &w.task == task).ok_or_else(|| {
                format!(
                    "{tool}: the node `{name}` of plan {} has the task {task}, which this session's \
journal does not list as a worker",
                    plan.id
                )
            }),
            None => Err(format!(
                "{tool}: the node `{name}` of plan {} has no worker yet (state: {}): it starts \
once the nodes it comes after are done; `wait` without `tasks` waits for the plan",
                plan.id,
                node.state.name()
            )),
        },
        several => Err(format!(
            "{tool}: `{name}` is a node of {} plans; name its task instead: {}",
            several.len(),
            several
                .iter()
                .map(|(plan, node)| format!(
                    "{} → {}",
                    plan.id,
                    node.task.as_deref().unwrap_or("not started")
                ))
                .collect::<Vec<_>>()
                .join(", ")
        )),
    }
}

/// Neither a worker nor a node: the workers, then the nodes with their tasks.
fn unknown(tool: &str, name: &str, workers: &[WorkerRecord], plans: &[PlanView]) -> String {
    if workers.is_empty() && plans.is_empty() {
        return format!("{tool}: no worker was started from this session");
    }
    let known: Vec<&str> = workers.iter().map(|w| w.task.as_str()).collect();
    let mut text = match known.is_empty() {
        true => format!("{tool}: {name} is not a worker of this session; none has started yet"),
        false => format!(
            "{tool}: {name} is not a worker of this session; they are: {}",
            known.join(", ")
        ),
    };
    let nodes: Vec<String> = plans
        .iter()
        .flat_map(|plan| plan.nodes.iter())
        .map(|node| {
            format!(
                "{} → {}",
                node.node.id,
                node.task.as_deref().unwrap_or("not started")
            )
        })
        .collect();
    if !nodes.is_empty() {
        text.push_str(&format!("; plan nodes: {}", nodes.join(", ")));
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::harness::{NodeState, NodeView, PlanNode};

    fn worker(task: &str) -> WorkerRecord {
        WorkerRecord {
            task: task.into(),
            title: String::new(),
            engine: "scripted".into(),
        }
    }

    fn plan(id: &str, nodes: &[(&str, Option<&str>)]) -> PlanView {
        PlanView {
            id: id.into(),
            nodes: nodes
                .iter()
                .map(|(node, task)| NodeView {
                    node: PlanNode {
                        id: (*node).into(),
                        title: String::new(),
                        prompt: String::new(),
                        after: Vec::new(),
                        agent: None,
                        engine: None,
                        model: None,
                        combine: false,
                    },
                    task: task.map(str::to_owned),
                    state: match task {
                        Some(_) => NodeState::Done,
                        None => NodeState::Pending,
                    },
                })
                .collect(),
        }
    }

    #[test]
    fn a_task_id_wins_and_a_node_id_names_its_started_worker() {
        let workers = [worker("w-1"), worker("w-2"), worker("api")];
        let plans = [plan("p1", &[("api", Some("w-1")), ("tests", Some("w-2"))])];
        let task = |name: &str| named("result", name, &workers, &plans).map(|w| w.task.clone());
        assert_eq!(task("w-2").unwrap(), "w-2");
        assert_eq!(task("tests").unwrap(), "w-2");
        // A worker whose task id is also a node id elsewhere: the task id is meant.
        assert_eq!(task("api").unwrap(), "api");
    }

    #[test]
    fn a_node_without_worker_or_in_two_plans_is_refused_with_what_to_name() {
        let workers = [worker("w-1"), worker("w-2")];
        let plans = [
            plan("p1", &[("api", Some("w-1")), ("docs", None)]),
            plan("p2", &[("api", Some("w-2"))]),
        ];
        let refused = |name: &str| named("wait", name, &workers, &plans).unwrap_err();
        let pending = refused("docs");
        assert!(
            pending.contains("no worker yet") && pending.contains("pending"),
            "{pending}"
        );
        let twice = refused("api");
        assert!(
            twice.contains("p1 → w-1") && twice.contains("p2 → w-2"),
            "{twice}"
        );
        let unknown = refused("nope");
        assert!(
            unknown.contains("they are: w-1, w-2") && unknown.contains("docs → not started"),
            "{unknown}"
        );
        assert_eq!(
            named("result", "x", &[], &[]).unwrap_err(),
            "result: no worker was started from this session"
        );
    }
}
