//! The prompts of a task's MCP servers, for a client (issue #146): listed with the
//! command OpenCode registers for each (`server:prompt`, `plugin/command.ts`), and one
//! fetched with its arguments, its messages joined into the text a client sends as the
//! user's message. A client asks between two turns; the task's own connections answer.
use super::super::{Harness, HarnessError, Task};
use crate::harness::shown;
use orcharness_kernel_mcp::Hub;
use serde::Serialize;
use serde_json::{json, Value};
use std::collections::BTreeMap;

/// Of a prompt's joined text, the characters a client gets.
const PROMPT_CHARS: usize = 100_000;

/// One prompt of a server of a task (`harness_mcp_prompts`). What the server wrote is
/// masked then escaped ([`shown::line`]); `name` is what [`Harness::mcp_prompt`] takes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct McpPromptView {
    /// Redacted display name of the server that announced this prompt.
    pub server: String,
    /// Prompt name as shown to the client.
    pub name: String,
    /// `server:prompt`, each part's characters other than ASCII letters, digits, `_` and
    /// `-` turned into `_` ([`crate::mcp_permissions::prompt_command`]), from the name as
    /// shown: what is masked there is masked here too.
    pub command: String,
    /// Optional description announced by the server, after masking.
    pub description: Option<String>,
    /// Arguments declared by the server for this prompt.
    pub arguments: Vec<McpPromptArgument>,
}

/// Argument metadata for a catalogued MCP prompt.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct McpPromptArgument {
    /// Argument name to show in the prompt form.
    pub name: String,
    /// Optional argument help from the server.
    pub description: Option<String>,
    /// Whether the server requires the argument.
    pub required: bool,
}

/// One prompt of a listing: what a client sees, and the exact names the server gave it
/// and its arguments, which only the server gets back.
struct Listed {
    view: McpPromptView,
    name: String,
    /// The exact name of each argument, by the name `view` shows.
    arguments: BTreeMap<String, String>,
    /// Why no client can use it: two of its arguments, or two prompts, show alike.
    refused: Option<String>,
}

/// The prompts `listing` (`Hub::prompts`, exact) holds for `server`: each name shown
/// masked by the server's secrets (`hub`) then by the task's (`values`), on one line. A
/// prompt two of whose arguments show alike is refused: one value could not tell them
/// apart. Two prompts of one command are both refused ([`refuse_shared_commands`]).
fn listed(
    hub: &mut Hub,
    listing: &Value,
    server: &str,
    values: Option<&crate::secret_values::SecretValues>,
) -> Vec<Listed> {
    let mut show = |text: &str| shown::line(&hub.mask_text(server, text), values);
    let prompts = listing[server].as_array().into_iter().flatten();
    let mut all = Vec::new();
    for prompt in prompts {
        let Some(name) = prompt["name"].as_str() else {
            continue;
        };
        let mut exact = BTreeMap::new();
        let mut arguments = Vec::new();
        let mut refused = None;
        for argument in prompt["arguments"].as_array().into_iter().flatten() {
            let Some(raw) = argument["name"].as_str() else {
                continue;
            };
            let shown = show(raw);
            if exact.insert(shown.clone(), raw.to_owned()).is_some() {
                refused = Some(format!(
                    "two arguments of the prompt show as \"{shown}\": no value can tell them apart"
                ));
            }
            arguments.push(McpPromptArgument {
                name: shown,
                description: argument["description"].as_str().map(&mut show),
                required: argument["required"] == true,
            });
        }
        let shown_name = show(name);
        let view = McpPromptView {
            server: shown::identifier(server),
            command: crate::mcp_permissions::prompt_command(server, &shown_name),
            name: shown_name,
            description: prompt["description"].as_str().map(&mut show),
            arguments,
        };
        all.push(Listed {
            view,
            name: name.to_owned(),
            arguments: exact,
            refused,
        });
    }
    all
}

