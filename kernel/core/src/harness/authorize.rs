//! Every request goes through the policy; `ask` becomes a card, journaled
//! before anyone can answer it. Decisions are journaled too, including those
//! taken by a grant (an earlier answer for the turn or the task). A request
//! that leaves the machine from a tainted task is asked on its own card.
use super::grants::Grant;
use super::project_grants::Candidate;
use super::{Harness, HarnessError};
use crate::permissions::{
    apply_mcp, Card, CardPayload, Decision, Evaluation, PermissionMode, PermissionRequest,
    RequestKind, Rule, Scope, DOCKER_COMMAND,
};
use crate::taint::TaintSource;
use orcharness_kernel_store::journal::Event;
use serde_json::{json, Value};
use std::sync::atomic::Ordering;

const JOURNAL_TEXT_PREVIEW: usize = 2000;

impl Harness {
    /// The folder of an open task, which its cards name ([`Card::project`]).
    pub(super) fn projects(
        &self,
    ) -> std::sync::MutexGuard<'_, std::collections::HashMap<String, String>> {
        self.projects.lock().unwrap_or_else(|p| p.into_inner())
    }

    pub(super) fn rooted(&self) -> std::sync::MutexGuard<'_, std::collections::HashSet<String>> {
        self.rooted.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// The folder a request writes in, for the card of a session with rights by folder: the
    /// one of an approved write, or the project for a cell and for a write in it. A web or
    /// an MCP call writes in none.
    fn root_asked(
        &self,
        task_id: &str,
        request: &PermissionRequest,
        write: Option<WriteSite<'_>>,
    ) -> Option<super::RootName> {
        if !self.rooted().contains(task_id) {
            return None;
        }
        if let Some(asked) = write.and_then(|site| site.asked) {
            return Some(asked.name.clone());
        }
        matches!(
            request.key().as_str(),
            "tool:run_code" | "host:fs.write" | "host:rlm.job_start"
        )
        .then(|| self.project_of(task_id))
        .flatten()
        .map(|project| super::primary_root(&project))
    }

    fn project_of(&self, task_id: &str) -> Option<String> {
        self.projects().get(task_id).cloned()
    }

    /// `taint`: the sources of the task's contamination; an exit of a tainted
    /// task is asked card by card, and the card and a refusal name them.
    pub(super) fn authorize(
        &self,
        task_id: &str,
        turn: u32,
        mode: PermissionMode,
        taint: &[TaintSource],
        request: PermissionRequest,
        requested: Option<&Event>,
    ) -> Result<Decision, HarnessError> {
        let grouping = Some(request.key());
        // A method behind a flag that is off is no exit: it does not exist.
        let exit = crate::taint::is_exit(&request) && !self.unknown_host_method(&request);
        self.decide(
            task_id, turn, mode, taint, request, grouping, exit, false, None, None, None,
            requested, None,
        )
    }

    /// [`Self::authorize`] for an `mcp.call`, decided by the user's rules
    /// ([`apply_mcp`]). The task's taint plays no part: an MCP call is no
    /// exit (owner decision, 08/12/2026, as OpenCode does). A grant covers the same tool
    /// only, by its exact server and tool: two tools of one OpenCode name never share one.
    pub(super) fn authorize_mcp_call(
        &self,
        task_id: &str,
        turn: u32,
        mode: PermissionMode,
        request: PermissionRequest,
        verdict: McpVerdict,
        project_rule: Option<Candidate>,
    ) -> Result<Decision, HarnessError> {
        let pair = json!([verdict.server, verdict.tool]);
        let grouping = Some(format!("{}:{pair}", request.key()));
        self.decide(
            task_id,
            turn,
            mode,
            &[],
            request,
            grouping,
            false,
            false,
            Some(verdict),
            None,
            project_rule,
            None,
            None,
        )
    }

    /// [`Self::authorize`] for the start of an MCP server that can run the project's code
    /// ([`super::mcp_servers::MCP_START`]): each start has its card, no grant covers another.
    pub(super) fn authorize_mcp_start(
        &self,
        task_id: &str,
        turn: u32,
        mode: PermissionMode,
        input: Value,
        gone: &dyn Fn() -> bool,
    ) -> Result<Decision, HarnessError> {
        let request = PermissionRequest {
            kind: RequestKind::HostCall,
            name: super::mcp_servers::MCP_START.into(),
            input,
        };
        self.decide(
            task_id,
            turn,
            mode,
            &[],
            request,
            None,
            false,
            false,
            None,
            None,
            None,
            None,
            Some(gone),
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn authorize_write(
        &self,
        task_id: &str,
        turn: u32,
        mode: PermissionMode,
        taint: &[TaintSource],
        request: PermissionRequest,
        site: WriteSite<'_>,
    ) -> Result<Decision, HarnessError> {
        let key = request.key();
        // An answer given for one folder covers that folder alone.
        let grouping = Some(site.asked.map_or(key.clone(), |asked| asked.grouping(&key)));
        // Its card goes with the folder: nobody approves a write in one that is gone.
        let lost = || site.asked.is_some_and(|asked| !asked.present());
        self.decide(
            task_id,
            turn,
            mode,
            taint,
            request,
            grouping,
            false,
            false,
            None,
            Some(site),
            None,
            None,
            site.asked.is_some().then_some(&lost),
        )
    }

    /// `grouping`: what a turn or task grant covers. The policy still matches
    /// the request's key; a request whose reach cannot be named (`None`) is
    /// asked card by card, whatever the answer's scope. `exit`: the request may
    /// carry data out of the machine ([`crate::taint::guard`]).
    /// `engine_prompt`: an engine has already requested a human decision.
    // One argument per thing a decision depends on.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn authorize_grouped(
        &self,
        task_id: &str,
        turn: u32,
        mode: PermissionMode,
        taint: &[TaintSource],
        request: PermissionRequest,
        grouping: Option<String>,
        exit: bool,
        engine_prompt: bool,
    ) -> Result<Decision, HarnessError> {
        self.decide(
            task_id,
            turn,
            mode,
            taint,
            request,
            grouping,
            exit,
            engine_prompt,
            None,
            None,
            None,
            None,
            None,
        )
    }

    /// What decides an exit whose caller can raise no card (a sub-agent's web call): allowed as
    /// [`Self::authorize_grouped`] allows it without asking, a grant of the user's included, and
    /// refused where that would ask. Returns who decided too. The caller journals it, as
    /// `agent.host_call`: a refusal here is no answer to the call that started the sub-agent.
    pub(super) fn decide_unasked(
        &self,
        task_id: &str,
        turn: u32,
        mode: PermissionMode,
        taint: &[TaintSource],
        request: &PermissionRequest,
        grouping: &str,
    ) -> (Decision, &'static str) {
        let deny = |reason: String| Decision::Deny { reason };
        if self.unknown_host_method(request) {
            return (
                deny(format!("unknown host method: {}", request.name)),
                "policy",
            );
        }
        if let Err(refusal) = self.org_call(&request.name, &request.input) {
            return (super::org::refused(&refusal), "organization");
        }
        let guarded = crate::taint::guard(true, self.config.policy.evaluate(request), taint);
        let evaluation = mode.apply(request, guarded);
        let key = request.key();
        match evaluation.rule {
            Rule::Allow => (Decision::Allow, "policy"),
            Rule::Deny => {
                let reason = evaluation.reason;
                let reason = reason.unwrap_or_else(|| format!("refused by policy ({key})"));
                (deny(reason), "policy")
            }
            Rule::Ask
                if evaluation.groupable
                    && self.grants().covering(task_id, turn, grouping).is_some() =>
            {
                (Decision::Allow, "grant")
            }
            Rule::Ask => {
                let why = match taint.is_empty() {
                    true => "it needs the user's approval".to_owned(),
                    false => format!(
                        "it needs the user's approval, since {}",
                        crate::taint::card_label(taint)
                    ),
                };
                let reason = format!(
                    "{} is refused: {why}, which a sub-agent cannot ask for. Say in your report \
                     what to look up, the task that delegated can ask",
                    request.name
                );
                (deny(reason), "policy")
            }
        }
    }

    /// [`Self::authorize`] for a host command (`command.once`, `command.docker`): `grouping`,
    /// what a turn's answer covers (Docker only); `judged`, the engine's own classifier let
    /// the cell through, which then runs Docker without a card, as T3 Code does, unless a
    /// rule or a refusal of this turn says otherwise; `gone`, the cell that asked is
    /// stopped, and its card goes with it.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn authorize_command(
        &self,
        task_id: &str,
        turn: u32,
        mode: PermissionMode,
        taint: &[TaintSource],
        request: PermissionRequest,
        grouping: Option<String>,
        judged: bool,
        gone: &dyn Fn() -> bool,
    ) -> Result<Decision, HarnessError> {
        let key = request.key();
        let asked = mode
            .apply(&request, self.config.policy.evaluate(&request))
            .rule
            == Rule::Ask;
        // A rule the user set to ask keeps its card, as a refusal of this turn does.
        if judged
            && asked
            && request.name == DOCKER_COMMAND
            && self.config.policy.explicit(&key) != Some(Rule::Ask)
            && self.grants().refused(task_id, turn, &key).is_none()
        {
            let label = (!taint.is_empty()).then(|| crate::taint::card_label(taint));
            let receipt = json!({ "key": key, "by": "engine", "decision": Decision::Allow });
            let receipt = marked(receipt, &label, false, &None);
            self.decided(task_id, turn, &request, receipt)?;
            return Ok(Decision::Allow);
        }
        self.decide(
            task_id,
            turn,
            mode,
            taint,
            request,
            grouping,
            true,
            false,
            None,
            None,
            None,
            None,
            Some(gone),
        )
    }

    /// [`Self::authorize`] for a connection of a kernel through the host's proxy, and whether
    /// the answer covers the turn (else its cell or command only)
    /// ([`super::network`]), an exit whose grant covers its host only. `turn_open`: the
    /// connection's turn runs, else no answer for it applies, a card offers the command
    /// alone and a refusal is that card's; asked again when the answer comes. `judged`: the
    /// engine's own classifier let through the cell it comes from, which then connects
    /// without a card, as T3 Code's commands do, unless a rule says to ask or the task met a
    /// secret file of the user (the caller already refused a host refused this turn). `gone`:
    /// whoever would use the answer ended, and the card with it. Returns, with the
    /// decision, how far it reaches and who answered its card, if one was raised (`by` of
    /// its `permission.decided`: `human`, `timeout`, `client`, `harness`).
    #[allow(clippy::too_many_arguments)]
    pub(super) fn authorize_connection(
        &self,
        task_id: &str,
        turn: u32,
        mode: PermissionMode,
        taint: &[TaintSource],
        request: PermissionRequest,
        judged: bool,
        turn_open: &dyn Fn() -> bool,
        gone: &dyn Fn() -> bool,
    ) -> Result<(Decision, Scope, Option<&'static str>), HarnessError> {
        let key = request.key();
        // The same measure as Docker's (`HostCommand::grouping`): a value masked in an
        // output is no secret file met.
        let secret = |source: &TaintSource| !matches!(source, TaintSource::Redacted { .. });
        if judged
            && !taint.iter().any(secret)
            && self.config.policy.explicit(&key) != Some(Rule::Ask)
        {
            let label = (!taint.is_empty()).then(|| crate::taint::card_label(taint));
            let connection = super::network::connection_of(&request);
            let receipt = json!({ "key": key, "by": "engine", "decision": Decision::Allow });
            let receipt = marked(receipt, &label, false, &connection);
            self.decided(task_id, turn, &request, receipt)?;
            return Ok((Decision::Allow, Scope::Once, Some("engine")));
        }
        // Between two turns no answer for one applies, and its card offers the command alone.
        let grouping = turn_open().then(|| format!("{}:{}", request.key(), request.input["host"]));
        let used = std::cell::Cell::new((Scope::Once, None));
        let decision = self.decide_scoped(
            task_id,
            turn,
            mode,
            taint,
            request,
            grouping,
            true,
            false,
            None,
            None,
            None,
            None,
            Some(gone),
            Some(turn_open),
            &used,
        )?;
        let (scope, by) = used.get();
        Ok((decision, scope, by))
    }

    /// [`Self::authorize_grouped`]; `mcp`: what decides an `mcp.call`.
    #[allow(clippy::too_many_arguments)]
    fn decide(
        &self,
        task_id: &str,
        turn: u32,
        mode: PermissionMode,
        taint: &[TaintSource],
        request: PermissionRequest,
        grouping: Option<String>,
        exit: bool,
        engine_prompt: bool,
        mcp: Option<McpVerdict>,
        write: Option<WriteSite<'_>>,
        project_rule: Option<Candidate>,
        requested: Option<&Event>,
        gone: Option<&dyn Fn() -> bool>,
    ) -> Result<Decision, HarnessError> {
        let used = std::cell::Cell::new((Scope::Once, None));
        self.decide_scoped(
            task_id,
            turn,
            mode,
            taint,
            request,
            grouping,
            exit,
            engine_prompt,
            mcp,
            write,
            project_rule,
            requested,
            gone,
            None,
            &used,
        )
    }

    /// [`Self::decide`], telling in `used` how far the answer reaches (the scope of the grant
    /// that covered it or of the answer given, `Once` for anything else) and who answered
    /// its card, if one was raised. `turn_open`: whether what holds for the turn applies
    /// now (always without it).
    #[allow(clippy::too_many_arguments)]
    fn decide_scoped(
        &self,
        task_id: &str,
        turn: u32,
        mode: PermissionMode,
        taint: &[TaintSource],
        request: PermissionRequest,
        grouping: Option<String>,
        exit: bool,
        engine_prompt: bool,
        mcp: Option<McpVerdict>,
        write: Option<WriteSite<'_>>,
        project_rule: Option<Candidate>,
        requested: Option<&Event>,
        gone: Option<&dyn Fn() -> bool>,
        turn_open: Option<&dyn Fn() -> bool>,
        used: &std::cell::Cell<(Scope, Option<&'static str>)>,
    ) -> Result<Decision, HarnessError> {
        let in_turn = || turn_open.is_none_or(|open| open());
        let connection = super::network::connection_of(&request);
        let key = request.key();
        let tainted = !taint.is_empty() && exit;
        // Docker already acts with the account's rights: its card names the contamination,
        // and its answer may still cover the turn (`host_command::grouping` ends that at a
        // secret file met since).
        let docker = request.kind == RequestKind::HostCall && request.name == DOCKER_COMMAND;
        let policy = match (write, request.input["path"].as_str()) {
            (Some(site), Some(path)) if mode == PermissionMode::Auto => {
                std::borrow::Cow::Owned(self.config.policy.for_write(site.root, path, site.created))
            }
            _ => std::borrow::Cow::Borrowed(&self.config.policy),
        };
        let mut evaluation = if self.unknown_host_method(&request) {
            // Refused as the policy refuses a method it does not know, word for word.
            Evaluation {
                rule: Rule::Deny,
                reason: Some(format!("unknown host method: {}", request.name)),
                groupable: false,
            }
        } else if let Some(verdict) = &mcp {
            apply_mcp(policy.evaluate(&request), verdict.rule.as_ref())
        } else {
            let guarded = crate::taint::guard(exit && !docker, policy.evaluate(&request), taint);
            mode.apply(&request, guarded)
        };
        // Who decides when no human does: for an MCP call, the user's rule or the mode's
        // default; otherwise the policy.
        let by = mcp_decider(&mcp, &policy.evaluate(&request), mode);
        if evaluation.rule != Rule::Deny && engine_prompt {
            evaluation.rule = Rule::Ask;
            evaluation.groupable = false;
        }
        // Outside the project, no mode and no rule stands for the user's decision.
        if evaluation.rule == Rule::Allow && write.is_some_and(|site| site.asked.is_some()) {
            evaluation.rule = Rule::Ask;
            evaluation.groupable = true;
        }
        evaluation.groupable &= grouping.is_some();
        let grouping = grouping.unwrap_or_else(|| key.clone());
        // What may come back many times in a turn: a refusal holds for the turn. A host the
        // kernel connects to, by its name; Docker, whatever the command.
        let held = match (request.kind, request.name.as_str()) {
            (RequestKind::HostCall, DOCKER_COMMAND) => Some(key.clone()),
            (RequestKind::HostCall, super::network::CONNECTION) => {
                Some(format!("{key}:{}", request.input["host"]))
            }
            (RequestKind::HostCall, super::mcp_servers::MCP_START) => {
                Some(format!("{key}:{}", request.input["server"]))
            }
            _ => None,
        };
        // Journaled with every decision of an exit of a tainted task.
        let label = tainted.then(|| crate::taint::card_label(taint));
        // A native exit has no key of `EXITS`: its decisions carry the mark
        // `journal check` reads (`nativeExit`).
        let native_exit = exit && !crate::taint::is_exit(&request);
        let (kind, name, input) = (request.kind, request.name.as_str(), &request.input);
        let decision = match evaluation.rule {
            Rule::Allow => Decision::Allow,
            Rule::Deny => Decision::Deny {
                reason: evaluation
                    .reason
                    .unwrap_or_else(|| format!("refused by policy ({key})")),
            },
            Rule::Ask => {
                let values = self.secret_values(task_id);
                let sanitize = |text: &str| match &values {
                    Some(values) => values.sanitize(text).text,
                    None => orcharness_kernel_store::redact::redact(text),
                };
                let project_rule = project_rule.filter(|candidate| {
                    evaluation.groupable
                        && !tainted
                        && sanitize(&candidate.rule.server) == candidate.rule.server
                        && sanitize(&candidate.rule.tool) == candidate.rule.tool
                });
                // Why an `allow` did not decide this call, journaled whoever decides it.
                let ambiguous = mcp.as_ref().and_then(|v| v.ambiguous.as_deref());
                if let Some(candidate) = &project_rule {
                    if self.use_project_grant(task_id, turn, candidate, ambiguous, &request)? {
                        return Ok(Decision::Allow);
                    }
                }
                // A refusal of this turn first: a grant given before it (another Docker
                // executable, say) does not undo it. Once the turn ended, none holds.
                let refused = held.as_deref().filter(|_| in_turn()).and_then(|held| {
                    self.grants()
                        .refused(task_id, turn, held)
                        .map(str::to_owned)
                });
                if let Some(reason) = refused {
                    // Said as it was: the model learns nothing new from a second card.
                    let decision = Decision::Deny { reason };
                    let receipt = json!({ "key": key, "by": "refusal", "decision": decision });
                    let receipt = marked(receipt, &label, native_exit, &connection);
                    self.decided(task_id, turn, &request, receipt)?;
                    return Ok(decision);
                }
                let covering = evaluation
                    .groupable
                    .then(|| self.grants().covering(task_id, turn, &grouping).cloned())
                    .flatten();
                if let Some(grant) = covering {
                    used.set((grant.scope, None));
                    let mut receipt = json!({
                        "key": key, "by": "grant", "decision": Decision::Allow,
                        "grant": { "cardId": grant.card_id, "scope": grant.scope, "turn": grant.turn },
                    });
                    if let Some(reason) = ambiguous {
                        receipt["ambiguous"] = json!(reason);
                    }
                    let receipt = marked(receipt, &label, native_exit, &connection);
                    self.decided(task_id, turn, &request, receipt)?;
                    return Ok(Decision::Allow);
                }
                let mut full_input = input.clone();
                // A host the kernel connects to: once or for the turn, never the task (D1),
                // as the client is told.
                if connection.is_some() && evaluation.groupable {
                    if let Some(fields) = full_input.as_object_mut() {
                        fields.insert("allowForTurn".into(), json!(true));
                    }
                }
                // A command of the user's takes the upcoming turn's permissions: « for the
                // turn » reaches the end of the next agent turn, as the card says.
                if self.shells().contains(task_id) {
                    if let Some(fields) = full_input.as_object_mut() {
                        fields.insert("nextTurn".into(), json!(true));
                    }
                }
                redact_card_input(&mut full_input, &sanitize);
                let root = self.root_asked(task_id, &request, write);
                let summary = evaluation.reason.map_or_else(
                    || match root.as_ref().filter(|root| !root.primary) {
                        Some(root) => write_elsewhere(&full_input, &root.path),
                        None => summarize(kind, name, &full_input),
                    },
                    |reason| sanitize(&reason),
                );
                let mut payload = CardPayload::from_redacted(&full_input);
                payload.write_diff =
                    write.map(|site| super::write_diff::preview(site.root, input, &sanitize));
                payload.project_rule = project_rule
                    .as_ref()
                    .map(|candidate| candidate.rule.clone());
                let card = Card {
                    id: format!("card-{}", self.next_card.fetch_add(1, Ordering::SeqCst) + 1),
                    task_id: task_id.into(),
                    turn,
                    kind,
                    name: name.into(),
                    summary,
                    input: journal_preview(&full_input),
                    groupable: evaluation.groupable,
                    taint: label.clone(),
                    secret_request: self.secret_request(&request),
                    project: self.project_of(task_id),
                    root,
                };
                // The card is on disk before anyone can answer it.
                let mut journaled = serde_json::to_value(&card).unwrap_or(Value::Null);
                if let Some(fields) = journaled.as_object_mut() {
                    fields.remove("project");
                }
                if let Some(requested) = requested.filter(|event| {
                    card.name == "run_code"
                        && event
                            .payload
                            .pointer("/input/code")
                            .is_some_and(Value::is_string)
                }) {
                    if let Some(input) = journaled["input"].as_object_mut() {
                        input.remove("code");
                    }
                    journaled["toolId"] = requested.payload["toolId"].clone();
                    journaled["requestSeq"] = json!(requested.seq);
                }
                self.record(task_id, Some(turn), "permission.card", journaled)?;
                let answered = self.approver.decide_answered(&card, payload, gone);
                // Withdrawn with the command that asked, expired, or refused by a client with
                // nobody there: nobody refused it.
                let mut late = None;
                let (answer, by) = match answered {
                    // Whatever it said, it serves no one: refused here, for this card only,
                    // before any scope or grant is drawn from it. It was said all the same.
                    Ok(said) if gone.is_some_and(|gone| gone()) => {
                        late = Some(match said.decision {
                            Decision::Allow => "allow",
                            Decision::Deny { .. } => "deny",
                        });
                        let reason = "what asked for it ended first".into();
                        (Decision::Deny { reason }.into(), "harness")
                    }
                    Ok(answer) => (answer, "human"),
                    Err(unanswered) => (
                        Decision::Deny {
                            reason: unanswered.reason().to_owned(),
                        }
                        .into(),
                        unanswered.by(),
                    ),
                };
                // Whether the turn still runs as the answer comes: the receipt, the grant and
                // what the caller does with it say the same.
                let open = in_turn();
                // A refusal, a card that cannot be grouped, or an answer given once its turn
                // ended covers this card only.
                let scope = if open
                    && card.groupable
                    && answer.decision == Decision::Allow
                    && (answer.scope != Scope::Project || project_rule.is_some())
                {
                    match answer.scope {
                        // A client that offers the whole task gets the turn, never more: for
                        // Docker as for a host the kernel connects to.
                        Scope::Task if docker || connection.is_some() => Scope::Turn,
                        scope => scope,
                    }
                } else {
                    Scope::Once
                };
                // The model learns why this one was asked, whoever refused it.
                let decision = match answer.decision {
                    Decision::Deny { reason } => {
                        let reason = sanitize(&reason);
                        Decision::Deny {
                            reason: if tainted {
                                format!("{reason} ({})", crate::taint::model_note(taint))
                            } else {
                                reason
                            },
                        }
                    }
                    decision => decision,
                };
                let mut receipt =
                    json!({ "cardId": card.id, "by": by, "decision": decision, "scope": scope });
                if let Some(said) = late {
                    receipt["late"] = json!(said);
                }
                if let Some(reason) = ambiguous {
                    receipt["ambiguous"] = json!(reason);
                }
                if card.name == crate::engine_tools::PLAN_TOOL && engine_prompt && !card.groupable {
                    if let Some(proposal) = card.input["proposalId"].as_str() {
                        receipt["proposalId"] = json!(proposal);
                    }
                }
                let receipt = marked(receipt, &label, native_exit, &connection);
                self.decided(task_id, turn, &request, receipt)?;
                // Kept once journaled, as a grant: withdrawn with its asker, it was no answer.
                if let (Some(held), Decision::Deny { reason }) = (&held, &decision) {
                    if by == "human" && open {
                        self.grants().refuse(task_id, turn, held, reason);
                    }
                }
                if let Some(candidate) = project_rule.filter(|_| scope == Scope::Project) {
                    self.create_project_grant(task_id, &card.id, candidate)?;
                }
                // A refusal reaches this card only (`scope` is `Once`).
                used.set((scope, Some(by)));
                // Kept only once journaled: a grant never covers anything unrecorded.
                self.grants().add(
                    task_id,
                    Grant {
                        key: grouping,
                        card_id: card.id,
                        scope,
                        turn,
                    },
                );
                return Ok(decision);
            }
        };
        let mut receipt = json!({ "key": key, "by": by.0, "decision": decision });
        if let Some((name, value)) = by.1 {
            receipt[name] = value;
        }
        let receipt = marked(receipt, &label, native_exit, &connection);
        self.decided(task_id, turn, &request, receipt)?;
        Ok(decision)
    }
}

