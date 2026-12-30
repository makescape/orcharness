//! Official OpenRouter text models supporting client tools.
use orcharness_kernel_core::engine::ModelInfo;
use orcharness_kernel_core::permissions::PermissionMode;
use serde_json::{json, Value};

#[derive(Debug, Clone)]
pub struct Model {
    pub id: String,
    pub name: String,
    pub context: u64,
    pub output: u64,
    pub images: bool,
}

impl Model {
    pub fn info(&self) -> ModelInfo {
        ModelInfo {
            input_modalities: Vec::new(),
            resolved_id: None,
            release_date: None,
            context_options: Default::default(),
            context_window: Some(self.context).filter(|window| *window > 0),
            id: format!("openrouter/{}", self.id),
            name: self.name.clone(),
            description: format!("Via OpenRouter · context {} k", self.context / 1000),
            // Reasoning controls are not exposed by this driver.
            efforts: Vec::new(),
            default_effort: None,
            fast: None,
            modes: vec![
                PermissionMode::Plan,
                PermissionMode::Auto,
                PermissionMode::Full,
            ],
        }
    }
}

/// The current official catalog, across makers. Refuse malformed entries and models
/// without tools instead of inventing capabilities or a default model.
pub fn models(document: &Value) -> Result<Vec<Model>, String> {
    let entries = document["data"]
        .as_array()
        .ok_or("OpenRouter catalog without models")?;
    let mut models: Vec<Model> = Vec::new();
    for entry in entries {
        let Some(id) = entry["id"]
            .as_str()
            .filter(|id| id.contains('/') && !id.chars().any(char::is_whitespace))
        else {
            continue;
        };
        let has = |field: &Value, name: &str| {
            field
                .as_array()
                .is_some_and(|values| values.iter().any(|v| v.as_str() == Some(name)))
        };
        if !has(&entry["supported_parameters"], "tools")
            || !has(&entry["architecture"]["input_modalities"], "text")
            || entry["architecture"]["output_modalities"] != json!(["text"])
        {
            continue;
        }
        let Some(context) = entry["context_length"].as_u64().filter(|v| *v > 0) else {
            continue;
        };
        if models.iter().any(|model| model.id == id) {
            continue;
        }
        models.push(Model {
            id: id.into(),
            name: entry["name"].as_str().unwrap_or(id).into(),
            context,
            output: entry["top_provider"]["max_completion_tokens"]
                .as_u64()
                .filter(|v| *v > 0)
                .unwrap_or(context.min(8192))
                .min(context),
            images: has(&entry["architecture"]["input_modalities"], "image"),
        });
    }
    if models.is_empty() {
        return Err("OpenRouter offers no usable text model with tools".into());
    }
    Ok(models)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_valid_text_models_with_tools_are_offered_once() {
        let model = json!({"id":"maker/text","name":"Text","context_length":131072,"supported_parameters":["tools"],"architecture":{"input_modalities":["text","image"],"output_modalities":["text"]}});
        let mut no_tools = model.clone();
        no_tools["supported_parameters"] = json!([]);
        let mut image_out = model.clone();
        image_out["architecture"]["output_modalities"] = json!(["image"]);
        let mut malformed = model.clone();
        malformed["context_length"] = json!(-1);
        let listed = models(&json!({"data":[no_tools,image_out,malformed,model,model]})).unwrap();
        assert_eq!(listed.len(), 1);
        assert!(listed[0].images);
        assert_eq!(listed[0].info().id, "openrouter/maker/text");
        assert!(models(&json!({"data":[]})).is_err());
    }
}
