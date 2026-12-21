//! What fills the context window, as Claude Code reports it to `get_context_usage`.
//! No inference: it is the breakdown of its `/context`, read between two turns.

use serde_json::Value;

/// The report without `gridRows`, a drawing of the same numbers, ten times their size.
/// `None` when it has no category: an older or scripted Claude Code.
pub(crate) fn snapshot(mut report: Value) -> Option<Value> {
    report["categories"].as_array().filter(|c| !c.is_empty())?;
    report.as_object_mut()?.remove("gridRows");
    Some(report)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn the_snapshot_keeps_the_numbers_and_drops_the_drawing() {
        let report = json!({ "categories": [{ "id": "messages", "tokens": 5 }], "gridRows": [[{}]], "maxTokens": 10 });
        let kept = snapshot(report).unwrap();
        assert_eq!(kept["maxTokens"], 10);
        assert!(kept.get("gridRows").is_none());
    }

    #[test]
    fn a_report_without_categories_is_not_journaled() {
        assert!(snapshot(json!({})).is_none());
        assert!(snapshot(json!({ "categories": [] })).is_none());
    }
}