/// Where an `fs.write` goes: the task's folder, and the protected paths the task may
/// create there ([`crate::permissions::Policy::absent`]).
#[derive(Clone, Copy)]
pub(super) struct WriteSite<'a> {
    pub root: &'a std::path::Path,
    pub created: &'a [std::path::PathBuf],
    /// Set for an additional folder with rights of its own ([`super::roots`]).
    pub asked: Option<&'a super::roots::RootSite>,
}

/// What decides an `mcp.call` besides its card: its permission action
/// ([`crate::mcp_permissions::tool_name`]) and the user's rule that matches it; the exact
/// tool, which keys a grant.
pub(super) struct McpVerdict {
    pub server: String,
    pub tool: String,
    pub action: String,
    pub rule: Option<crate::mcp_permissions::McpRule>,
    /// Why another declared server could bear the same action, which then takes no
    /// `allow` ([`crate::mcp_permissions::ambiguous`]); journaled with the decision.
    pub ambiguous: Option<String>,
}

/// `by` of a decision no human took, and what names it: `rule` (the rule), `default`
/// (the mode) for an `mcp.call`; `policy` otherwise, and for a refusal of the policy.
fn mcp_decider(
    mcp: &Option<McpVerdict>,
    policy: &Evaluation,
    mode: PermissionMode,
) -> (&'static str, Option<(&'static str, Value)>) {
    let (by, mut named) = match mcp {
        Some(_) if policy.rule == Rule::Deny => return ("policy", None),
        None => return ("policy", None),
        Some(McpVerdict {
            rule: Some(rule), ..
        }) => ("rule", ("rule", json!(rule))),
        Some(verdict) => (
            "default",
            ("default", json!({ "mode": mode, "action": verdict.action })),
        ),
    };
    if let Some(reason) = mcp.as_ref().and_then(|v| v.ambiguous.as_ref()) {
        named.1["ambiguous"] = json!(reason);
    }
    (by, Some(named))
}

