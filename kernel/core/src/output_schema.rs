//! The JSON Schema subset accepted for a caller's structured final reply.
use crate::engine::EngineError;
use serde_json::Value;
use std::collections::BTreeSet;

/// Maximum serialized JSON size of an output schema.
pub const MAX_OUTPUT_SCHEMA_BYTES: usize = 64 * 1024;

/// Validated structured-reply schema and the original JSON document.
#[derive(Debug)]
pub struct OutputSchema {
    document: Value,
    root: Schema,
}

#[derive(Debug)]
struct Schema {
    shape: Shape,
    nullable: bool,
    choices: Option<Vec<Value>>,
}

#[derive(Debug)]
enum Shape {
    Object(Vec<(String, Schema)>),
    Array(Box<Schema>),
    String,
    Integer,
    Number,
    Boolean,
    Null,
    AnyOf(Vec<Schema>),
}

impl OutputSchema {
    /// Parses the supported schema subset and rejects documents beyond the size bound.
    pub fn parse(document: Value) -> Result<Self, String> {
        if document.to_string().len() > MAX_OUTPUT_SCHEMA_BYTES {
            return Err("outputSchema exceeds 64 KiB".into());
        }
        if document["type"] != "object" {
            return Err("outputSchema must declare type object at the root".into());
        }
        let mut enum_values = 0;
        let root = Schema::parse(&document, "outputSchema", 1, &mut enum_values)?;
        Ok(Self { document, root })
    }

    /// Original JSON schema passed to the engine for structured replies.
    pub fn document(&self) -> &Value {
        &self.document
    }

    pub(crate) fn validate(&self, reply: &str) -> Result<Value, EngineError> {
        let value: Value = serde_json::from_str(reply).map_err(|error| {
            EngineError(format!(
                "Structured final response is not valid JSON (line {}, column {})",
                error.line(),
                error.column()
            ))
        })?;
        if !self.root.matches(&value) {
            return Err(EngineError(
                "Structured final response does not match outputSchema".into(),
            ));
        }
        Ok(value)
    }
}

impl Schema {
    fn parse(
        value: &Value,
        path: &str,
        depth: usize,
        enum_values: &mut usize,
    ) -> Result<Self, String> {
        let error = |message| format!("{path}: {message}");
        if depth > 10 {
            return Err(error("schemas can nest at most 10 levels"));
        }
        let object = value
            .as_object()
            .ok_or_else(|| error("expected an object"))?;
        let mut type_name = value["type"].as_str();
        let mut nullable = false;
        if let Some(types) = value["type"].as_array() {
            if types.len() == 2 && types.iter().any(|kind| kind == "null") {
                type_name = types
                    .iter()
                    .find(|kind| *kind != "null")
                    .and_then(Value::as_str);
                nullable = type_name.is_some();
            }
        }
        let mut child = |value, at: &str| Self::parse(value, at, depth + 1, enum_values);
        let (shape, keywords): (Shape, &[&str]) = match type_name {
            Some("object") => {
                let properties = value["properties"]
                    .as_object()
                    .ok_or_else(|| error("object schemas require a properties object"))?;
                let required = value["required"]
                    .as_array()
                    .ok_or_else(|| error("object schemas require a required array"))?;
                let required_names: BTreeSet<_> =
                    required.iter().filter_map(Value::as_str).collect();
                if required.len() != properties.len()
                    || required_names.len() != required.len()
                    || !properties
                        .keys()
                        .all(|key| required_names.contains(key.as_str()))
                {
                    return Err(error("required must list each property exactly once"));
                }
                if value["additionalProperties"] != false {
                    return Err(error("object schemas require additionalProperties: false"));
                }
                let properties = properties
                    .iter()
                    .enumerate()
                    .map(|(index, (name, value))| {
                        child(value, &format!("{path}/properties[{index}]"))
                            .map(|node| (name.clone(), node))
                    })
                    .collect::<Result<_, _>>()?;
                (
                    Shape::Object(properties),
                    &["properties", "required", "additionalProperties"],
                )
            }
            Some("array") => (
                Shape::Array(Box::new(child(&value["items"], &format!("{path}/items"))?)),
                &["items"],
            ),
            Some("string") => (Shape::String, &["enum"]),
            Some("integer") => (Shape::Integer, &[]),
            Some("number") => (Shape::Number, &[]),
            Some("boolean") => (Shape::Boolean, &[]),
            Some("null") => (Shape::Null, &[]),
            None if !object.contains_key("type") => {
                let variants = value["anyOf"]
                    .as_array()
                    .filter(|variants| !variants.is_empty())
                    .ok_or_else(|| error("expected a supported type or a nonempty anyOf array"))?;
                let variants = variants
                    .iter()
                    .enumerate()
                    .map(|(index, value)| child(value, &format!("{path}/anyOf/{index}")))
                    .collect::<Result<_, _>>()?;
                (Shape::AnyOf(variants), &["anyOf"])
            }
            _ => {
                return Err(error(
                    "expected a supported JSON type, optionally paired with null",
                ))
            }
        };
        for (key, field) in object {
            match key.as_str() {
                "type" => {}
                "title" | "description" if field.is_string() => {}
                "$schema"
                    if depth == 1 && field == "https://json-schema.org/draft/2020-12/schema" => {}
                keyword if keywords.contains(&keyword) => {}
                _ => {
                    return Err(error(
                        "unsupported keyword or invalid annotation for this schema",
                    ))
                }
            }
        }
        let choices = object
            .get("enum")
            .map(|field| {
                field
                    .as_array()
                    .filter(|choices| {
                        let strings: BTreeSet<_> =
                            choices.iter().filter_map(Value::as_str).collect();
                        let nulls = usize::from(nullable && choices.iter().any(Value::is_null));
                        !choices.is_empty() && strings.len() + nulls == choices.len()
                    })
                    .cloned()
                    .ok_or_else(|| error("enum must list unique strings or allowed null"))
            })
            .transpose()?;
        if let Some(choices) = &choices {
            *enum_values += choices.len();
            if *enum_values > 1_000 {
                return Err(error("schemas can have at most 1,000 enum values total"));
            }
            if choices.len() > 250
                && choices
                    .iter()
                    .filter_map(Value::as_str)
                    .map(str::len)
                    .sum::<usize>()
                    > 15_000
            {
                return Err(error(
                    "enums with over 250 values allow at most 15,000 UTF-8 bytes of strings",
                ));
            }
        }
        Ok(Self {
            shape,
            nullable,
            choices,
        })
    }

