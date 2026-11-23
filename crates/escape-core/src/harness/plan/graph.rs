//! The nodes of a plan as the model declares them, checked before anything is
//! journaled: ids, dependencies that exist, no cycle, no more than the workers left.
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};

/// Longest node id: a word the model and the user read.
const ID_LIMIT: usize = 32;

/// One task of a plan: a worker to start once those it comes `after` are done.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PlanNode {
    pub id: String,
    pub title: String,
    pub prompt: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub after: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub engine: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// Flag `plan.combine`: its worker starts with the changes of the nodes it comes
    /// after applied ([`super::combine`]). Journaled only when set: a plan without it
    /// reads as it always did.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub combine: bool,
}

/// The nodes, tidied (titles on one line, each dependency once), when they make a
/// plan of at most `room` workers; why not otherwise, in the words of the model.
pub fn check(nodes: Vec<PlanNode>, room: usize) -> Result<Vec<PlanNode>, String> {
    if nodes.is_empty() {
        return Err("plan_tasks: a plan needs at least one task".into());
    }
    if nodes.len() > room {
        return Err(format!(
            "plan_tasks: {} tasks, but only {room} more worker(s) can start from this session",
            nodes.len()
        ));
    }
    let mut seen: HashSet<String> = HashSet::new();
    for node in &nodes {
        let fine = !node.id.is_empty()
            && node.id.len() <= ID_LIMIT
            && node
                .id
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
        if !fine {
            return Err(format!(
                "plan_tasks: `{}` is not a task id: 1 to {ID_LIMIT} letters, digits, `-` or `_`",
                node.id
            ));
        }
        if !seen.insert(node.id.clone()) {
            return Err(format!("plan_tasks: two tasks are named `{}`", node.id));
        }
        if node.title.trim().is_empty() || node.prompt.trim().is_empty() {
            return Err(format!(
                "plan_tasks: the task `{}` needs a `title` and a `prompt`",
                node.id
            ));
        }
    }
    let mut tidy = Vec::with_capacity(nodes.len());
    for mut node in nodes {
        let mut after = Vec::new();
        for dep in node.after.drain(..) {
            if dep == node.id {
                return Err(format!("plan_tasks: `{}` comes after itself", node.id));
            }
            if !seen.contains(dep.as_str()) {
                return Err(format!(
                    "plan_tasks: `{}` comes after `{dep}`, which is not a task of the plan",
                    node.id
                ));
            }
            if !after.contains(&dep) {
                after.push(dep);
            }
        }
        if node.combine && after.is_empty() {
            return Err(format!(
                "plan_tasks: the task `{}` sets `combine` but comes after no task: there is nothing to combine",
                node.id
            ));
        }
        node.after = after;
        node.title = node.title.split_whitespace().collect::<Vec<_>>().join(" ");
        tidy.push(node);
    }
    if let Some(cycle) = cycle(&tidy) {
        return Err(format!(
            "plan_tasks: the tasks wait for each other ({}), so none of them would start",
            cycle.join(" → ")
        ));
    }
    Ok(tidy)
}

/// Validate an additive revision against the complete existing graph without
/// changing previously declared nodes. `room` counts workers still available.
pub(super) fn check_append(
    existing: &[PlanNode],
    node: PlanNode,
    room: usize,
) -> Result<PlanNode, String> {
    if room == 0 {
        return Err("plan revision: no worker remains available".into());
    }
    let mut combined = existing.to_vec();
    combined.push(node);
    let mut checked = check(combined, existing.len().saturating_add(room))?;
    let added = checked.pop().expect("the revision added one node");
    if checked != existing {
        return Err("plan revision: existing nodes must remain unchanged".into());
    }
    Ok(added)
}