impl Harness {
    /// A host method whose module is off on this machine: the policy gets it as a method
    /// it does not know, so a flag that is off leaves the refusal and its journal as they
    /// were before the method existed (`secret.call` without `secrets.broker`).
    pub(super) fn unknown_host_method(&self, request: &PermissionRequest) -> bool {
        request.kind == RequestKind::HostCall
            && match request.name.as_str() {
                super::secret_broker::METHOD => {
                    !self.config.flags.on(crate::flags::Flag::SecretsBroker)
                }
                method if super::is_web_method(method) => {
                    !self.config.flags.on(crate::flags::Flag::WebAccess)
                }
                super::memory::propose::METHOD => !self.memory_enabled(),
                _ => false,
            }
    }
}

/// `taint` in a decision about an exit of a tainted task, `nativeExit` in one
/// about a native action that may leave the machine, `connection` in one about a
/// connection of a kernel (its host); absent otherwise.
fn marked(
    mut payload: Value,
    label: &Option<String>,
    native_exit: bool,
    connection: &Option<Value>,
) -> Value {
    if let Some(host) = connection {
        payload["connection"] = host.clone();
    }
    if let Some(label) = label {
        payload["taint"] = json!(label);
    }
    if native_exit {
        payload["nativeExit"] = json!(true);
    }
    payload
}

