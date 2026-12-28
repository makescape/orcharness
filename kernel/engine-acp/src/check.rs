//! What orcharness checks of an agent, fail closed. ACP lists no tool of the agent's own:
//! at startup, orcharness only starts an agent of its registry that says it is the validated
//! version of that entry, whose arguments keep it on orcharness's tools ([`check_initialize`]).
//! During a turn, a tool of the agent's that ends having done its work without orcharness is
//! caught when it reports so ([`Tracker`]): the session stops.
use crate::{AcpAgent, PROTOCOL_VERSION};
use serde_json::{json, Value};
use std::collections::HashMap;

/// Kinds of tool that act on files, processes or the network: orcharness must have served
/// them (a cell, an MCP call). `think`, `switch_mode` and `other` act on nothing orcharness
/// guards, or nothing ACP lets it tell apart from its own tools.
const ACTING_KINDS: &[&str] = &[
    "read", "edit", "delete", "move", "search", "execute", "fetch",
];

/// Refuses an agent that is not the one of `agent`, in one of the `accepted` versions, or
/// that speaks another protocol. `accepted` is its validated version alone
/// ([`AcpConfig::accepted_versions`](crate::AcpConfig)), unless the app's compatibility
/// manifest says another one keeps to orcharness's tools too (DEV-ESC-82).
pub fn check_initialize(
    agent: &AcpAgent,
    accepted: &[String],
    answer: &Value,
) -> Result<(), String> {
    let protocol = answer["protocolVersion"].as_u64();
    if protocol != Some(PROTOCOL_VERSION) {
        return Err(format!(
            "{} speaks ACP protocol {}, orcharness version {PROTOCOL_VERSION}",
            agent.name, answer["protocolVersion"]
        ));
    }
    // An agent of the machine is confined instead (`AcpConfig::command`).
    if agent.found.is_some() {
        return Ok(());
    }
    let info = match agent.id == crate::grok::GROK.id {
        true => &crate::grok::info(answer),
        false => &answer["agentInfo"],
    };
    let (name, version) = (info["name"].as_str(), info["version"].as_str());
    let known = version.is_some_and(|version| accepted.iter().any(|v| v == version));
    if name != Some(agent.agent_name) || !known {
        return Err(format!(
            "agent {} {} refused: orcharness only launches {} {}, the versions it checked \
             act through the kernel only",
            name.unwrap_or("no name"),
            version.unwrap_or("no version"),
            agent.agent_name,
            if accepted.is_empty() {
                "(aucune)".to_owned()
            } else {
                accepted.join(", ")
            }
        ));
    }
    Ok(())
}

/// The capabilities orcharness declares in `initialize`: files and terminals, both served
/// through the kernel. None for an agent whose session opens in an empty folder
/// ([`AcpConfig::apart`](crate::AcpConfig::apart)): `run_code` alone reaches the project.
pub fn client_capabilities(apart: bool) -> Value {
    let served = !apart;
    json!({ "fs": { "readTextFile": served, "writeTextFile": served }, "terminal": served })
}

/// The answer to `session/request_permission` of an agent of the machine, and whether it lets
/// the call through: orcharness's own tools, and what changes nothing, for it sees neither the
/// project nor the user's files.
pub fn permission_of_machine(params: &Value) -> (Value, &'static str, bool) {
    let call = &params["toolCall"];
    let ours = [&call["title"], &call["name"], &call["_meta"]]
        .into_iter()
        .map(Value::to_string)
        .any(|said| {
            ["run_code", "delegate"]
                .iter()
                .any(|tool| said.contains(tool))
        });
    let harmless = matches!(call["kind"].as_str(), Some("read" | "search" | "think"));
    let wanted: &[&str] = match ours || harmless {
        true => &["allow_once", "allow_always"],
        false => &["reject_once", "reject_always"],
    };
    let (answer, chosen) = choose(params, wanted);
    (answer, chosen, ours || harmless)
}

/// Whether an agent of the machine tried a tool of its own since its last prompt.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Stray {
    /// It did not.
    #[default]
    No,
    /// One was refused: some agents end their turn on that.
    Refused,
    /// One ran, and the prompt was cut: whatever it says it ended on.
    Cut,
}

