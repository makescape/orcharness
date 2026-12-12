//! A native agent's `session/request_permission`, made into a harness card, and what its
//! own tool calls show of the work they do. The card decides; the agent is let through once
//! (`allow_once`), never always: no rule persists in the agent's settings.
use orcharness_kernel_core::engine::NativeToolFacts;
use serde_json::{json, Value};
use std::collections::HashMap;

/// Kinds that may carry data out of the machine. Any kind not listed in [`LOCAL_KINDS`]
/// counts as one too: when unsure, an exit.
const LOCAL_KINDS: &[&str] = &["read", "edit", "delete", "move", "search", "think"];

/// Kinds that change the machine or reach the network: one that completes without a
/// card having allowed it stops the session. Unasked reads and searches are journaled only.
const GUARDED_KINDS: &[&str] = &["edit", "delete", "move", "execute", "fetch"];

/// Whether a tool of this kind may carry data out of the machine.
pub fn may_leave(kind: &str) -> bool {
    !LOCAL_KINDS.contains(&kind)
}

/// A request the harness is deciding.
#[derive(Debug, Clone, PartialEq)]
pub struct Pending {
    /// The JSON-RPC id of the agent's request.
    pub rpc: Value,
    /// Tool-call identifier whose permission is being requested.
    pub call: String,
    /// ACP tool kind used to classify the operation for approval.
    pub kind: String,
    allow: Value,
    reject: Value,
}

/// A request orcharness refuses before any card: the answer to send, and why.
#[derive(Debug, Clone, PartialEq)]
pub struct Refused {
    /// The reject option to select, or `None` to answer with a JSON-RPC error.
    pub answer: Option<Value>,
    /// Reason the request could not be shown for approval.
    pub reason: &'static str,
}

/// Checks a `session/request_permission` of `session` while a turn runs: one call, an
/// `allow_once` option and a reject option. Anything else is refused.
pub fn read(
    rpc: &Value,
    params: &Value,
    session: Option<&str>,
    turn_running: bool,
) -> Result<Pending, Refused> {
    let options = params["options"].as_array().map_or(&[][..], Vec::as_slice);
    let option = |kinds: &[&str]| {
        kinds.iter().find_map(|kind| {
            options
                .iter()
                .find(|o| o["kind"] == *kind && o["optionId"].is_string())
                .map(|o| o["optionId"].clone())
        })
    };
    let reject = option(&["reject_once", "reject_always"]);
    let refuse = |reason| {
        Err(Refused {
            answer: reject.as_ref().map(selected),
            reason,
        })
    };
    if !turn_running {
        return refuse("no turn running");
    }
    if session.is_none() || params["sessionId"].as_str() != session {
        return refuse("request from another session");
    }
    let Some(call) = params["toolCall"]["toolCallId"].as_str() else {
        return refuse("request without a toolCallId");
    };
    let Some(reject) = reject.clone() else {
        return refuse("request without a reject option");
    };
    let Some(allow) = option(&["allow_once"]) else {
        return refuse("request without an allow_once option");
    };
    Ok(Pending {
        rpc: rpc.clone(),
        call: call.to_owned(),
        kind: params["toolCall"]["kind"]
            .as_str()
            .unwrap_or("other")
            .to_owned(),
        allow,
        reject,
    })
}

/// The `outcome` selecting `option`.
fn selected(option: &Value) -> Value {
    json!({ "outcome": { "outcome": "selected", "optionId": option } })
}

impl Pending {
    /// The answer for the card's decision, and its name in the journal.
    pub fn answer(&self, allowed: bool) -> (Value, &'static str) {
        if allowed {
            (selected(&self.allow), "allow_once")
        } else {
            (selected(&self.reject), "reject")
        }
    }
}

