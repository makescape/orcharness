//! The skills and agents a session may name with `$`: what `harness_catalog` lists for its
//! folder, or, from a harness without that method, what the journal of the task loaded
//! (`skills.loaded`, `agents.loaded`).
use serde_json::{json, Value};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Skill,
    /// A skill or a command the model is not told of: called with `/skill:name`.
    Called,
    Agent,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Entry {
    pub kind: Kind,
    pub name: String,
    pub description: String,
}

/// What orcli knows of the list, as the `$` picker says it.
#[derive(Debug, Clone, PartialEq, Default)]
pub enum Catalog {
    /// Asked, no answer yet.
    #[default]
    Loading,
    Loaded(Vec<Entry>),
    /// The harness has no `harness_catalog` and the session no task yet: its journal
    /// holds the list from the first message on.
    Unsupported,
}

/// The kinds of journal events that hold the list on an older harness.
pub const KINDS: [&str; 2] = ["skills.loaded", "agents.loaded"];

/// The parameters of `harness_journal` for the list of `task` on an older harness.
pub fn journal_params(task: &str) -> Value {
    json!({ "taskId": task, "kinds": KINDS, "limit": 20 })
}

/// An error of the harness that says it does not know the method (an older harness).
pub fn unknown_method(error: &str) -> bool {
    let error = error.to_lowercase();
    error.contains("inconnue") || error.contains("unknown")
}

fn entries(list: &Value, kind: Kind) -> Vec<Entry> {
    let mut found: Vec<Entry> = list
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|item| {
            // A name alone, or an object with its name and description.
            let name = item.as_str().or_else(|| item["name"].as_str())?;
            Some(Entry {
                kind: match item["userOnly"] == true {
                    true => Kind::Called,
                    false => kind,
                },
                name: name.to_owned(),
                description: item["description"].as_str().unwrap_or_default().to_owned(),
            })
        })
        .collect();
    found.sort_by(|a, b| a.name.cmp(&b.name));
    found
}

/// The answer of `harness_catalog`: the skills, then the agents, each by name.
pub fn read(answer: &Value) -> Vec<Entry> {
    let mut list = entries(&answer["skills"], Kind::Skill);
    list.extend(entries(&answer["agents"], Kind::Agent));
    list
}

/// The last `skills.loaded` and `agents.loaded` of a task's journal.
pub fn from_journal(events: &Value) -> Vec<Entry> {
    let mut events: Vec<&Value> = events.as_array().into_iter().flatten().collect();
    events.sort_by_key(|event| std::cmp::Reverse(event["seq"].as_u64().unwrap_or(0)));
    let last = |kind: &str| {
        events
            .iter()
            .find(|event| event["kind"] == kind)
            .map(|event| &event["payload"])
    };
    let mut list = last("skills.loaded")
        .map(|payload| entries(&payload["skills"], Kind::Skill))
        .unwrap_or_default();
    if let Some(payload) = last("agents.loaded") {
        list.extend(entries(&payload["agents"], Kind::Agent));
    }
    list
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_catalog_lists_skills_then_agents_by_name() {
        let list = read(&json!({
            "skills": [
                { "name": "review", "description": "Relit", "source": "user" },
                { "name": "deploy", "description": "Déploie", "source": "project" },
                { "name": "tools-go", "description": "Part", "source": "extension", "userOnly": true },
            ],
            "agents": [{ "name": "codex-review", "description": "Revue", "engine": "codex", "access": "read" }],
        }));
        let names: Vec<(&str, Kind)> = list.iter().map(|e| (e.name.as_str(), e.kind)).collect();
        assert_eq!(
            names,
            [
                ("deploy", Kind::Skill),
                ("review", Kind::Skill),
                ("tools-go", Kind::Called),
                ("codex-review", Kind::Agent)
            ]
        );
        assert_eq!(list[0].description, "Déploie");
    }

    #[test]
    fn an_older_harness_gives_the_list_through_the_journal() {
        // As the real journal holds them.
        let list = from_journal(&json!([
            { "kind": "agents.loaded", "seq": 140, "payload": { "agents": [
                { "access": "read", "description": "Reviews the changes", "engine": "codex",
                  "name": "codex-review", "origin": "builtin" }] } },
            { "kind": "skills.loaded", "seq": 139, "payload": { "skills": [{ "name": "pdf" }] } },
            { "kind": "agents.loaded", "seq": 10, "payload": { "agents": [{ "name": "old" }] } },
        ]));
        let names: Vec<&str> = list.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names, ["pdf", "codex-review"]);
        assert!(unknown_method("méthode inconnue : harness_catalog"));
        assert!(unknown_method("unknown method: harness_catalog"));
        assert!(!unknown_method("dossier introuvable"));
    }
}
