//! What the user sends Claude Code besides the prompt's text: the images joined to it
//! ([`Engine::attach_images`](termorcharness_core::engine::Engine::attach_images)).
use serde_json::{json, Value};
use termorcharness_core::image::ToolImage;

/// The images of the next prompt, taken by the frame that sends it, and the messages the
/// running turn was steered with.
#[derive(Default)]
pub(super) struct UserInput {
    pub images: Vec<ToolImage>,
    /// `uuid` of each `user` frame sent while the turn ran, until a result lists it.
    pub steered: Vec<String>,
}

impl UserInput {
    /// Whether a frame names one of the steered messages as its prompt (`user_message_uuids`
    /// or `user_message_uuid` of a result).
    pub fn echoes(&self, message: &Value) -> bool {
        echoed(message).is_some_and(|ids| ids.iter().any(|id| self.steered.contains(id)))
    }

    /// A result was read: the steered messages it lists are answered. One that lists no
    /// prompt at all (an older Claude Code) answers them all, as it answers the turn.
    pub fn answered(&mut self, result: &Value) {
        match echoed(result) {
            Some(ids) => self.steered.retain(|id| !ids.contains(id)),
            None => self.steered.clear(),
        }
    }
}

/// The prompts a frame says it answers, when it says any.
fn echoed(message: &Value) -> Option<Vec<String>> {
    let ids = match message["user_message_uuids"]
        .as_array()
        .filter(|ids| !ids.is_empty())
    {
        Some(ids) => ids
            .iter()
            .filter_map(Value::as_str)
            .map(str::to_owned)
            .collect(),
        None => vec![message["user_message_uuid"].as_str()?.to_owned()],
    };
    Some(ids)
}

/// The `content` of a `user` frame: its text alone, as before, or the images first (where
/// Claude reads them best) as base64 `image` blocks, then the text.
pub(super) fn content(text: &str, images: &[ToolImage]) -> Value {
    if images.is_empty() {
        return json!(text);
    }
    let mut blocks: Vec<Value> = images
        .iter()
        .map(|image| {
            json!({
                "type": "image",
                "source": { "type": "base64", "media_type": image.mime_type, "data": image.base64() },
            })
        })
        .collect();
    blocks.push(json!({ "type": "text", "text": text }));
    Value::Array(blocks)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Claude Code may answer a steered message in the turn's own result or in one of its
    /// own: the turn waits until a result lists it, or until one lists no prompt at all.
    #[test]
    fn a_steered_message_is_answered_by_the_result_that_lists_it() {
        let mut input = UserInput {
            images: Vec::new(),
            steered: vec!["s1".into()],
        };
        let prompt_only = json!({ "type": "result", "user_message_uuid": "p1" });
        assert!(!input.echoes(&prompt_only));
        input.answered(&prompt_only);
        assert_eq!(input.steered, ["s1"]);
        let its_own = json!({ "type": "result", "user_message_uuid": "s1" });
        assert!(input.echoes(&its_own));
        let merged = json!({ "type": "result", "user_message_uuids": ["p1", "s1"] });
        assert!(input.echoes(&merged));
        input.answered(&merged);
        assert!(input.steered.is_empty());
        input.steered.push("s2".into());
        input.answered(&json!({ "type": "result" }));
        assert!(input.steered.is_empty());
    }
}
