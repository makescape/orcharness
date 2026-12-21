//! Reading a streamed answer of a direct API engine: text, reasoning, tool calls and the token
//! usage of the request.
use orcharness_kernel_core::engine::{
    Capabilities, DeltaKind, EngineError, EngineStep, TokenUsage,
};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashSet, VecDeque};

#[derive(Default)]
struct Call {
    id: String,
    name: String,
    arguments: String,
    thought_signature: Option<String>,
}

#[derive(Default)]
pub struct Response {
    /// The provider's name in errors (`OpenRouter`, a declarative instance's label).
    name: String,
    text: String,
    reasoning: String,
    reasoning_content: Option<String>,
    compatible: bool,
    details: BTreeMap<u64, Value>,
    calls: BTreeMap<u64, Call>,
    finish: Option<String>,
    refused: bool,
    usage: Option<Value>,
}

impl Response {
    pub fn new(name: &str, compatible: bool) -> Self {
        Self {
            name: name.into(),
            compatible,
            ..Self::default()
        }
    }

    pub fn chunk(&mut self, chunk: Value) -> Result<Vec<EngineStep>, EngineError> {
        if chunk.get("error").is_some() {
            return Err(EngineError(format!(
                "{} interrupted the generation (provider error)",
                self.name
            )));
        }
        if let Some(usage) = chunk.get("usage").filter(|v| !v.is_null()) {
            self.usage = Some(usage.clone());
        }
        let choices = chunk["choices"]
            .as_array()
            .ok_or_else(|| EngineError(format!("{} stream without choices", self.name)))?;
        let Some(choice) = choices.first() else {
            return Ok(Vec::new());
        };
        if let Some(reason) = choice["finish_reason"].as_str() {
            self.finish = Some(reason.into());
        }
        let delta = &choice["delta"];
        if delta["refusal"]
            .as_str()
            .is_some_and(|text| !text.is_empty())
        {
            self.refused = true;
        }
        if let Some(calls) = delta["tool_calls"].as_array() {
            for call in calls {
                let index = call["index"]
                    .as_u64()
                    .ok_or_else(|| EngineError(format!("{} tool without an index", self.name)))?;
                let entry = self.calls.entry(index).or_default();
                if let Some(id) = call["id"].as_str() {
                    entry.id.push_str(id);
                }
                if let Some(name) = call["function"]["name"].as_str() {
                    entry.name.push_str(name);
                }
                if self.compatible {
                    if let Some(signature) =
                        call["extra_content"]["google"]["thought_signature"].as_str()
                    {
                        entry.thought_signature = Some(signature.to_owned());
                    }
                }
                if let Some(args) = call["function"]["arguments"].as_str() {
                    entry.arguments.push_str(args);
                }
            }
        }
        if let Some(details) = delta["reasoning_details"].as_array() {
            for detail in details {
                let index = detail["index"].as_u64().unwrap_or(0);
                let entry = self.details.entry(index).or_insert_with(|| json!({}));
                let fields = detail
                    .as_object()
                    .ok_or_else(|| EngineError(format!("{} reasoning unreadable", self.name)))?;
                for (key, value) in fields {
                    if ["text", "data", "summary"].contains(&key.as_str()) {
                        let text = value
                            .as_str()
                            .ok_or_else(|| EngineError("reasoning fragment unreadable".into()))?;
                        let previous = entry[key].as_str().unwrap_or("");
                        entry[key] = json!(format!("{previous}{text}"));
                    } else {
                        entry[key] = value.clone();
                    }
                }
            }
        }
        let mut steps = Vec::new();
        if let Some(text) = delta["content"].as_str().filter(|s| !s.is_empty()) {
            self.text.push_str(text);
            steps.push(EngineStep::Delta {
                kind: DeltaKind::Text,
                text: text.into(),
            });
        }
        if let Some(text) = delta["reasoning"].as_str().filter(|s| !s.is_empty()) {
            self.reasoning.push_str(text);
            steps.push(EngineStep::Delta {
                kind: DeltaKind::Reasoning,
                text: text.into(),
            });
        }
        if self.compatible {
            if let Some(text) = delta["reasoning_content"].as_str() {
                self.reasoning_content
                    .get_or_insert_with(String::new)
                    .push_str(text);
                if !text.is_empty() {
                    steps.push(EngineStep::Delta {
                        kind: DeltaKind::Reasoning,
                        text: text.into(),
                    });
                }
            }
        }
        Ok(steps)
    }

