//! The MCP prompts of a task as `/server:prompt` commands, as OpenCode makes them
//! (`packages/core/src/plugin/command.ts`): listed by `harness_mcp_prompts`, their text
//! fetched by `harness_mcp_prompt` and sent as the user's message.
use serde_json::{json, Map, Value};

use super::dialog::Choice;

#[derive(Debug, Clone, PartialEq)]
pub struct Prompt {
    pub server: String,
    pub name: String,
    /// The command without its `/`, `server:prompt`, as the harness made it.
    pub command: String,
    pub description: String,
    /// The declared arguments in their order: the name, and whether it is required.
    pub arguments: Vec<(String, bool)>,
}

/// The answer of `harness_mcp_prompts`.
pub fn read(answer: &Value) -> Vec<Prompt> {
    answer
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|item| {
            let text = |key: &str| item[key].as_str().map(str::to_owned);
            Some(Prompt {
                server: text("server")?,
                name: text("name")?,
                command: text("command").filter(|command| !command.is_empty())?,
                description: text("description").unwrap_or_default(),
                arguments: item["arguments"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|argument| {
                        let name = argument["name"].as_str()?.to_owned();
                        Some((name, argument["required"].as_bool().unwrap_or(false)))
                    })
                    .collect(),
            })
        })
        .collect()
}

impl Prompt {
    pub fn choice(&self) -> Choice {
        let hint = match self.description.is_empty() {
            true => self.server.clone(),
            false => format!("{} · {}", self.server, self.description),
        };
        Choice::new(
            &format!("mcp:{}", self.command),
            &format!("/{}", self.command),
            &hint,
        )
    }

    /// The parameters of `harness_mcp_prompt` for the words typed after the command: each
    /// word, quotes keeping spaces together, goes to the declared argument of its place;
    /// one left out is not sent, a word past the last is dropped (OpenCode's mapping).
    /// A required argument missing is the harness's to refuse, with its usage.
    pub fn params(&self, task: &str, typed: &str) -> Result<Value, &'static str> {
        let words = super::custom::words(typed)?;
        let arguments: Map<String, Value> = self
            .arguments
            .iter()
            .zip(words)
            .map(|((name, _), word)| (name.clone(), json!(word)))
            .collect();
        Ok(json!({
            "taskId": task,
            "server": self.server,
            "name": self.name,
            "arguments": arguments,
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn review() -> Prompt {
        read(&json!([{
            "server": "docs",
            "name": "review code",
            "command": "docs:review_code",
            "description": "Relit le code",
            "arguments": [
                { "name": "topic", "description": null, "required": true },
                { "name": "style", "description": "Ton", "required": false },
            ],
        }]))
        .remove(0)
    }

    #[test]
    fn words_map_to_the_declared_arguments_in_their_order() {
        let prompt = review();
        assert_eq!(prompt.choice().label, "/docs:review_code");
        assert_eq!(prompt.choice().hint, "docs · Relit le code");
        let params = prompt.params("t1", "\"error handling\" terse").unwrap();
        assert_eq!(
            params,
            json!({
                "taskId": "t1",
                "server": "docs",
                "name": "review code",
                "arguments": { "topic": "error handling", "style": "terse" },
            })
        );
        // An optional argument left out is not sent; a word past the last is dropped.
        let params = prompt.params("t1", "parser").unwrap();
        assert_eq!(params["arguments"], json!({ "topic": "parser" }));
        let params = prompt.params("t1", "a b c").unwrap();
        assert_eq!(params["arguments"], json!({ "topic": "a", "style": "b" }));
        // A required one missing goes as it is: the harness answers with the usage.
        assert_eq!(prompt.params("t1", "").unwrap()["arguments"], json!({}));
        assert!(prompt.params("t1", "\"open").is_err());
    }
}
