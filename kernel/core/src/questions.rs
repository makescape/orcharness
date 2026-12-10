//! Interactive engine questions, independent of tool authorization.
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashSet};

pub type QuestionAnswers = BTreeMap<String, Vec<String>>;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct QuestionRequest {
    pub id: String,
    pub task_id: String,
    pub turn: u32,
    pub questions: Vec<Question>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Question {
    pub id: String,
    pub header: String,
    pub question: String,
    #[serde(default)]
    pub multi_select: bool,
    pub options: Vec<QuestionOption>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QuestionOption {
    pub label: String,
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
