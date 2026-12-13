//! Operator opt-in for strictly narrower revisions. Model proposals can only
//! trigger the explicit subset that the current approving operator authorised.
use super::{can_replan, execution::Run, plan, Event, Harness, HarnessError, MissionAmounts};
use serde_json::{json, Value};

pub(super) const APPLIED_EVENT: &str = "mission.restriction_applied";

impl Harness {
    pub(super) fn apply_restriction_policy(
        &self,
        task_id: &str,
        events: &[Event],
        view: &Value,
    ) -> Result<bool, HarnessError> {
        let policy = &view["restrictionApproval"];
        let draft = &view["pendingRevision"];
        let Some(operator) = policy["operator"].as_str() else {
            return Ok(false);
        };
        // A newly configured policy never signs a draft that was already open.
        let prospectively_enabled = policy["activatedSeq"]
            .as_i64()
            .zip(draft["proposalSeq"].as_i64())
            .is_some_and(|(activated, proposed)| activated < proposed);
        if !can_replan(view)
            || !prospectively_enabled
            || view["approvedBy"] != operator
            || !policy["idempotencyKey"].is_string()
            || !is_restriction(&view["plan"], &draft["plan"])
        {
            return Ok(false);
        }
        // Reconciliation can run while the model still owns its proposal turn.
        // Leave the draft pending and retry once the coordinator is idle.
        let Ok(_turn) = plan::run::coordinator_turn_file_lock(&self.config.data_dir, task_id)
        else {
            return Ok(false);
        };
        if self
            .mission_authority_current(task_id, events, &view["plan"])?
            .is_err()
        {
            return Ok(false);
        }
        let run: Run = serde_json::from_value(view["execution"].clone())
            .map_err(|error| HarnessError::Plan(error.to_string()))?;
        let Ok(mut run) = self.prepare_mission_revision(task_id, events, view, draft, run) else {
            return Ok(false);
        };
        self.record(
            task_id,
            None,
            APPLIED_EVENT,
            json!({
                "revision":draft["revision"],"operator":operator,
                "policyDecision":policy["idempotencyKey"],
                "updatedRevision":draft,"state":"replanning","execution":run.journal_payload(),
            }),
        )?;
        Ok(true)
    }
}

fn is_restriction(previous: &Value, proposed: &Value) -> bool {
    let (Some(before), Some(after)) = (previous.as_object(), proposed.as_object()) else {
        return false;
    };
    if previous["tainted"] != false
        || proposed["tainted"] != false
        || before.keys().ne(after.keys())
        || before.iter().any(|(field, value)| {
            !matches!(field.as_str(), "tasks" | "budget" | "deadlineSecs") && after[field] != *value
        })
    {
        return false;
    }
    let previous_budget = serde_json::from_value::<MissionAmounts>(previous["budget"].clone());
    let proposed_budget = serde_json::from_value::<MissionAmounts>(proposed["budget"].clone());
    let (Ok(previous_budget), Ok(proposed_budget)) = (previous_budget, proposed_budget) else {
        return false;
    };
    let (Some(previous_deadline), Some(proposed_deadline)) = (
        previous["deadlineSecs"].as_u64(),
        proposed["deadlineSecs"].as_u64(),
    ) else {
        return false;
    };
    let (Some(previous_tasks), Some(proposed_tasks)) =
        (previous["tasks"].as_array(), proposed["tasks"].as_array())
    else {
        return false;
    };
    if !proposed_budget.all_positive()
        || !proposed_budget.fits(previous_budget)
        || proposed_deadline == 0
        || proposed_deadline > previous_deadline
        || proposed_tasks.is_empty()
    {
        return false;
    }
    let mut previous_tasks_in_order = previous_tasks.iter();
    let mut lowered_attempt_limit = false;
    for proposed in proposed_tasks {
        let Some(previous) = previous_tasks_in_order
            .find(|task| task["id"].is_string() && task["id"] == proposed["id"])
        else {
            return false;
        };
        let (Some(previous_limit), Some(proposed_limit)) = (
            previous["max_attempts"].as_u64(),
            proposed["max_attempts"].as_u64(),
        ) else {
            return false;
        };
        if proposed_limit == 0 || proposed_limit > previous_limit {
            return false;
        }
        let mut original = previous.clone();
        original["max_attempts"] = proposed["max_attempts"].clone();
        if original != *proposed {
            return false;
        }
        lowered_attempt_limit |= proposed_limit < previous_limit;
    }
    proposed_tasks.len() < previous_tasks.len()
        || lowered_attempt_limit
        || proposed_deadline < previous_deadline
        || proposed_budget != previous_budget
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_removal_and_lower_numeric_limits_are_eligible() {
        let baseline = json!({
            "tasks":[
                {"id":"a","prompt":"unchanged text","engine":"engine-a","max_attempts":2,"touches":["a"]},
                {"id":"b","prompt":"more text","model":"model-b","max_attempts":2},
            ],
            "repo":"repo","base":"base","permissionMode":"auto","tainted":false,
            "note":"fixed note","unattended":false,"deadlineSecs":600,
            "budget":{"tokens":100,"microDollars":100,"activeSeconds":100},
        });
        let mut eligible = baseline.clone();
        eligible["tasks"].as_array_mut().unwrap().remove(1);
        assert!(is_restriction(&baseline, &eligible));
        eligible = baseline.clone();
        eligible["tasks"][1]["max_attempts"] = json!(1);
        assert!(is_restriction(&baseline, &eligible));

        for (field, value) in [
            ("note", json!("new untainted text")),
            ("tainted", json!(true)),
            ("unattended", json!(true)),
            ("permissionMode", json!("full")),
            ("base", json!("another base")),
            ("repo", json!("another repo")),
        ] {
            let mut denied = baseline.clone();
            denied["deadlineSecs"] = json!(500);
            denied[field] = value;
            assert!(!is_restriction(&baseline, &denied), "{field}");
        }
        for (field, value) in [
            ("prompt", json!("other text")),
            ("touches", json!(["a", "b"])),
            ("engine", json!("engine-other")),
            ("model", json!("model-other")),
            ("max_attempts", json!(3)),
        ] {
            let mut denied = baseline.clone();
            denied["deadlineSecs"] = json!(500);
            denied["tasks"][0][field] = value;
            assert!(!is_restriction(&baseline, &denied), "{field}");
        }
        let mut reordered = baseline.clone();
        reordered["deadlineSecs"] = json!(500);
        reordered["tasks"].as_array_mut().unwrap().swap(0, 1);
        assert!(!is_restriction(&baseline, &reordered));
        let mut overspent = baseline.clone();
        overspent["deadlineSecs"] = json!(500);
        overspent["budget"]["microDollars"] = json!(101);
        assert!(!is_restriction(&baseline, &overspent));
    }
}