#[derive(Default)]
struct Open {
    kind: String,
    title: String,
    served: bool,
}

/// The agent's tool calls of a turn, and whether orcharness served each.
#[derive(Default)]
pub struct Tracker {
    open: HashMap<String, Open>,
}

impl Tracker {
    /// Discards the completed turn's open tool-call tracking.
    pub fn clear(&mut self) {
        self.open.clear();
    }

    /// Orcharness ran something for the agent: every open call may be the one that asked.
    /// ACP does not say which call a file or terminal request belongs to.
    pub fn served(&mut self) {
        for call in self.open.values_mut() {
            call.served = true;
        }
    }

    /// A managed OpenCode read carries its ACP call ID, even if the MCP request arrives
    /// before the notification that announces the call on ACP stdout.
    pub fn served_call(&mut self, id: &str) {
        self.open.entry(id.to_owned()).or_default().served = true;
    }

    /// A `tool_call` or `tool_call_update`; `Err` when a call that acts reports it is done
    /// without orcharness having run anything for it.
    pub fn update(&mut self, update: &Value) -> Result<(), String> {
        let Some(id) = update["toolCallId"].as_str() else {
            return Ok(());
        };
        let call = self.open.entry(id.to_owned()).or_insert(Open {
            kind: "other".into(),
            title: String::new(),
            served: false,
        });
        if let Some(kind) = update["kind"].as_str() {
            call.kind = kind.to_owned();
        }
        if let Some(title) = update["title"].as_str() {
            call.title = title.to_owned();
        }
        match update["status"].as_str() {
            Some("completed") => {
                let call = self.open.remove(id).expect("inserted above");
                if ACTING_KINDS.contains(&call.kind.as_str()) && !call.served {
                    return Err(format!(
                        "the agent used its own tool \"{}\" ({}) without going through the kernel: \
                         session stopped",
                        call.title, call.kind
                    ));
                }
            }
            Some("failed") => {
                self.open.remove(id);
            }
            _ => {}
        }
        Ok(())
    }
}

/// The answer to `session/request_permission`. The card is the one of the cell that will
/// do the work, decided by the policy and the mode: the agent is let through once. A
/// `fetch` reaches the network outside the kernel, which orcharness cannot serve: refused.
pub fn permission_answer(params: &Value) -> (Value, &'static str) {
    let kind = params["toolCall"]["kind"].as_str().unwrap_or("other");
    let wanted: &[&str] = if kind == "fetch" {
        &["reject_once", "reject_always"]
    } else {
        &["allow_once", "allow_always"]
    };
    choose(params, wanted)
}

