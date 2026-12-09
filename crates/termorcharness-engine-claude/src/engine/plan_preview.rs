//! Incremental preview of `propose_plan`'s single string argument. The MCP call supplies the final plan.

pub(super) enum PlanPreview {
    Opening(String),
    Text(String),
    Done,
}

impl PlanPreview {
    pub(super) fn push(&mut self, chunk: &str) -> String {
        let state = std::mem::replace(self, Self::Done);
        let input = match state {
            Self::Opening(mut input) => {
                input.push_str(chunk);
                let Some((key, value)) = input.split_once(':') else {
                    *self = Self::Opening(input);
                    return String::new();
                };
                if key
                    .trim_start()
                    .strip_prefix('{')
                    .and_then(|key| serde_json::from_str::<String>(key).ok())
                    .as_deref()
                    != Some("plan")
                {
                    return String::new();
                }
                let value = value.trim_start();
                if value.is_empty() {
                    *self = Self::Opening(input);
                    return String::new();
                }
                let Some(text) = value.strip_prefix('"') else {
                    return String::new();
                };
                text.to_owned()
            }
            Self::Text(mut input) => {
                input.push_str(chunk);
                input
            }
            Self::Done => return String::new(),
        };

        let mut output = String::new();
        let mut remaining = input.as_str();
        while let Some(index) = remaining.find(['"', '\\']) {
            output.push_str(&remaining[..index]);
            remaining = &remaining[index..];
            if remaining.starts_with('"') {
                return output;
            }
            // JSON uses six bytes per Unicode escape, or twelve for a surrogate pair.
            let len = if remaining.starts_with("\\u") {
                let Some(hex) = remaining.get(2..6) else {
                    break;
                };
                match u16::from_str_radix(hex, 16) {
                    Ok(0xd800..=0xdbff) => 12,
                    Ok(_) => 6,
                    Err(_) => return output,
                }
            } else {
                2
            };
            let Some(escape) = remaining.get(..len) else {
                break;
            };
            let Ok(decoded) = serde_json::from_str::<String>(&format!("\"{escape}\"")) else {
                return output;
            };
            output.push_str(&decoded);
            remaining = &remaining[len..];
        }
        if remaining.starts_with('\\') {
            *self = Self::Text(remaining.to_owned());
        } else {
            output.push_str(remaining);
            *self = Self::Text(String::new());
        }
        output
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_plan_preview_yields_only_complete_escapes_across_chunks() {
        let mut preview = PlanPreview::Opening(String::new());
        for (input, expected) in [
            (r#" { "pla"#, ""),
            (r#"n" : "#, ""),
            ("\"# Plan \\", "# Plan "),
            (r#""Claude\"\nDecision: \uD83"#, "\"Claude\"\nDecision: "),
            (r"D\uDE", ""),
            (r#"97" }"#, "🚗"),
        ] {
            assert_eq!(preview.push(input), expected);
        }
    }
}
