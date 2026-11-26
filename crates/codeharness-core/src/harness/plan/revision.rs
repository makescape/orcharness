//! An additive revision is a recorded proposal, an exact one-use human decision,
//! and a graph update committed under the ordinary coordinator admission lock.
use super::automatic::AutomaticPlan;
use super::graph::{check_append, PlanNode};
use super::replay::{replay_with_evidence, NodeState, NodeView, ReplayedPlan};
use super::run::{coordinator_file_lock, coordinator_lock, spawn_of};
use crate::engine_tools::{MAX_WORKERS, PLAN_TOOL};
use crate::flags::Flag;
use crate::harness::workers::{check_coordinator, route_digest, Refusal};
use crate::harness::{Harness, HarnessError, Task};
use crate::permissions::{
    Answer, Card, Decision, PermissionMode, PermissionRequest, RequestKind, Rule, Scope,
};
use codeharness_store::journal::Event;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet, HashMap};

const CARD_PREFIX: &str = "plan-revision:";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Request {
    revision: Revision,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Revision {
    plan: String,
    evidence: Evidence,
    task: PlanNode,
    reason: String,
    scope: String,
    expected_evidence: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Evidence {
    node: String,
    checkpoint: String,
    intent_seq: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Proposal {
    declaration_seq: i64,
    project: String,
    revision: Revision,
    route: String,
}

impl Proposal {
    fn id(&self) -> String {
        format!("{:x}", Sha256::digest(self.value().to_string().as_bytes()))
    }

    fn value(&self) -> Value {
        serde_json::to_value(self).expect("plan proposal serializes")
    }

    fn card_input(&self, id: &str) -> Value {
        json!({"proposalId": id, "proposal": self})
    }

    fn matches(&self, plan: &ReplayedPlan) -> bool {
        let evidence = &self.revision.evidence;
        self.declaration_seq == plan.declared_seq
            && self.revision.plan == plan.view.id
            && self.revision.task.after.contains(&evidence.node)
            && plan.accepted.get(&evidence.node).is_some_and(|accepted| {
                accepted.intent_seq == evidence.intent_seq && accepted.commit == evidence.checkpoint
            })
    }
}

pub(super) struct ApprovedRevision {
    pub route: String,
    scope: String,
    expected_evidence: String,
}

impl ApprovedRevision {
    pub(super) fn instructions(&self) -> String {
        format!(
            "Human-approved scope: {}\nExpected evidence: {}",
            self.scope, self.expected_evidence
        )
    }
}

#[derive(Default)]
pub(super) struct RevisionJournal {
    proposals: BTreeMap<i64, (String, Proposal)>,
    cards: HashMap<String, String>,
    decisions: HashMap<String, (String, bool)>,
    durable: BTreeMap<String, Card>,
}

impl RevisionJournal {
    pub(super) fn observe(&mut self, event: &Event) {
        let p = &event.payload;
        match event.kind.as_str() {
            "plan.revision_proposed" => {
                let Ok(proposal) = serde_json::from_value::<Proposal>(p["proposal"].clone()) else {
                    return;
                };
                let id = proposal.id();
                if p["proposalId"] == id {
                    self.observe_durable_card(event, &proposal, &id);
                    self.proposals.insert(event.seq, (id, proposal));
                }
            }
            "plan.revision_card" => {
                if let Some((id, proposal)) = self
                    .proposals
                    .values()
                    .find(|(id, _)| p["proposalId"] == *id)
                    .cloned()
                {
                    self.observe_durable_card(event, &proposal, &id);
                }
            }
            "permission.card" if p["name"] == PLAN_TOOL && p["groupable"] == false => {
                if let (Some(card), Some(id)) =
                    (p["id"].as_str(), p["input"]["proposalId"].as_str())
                {
                    if self.proposals.values().any(|(known, proposal)| {
                        known == id && proposal.card_input(id) == p["input"]
                    }) {
                        self.cards.insert(card.into(), id.into());
                    }
                }
            }
            "permission.decided" if p["by"] == "human" && p["scope"] == "once" => {
                if let Some(card) = p["cardId"].as_str() {
                    if let Some(id) = self.cards.get(card).filter(|id| p["proposalId"] == **id) {
                        self.decisions
                            .entry(id.clone())
                            .or_insert_with(|| (card.into(), p["decision"]["decision"] == "allow"));
                    }
                }
            }
            _ => {}
        }
    }

    fn observe_durable_card(&mut self, event: &Event, proposal: &Proposal, id: &str) {
        if let Ok(card) = serde_json::from_value::<Card>(event.payload["card"].clone()) {
            if card == revision_card(&event.task_id, card.turn, proposal, id)
                && event.turn == Some(card.turn)
            {
                self.cards.insert(card.id.clone(), id.into());
                self.durable.entry(card.id.clone()).or_insert(card);
            }
        }
    }

    pub(super) fn read(events: &[Event]) -> Self {
        let mut journal = Self::default();
        for event in events {
            journal.observe(event);
        }
        journal
    }

    pub(super) fn unresolved(&self, plan: &ReplayedPlan) -> bool {
        self.proposals.values().any(|(id, proposal)| {
            proposal.matches(plan)
                && !plan.revised_nodes.contains_key(&proposal.revision.task.id)
                && !self.decisions.get(id).is_some_and(|(_, allowed)| !allowed)
        })
    }

    pub(super) fn apply(&self, plan: &mut ReplayedPlan, event: &Event) {
        let (Some(id), Some(card)) = (
            event.payload["proposalId"].as_str(),
            event.payload["cardId"].as_str(),
        ) else {
            return;
        };
        let Some((_, proposal)) = self.proposals.values().find(|(known, _)| known == id) else {
            return;
        };
        if !self
            .decisions
            .get(id)
            .is_some_and(|(known, allowed)| known == card && *allowed)
            || !proposal.matches(plan)
        {
            return;
        }
        let existing: Vec<_> = plan
            .view
            .nodes
            .iter()
            .map(|view| view.node.clone())
            .collect();
        let room = MAX_WORKERS.saturating_sub(existing.len());
        let Ok(node) = check_append(&existing, proposal.revision.task.clone(), room) else {
            return;
        };
        plan.revised_nodes.insert(
            node.id.clone(),
            ApprovedRevision {
                route: proposal.route.clone(),
                scope: proposal.revision.scope.clone(),
                expected_evidence: proposal.revision.expected_evidence.clone(),
            },
        );
        plan.view.nodes.push(NodeView {
            node,
            task: None,
            state: NodeState::Pending,
        });
    }
}

impl Harness {
    pub(super) fn plan_revision_enabled(&self) -> bool {
        self.plan_auto_advance_enabled() && self.config.flags.on(Flag::PlanRevision)
    }

    pub(in crate::harness) fn propose_plan_revision(
        &self,
        task: &Task,
        turn: u32,
        tool_id: &str,
        input: &Value,
    ) -> Result<(String, Vec<crate::taint::TaintSource>), Refusal> {
        if !self.plan_revision_enabled() {
            return Err(Refusal::Model(
                "Plan revision requires plan.revision and plan.auto-advance.".into(),
            ));
        }
        if task.mode == PermissionMode::Plan {
            return Err(Refusal::Model(
                "Plan mode does not permit adding a worker.".into(),
            ));
        }
        check_coordinator(task).map_err(Refusal::Model)?;
        let Request { mut revision } = serde_json::from_value(input.clone())
            .map_err(|error| Refusal::Model(format!("Invalid plan revision: {error}")))?;
        revision.reason = revision.reason.trim().to_owned();
        revision.scope = revision.scope.trim().to_owned();
        revision.expected_evidence = revision.expected_evidence.trim().to_owned();
        revision.task.title = revision
            .task
            .title
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        let mut seen = std::collections::HashSet::new();
        revision.task.after.retain(|dep| seen.insert(dep.clone()));
        if [
            &revision.reason,
            &revision.scope,
            &revision.expected_evidence,
        ]
        .into_iter()
        .any(|text| text.is_empty() || text.len() > 500)
            || revision.task.title.len() > 160
            || revision.task.prompt.len() > 2000
        {
            return Err(Refusal::Model(
                "A revision requires a reason, scope and expected evidence (each at most 500 bytes), a title of at most 160 bytes and a prompt of at most 2000 bytes.".into(),
            ));
        }
        let durable = self.approver.supports_durable_revision_cards();
        let (id, proposal) = {
            let lock = coordinator_lock(&task.id);
            let _coordinator = lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
            let _file =
                coordinator_file_lock(&self.config.data_dir, &task.id).map_err(Refusal::Model)?;
            let events = self.events_of(&task.id)?;
            crate::harness::assembly_recovery::ensure_resolved(&events)?;
            let plans = replay_with_evidence(&events);
            let plan = latest_plan(&plans, &revision.plan)?;
            let journal = RevisionJournal::read(&events);
            match journal.proposals.values().find(|(_, proposal)| {
                proposal.declaration_seq == plan.declared_seq && proposal.revision == revision
            }) {
                Some((id, proposal)) => {
                    if durable
                        && !journal.decisions.contains_key(id)
                        && !journal
                            .durable
                            .contains_key(&revision_card_id(&task.id, id))
                    {
                        if self.validate_revision(task, &events, plan, proposal)? != proposal.route
                        {
                            return Err(Refusal::Model(
                                "The proposed worker's authority changed.".into(),
                            ));
                        }
                        let payload = json!({"proposalId": id, "card": revision_card(&task.id, turn, proposal, id)});
                        verify_reviewable(task, &payload)?;
                        self.record(&task.id, Some(turn), "plan.revision_card", payload)?;
                    }
                    (id.clone(), proposal.clone())
                }
                None => {
                    let mut proposal = Proposal {
                        declaration_seq: plan.declared_seq,
                        project: task.worktree.repo.display().to_string(),
                        revision,
                        route: String::new(),
                    };
                    proposal.route = self.validate_revision(task, &events, plan, &proposal)?;
                    if journal.proposals.values().any(|(id, old)| {
                        old.declaration_seq == plan.declared_seq
                            && old.revision.task.id == proposal.revision.task.id
                            && !journal.decisions.contains_key(id)
                    }) {
                        return Err(Refusal::Model(
                            "A different proposal already awaits a decision for this node.".into(),
                        ));
                    }
                    let id = proposal.id();
                    let mut payload = proposal.card_input(&id);
                    if durable {
                        payload["card"] = json!(revision_card(&task.id, turn, &proposal, &id));
                    }
                    verify_reviewable(task, &payload)?;
                    let recorded = self.record(
                        &task.id,
                        Some(turn),
                        "plan.revision_proposed",
                        payload.clone(),
                    )?;
                    if recorded.payload != payload {
                        return Err(Refusal::Model(
                            "The proposal changed while recording it for review.".into(),
                        ));
                    }
                    (id, proposal)
                }
            }
        };
        if durable {
            let journal = RevisionJournal::read(&self.events_of(&task.id)?);
            if journal.decisions.contains_key(&id) {
                return self.finish_plan_revision(task, turn, tool_id, &id, &proposal);
            }
            return Ok((format!("Plan revision {id} is awaiting human approval. No worker was admitted by this call."), Vec::new()));
        }
        // This lock is only for duplicate cards. Pause, stop and admission can
        // still acquire the coordinator lock while the human considers the proposal.
        let _approval = coordinator_file_lock(
            &self.config.data_dir,
            &format!("revision\0{}\0{id}", task.id),
        )
        .map_err(|_| Refusal::Model("This revision is already awaiting a decision.".into()))?;
        let events = self.events_of(&task.id)?;
        let journal = RevisionJournal::read(&events);
        if let Some((_, false)) = journal.decisions.get(&id) {
            return Err(Refusal::Model(
                "The human declined this exact revision.".into(),
            ));
        }
        if !journal.decisions.contains_key(&id) {
            let plans = replay_with_evidence(&events);
            let plan = latest_plan(&plans, &proposal.revision.plan)?;
            if self.validate_revision(task, &events, plan, &proposal)? != proposal.route {
                return Err(Refusal::Model(
                    "The proposed worker's authority changed.".into(),
                ));
            }
            let payload = proposal.card_input(&id);
            verify_reviewable(task, &payload)?;
            let decision = self.authorize_grouped(
                &task.id,
                turn,
                task.mode,
                task.taint.sources(),
                PermissionRequest {
                    kind: RequestKind::Tool,
                    name: PLAN_TOOL.into(),
                    input: payload,
                },
                None,
                false,
                true,
            )?;
            if let Decision::Deny { reason } = decision {
                return Err(Refusal::Model(reason));
            }
        }
        self.finish_plan_revision(task, turn, tool_id, &id, &proposal)
    }

    fn finish_plan_revision(
        &self,
        task: &Task,
        turn: u32,
        tool_id: &str,
        id: &str,
        proposal: &Proposal,
    ) -> Result<(String, Vec<crate::taint::TaintSource>), Refusal> {
        if RevisionJournal::read(&self.events_of(&task.id)?)
            .decisions
            .get(id)
            .is_some_and(|(_, allowed)| !allowed)
        {
            return Err(Refusal::Model(
                "The human declined this exact revision.".into(),
            ));
        }
        let plans = self.advance_plans(task, turn, tool_id)?;
        let added = plans
            .iter()
            .find(|plan| plan.id == proposal.revision.plan)
            .is_some_and(|plan| {
                plan.nodes
                    .iter()
                    .any(|node| node.node == proposal.revision.task)
            });
        let status = if added {
            "approved and added"
        } else {
            "approved and awaiting revalidation"
        };
        Ok((format!("Plan revision {id} {status}."), Vec::new()))
    }

    fn validate_revision(
        &self,
        task: &Task,
        events: &[Event],
        plan: &ReplayedPlan,
        proposal: &Proposal,
    ) -> Result<String, Refusal> {
        let reject = |message: &str| Refusal::Model(message.into());
        if task.turn_control.interrupted() || task.turn_control.stopped().is_some() {
            return Err(reject("The coordinator was interrupted or stopped."));
        }
        if !proposal.matches(plan) {
            return Err(reject("The revision must reference the current accepted checkpoint and intent of one dependency."));
        }
        if proposal.project != task.worktree.repo.display().to_string() {
            return Err(reject("The revision's project changed."));
        }
        let authority = plan
            .automatic
            .as_ref()
            .and_then(|value| serde_json::from_value::<AutomaticPlan>(value.clone()).ok())
            .ok_or_else(|| reject("Revisions require a plan with immutable accepted results."))?;
        self.check_plan_identity(task, events, &authority)
            .map_err(|error| Refusal::Model(error.to_string()))?;
        self.check_plan_commit(task, &proposal.revision.evidence.checkpoint)
            .map_err(|error| Refusal::Model(error.to_string()))?;
        self.budget_left(task)
            .map_err(|error| Refusal::Model(error.to_string()))?;
        let request = PermissionRequest {
            kind: RequestKind::Tool,
            name: PLAN_TOOL.into(),
            input: proposal.card_input(&proposal.id()),
        };
        let policy = task
            .mode
            .apply(&request, self.config.policy.evaluate(&request));
        if policy.rule == Rule::Deny {
            return Err(Refusal::Model(
                policy
                    .reason
                    .unwrap_or_else(|| "Plan revision refused by policy.".into()),
            ));
        }
        if proposal.revision.task.combine && !self.config.flags.on(Flag::PlanCombine) {
            return Err(reject("This revision requires plan.combine."));
        }
        let limit = task
            .system
            .as_ref()
            .and_then(|system| system.manifest.delegation.max_workers)
            .unwrap_or(MAX_WORKERS);
        let existing: Vec<_> = plan
            .view
            .nodes
            .iter()
            .map(|view| view.node.clone())
            .collect();
        let outside = self
            .workers_of(&task.id)?
            .iter()
            .filter(|worker| {
                !plan
                    .view
                    .nodes
                    .iter()
                    .any(|node| node.task.as_deref() == Some(&worker.task))
            })
            .count();
        let room = limit.saturating_sub(existing.len().saturating_add(outside));
        check_append(&existing, proposal.revision.task.clone(), room).map_err(Refusal::Model)?;
        let source = task.workers.as_deref().expect("checked by the turn");
        route_digest(
            task,
            source,
            &spawn_of(&proposal.revision.task, String::new()),
        )
        .map_err(Refusal::Model)
    }

    /// Called under the coordinator admission lock, including on reopen. A
    /// crash after the human's durable answer cannot consume it twice.
    pub(super) fn settle_plan_revisions(
        &self,
        task: &Task,
        events: &[Event],
    ) -> Result<bool, Refusal> {
        if !self.plan_revision_enabled() {
            return Ok(false);
        }
        let journal = RevisionJournal::read(events);
        if journal.decisions.is_empty() {
            return Ok(false);
        }
        let mut plans = replay_with_evidence(events);
        let Some(plan) = plans.last_mut() else {
            return Ok(false);
        };
        let mut changed = false;
        for (id, proposal) in journal.proposals.values() {
            let Some((card, true)) = journal.decisions.get(id) else {
                continue;
            };
            if plan.revised_nodes.contains_key(&proposal.revision.task.id) {
                continue;
            }
            let hold = match self.validate_revision(task, events, plan, proposal) {
                Ok(route) if route == proposal.route => None,
                Ok(_) => Some("L'autorité du moteur proposé a changé.".to_owned()),
                Err(Refusal::Harness(error)) => return Err(error.into()),
                Err(Refusal::Model(reason)) => Some(reason),
            };
            if let Some(reason) = hold {
                let same = events
                    .iter()
                    .rev()
                    .find(|event| {
                        event.kind == "plan.revision_held" && event.payload["proposalId"] == *id
                    })
                    .is_some_and(|event| event.payload["reason"] == reason);
                if !same {
                    self.record(
                        &task.id,
                        Some(task.turn),
                        "plan.revision_held",
                        json!({
                            "proposalId":id, "plan":proposal.revision.plan,
                            "node":proposal.revision.task.id, "reason":reason
                        }),
                    )?;
                }
                continue;
            }
            let event = self.record(
                &task.id,
                Some(task.turn),
                "plan.revised",
                json!({"plan":proposal.revision.plan, "proposalId":id, "cardId": card}),
            )?;
            journal.apply(plan, &event);
            changed = true;
        }
        Ok(changed)
    }

    /// Recover outstanding cards even before a coordinator session is reopened.
    pub fn pending_plan_revision_cards(&self) -> Result<Vec<Card>, HarnessError> {
        if !self.plan_revision_enabled() {
            return Ok(Vec::new());
        }
        let owners: BTreeSet<_> = self
            .journal
            .kinds_since(0, &["plan.revision_proposed", "plan.revision_card"])?
            .into_iter()
            .filter(|event| event.payload.get("card").is_some())
            .map(|event| event.task_id)
            .collect();
        let mut pending = Vec::new();
        for owner in owners {
            let journal = RevisionJournal::read(&self.events_of(&owner)?);
            pending.extend(journal.durable.into_values().filter(|card| {
                card.input["proposalId"]
                    .as_str()
                    .is_some_and(|id| !journal.decisions.contains_key(id))
            }));
        }
        Ok(pending)
    }

    /// Acknowledge only after recording the one-use answer. Identical retries
    /// succeed, and a later answer cannot change the original decision.
    pub fn answer_plan_revision_card(
        &self,
        card_id: &str,
        answer: &Answer,
    ) -> Result<Option<String>, HarnessError> {
        let Some((task_id, id)) = card_id
            .strip_prefix(CARD_PREFIX)
            .and_then(|card| card.rsplit_once(':'))
        else {
            return Ok(None);
        };
        if !self.plan_revision_enabled() {
            return Err(HarnessError::Plan("Révision de plan désactivée".into()));
        }
        self.with_plan_lock(task_id, || {
            let journal = RevisionJournal::read(&self.events_of(task_id)?);
            let card = journal
                .durable
                .get(card_id)
                .ok_or_else(|| HarnessError::Plan("Carte de révision inconnue".into()))?;
            let allowed = answer.decision == Decision::Allow;
            if let Some((_, recorded)) = journal.decisions.get(id) {
                if *recorded != allowed {
                    return Err(HarnessError::Plan(
                        "Cette révision a déjà reçu une autre décision".into(),
                    ));
                }
            } else {
                self.record(
                    task_id,
                    Some(card.turn),
                    "permission.decided",
                    json!({
                        "cardId": card_id, "by": "human", "scope": Scope::Once,
                        "decision": answer.decision, "proposalId": id
                    }),
                )?;
            }
            Ok(Some(task_id.into()))
        })
    }

    pub(in crate::harness) fn accepted_worker_evidence(
        &self,
        coordinator: &str,
        worker: &str,
    ) -> Result<Option<(u32, Value)>, HarnessError> {
        let events = self.events_of(coordinator)?;
        let plans = replay_with_evidence(&events);
        super::validate_automatic_graphs(&events, &plans).map_err(HarnessError::Plan)?;
        for plan in plans.iter().rev() {
            for view in &plan.view.nodes {
                if view.task.as_deref() == Some(worker) {
                    if let Some(accepted) = plan.accepted.get(&view.node.id) {
                        let evidence = json!({
                            "plan":plan.view.id, "evidence":{
                                "node":view.node.id, "checkpoint":accepted.commit, "intentSeq":accepted.intent_seq
                            }
                        });
                        return Ok(Some((accepted.turn, evidence)));
                    }
                }
            }
        }
        Ok(None)
    }
}

fn revision_card(task: &str, turn: u32, proposal: &Proposal, id: &str) -> Card {
    Card {
        id: revision_card_id(task, id),
        task_id: task.into(),
        turn,
        kind: RequestKind::Tool,
        name: PLAN_TOOL.into(),
        summary: "Approuver ce nœud supplémentaire du plan".into(),
        input: proposal.card_input(id),
        groupable: false,
        taint: None,
        secret_request: None,
    }
}

fn revision_card_id(task: &str, proposal: &str) -> String {
    format!("{CARD_PREFIX}{task}:{proposal}")
}

fn latest_plan<'a>(plans: &'a [ReplayedPlan], id: &str) -> Result<&'a ReplayedPlan, Refusal> {
    plans
        .last()
        .filter(|plan| plan.view.id == id)
        .ok_or_else(|| Refusal::Model("Only the coordinator's latest plan may be revised.".into()))
}

fn verify_reviewable(task: &Task, payload: &Value) -> Result<(), Refusal> {
    let mut clean = payload.clone();
    codeharness_store::redact::strip_images(&mut clean);
    codeharness_store::redact::redact_value(&mut clean);
    task.secrets.values().mask_value(&mut clean);
    if clean != *payload {
        return Err(Refusal::Model(
            "The proposal contains data that would be hidden from the human reviewer.".into(),
        ));
    }
    Ok(())
}