/// The first of the `wanted` kinds of option that `params` offers.
fn choose(params: &Value, wanted: &[&'static str]) -> (Value, &'static str) {
    let options = params["options"].as_array().map_or(&[][..], Vec::as_slice);
    let chosen = wanted.iter().find_map(|wanted| {
        options
            .iter()
            .find(|option| option["kind"] == *wanted)
            .map(|option| (option["optionId"].clone(), *wanted))
    });
    match chosen {
        Some((id, kind)) => (
            json!({ "outcome": { "outcome": "selected", "optionId": id } }),
            kind,
        ),
        None => (
            json!({ "outcome": { "outcome": "cancelled" } }),
            "cancelled",
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    static AGENT: AcpAgent = AcpAgent {
        found: None,
        id: "essai",
        name: "Essai",
        logo: "",
        program: |_| "agent".into(),
        args: &[],
        agent_name: "essai-agent",
        version: "1.2.3",
        env: crate::no_env,
        loopback: false,
        setup: None,
    };

    #[test]
    fn only_the_validated_agent_and_version_start() {
        let answer = |name: &str, version: &str| json!({ "protocolVersion": 1, "agentInfo": { "name": name, "version": version } });
        let validated = ["1.2.3".to_owned()];
        assert!(check_initialize(&AGENT, &validated, &answer("essai-agent", "1.2.3")).is_ok());
        let other =
            check_initialize(&AGENT, &validated, &answer("essai-agent", "1.2.4")).unwrap_err();
        assert!(
            other.contains("1.2.4") && other.contains("1.2.3"),
            "{other}"
        );
        assert!(check_initialize(&AGENT, &validated, &answer("autre", "1.2.3")).is_err());
        assert!(check_initialize(&AGENT, &validated, &json!({ "protocolVersion": 1 })).is_err());
        let v2 = json!({ "protocolVersion": 2, "agentInfo": { "name": "essai-agent", "version": "1.2.3" } });
        assert!(check_initialize(&AGENT, &validated, &v2)
            .unwrap_err()
            .contains("protocol"));
        // Nothing accepted, nothing starts.
        assert!(check_initialize(&AGENT, &[], &answer("essai-agent", "1.2.3")).is_err());
    }

    /// The app may accept another version its manifest says is supported: that one
    /// only, never any version the agent answers.
    #[test]
    fn a_version_the_manifest_supports_starts_too() {
        let answer = |version: &str| json!({ "protocolVersion": 1, "agentInfo": { "name": "essai-agent", "version": version } });
        let accepted = ["1.3.0".to_owned()];
        assert!(check_initialize(&AGENT, &accepted, &answer("1.3.0")).is_ok());
        assert!(check_initialize(&AGENT, &accepted, &answer("1.2.3")).is_err());
        assert!(check_initialize(&AGENT, &accepted, &answer("1.3.1")).is_err());
    }

    #[test]
    fn a_tool_that_acts_without_orcharness_kernel_stops_the_session() {
        let mut tracker = Tracker::default();
        let start = json!({ "toolCallId": "a", "title": "Edit a.txt", "kind": "edit", "status": "pending" });
        tracker.update(&start).unwrap();
        let done = json!({ "toolCallId": "a", "status": "completed" });
        let error = tracker.update(&done).unwrap_err();
        assert!(
            error.contains("Edit a.txt") && error.contains("edit"),
            "{error}"
        );

        // The same tool, served by orcharness (fs/write_text_file), is fine.
        tracker.update(&start).unwrap();
        tracker.served();
        tracker.update(&done).unwrap();

        // A failed call or a call that acts on nothing orcharness guards.
        tracker.update(&start).unwrap();
        tracker
            .update(&json!({ "toolCallId": "a", "status": "failed" }))
            .unwrap();
        for kind in ["think", "other", "switch_mode"] {
            let call =
                json!({ "toolCallId": "t", "title": "x", "kind": kind, "status": "completed" });
            tracker.update(&call).unwrap();
        }
        // No kind said: `other`, as ACP defaults it.
        tracker
            .update(&json!({ "toolCallId": "n", "status": "completed" }))
            .unwrap();
    }

    #[test]
    fn a_kernel_read_can_arrive_before_its_acp_update_without_authorizing_another_call() {
        let mut tracker = Tracker::default();
        tracker.served_call("managed-read");
        tracker
            .update(&json!({ "toolCallId": "managed-read", "kind": "read", "status": "completed" }))
            .unwrap();
        assert!(tracker
            .update(&json!({ "toolCallId": "native-read", "kind": "read", "status": "completed" }))
            .is_err());
    }

    #[test]
    fn a_permission_is_let_through_once_and_a_fetch_refused() {
        let options = json!([
            { "optionId": "always", "name": "Always", "kind": "allow_always" },
            { "optionId": "once", "name": "Once", "kind": "allow_once" },
            { "optionId": "no", "name": "No", "kind": "reject_once" },
        ]);
        let ask = |kind: &str| {
            permission_answer(
                &json!({ "toolCall": { "toolCallId": "a", "kind": kind }, "options": options }),
            )
        };
        let (answer, kind) = ask("edit");
        assert_eq!(answer["outcome"]["optionId"], "once");
        assert_eq!(kind, "allow_once");
        let (answer, kind) = ask("fetch");
        assert_eq!(answer["outcome"]["optionId"], "no");
        assert_eq!(kind, "reject_once");
        let (answer, _) = permission_answer(&json!({ "toolCall": {}, "options": [] }));
        assert_eq!(answer["outcome"]["outcome"], "cancelled");
    }
}