    pub fn has_visible_output(&self) -> bool {
        self.refused
            || !self.text.is_empty()
            || !self.reasoning.is_empty()
            || self
                .reasoning_content
                .as_ref()
                .is_some_and(|text| !text.is_empty())
    }

    pub fn usage(&self, model: &str) -> Option<TokenUsage> {
        self.usage.as_ref().map(|usage| token_usage(usage, model))
    }

    pub fn measured_cache_read(&self) -> Option<u64> {
        self.usage
            .as_ref()?
            .pointer("/prompt_tokens_details/cached_tokens")?
            .as_u64()
    }

    pub fn finish(self, capabilities: &Capabilities, model: &str) -> Result<Finished, EngineError> {
        let finish = self
            .finish
            .as_deref()
            .ok_or_else(|| EngineError(format!("{} answer without a finish reason", self.name)))?;
        if self.refused {
            return Err(EngineError(format!("{} refused the request", self.name)));
        }
        if !["stop", "tool_calls"].contains(&finish) {
            return Err(EngineError(format!(
                "{} stopped the answer: {finish}",
                self.name
            )));
        }
        if (finish == "tool_calls") != !self.calls.is_empty() {
            return Err(EngineError(
                "end of answer inconsistent with the tool calls".into(),
            ));
        }
        let name = self.name;
        let mut calls = Vec::new();
        let mut pending = VecDeque::new();
        let mut ids = HashSet::new();
        for call in self.calls.into_values() {
            if call.id.is_empty()
                || !ids.insert(call.id.clone())
                || !capabilities.offers(&call.name)
            {
                return Err(EngineError(format!(
                    "{name} tool call unknown or identifier duplicated"
                )));
            }
            let input: Value = serde_json::from_str(&call.arguments)
                .map_err(|_| EngineError(format!("{name} tool arguments incomplete or invalid")))?;
            if !input.is_object() {
                return Err(EngineError(format!("{name} tool arguments not structured")));
            }
            let mut wire = json!({"id":call.id,"type":"function","function":{"name":call.name,"arguments":call.arguments}});
            if let Some(signature) = call.thought_signature {
                wire["extra_content"] = json!({"google":{"thought_signature":signature}});
            }
            calls.push(wire);
            pending.push_back(EngineStep::UseTool {
                id: call.id,
                name: call.name,
                input,
            });
        }
        let mut message = json!({"role":"assistant","content":self.text});
        if !calls.is_empty() {
            message["tool_calls"] = json!(calls);
        }
        if !self.reasoning.is_empty() {
            message["reasoning"] = json!(self.reasoning);
        }
        if !self.details.is_empty() {
            message["reasoning_details"] = json!(self.details.into_values().collect::<Vec<_>>());
        }
        if let Some(ref reasoning) = self.reasoning_content {
            message["reasoning_content"] = json!(reasoning);
        }
        let usage = self.usage.as_ref().map(|usage| token_usage(usage, model));
        Ok(Finished {
            message,
            pending,
            usage,
            reasoning: self.reasoning_content.unwrap_or(self.reasoning),
            text: self.text,
        })
    }
}

fn token_usage(usage: &Value, model: &str) -> TokenUsage {
    let prompt = usage["prompt_tokens"].as_u64().unwrap_or(0);
    let details = &usage["prompt_tokens_details"];
    let cached = details["cached_tokens"].as_u64().unwrap_or(0).min(prompt);
    // `prompt_tokens` counts the tokens written to the cache too. OpenRouter does not
    // say their duration; orcharness asks for none, so they are the 5 minute writes.
    let written = details["cache_write_tokens"]
        .as_u64()
        .unwrap_or(0)
        .min(prompt - cached);
    TokenUsage {
        model: Some(model.into()),
        input: prompt - cached - written,
        cache_read: cached,
        cache_write: written,
        output: usage["completion_tokens"].as_u64().unwrap_or(0),
        ..Default::default()
    }
}

pub struct Finished {
    pub message: Value,
    pub pending: VecDeque<EngineStep>,
    pub usage: Option<TokenUsage>,
    pub reasoning: String,
    pub text: String,
}