/// A cycle of dependencies, as `a, b, a`, if there is one.
fn cycle(nodes: &[PlanNode]) -> Option<Vec<String>> {
    let after: HashMap<&str, &[String]> = nodes
        .iter()
        .map(|n| (n.id.as_str(), n.after.as_slice()))
        .collect();
    // 0: not seen, 1: on the path, 2: done.
    let mut mark: HashMap<&str, u8> = HashMap::new();
    let mut path: Vec<&str> = Vec::new();
    fn visit<'a>(
        id: &'a str,
        after: &HashMap<&'a str, &'a [String]>,
        mark: &mut HashMap<&'a str, u8>,
        path: &mut Vec<&'a str>,
    ) -> Option<Vec<String>> {
        match mark.get(id).copied().unwrap_or(0) {
            2 => return None,
            1 => {
                let start = path.iter().position(|p| *p == id).unwrap_or(0);
                let mut cycle: Vec<String> = path[start..].iter().map(|p| p.to_string()).collect();
                cycle.push(id.to_owned());
                return Some(cycle);
            }
            _ => {}
        }
        mark.insert(id, 1);
        path.push(id);
        for dep in after.get(id).copied().unwrap_or_default() {
            if let Some(cycle) = visit(dep.as_str(), after, mark, path) {
                return Some(cycle);
            }
        }
        path.pop();
        mark.insert(id, 2);
        None
    }
    nodes
        .iter()
        .find_map(|n| visit(n.id.as_str(), &after, &mut mark, &mut path))
}

/// A node of the tests, `title` and `prompt` from its id.
#[cfg(test)]
pub(super) fn node(id: &str, after: &[&str]) -> PlanNode {
    PlanNode {
        id: id.into(),
        title: format!("Tâche {id}"),
        prompt: format!("fais {id}"),
        after: after.iter().map(|a| a.to_string()).collect(),
        agent: None,
        engine: None,
        model: None,
        combine: false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_plan_is_a_graph_without_cycle_within_the_workers_left() {
        let mut a = node("a", &[]);
        a.title = " Tâche
  a "
        .into();
        let plan = check(vec![a, node("b", &[]), node("c", &["a", "b", "a"])], 8).unwrap();
        assert_eq!(plan[2].after, ["a", "b"], "each dependency once");
        assert_eq!(plan[0].title, "Tâche a", "on one line");

        let refused = |nodes, room| check(nodes, room).unwrap_err();
        assert!(refused(vec![], 8).contains("at least one"));
        assert!(refused(vec![node("a", &[]), node("b", &[])], 1).contains("only 1 more"));
        assert!(refused(vec![node("a", &[]), node("a", &[])], 8).contains("two tasks"));
        assert!(refused(vec![node("a b", &[])], 8).contains("not a task id"));
        assert!(refused(vec![node("a", &["a"])], 8).contains("after itself"));
        assert!(refused(vec![node("a", &["z"])], 8).contains("not a task of the plan"));
        let cyclic = refused(
            vec![node("a", &["c"]), node("b", &["a"]), node("c", &["b"])],
            8,
        );
        assert!(cyclic.contains("a → c → b → a"), "{cyclic}");
        let mut empty = node("a", &[]);
        empty.prompt = " ".into();
        assert!(refused(vec![empty], 8).contains("needs a `title` and a `prompt`"));
        let mut alone = node("b", &[]);
        alone.combine = true;
        let alone = refused(vec![node("a", &[]), alone], 8);
        assert!(
            alone.contains("`b` sets `combine` but comes after no task"),
            "{alone}"
        );
    }

    #[test]
    fn an_addition_preserves_the_graph_and_respects_remaining_capacity() {
        let original = check(vec![node("a", &[]), node("b", &["a"])], 2).unwrap();
        assert_eq!(
            check_append(&original, node("c", &["b"]), 1).unwrap().id,
            "c"
        );
        assert!(check_append(&original, node("c", &["b"]), 0).is_err());
        assert!(check_append(&original, node("a", &[]), 1).is_err());
        assert!(check_append(&original, node("c", &["missing"]), 1).is_err());
        assert!(check_append(&original, node("c", &["c"]), 1).is_err());
    }
}
