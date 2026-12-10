//! What the user sends Claude Code besides the prompt's text: the images joined to it
//! ([`Engine::attach_images`](orcharness_kernel_core::engine::Engine::attach_images)).
use orcharness_kernel_core::image::ToolImage;
use serde_json::{json, Value};

/// The images of the next prompt, taken by the frame that sends it.
#[derive(Default)]
pub(super) struct UserInput {
    pub images: Vec<ToolImage>,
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