/// Refuses every prompt whose command another prompt shares, as two tools of one
/// OpenCode name are both left out ([`crate::mcp_permissions::collisions`]): never
/// merged, never the first one silently.
fn refuse_shared_commands(all: &mut [Listed]) {
    let mut count: BTreeMap<String, usize> = BTreeMap::new();
    for listed in all.iter() {
        *count.entry(listed.view.command.clone()).or_default() += 1;
    }
    for listed in all.iter_mut() {
        if count[&listed.view.command] > 1 && listed.refused.is_none() {
            listed.refused = Some(format!(
                "command \"{}\" shared with another prompt: neither is offered",
                listed.view.command
            ));
        }
    }
}

/// Whether a prompt request of `task` must end: an interruption raised after the host
/// accepted it (`since`, [`crate::harness::TurnControl::interruptions`] read then; the
/// user's Stop and a close both raise one), or a stop for good. An interruption of an
/// earlier turn, raised before, does not count; nothing is reset, so none is lost.
pub(super) fn request_stop(task: &Task, since: Option<u64>) -> impl Fn() -> bool {
    let control = task.turn_control.clone();
    let since = since.unwrap_or_else(|| control.interruptions());
    move || control.interruptions() > since || control.stopped().is_some()
}

impl Harness {
    /// Every prompt of the hub's servers, the shared commands refused. A refusal is
    /// journaled (`mcp.collision`) when it appears: one already in `journaled` (the
    /// task's last ones) is not written again, as `mcp.servers` is journaled on a change
    /// only; `journaled` then holds the refusals of this listing.
    fn all_prompts(
        &self,
        task_id: &str,
        hub: &mut Hub,
        journaled: &mut std::collections::BTreeSet<String>,
        listing: &Value,
        servers: &[String],
    ) -> Result<Vec<Listed>, HarnessError> {
        let values = self.secret_values(task_id);
        let mut all: Vec<Listed> = servers
            .iter()
            .flat_map(|server| listed(hub, listing, server, values.as_deref()))
            .collect();
        refuse_shared_commands(&mut all);
        let mut now = std::collections::BTreeSet::new();
        for listed in &all {
            if let Some(reason) = &listed.refused {
                let payload = json!({ "server": listed.view.server, "prompt": listed.view.name,
                    "name": listed.view.command, "reason": reason });
                if !journaled.contains(&payload.to_string()) {
                    self.record(task_id, None, "mcp.collision", payload.clone())?;
                }
                now.insert(payload.to_string());
            }
        }
        *journaled = now;
        Ok(all)
    }

    /// The prompts of `task`'s servers, in their order: a server is reached if it was not
    /// yet (within its startup and catalog bounds); one out of reach lists none (its
    /// status says why), one that did not announce prompts is not asked. A prompt no
    /// client could use (two arguments, or two prompts, shown alike) is left out and
    /// journaled. `since`: the task's interruptions when the host accepted the request.
    pub fn mcp_prompts(
        &self,
        task: &mut Task,
        since: Option<u64>,
    ) -> Result<Vec<McpPromptView>, HarnessError> {
        let stopped = request_stop(task, since);
        let Some(hub) = task.mcp.as_mut() else {
            return Ok(Vec::new());
        };
        let listing = hub.prompts(None, &stopped);
        for (kind, payload) in self.shown_mcp_events(&task.id, hub) {
            self.record(&task.id, None, kind, payload)?;
        }
        let listing = listing.map_err(HarnessError::Mcp)?;
        let servers: Vec<String> = hub.servers().iter().map(|s| s.name.clone()).collect();
        let journaled = &mut task.mcp_prompt_collisions;
        let all = self.all_prompts(&task.id, hub, journaled, &listing, &servers)?;
        Ok(all
            .into_iter()
            .filter(|listed| listed.refused.is_none())
            .map(|listed| listed.view)
            .collect())
    }