/// A file of an additional folder: the only call whose card names a folder that is not the project.
fn write_elsewhere(input: &Value, folder: &str) -> String {
    let name = std::path::Path::new(folder)
        .file_name()
        .map_or_else(|| folder.into(), |name| name.to_string_lossy());
    format!(
        "Write {} in the folder {name}",
        input.get("path").and_then(Value::as_str).unwrap_or("?")
    )
}

fn summarize(kind: RequestKind, name: &str, input: &Value) -> String {
    match (kind, name) {
        (RequestKind::Tool, "run_code") => {
            let code = input.get("code").and_then(Value::as_str).unwrap_or("");
            let lines = code.lines().count();
            format!(
                "Run {lines} line{} of Python in the kernel",
                if lines > 1 { "s" } else { "" }
            )
        }
        (RequestKind::Tool, "delegate") => {
            // Each entry names a declared agent, an engine, or neither (the task's own engine).
            let agents: &[Value] = input
                .get("agents")
                .and_then(Value::as_array)
                .map_or(&[], Vec::as_slice);
            let names: Vec<&str> = agents
                .iter()
                .map(|agent| {
                    ["agent", "engine"]
                        .into_iter()
                        .find_map(|key| agent.get(key).and_then(Value::as_str))
                        .unwrap_or("the task's engine")
                })
                .collect();
            format!(
                "Start {} read-only sub-agent{} ({})",
                agents.len(),
                if agents.len() > 1 { "s" } else { "" },
                names.join(", ")
            )
        }
        (RequestKind::HostCall, "fs.write") => format!(
            "Write {} in the worktree",
            input.get("path").and_then(Value::as_str).unwrap_or("?")
        ),
        (RequestKind::HostCall, "command.once") => format!(
            "Run once on the host in {}: {}. Reason: {}",
            input["cwd"], input["argv"], input["reason"]
        ),
        (RequestKind::HostCall, DOCKER_COMMAND) => format!(
            "Run Docker on the host in {}: {}. Reason: {}. {}",
            input["cwd"],
            input["argv"],
            input["reason"],
            input["warning"].as_str().unwrap_or_default()
        ),
        (RequestKind::HostCall, "rlm.job_start") => {
            let command = super::rlm::shown_command(input);
            let short: String = command.chars().take(120).collect();
            let more = if short.len() < command.len() {
                "…"
            } else {
                ""
            };
            if short.is_empty() {
                "Start a background command".into()
            } else {
                format!("Start in the background: {short}{more}")
            }
        }
        // On one line, as every text a server or the kernel wrote (the host refused one
        // that needed escaping: this holds whatever calls it).
        (RequestKind::HostCall, "mcp.call") => format!(
            "Call MCP tool {} of server {}",
            orcharness_kernel_mcp::redact::printable(
                input.get("tool").and_then(Value::as_str).unwrap_or("?")
            ),
            orcharness_kernel_mcp::redact::printable(
                input.get("server").and_then(Value::as_str).unwrap_or("?")
            )
        ),
        (RequestKind::HostCall, super::mcp_servers::MCP_START) => {
            let words = input["command"].as_array().into_iter().flatten();
            let command: Vec<&str> = words.filter_map(Value::as_str).collect();
            format!(
                "Start MCP server {}: {}. It can run this project's code, which the agent may have \
                 changed, outside the sandbox with your account's rights.",
                orcharness_kernel_mcp::redact::printable(input["server"].as_str().unwrap_or("?")),
                orcharness_kernel_mcp::redact::printable(&command.join(" "))
            )
        }
        (RequestKind::HostCall, "mcp.read") => format!(
            "Read MCP resource {} of server {}",
            orcharness_kernel_mcp::redact::printable(
                input.get("uri").and_then(Value::as_str).unwrap_or("?")
            ),
            orcharness_kernel_mcp::redact::printable(
                input.get("server").and_then(Value::as_str).unwrap_or("?")
            )
        ),
        (RequestKind::HostCall, "web.fetch") => format!(
            "Fetch {}",
            orcharness_kernel_mcp::redact::printable(input["url"].as_str().unwrap_or("?")),
        ),
        (RequestKind::HostCall, super::network::CONNECTION) => format!(
            "Connect to {}:{}. The code of this session can send project data there.",
            input["host"].as_str().unwrap_or("?"),
            input["port"]
        ),
        (RequestKind::HostCall, "web.search") => format!(
            "Search the web for \"{}\"",
            orcharness_kernel_mcp::redact::printable(input["query"].as_str().unwrap_or("?")),
        ),
        (RequestKind::HostCall, "secret.call") => format!(
            "Call {} {} as {}",
            input
                .get("http_method")
                .and_then(Value::as_str)
                .unwrap_or("GET"),
            input.get("url").and_then(Value::as_str).unwrap_or("?"),
            input.get("identity").and_then(Value::as_str).unwrap_or("?")
        ),
        _ => format!("{name} requested"),
    }
}