/// What the harness shows on the card: the call, and the resources its grant covers
/// (`native_grouping`: the same action on the same resources only).
pub fn card_input(params: &Value) -> Value {
    let call = &params["toolCall"];
    json!({
        "toolCallId": call["toolCallId"],
        "title": call["title"],
        "kind": call["kind"],
        "locations": call["locations"],
        "rawInput": call["rawInput"],
        "resources": resources(call),
    })
}

/// The files a call names, else its command: what a grant for the turn may cover.
fn resources(call: &Value) -> Vec<String> {
    let mut found = paths(call);
    if found.is_empty() {
        if let Some(command) = command(call) {
            found.push(command);
        }
    }
    found
}

fn paths(call: &Value) -> Vec<String> {
    call["locations"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|l| l["path"].as_str().map(str::to_owned))
        .collect()
}

/// The command line of an `execute` call, as its raw input gives it.
fn command(call: &Value) -> Option<String> {
    let raw = &call["rawInput"];
    match &raw["command"] {
        Value::String(text) => Some(text.clone()),
        Value::Array(parts) => Some(
            parts
                .iter()
                .filter_map(Value::as_str)
                .collect::<Vec<_>>()
                .join(" "),
        ),
        _ => None,
    }
}

struct Call {
    kind: String,
    title: String,
    allowed: bool,
    called: bool,
}

/// The agent's tool calls of a turn: what each shows the harness, and whether a card
/// allowed it.
#[derive(Default)]
pub struct Calls {
    open: HashMap<String, Call>,
}

impl Calls {
    /// Discards tool calls and approvals recorded for the preceding turn.
    pub fn clear(&mut self) {
        self.open.clear();
    }

    /// A card allowed this call.
    pub fn allow(&mut self, id: &str) {
        self.entry(id).allowed = true;
    }

    fn entry(&mut self, id: &str) -> &mut Call {
        self.open.entry(id.to_owned()).or_insert(Call {
            kind: "other".into(),
            title: String::new(),
            allowed: false,
            called: false,
        })
    }