    fn matches(&self, value: &Value) -> bool {
        if self
            .choices
            .as_ref()
            .is_some_and(|choices| !choices.contains(value))
        {
            return false;
        }
        if self.nullable && value.is_null() {
            return true;
        }
        match &self.shape {
            Shape::Object(properties) => value.as_object().is_some_and(|object| {
                object.len() == properties.len()
                    && properties.iter().all(|(name, node)| {
                        object.get(name).is_some_and(|value| node.matches(value))
                    })
            }),
            Shape::Array(items) => value
                .as_array()
                .is_some_and(|values| values.iter().all(|value| items.matches(value))),
            Shape::String => value.is_string(),
            Shape::Integer => value.as_f64().is_some_and(|number| number.fract() == 0.0),
            Shape::Number => value.is_number(),
            Shape::Boolean => value.is_boolean(),
            Shape::Null => value.is_null(),
            Shape::AnyOf(variants) => variants.iter().any(|node| node.matches(value)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn structured_reply_enforces_nested_arrays_nullable_enums_and_closed_objects() {
        let schema = OutputSchema::parse(json!({
            "type": "object",
            "properties": {
                "findings": {
                    "type": "array",
                    "items": {
                        "type": "object",
                        "properties": {
                            "line": {"anyOf": [{"type":"integer"}, {"type":"null"}]},
                            "severity": {"type":["string","null"], "enum":["high",null]}
                        },
                        "required": ["line", "severity"],
                        "additionalProperties": false
                    }
                }
            },
            "required": ["findings"],
            "additionalProperties": false
        }))
        .unwrap();
        assert!(schema
            .validate(r#"{"findings":[{"line":3,"severity":null}]}"#)
            .is_ok());
        for reply in [
            r#"{"findings":[{"line":3.5,"severity":"high"}]}"#,
            r#"{"findings":[{"line":3,"severity":"other"}]}"#,
            r#"{"findings":[{"line":null}]}"#,
            r#"{"findings":[{"line":null,"severity":null,"title":"extra"}]}"#,
        ] {
            assert!(schema.validate(reply).is_err(), "{reply}");
        }
    }

    #[test]
    fn output_schema_rejects_unsupported_keywords_and_missing_requirements() {
        let valid = json!({
            "type":"object", "properties":{"result":{"type":"string"}},
            "required":["result"], "additionalProperties":false,
        });
        let mut schema = valid.clone();
        schema["properties"]["result"]["pattern"] = json!("one|two");
        let error = OutputSchema::parse(schema).unwrap_err();
        assert!(error.contains("outputSchema/properties[0]: unsupported keyword"));
        let mut schema = valid;
        schema["required"] = json!(["absent"]);
        let error = OutputSchema::parse(schema).unwrap_err();
        assert!(error.contains("required must list each property exactly once"));
    }
}
