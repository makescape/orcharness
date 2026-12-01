//! What the user sends Claude Code besides the prompt's text: the images joined to it
//! ([`Engine::attach_images`](termorcharness_core::engine::Engine::attach_images)).
use serde_json::{json, Value};
use termorcharness_core::engine::UserMessage;
use termorcharness_core::image::ToolImage;

/// The images of the next prompt, taken by the frame that sends it, and the messages the
/// running turn was steered with.
#[derive(Default)]
pub(super) struct UserInput {
    pub images: Vec<ToolImage>,
    /// Each `user` frame sent while the turn ran, by its `uuid`, kept whole until Claude Code
    /// acknowledges it ([`UserInput::acknowledged`]): until then it is not journaled, and a
    /// turn that fails gives it back to the host.
    pub steered: Vec<(String, UserMessage)>,
}

impl UserInput {
    /// Whether a frame names one of the steered messages as the prompt it answers.
    pub fn echoes(&self, message: &Value) -> bool {
        echoed(message).is_some_and(|ids| ids.iter().any(|id| self.is_steered(id)))
    }

    fn is_steered(&self, id: &str) -> bool {
        self.steered.iter().any(|(sent, _)| sent == id)
    }

    /// The steered messages a frame acknowledges, oldest first, no longer pending: a result
    /// that lists them, a reply frame stamped with one (`user_message_uuid`, a message folded
    /// into the turn), or a replayed `user` frame. A frame that names no prompt acknowledges
    /// nothing.
    pub fn acknowledged(&mut self, message: &Value) -> Vec<UserMessage> {
        let Some(ids) = echoed(message) else {
            return Vec::new();
        };
        let (taken, kept) = std::mem::take(&mut self.steered)
            .into_iter()
            .partition(|(id, _)| ids.contains(id));
        self.steered = kept;
        taken.into_iter().map(|(_, message)| message).collect()
    }
}

/// The prompts a frame says it answers, when it says any.
fn echoed(message: &Value) -> Option<Vec<String>> {
    if message["type"] == "user" {
        // Claude Code's replay of a frame it read (`--replay-user-messages`).
        return (message["isReplay"] == true)
            .then(|| message["uuid"].as_str().map(|id| vec![id.to_owned()]))
            .flatten();
    }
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

    /// Claude Code may acknowledge a steered message in the turn's own result, in one of
    /// its own, or on a reply frame; a frame that names no prompt acknowledges nothing.
    #[test]
    fn a_steered_message_is_acknowledged_only_by_a_frame_that_names_it() {
        let message = |text: &str| UserMessage {
            text: text.into(),
            images: Vec::new(),
        };
        let mut input = UserInput {
            images: Vec::new(),
            steered: vec![("s1".into(), message("un")), ("s2".into(), message("deux"))],
        };
        assert!(input.acknowledged(&json!({ "type": "result" })).is_empty());
        let prompt_only = json!({ "type": "result", "user_message_uuid": "p1" });
        assert!(!input.echoes(&prompt_only));
        assert!(input.acknowledged(&prompt_only).is_empty());
        let stamped = json!({ "type": "assistant", "user_message_uuid": "s2" });
        assert!(input.echoes(&stamped));
        assert_eq!(input.acknowledged(&stamped), [message("deux")]);
        let replay = json!({ "type": "user", "uuid": "s1", "isReplay": true });
        assert_eq!(input.acknowledged(&replay), [message("un")]);
        assert!(input.steered.is_empty());
        input.steered.push(("s3".into(), message("trois")));
        let merged = json!({ "type": "result", "user_message_uuids": ["p1", "s3"] });
        assert_eq!(input.acknowledged(&merged), [message("trois")]);
        // A user frame of the model's tools is no acknowledgement.
        input.steered.push(("s4".into(), message("quatre")));
        assert!(input
            .acknowledged(&json!({ "type": "user", "uuid": "s4" }))
            .is_empty());
    }
}