#[test]
fn web_card_summaries_keep_model_supplied_text_on_one_visible_line() {
    let plain = "https://example.test/guide";
    let controls = format!("{plain}\r\u{1b}[2K\u{202e}");
    for (name, field, prefix, suffix) in [
        ("web.fetch", "url", "Fetch ", ""),
        ("web.search", "query", "Search the web for \"", "\""),
    ] {
        let summary = |value| summarize(RequestKind::HostCall, name, &json!({ (field): value }));
        assert_eq!(summary(plain), format!("{prefix}{plain}{suffix}"));
        assert_eq!(
            summary(&controls),
            format!(r"{prefix}{plain}\u{{d}}\u{{1b}}[2K\u{{202e}}{suffix}")
        );
    }
}

/// Unlike a journal event's fixed keys, an approval input can have arbitrary keys.
fn redact_card_input(value: &mut Value, sanitize: &impl Fn(&str) -> String) {
    match value {
        Value::String(text) => *text = sanitize(text),
        Value::Array(values) => values
            .iter_mut()
            .for_each(|value| redact_card_input(value, sanitize)),
        Value::Object(object) => {
            *object = std::mem::take(object)
                .into_iter()
                .map(|(key, mut value)| {
                    redact_card_input(&mut value, sanitize);
                    (sanitize(&key), value)
                })
                .collect();
        }
        _ => {}
    }
}