#[cfg(test)]
mod tests {
    use super::*;
    fn caps() -> Capabilities {
        Capabilities::from_flags(&Default::default())
    }
    #[test]
    fn fragmented_tool_calls_are_validated_before_any_execution() {
        let mut response = Response::new("OpenRouter", false);
        response.chunk(json!({"choices":[{"delta":{"tool_calls":[{"index":0,"id":"a","function":{"name":"run_code","arguments":"{\"code\":"}}]}}]})).unwrap();
        response.chunk(json!({"choices":[{"delta":{"tool_calls":[{"index":0,"function":{"arguments":"\"1+1\"}"}}]},"finish_reason":"tool_calls"}]})).unwrap();
        let result = response.finish(&caps(), "x/model").unwrap();
        assert!(
            matches!(&result.pending[0],EngineStep::UseTool {name,input,..} if name=="run_code" && input["code"]=="1+1")
        );
        let mut bad = Response::new("OpenRouter", false);
        bad.chunk(json!({"choices":[{"delta":{"tool_calls":[{"index":0,"id":"a","function":{"name":"exec","arguments":"{}"}}]},"finish_reason":"tool_calls"}]})).unwrap();
        assert!(bad.finish(&caps(), "x").is_err());
    }
    #[test]
    fn usage_only_chunks_count_cache_separately_and_truncation_is_an_error() {
        let mut response = Response::new("OpenRouter", false);
        response
            .chunk(json!({"choices":[{"delta":{"content":"ok"},"finish_reason":"stop"}]}))
            .unwrap();
        response.chunk(json!({"choices":[],"usage":{"prompt_tokens":20,"prompt_tokens_details":{"cached_tokens":5},"completion_tokens":4}})).unwrap();
        let usage = response.finish(&caps(), "x").unwrap().usage.unwrap();
        assert_eq!((usage.input, usage.cache_read, usage.output), (15, 5, 4));
        assert!(Response::new("OpenRouter", false)
            .finish(&caps(), "x")
            .is_err());
    }
    #[test]
    fn cache_writes_are_taken_out_of_the_input() {
        let mut response = Response::new("OpenRouter", false);
        response
            .chunk(json!({"choices":[{"delta":{"content":"ok"},"finish_reason":"stop"}]}))
            .unwrap();
        response.chunk(json!({"choices":[],"usage":{"prompt_tokens":1000,"prompt_tokens_details":{"cached_tokens":600,"cache_write_tokens":390},"completion_tokens":4}})).unwrap();
        let usage = response.finish(&caps(), "x").unwrap().usage.unwrap();
        assert_eq!(
            (
                usage.input,
                usage.cache_read,
                usage.cache_write,
                usage.cache_write_long
            ),
            (10, 600, 390, 0)
        );
        // A write count above what the prompt holds never makes the input negative.
        let mut odd = Response::new("OpenRouter", false);
        odd.chunk(json!({"choices":[{"delta":{"content":"ok"},"finish_reason":"stop"}]}))
            .unwrap();
        odd.chunk(json!({"choices":[],"usage":{"prompt_tokens":10,"prompt_tokens_details":{"cached_tokens":4,"cache_write_tokens":50},"completion_tokens":1}})).unwrap();
        let usage = odd.finish(&caps(), "x").unwrap().usage.unwrap();
        assert_eq!(
            (usage.input, usage.cache_read, usage.cache_write),
            (0, 4, 6)
        );
    }
    #[test]
    fn reasoning_and_content_in_one_chunk_are_kept_with_tool_continuations() {
        let mut response = Response::new("OpenRouter", false);
        let steps=response.chunk(json!({"choices":[{"delta":{"content":"answer","reasoning":"thinking","reasoning_details":[{"index":0,"type":"reasoning.text","text":"first "}]}}]})).unwrap();
        assert_eq!(steps.len(), 2);
        response.chunk(json!({"choices":[{"delta":{"reasoning_details":[{"index":0,"text":"second"}]},"finish_reason":"stop"}]})).unwrap();
        let response = response.finish(&caps(), "test").unwrap();
        assert_eq!(
            response.message["reasoning_details"][0]["text"],
            "first second"
        );
        assert_eq!(response.message["reasoning"], "thinking");
        assert_eq!(response.message["content"], "answer");
    }
}
