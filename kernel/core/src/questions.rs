//! Interactive engine questions, independent of tool authorization.
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashSet};

/// Selected or free-text answers keyed by the engine's question IDs.
pub type QuestionAnswers = BTreeMap<String, Vec<String>>;

/// The ordinary dismissal sent to an engine, distinct from cancelling the turn.
pub const QUESTION_DISMISSED: &str =
    "The user did not answer the question. Do not assume a choice was approved.";

/// One pending user-answer request tied to a task turn.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct QuestionRequest {
    /// Request identifier used to correlate the client's response.
    pub id: String,
    /// Task that owns the pending request.
    pub task_id: String,
    /// Turn waiting for the answer.
    pub turn: u32,
    /// Questions presented together in this request.
    pub questions: Vec<Question>,
}

/// An engine-supplied question and its suggested answers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Question {
    /// Unique question identifier within the request.
    pub id: String,
    /// Short heading used to label this question in the client.
    pub header: String,
    /// Question text shown to the user.
    pub question: String,
    /// Whether the user may select several answers.
    #[serde(default)]
    pub multi_select: bool,
    /// Suggested choices, apart from the client's free-text option.
    pub options: Vec<QuestionOption>,
}

/// One suggested answer to a question.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QuestionOption {
    /// Display label returned for a selected option.
    pub label: String,
    /// Additional context shown alongside this choice.
    pub description: String,
}

/// Engines supply their own IDs. The client supplies its own free-text option.
pub fn prepare_questions(mut questions: Vec<Question>) -> Option<Vec<Question>> {
    let mut ids = HashSet::new();
    if !(1..=4).contains(&questions.len()) {
        return None;
    }
    for question in &mut questions {
        question.options.retain(|option| {
            let label = option.label.trim();
            !label.eq_ignore_ascii_case("other") && !label.eq_ignore_ascii_case("other (specify)")
        });
        if question.id.is_empty()
            || !ids.insert(question.id.clone())
            || !(2..=4).contains(&question.options.len())
        {
            return None;
        }
    }
    Some(questions)
}