/// Long `text`/`code` fields are cut for the journal and cards; the file itself is complete.
pub(super) fn journal_preview(input: &Value) -> Value {
    let mut value = input.clone();
    if let Value::Object(map) = &mut value {
        for (_, field) in map.iter_mut() {
            if let Value::String(text) = field {
                if text.len() > JOURNAL_TEXT_PREVIEW {
                    let cut = (0..=JOURNAL_TEXT_PREVIEW)
                        .rev()
                        .find(|i| text.is_char_boundary(*i))
                        .unwrap_or(0);
                    *text = format!("{}… [{} octets au total]", &text[..cut], text.len());
                }
            }
        }
    }
    value
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_cell_card_references_the_source_without_changing_the_live_preview() {
        use crate::harness::{HarnessConfig, NullSink};
        use crate::permissions::{Answer, Approver};
        use std::sync::Arc;

        struct Review;
        impl Approver for Review {
            fn decide(&self, card: &Card) -> Answer {
                assert_eq!(card.input["code"], "print(42)");
                Decision::Allow.into()
            }
        }

        let dir = tempfile::tempdir().unwrap();
        let harness = Harness::open(
            HarnessConfig::new(dir.path()),
            Arc::new(Review),
            Arc::new(NullSink),
        )
        .unwrap();
        let input = json!({"code": "print(42)"});
        let requested = harness
            .record(
                "cell",
                Some(1),
                "tool.requested",
                json!({"toolId": "c1", "name": "run_code", "input": input}),
            )
            .unwrap();
        let request = PermissionRequest {
            kind: RequestKind::Tool,
            name: "run_code".into(),
            input,
        };
        assert_eq!(
            harness
                .decide(
                    "cell",
                    1,
                    PermissionMode::Auto,
                    &[],
                    request,
                    None,
                    false,
                    true,
                    None,
                    None,
                    None,
                    Some(&requested),
                    None,
                )
                .unwrap(),
            Decision::Allow
        );
        let cards = harness
            .journal()
            .task_kinds(&["cell"], &["permission.card"])
            .unwrap();
        assert_eq!(cards[0].payload["toolId"], "c1");
        assert_eq!(cards[0].payload["requestSeq"], requested.seq);
        assert!(cards[0].payload["input"].get("code").is_none());
    }

    /// A person answers once what had asked is over: nothing leaves, and the log has the answer as
    /// it was given, with who gave it, then the refusal.
    #[cfg(unix)]
    #[test]
    fn a_late_answer_is_told_as_it_was_given_and_opens_nothing() {
        use crate::harness::{HarnessConfig, NullSink};
        use crate::permissions::StaticApprover;
        use orcharness_rpc::policy::AuditActor;
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        use std::sync::Arc;

        let refusal = || Decision::Deny {
            reason: "no".into(),
        };
        for (answer, said) in [(Decision::Allow, "allow"), (refusal(), "deny")] {
            let dir = tempfile::tempdir().unwrap();
            let folder = dir.path().canonicalize().unwrap().join("rules");
            let path = folder.join("policy.json");
            std::fs::create_dir(&folder).unwrap();
            let text = r#"{"schema": 1, "organization": "Example", "audit": {}}"#;
            std::fs::write(&path, text).unwrap();
            for (at, mode) in [(&folder, 0o700), (&path, 0o600)] {
                std::fs::set_permissions(at, PermissionsExt::from_mode(mode)).unwrap();
            }
            let owner = std::fs::metadata(&path).unwrap().uid();
            let mut config = HarnessConfig::new(dir.path().join("data"));
            config.org_policy = Some(crate::org_policy::Source::at(path, folder, owner));
            let approver = Arc::new(StaticApprover(answer));
            let harness = Harness::open(config, approver, Arc::new(NullSink)).unwrap();
            let request = PermissionRequest {
                kind: RequestKind::HostCall,
                name: DOCKER_COMMAND.into(),
                input: json!({ "argv": ["docker", "ps"], "reason": "look" }),
            };
            harness.answered_by("card-1", AuditActor::Device);
            let decided = harness
                .authorize_command(
                    "late",
                    1,
                    PermissionMode::Auto,
                    &[],
                    request,
                    None,
                    false,
                    &|| true,
                )
                .unwrap();
            let reason = "what asked for it ended first".to_owned();
            assert_eq!(decided, Decision::Deny { reason });
            let page = harness.audit_page(&Default::default()).unwrap();
            let lines = page.lines.iter();
            let lines: Vec<Value> = lines
                .map(|line| serde_json::from_str(line).unwrap())
                .collect();
            let told = |event: &str| {
                let mut found = lines.iter().filter(|line| line["event"] == event);
                let line = found.next().unwrap();
                assert!(found.next().is_none(), "{event}");
                (line["actor"].clone(), line["detail"].clone())
            };
            let detail = |decision: &str, by: &str| json!({ "kind": DOCKER_COMMAND, "program": "docker", "decision": decision, "by": by });
            let mut card = detail(said, "human");
            card["scope"] = json!("once");
            assert_eq!(told("card.decided"), (json!("device"), card));
            assert_eq!(told("exit"), (json!("user"), detail("deny", "harness")));
        }
    }

    /// An entry names a declared agent, an engine, or neither: each one is counted.
    #[test]
    fn a_delegate_card_counts_every_sub_agent() {
        let summary = |input: Value| summarize(RequestKind::Tool, "delegate", &input);
        assert_eq!(
            summary(
                json!({ "agents": [{ "agent": "codex-review", "title": "T", "prompt": "P" }] })
            ),
            "Start 1 read-only sub-agent (codex-review)"
        );
        assert_eq!(
            summary(json!({ "agents": [
                { "engine": "claude", "title": "T", "prompt": "P" },
                { "title": "T", "prompt": "P" },
            ] })),
            "Start 2 read-only sub-agents (claude, the task's engine)"
        );
    }
}
