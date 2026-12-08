//! The prompts of a task's MCP servers, for a client (issue #146): listed with the
//! command OpenCode registers for each (`server:prompt`, `plugin/command.ts`), and one
//! fetched with its arguments, its messages joined into the text a client sends as the
//! user's message. A client asks between two turns; the task's own connections answer.
use super::super::{Harness, HarnessError, Task};
use crate::harness::shown;
use serde::Serialize;
use serde_json::{json, Value};
use std::collections::BTreeMap;

/// Of a prompt's joined text, the characters a client gets.
const PROMPT_CHARS: usize = 100_000;

/// One prompt of a server of a task (`harness_mcp_prompts`). What the server wrote is
/// masked then escaped ([`shown::line`]); `name` is what [`Harness::mcp_prompt`] takes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct McpPromptView {
    pub server: String,
    pub name: String,
    /// `server:prompt`, each part's characters other than ASCII letters, digits, `_` and
    /// `-` turned into `_` ([`crate::mcp_permissions::prompt_command`]).
    pub command: String,
    pub description: Option<String>,
    pub arguments: Vec<McpPromptArgument>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct McpPromptArgument {
    pub name: String,
    pub description: Option<String>,
    pub required: bool,
}

/// The prompts `listing` (`Hub::prompts`) holds for `server`, each with the exact name
/// the server gave it.
fn listed(
    listing: &Value,
    server: &str,
    values: Option<&crate::secret_values::SecretValues>,
) -> Vec<(String, McpPromptView)> {
    let text = |value: &Value| value.as_str().map(|text| shown::line(text, values));
    let prompts = listing[server].as_array().into_iter().flatten();
    prompts
        .filter_map(|prompt| {
            let name = prompt["name"].as_str()?;
            let arguments = prompt["arguments"].as_array().into_iter().flatten();
            let arguments = arguments
                .filter_map(|argument| {
                    Some(McpPromptArgument {
                        name: text(&argument["name"])?,
                        description: text(&argument["description"]),
                        required: argument["required"] == true,
                    })
                })
                .collect();
            let view = McpPromptView {
                server: shown::identifier(server),
                name: shown::line(name, values),
                command: crate::mcp_permissions::prompt_command(server, name),
                description: text(&prompt["description"]),
                arguments,
            };
            Some((name.to_owned(), view))
        })
        .collect()
}

impl Harness {
    /// The prompts of `task`'s servers, in their order: a server is reached if it was not
    /// yet (within its startup and catalog bounds); one out of reach lists none (its
    /// status says why), one that did not announce prompts is not asked.
    pub fn mcp_prompts(&self, task: &mut Task) -> Result<Vec<McpPromptView>, HarnessError> {
        let control = task.turn_control.clone();
        let stopped = || control.stopped().is_some();
        let values = self.secret_values(&task.id);
        let Some(hub) = task.mcp.as_mut() else {
            return Ok(Vec::new());
        };
        let listing = hub.prompts(None, &stopped);
        for (kind, payload) in self.shown_mcp_events(&task.id, hub) {
            self.record(&task.id, None, kind, payload)?;
        }
        let listing = listing.map_err(HarnessError::Mcp)?;
        let servers: Vec<String> = hub.servers().iter().map(|s| s.name.clone()).collect();
        Ok(servers
            .iter()
            .flat_map(|server| listed(&listing, server, values.as_deref()))
            .map(|(_, view)| view)
            .collect())
    }

    /// The text of the prompt `name` (as [`Harness::mcp_prompts`] lists it) of `server`,
    /// with `arguments`: a required one missing, or one the prompt does not declare, is
    /// refused before the server is asked; an omitted optional one is not sent. Its
    /// messages' text parts and embedded text resources, joined by line breaks
    /// ([`termorcharness_mcp::prompt_text`]), masked, each line escaped ([`shown::lines`]),
    /// cut to [`PROMPT_CHARS`]. Journaled (`mcp.prompt`) with names and a size, never the text.
    pub fn mcp_prompt(
        &self,
        task: &mut Task,
        server: &str,
        name: &str,
        arguments: BTreeMap<String, String>,
    ) -> Result<String, HarnessError> {
        let control = task.turn_control.clone();
        let stopped = || control.stopped().is_some();
        let values = self.secret_values(&task.id);
        let hub = task.mcp.as_mut().ok_or_else(|| {
            HarnessError::Mcp(format!("la tâche {} n'a pas de serveur MCP", task.id))
        })?;
        let listing = hub.prompts(Some(server), &stopped);
        let found = listing.map(|listing| {
            listed(&listing, server, values.as_deref())
                .into_iter()
                .find(|(_, view)| view.name == name)
        });
        let text = match found {
            Err(error) => Err(error),
            Ok(None) => Err(format!("pas de prompt « {name} » sur le serveur {server}")),
            Ok(Some((exact, view))) => {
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
                    .find(|key| !view.arguments.iter().any(|a| &a.name == *key));
                match (missing.is_empty(), unknown) {
                    (false, _) => Err(format!(
                        "/{} attend {}. Usage : {}",
                        view.command,
                        missing.join(", "),
                        usage()
                    )),
                    (true, Some(key)) => Err(format!(
                        "/{} ne déclare pas l'argument « {key} ». Usage : {}",
                        view.command,
                        usage()
                    )),
                    (true, None) => hub
                        .prompt(server, &exact, json!(arguments), &stopped)
                        .map(|result| termorcharness_mcp::prompt_text(&result)),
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
