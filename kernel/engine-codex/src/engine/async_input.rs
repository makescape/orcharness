//! Interactive questions on an app-server agentMessage notification.

use super::{EngineError, EngineStep, PendingCall, SteeringResult, ToolResult, ToolSet, Value};
use orcharness_kernel_core::engine::StopProbe;
use orcharness_kernel_core::questions::{
    prepare_questions, Question, QuestionAnswers, QuestionOption, QUESTION_DISMISSED,
};
use serde::Deserialize;
use std::collections::HashSet;

fn say(item: &Value) -> Option<EngineStep> {
    item.get("text")
        .and_then(Value::as_str)
        .filter(|t| !t.trim().is_empty())
        .map(|text| EngineStep::Say {
            text: text.to_owned(),
        })
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Prompt {
    title: String,
    options: Vec<String>,
}

fn choices(item: &Value) -> Option<Vec<Question>> {
    let items = item["questions"].as_array()?;
    if !(1..=4).contains(&items.len()) {
        return None;
    }
    let mut questions = Vec::new();
    for (index, item) in items.iter().enumerate() {
        let Prompt { title, options } = Prompt::deserialize(item).ok()?;
        if title.trim().is_empty() || !(2..=4).contains(&options.len()) {
            return None;
        }
        let mut labels = HashSet::new();
        if options
            .iter()
            .any(|label| label.trim().is_empty() || !labels.insert(label.trim()))
        {
            return None;
        }
        questions.push(Question {
            id: index.to_string(),
            header: String::new(),
            question: title,
            multi_select: false,
            options: options
                .into_iter()
                .map(|label| QuestionOption {
                    label,
                    description: String::new(),
                })
                .collect(),
        });
    }
    prepare_questions(questions)
}

/// This is a notification, with no RPC request id to respond to. Only a
/// verified interactive thread can accept the answer as input to this turn.
pub(super) struct Waiting {
    thread: String,
    turn: String,
    id: String,
    count: usize,
}

pub(super) fn agent_message(
    params: &Value,
    current: Option<(&str, &str)>,
    tools: Option<&ToolSet>,
    seen: &mut HashSet<String>,
    pending: &mut Option<PendingCall>,
) -> Option<EngineStep> {
    let item = &params["item"];
    if item["questions"].is_null() {
        return say(item);
    }
    let (thread, turn) = current?;
    if thread.is_empty()
        || turn.is_empty()
        || params["threadId"] != thread
        || params["turnId"] != turn
    {
        return None;
    }
    let Some(id) = item["id"].as_str().filter(|id| !id.trim().is_empty()) else {
        return say(item);
    };
    if seen.contains(id) || pending.is_some() {
        return None;
    }
    if !tools.is_some_and(|tools| {
        tools
            .tools
            .iter()
            .any(|tool| tool == "functions.request_user_input_async")
    }) {
        return say(item);
    }
    let Some(questions) = choices(item) else {
        return say(item);
    };
    seen.insert(id.to_owned());
    let id = format!("async-{turn}-{id}");
    *pending = Some(PendingCall::AsyncQuestion(Waiting {
        thread: thread.to_owned(),
        turn: turn.to_owned(),
        id: id.clone(),
        count: questions.len(),
    }));
    Some(EngineStep::Question { id, questions })
}

impl Waiting {
    /// Consume the notification before a single delivery attempt, even if its
    /// acknowledgement is lost. No further turn may ever receive this answer.
    pub(super) fn answer(
        self,
        current: Option<(&str, &str)>,
        result: &ToolResult,
        stop: &StopProbe,
    ) -> Result<String, EngineError> {
        let invalid = || EngineError("Invalid answer to a Codex question".into());
        if current != Some((&self.thread, &self.turn)) {
            return Err(EngineError(
                "The Codex question belongs to another turn".into(),
            ));
        }
        let text = match result {
            ToolResult::Denied { id, reason } if *id == self.id && reason == QUESTION_DISMISSED => {
                reason.clone()
            }
            ToolResult::Denied { .. } => {
                return Err(EngineError("Codex question cancelled".into()))
            }
            ToolResult::Completed { id, output, images } => {
                if *id != self.id || !images.is_empty() {
                    return Err(invalid());
                }
                let mut answers =
                    QuestionAnswers::deserialize(&output["answers"]).map_err(|_| invalid())?;
                if answers.is_empty() {
                    return Err(invalid());
                }
                let mut lines = Vec::new();
                for index in 0..self.count {
                    let value = match answers.remove(&index.to_string()) {
                        Some(mut values) if values.len() == 1 => values.remove(0),
                        Some(_) => return Err(invalid()),
                        None => "(not answered: do not assume a choice was approved)".into(),
                    };
                    if value.trim().is_empty()
                        || value.contains('\0')
                        || value.chars().count() > 2000
                    {
                        return Err(invalid());
                    }
                    lines.push(if self.count == 1 {
                        value
                    } else {
                        format!("{}. {value}", index + 1)
                    });
                }
                if !answers.is_empty() {
                    return Err(invalid());
                }
                lines.join("\n")
            }
        };
        stop.check()?;
        Ok(text)
    }
}

pub(super) fn delivered(status: SteeringResult) -> Result<(), EngineError> {
    match status {
        SteeringResult::Steered => Ok(()),
        SteeringResult::Uncertain => Err(EngineError(
            "Codex did not confirm delivery of the answer. It may have been received.".into(),
        )),
        _ => Err(EngineError(
            "Codex did not accept the answer to this question".into(),
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const CURRENT: Option<(&str, &str)> = Some(("t", "u"));

    fn message() -> Value {
        json!({"threadId":"t","turnId":"u","item":{
            "type": "agentMessage", "id": "m1", "text": "Which colour?",
            "questions": [{"title": "Which colour?", "options": ["Blue", "Green"]}]
        }})
    }

    fn attested() -> ToolSet {
        ToolSet {
            tools: vec!["functions.request_user_input_async".into()],
            code_mode: Vec::new(),
        }
    }

    fn waiting(params: &Value) -> Waiting {
        let mut pending = None;
        let step = agent_message(
            params,
            CURRENT,
            Some(&attested()),
            &mut HashSet::new(),
            &mut pending,
        );
        let Some(PendingCall::AsyncQuestion(question)) = pending else {
            panic!("no pending question");
        };
        assert!(matches!(step, Some(EngineStep::Question { id, .. }) if id == question.id));
        question
    }

    fn answer(answers: Value) -> ToolResult {
        ToolResult::Completed {
            id: "async-u-m1".into(),
            output: json!({"answers": answers}),
            images: Vec::new(),
        }
    }

    #[test]
    fn an_agent_message_with_choices_requests_operator_input() {
        let step = agent_message(
            &message(),
            CURRENT,
            Some(&attested()),
            &mut HashSet::new(),
            &mut None,
        );
        let Some(EngineStep::Question { questions, .. }) = &step else {
            panic!("expected an interactive question, got {step:?}");
        };
        assert_eq!(questions.len(), 1);
        assert_eq!(questions[0].id, "0");
        assert_eq!(questions[0].question, "Which colour?");
        assert!(!questions[0].multi_select);
        assert_eq!(questions[0].options[0].label, "Blue");
        assert_eq!(questions[0].options[1].label, "Green");
        for value in ["Blue", "JADE", "First line\nSecond line"] {
            let reply = answer(json!({"0":[value]}));
            assert_eq!(
                waiting(&message())
                    .answer(CURRENT, &reply, &StopProbe::default())
                    .unwrap(),
                value
            );
        }
    }

    #[test]
    fn unsupported_shapes_keep_the_message_and_do_not_block_steering() {
        let mut params = message();
        let original = params["item"]["questions"][0].clone();
        for questions in [
            Value::Null,
            json!([]),
            json!([{"title":"Free"}]),
            json!([{"title":"Free","options":null}]),
            json!([{"title":"Only","options":["Yes"]}]),
            json!([{"title":"Mixed","options":["Yes","Other"]}]),
            json!([{"title":"Too many","options":["A","B","C","D","E"]}]),
            json!([{"title":"Bad","options":["A",1]}]),
            json!([{"title":"Bad","options":["A"," A "]}]),
            json!([{"title":"Bad","options":["A"," "]}]),
            json!([{"title":" ","options":["A","B"]}]),
            json!([{"title":"Secret","options":["A","B"],"isSecret":true}]),
            json!([original, {"title":"No options"}]),
            json!(vec![original.clone(); 5]),
        ] {
            params["item"]["questions"] = questions;
            let mut pending = None;
            let step = agent_message(
                &params,
                CURRENT,
                Some(&attested()),
                &mut HashSet::new(),
                &mut pending,
            );
            assert!(matches!(step, Some(EngineStep::Say {text}) if text == "Which colour?"));
            assert!(pending.is_none());
        }
        let literal = json!({"item": {"text": original.to_string()}});
        let step = agent_message(
            &literal,
            CURRENT,
            Some(&attested()),
            &mut HashSet::new(),
            &mut None,
        );
        assert!(matches!(step, Some(EngineStep::Say { text }) if text == literal["item"]["text"]));
    }

    #[test]
    fn only_a_current_attested_item_opens_one_card() {
        let mut seen = HashSet::new();
        let mut pending = None;
        let item = message();
        for current in [None, Some(("t", "different")), Some(("different", "u"))] {
            assert!(
                agent_message(&item, current, Some(&attested()), &mut seen, &mut pending).is_none()
            );
        }
        let old = ToolSet {
            tools: vec!["functions.request_user_input".into()],
            code_mode: Vec::new(),
        };
        for tools in [None, Some(&old)] {
            assert!(matches!(
                agent_message(&item, CURRENT, tools, &mut seen, &mut pending),
                Some(EngineStep::Say { .. })
            ));
        }
        assert!(pending.is_none() && seen.is_empty());
        pending = Some(PendingCall::Question(json!(8)));
        assert!(
            agent_message(&item, CURRENT, Some(&attested()), &mut seen, &mut pending).is_none()
        );
        assert!(pending.as_ref().unwrap().steering_override().is_none());
        assert!(matches!(pending.take(), Some(PendingCall::Question(id)) if id == 8));
        assert!(matches!(
            agent_message(&item, CURRENT, Some(&attested()), &mut seen, &mut pending),
            Some(EngineStep::Question { .. })
        ));
        assert!(
            agent_message(&item, CURRENT, Some(&attested()), &mut seen, &mut pending).is_none()
        );
        let line = pending.as_ref().unwrap().steering_override().unwrap();
        assert_eq!(line("A concurrent guide"), SteeringResult::Busy);
        assert!(matches!(
            pending.take(),
            Some(PendingCall::AsyncQuestion(_))
        ));
        assert!(
            agent_message(&item, CURRENT, Some(&attested()), &mut seen, &mut pending).is_none()
        );
        assert!(pending.is_none());
    }

    #[test]
    fn partial_group_answers_use_question_order_and_do_not_guess_missing_choices() {
        let mut params = message();
        params["item"]["questions"] = json!(vec![
            json!({"title":"Choice", "options":["A","B","C","D"]});
            4
        ]);
        let result = answer(json!({"3":["D"],"0":["A"],"2":["Different"]}));
        assert_eq!(
            waiting(&params)
                .answer(CURRENT, &result, &StopProbe::default())
                .unwrap(),
            "1. A\n2. (not answered: do not assume a choice was approved)\n3. Different\n4. D"
        );
    }

    #[test]
    fn cancellation_and_stale_or_invalid_answers_never_supply_input() {
        let stop = StopProbe::default();
        let good = answer(json!({"0":["JADE"]}));
        for current in [None, Some(("t", "next")), Some(("other", "u"))] {
            assert!(waiting(&message()).answer(current, &good, &stop).is_err());
        }
        for invalid in [
            json!({}),
            json!({"0":[]}),
            json!({"0":[""]}),
            json!({"0":["A","B"]}),
            json!({"1":["A"]}),
            json!({"0":["A"],"2":["B"]}),
        ] {
            assert!(waiting(&message())
                .answer(CURRENT, &answer(invalid), &stop)
                .is_err());
        }
        let denied = |id: &str, reason: &str| ToolResult::Denied {
            id: id.into(),
            reason: reason.into(),
        };
        let skip = denied("async-u-m1", QUESTION_DISMISSED);
        assert_eq!(
            waiting(&message()).answer(CURRENT, &skip, &stop).unwrap(),
            QUESTION_DISMISSED
        );
        for result in [
            denied("other", QUESTION_DISMISSED),
            denied("async-u-m1", "Cancelled"),
        ] {
            assert!(waiting(&message()).answer(CURRENT, &result, &stop).is_err());
        }
        let stopped = StopProbe::new(|| Some("Stopped".into()));
        for result in [good, skip] {
            assert!(waiting(&message())
                .answer(CURRENT, &result, &stopped)
                .is_err());
            assert_eq!(stopped.take_seen().as_deref(), Some("Stopped"));
        }
    }

    #[test]
    fn a_missing_acknowledgement_is_neither_success_nor_a_refusal() {
        use super::super::{steer_params, steer_reply};
        use crate::client::ClientError;

        assert_eq!(
            steer_params("t", "u", "JADE"),
            json!({
                "threadId": "t", "expectedTurnId": "u", "input": [{"type":"text", "text":"JADE"}]
            })
        );
        assert!(delivered(steer_reply("u", Ok(json!({"turnId": "u"})))).is_ok());
        assert_eq!(
            steer_reply("u", Ok(json!({"turnId": "v"}))),
            SteeringResult::Uncertain
        );
        let lost = steer_reply(
            "u",
            Err(ClientError::Timeout {
                method: "turn/steer".into(),
                seconds: 5,
            }),
        );
        assert!(delivered(lost)
            .unwrap_err()
            .0
            .contains("may have been received"));
        let refused = steer_reply(
            "u",
            Err(ClientError::Rpc {
                method: "turn/steer".into(),
                code: -32602,
                message: "private".into(),
            }),
        );
        assert_eq!(refused, SteeringResult::Rejected);
        for result in [
            refused,
            SteeringResult::Unavailable,
            SteeringResult::Unsupported,
            SteeringResult::Busy,
        ] {
            assert!(delivered(result).unwrap_err().0.contains("did not accept"));
        }
    }
}