    /// A `tool_call` or `tool_call_update`: what the harness journals of it, and `Err` when,
    /// a call that changes the machine or reaches the network completes without a
    /// card having allowed it.
    pub fn update(&mut self, update: &Value) -> Result<Option<(Value, NativeToolFacts)>, String> {
        let Some(id) = update["toolCallId"].as_str() else {
            return Ok(None);
        };
        let call = self.entry(id);
        if let Some(kind) = update["kind"].as_str() {
            call.kind = kind.to_owned();
        }
        if let Some(title) = update["title"].as_str() {
            call.title = title.to_owned();
        }
        let status = update["status"].as_str();
        let running = matches!(status, Some("in_progress" | "completed"));
        let called = running && !call.called;
        call.called |= running;
        let mut texts: Vec<String> = Vec::new();
        if !call.title.is_empty() {
            texts.push(call.title.clone());
        }
        texts.extend(command(update));
        let facts = NativeToolFacts {
            id: id.to_owned(),
            name: call.kind.clone(),
            called,
            exit: may_leave(&call.kind),
            paths: paths(update),
            texts,
        };
        let payload = json!({
            "toolCallId": id, "title": call.title, "kind": call.kind, "status": update["status"],
            "locations": update["locations"], "allowed": call.allowed,
        });
        if status == Some("completed")
            && GUARDED_KINDS.contains(&call.kind.as_str())
            && !call.allowed
        {
            return Err(format!(
                "the agent used its tool \"{}\" ({}) without asking for permission: session stopped",
                call.title, call.kind
            ));
        }
        if matches!(status, Some("completed" | "failed")) {
            self.open.remove(id);
        }
        Ok(Some((payload, facts)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request(options: Value) -> Value {
        json!({
            "sessionId": "s1",
            "toolCall": { "toolCallId": "c1", "title": "Write a.txt", "kind": "edit",
                          "locations": [{ "path": "/task/a.txt" }] },
            "options": options,
        })
    }

    fn all_options() -> Value {
        json!([
            { "optionId": "always", "kind": "allow_always", "name": "Always" },
            { "optionId": "once", "kind": "allow_once", "name": "Once" },
            { "optionId": "no", "kind": "reject_once", "name": "No" },
        ])
    }

    #[test]
    fn a_card_answers_once_or_rejects_never_always() {
        let pending = read(&json!(7), &request(all_options()), Some("s1"), true).unwrap();
        assert_eq!(pending.call, "c1");
        let (allow, name) = pending.answer(true);
        assert_eq!(allow["outcome"]["optionId"], "once");
        assert_eq!(name, "allow_once");
        let (reject, name) = pending.answer(false);
        assert_eq!(reject["outcome"]["optionId"], "no");
        assert_eq!(name, "reject");
    }

    #[test]
    fn a_request_orcharness_kernel_cannot_hold_is_refused_before_any_card() {
        let only_always = json!([
            { "optionId": "always", "kind": "allow_always" },
            { "optionId": "no", "kind": "reject_once" },
        ]);
        let refused = read(&json!(1), &request(only_always), Some("s1"), true).unwrap_err();
        assert_eq!(refused.answer.unwrap()["outcome"]["optionId"], "no");
        let no_reject = json!([{ "optionId": "once", "kind": "allow_once" }]);
        let refused = read(&json!(1), &request(no_reject), Some("s1"), true).unwrap_err();
        assert_eq!(refused.answer, None);
        let other = read(&json!(1), &request(all_options()), Some("s2"), true).unwrap_err();
        assert_eq!(other.reason, "request from another session");
        let idle = read(&json!(1), &request(all_options()), Some("s1"), false).unwrap_err();
        assert_eq!(idle.reason, "aucun tour en cours");
    }

    #[test]
    fn the_card_names_the_resources_its_grant_covers() {
        let input = card_input(&request(all_options()));
        assert_eq!(input["resources"], json!(["/task/a.txt"]));
        let shell = json!({ "toolCall": { "toolCallId": "c", "kind": "execute",
                                          "rawInput": { "command": ["ls", "-la"] } } });
        assert_eq!(card_input(&shell)["resources"], json!(["ls -la"]));
    }

    #[test]
    fn an_unasked_edit_stops_the_session_an_unasked_read_does_not() {
        let mut calls = Calls::default();
        let read_call = json!({ "toolCallId": "r", "kind": "read", "title": "Read .env",
                                "status": "completed", "locations": [{ "path": "/task/.env" }] });
        let (_, facts) = calls.update(&read_call).unwrap().unwrap();
        assert_eq!(facts.paths, ["/task/.env"]);
        assert!(facts.called && !facts.exit);
        calls
            .update(&json!({ "toolCallId": "e", "kind": "edit", "status": "pending" }))
            .unwrap();
        let error = calls
            .update(&json!({ "toolCallId": "e", "status": "completed" }))
            .unwrap_err();
        assert!(error.contains("session stopped"), "{error}");
        calls.allow("w");
        calls
            .update(&json!({ "toolCallId": "w", "kind": "edit", "status": "completed" }))
            .unwrap();
    }

    #[test]
    fn a_call_is_reported_called_once_and_unknown_kinds_may_leave() {
        let mut calls = Calls::default();
        let first = json!({ "toolCallId": "x", "kind": "execute", "status": "in_progress",
                            "rawInput": { "command": "curl example.com" } });
        let (_, facts) = calls.update(&first).unwrap().unwrap();
        assert!(facts.called && facts.exit);
        assert!(facts.texts.contains(&"curl example.com".to_owned()));
        calls.allow("x");
        let (_, again) = calls
            .update(&json!({ "toolCallId": "x", "status": "completed" }))
            .unwrap()
            .unwrap();
        assert!(!again.called);
        assert!(may_leave("other") && may_leave("mcp") && !may_leave("read"));
    }
}