    /// The text of the prompt `name` (as [`Harness::mcp_prompts`] lists it) of `server`,
    /// with `arguments` by the names the listing showed: a required one missing, or one
    /// the prompt does not declare, is refused before the server is asked; an omitted
    /// optional one is not sent; each goes out under the exact name the server gave it.
    /// Its messages' text parts and embedded text resources, joined by line breaks
    /// ([`orcharness_kernel_mcp::prompt_text`]), masked, each line escaped ([`shown::lines`]),
    /// cut to [`PROMPT_CHARS`]. Journaled (`mcp.prompt`) with names and a size, never the
    /// text. `since`: as for [`Harness::mcp_prompts`].
    pub fn mcp_prompt(
        &self,
        task: &mut Task,
        since: Option<u64>,
        server: &str,
        name: &str,
        arguments: BTreeMap<String, String>,
    ) -> Result<String, HarnessError> {
        let stopped = request_stop(task, since);
        let values = self.secret_values(&task.id);
        let hub = task
            .mcp
            .as_mut()
            .ok_or_else(|| HarnessError::Mcp(format!("task {} has no MCP server", task.id)))?;
        // Every server: a command it shares with another server's prompt refuses both.
        let servers: Vec<String> = hub.servers().iter().map(|s| s.name.clone()).collect();
        let listing = hub.prompts(None, &stopped);
        let found = match listing {
            // The server asked is out of reach: its own error.
            Ok(listing) if listing[server]["error"].is_string() => Err(listing[server]["error"]
                .as_str()
                .unwrap_or_default()
                .to_owned()),
            Ok(listing) => Ok(self
                .all_prompts(
                    &task.id,
                    hub,
                    &mut task.mcp_prompt_collisions,
                    &listing,
                    &servers,
                )?
                .into_iter()
                .find(|listed| listed.view.server == server && listed.view.name == name)),
            Err(error) => Err(error),
        };
        let text = match found {
            Err(error) => Err(error),
            Ok(None) => Err(format!("no prompt \"{name}\" on server {server}")),
            Ok(Some(Listed {
                refused: Some(reason),
                ..
            })) => Err(reason),
            Ok(Some(Listed {
                view,
                name: exact,
                arguments: exact_arguments,
                refused: None,
            })) => {
                let usage = || {
                    let shown: Vec<String> = view
                        .arguments
                        .iter()
                        .map(|a| match a.required {
                            true => format!("<{}>", a.name),
                            false => format!("[{}]", a.name),
                        })
                        .collect();
                    format!("/{} {}", view.command, shown.join(" "))
                };
                let missing: Vec<&str> = view
                    .arguments
                    .iter()
                    .filter(|a| a.required && !arguments.contains_key(&a.name))
                    .map(|a| a.name.as_str())
                    .collect();
                let unknown = arguments
                    .keys()
                    .find(|key| !exact_arguments.contains_key(*key));
                match (missing.is_empty(), unknown) {
                    (false, _) => Err(format!(
                        "/{} expects {}. Usage: {}",
                        view.command,
                        missing.join(", "),
                        usage()
                    )),
                    (true, Some(key)) => Err(format!(
                        "/{} does not declare the argument \"{key}\". Usage: {}",
                        view.command,
                        usage()
                    )),
                    (true, None) => {
                        let sent: BTreeMap<&String, &String> = arguments
                            .iter()
                            .map(|(shown, value)| (&exact_arguments[shown], value))
                            .collect();
                        hub.prompt(server, &exact, json!(sent), &stopped)
                            .map(|result| orcharness_kernel_mcp::prompt_text(&result))
                    }
                }
            }
        };
        for (kind, payload) in self.shown_mcp_events(&task.id, hub) {
            self.record(&task.id, None, kind, payload)?;
        }
        let text =
            text.map_err(|error| HarnessError::Mcp(shown::line(&error, values.as_deref())))?;
        let shown = shown::lines(&text, values.as_deref());
        let shown = match shown.char_indices().nth(PROMPT_CHARS) {
            Some((cut, _)) => format!("{}… [cut]", &shown[..cut]),
            None => shown,
        };
        self.record(
            &task.id,
            None,
            "mcp.prompt",
            json!({
                "server": shown::identifier(server),
                "prompt": shown::line(name, values.as_deref()),
                "arguments": arguments.keys().map(|k| shown::line(k, values.as_deref())).collect::<Vec<_>>(),
                "bytes": shown.len(),
            }),
        )?;
        Ok(shown)
    }
}
