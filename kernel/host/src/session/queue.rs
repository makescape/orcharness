//! Accepted human requests survive a lost session thread. The journal owns
//! admission; attachment bytes are flushed before their references are accepted.
use super::*;
use crate::attachments::RequestIdentity;
use orcharness_kernel_core::harness::mail::consumed_admission;
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};

/// The staged files and images of an admission whose dispatch or failure is journaled:
/// recovery never reads them again, and they leave the disk now rather than
/// with the task. An id that is not an admission's (hex) names nothing.
pub(crate) fn release(data_dir: &std::path::Path, task: &str, id: &str) {
    if id.is_empty() || !id.bytes().all(|b| b.is_ascii_hexdigit()) {
        return;
    }
    let staged = data_dir
        .join("runtime-context")
        .join(task)
        .join("queued-turns")
        .join(id);
    if let Err(error) = std::fs::remove_dir_all(&staged) {
        if error.kind() != std::io::ErrorKind::NotFound {
            eprintln!("[orcharness] attachments of a played admission not removed: {error}");
        }
    }
}

pub(crate) struct Queue {
    pub harness: Arc<Harness>,
    pub dir: PathBuf,
}

enum AdmissionGuard<'a> {
    Fresh(orcharness_kernel_core::harness::FreshContext<'a>),
    AfterTurn(i64),
}

impl Queue {
    /// Admit the resume request before any recovered turn can run. A crash during
    /// those turns must not lose the new instruction or its attachment bytes.
    pub fn reopen_keyed(
        &self,
        task: &str,
        first: Turn,
        identity: &RequestIdentity,
        response: &Value,
    ) -> Result<Vec<(Turn, String)>, String> {
        let attended = first.attended;
        self.accept_keyed(task, &first, identity, Some(response))?;
        // Nobody answers what was pending unless the client resuming it says so.
        let mut recovered = self.recover(task)?;
        for (turn, _) in &mut recovered {
            turn.attended &= attended;
        }
        Ok(recovered)
    }

    /// An unkeyed resume request is not journaled before the turns recovered ahead of it,
    /// so its mode bounds them here: none runs with more rights than the resume chose.
    pub fn reopen(&self, task: &str, first: Turn) -> Result<Vec<(Turn, Option<String>)>, String> {
        let attended = first.attended;
        let mut pending: Vec<_> = self
            .recover_under(task, first.permission_mode)?
            .into_iter()
            .map(|(mut turn, id)| {
                turn.attended &= attended;
                (turn, Some(id))
            })
            .collect();
        self.harness
            .expire_turn_redo(task)
            .map_err(|e| e.to_string())?;
        pending.push((first, None));
        Ok(pending)
    }

    /// Look up a caller's request without re-enqueueing its turn.
    pub fn lookup(&self, task: &str, identity: &RequestIdentity) -> Result<Option<String>, String> {
        self.lookup_event(task, identity)?
            .map(|event| {
                event.payload["admissionId"]
                    .as_str()
                    .map(str::to_owned)
                    .ok_or_else(|| "admission without an identifier".to_owned())
            })
            .transpose()
    }

    pub fn lookup_event(
        &self,
        task: &str,
        identity: &RequestIdentity,
    ) -> Result<Option<orcharness_kernel_store::journal::Event>, String> {
        let events = self
            .harness
            .journal()
            .task_events(task)
            .map_err(|error| error.to_string())?;
        let existing = events.into_iter().find(|event| {
            event.kind == "turn.queued_by_user"
                && event.payload["idempotencyKeyDigest"] == identity.key_digest
        });
        let Some(existing) = existing else {
            return Ok(None);
        };
        if existing.payload["requestDigest"] != identity.request_digest {
            return Err("the idempotency key was already used for another request".into());
        }
        Ok(Some(existing))
    }

    pub fn accept_keyed(
        &self,
        task: &str,
        turn: &Turn,
        identity: &RequestIdentity,
        response: Option<&Value>,
    ) -> Result<(String, bool), String> {
        self.accept(task, turn, identity, response, None)
    }

    pub(super) fn accept(
        &self,
        task: &str,
        turn: &Turn,
        identity: &RequestIdentity,
        response: Option<&Value>,
        fresh: Option<orcharness_kernel_core::harness::FreshContext<'_>>,
    ) -> Result<(String, bool), String> {
        self.accept_guarded(
            task,
            turn,
            identity,
            response,
            fresh.map(AdmissionGuard::Fresh),
        )
    }

    pub(crate) fn accept_after_turn(
        &self,
        task: &str,
        turn: &Turn,
        identity: &RequestIdentity,
        expected_seq: i64,
    ) -> Result<bool, String> {
        self.accept_guarded(
            task,
            turn,
            identity,
            None,
            Some(AdmissionGuard::AfterTurn(expected_seq)),
        )
        .map(|(_, created)| created)
    }

    fn accept_guarded(
        &self,
        task: &str,
        turn: &Turn,
        identity: &RequestIdentity,
        response: Option<&Value>,
        guard: Option<AdmissionGuard<'_>>,
    ) -> Result<(String, bool), String> {
        if let Some(existing) = self.lookup(task, identity)? {
            return Ok((existing, false));
        }
        let mut random = [0u8; 16];
        getrandom::fill(&mut random).map_err(|e| e.to_string())?;
        let id = random
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<String>();
        let root = self.dir.join("runtime-context").join(task);
        if turn.has_staged_inputs() {
            orcharness_kernel_platform::private_dir(&root).map_err(|e| e.to_string())?;
        }
        let (attachments, schema_digest) = turn.persist_inputs(&root, &id)?;
        let mut request = json!({
            "admissionId": id, "consigne": turn.consigne, "attachments": attachments,
            "runtime": turn.runtime, "review": turn.review, "requestReview": turn.request_review,
            "permissionMode": turn.permission_mode,
            "model": turn.model,
        });
        if let Some(digest) = schema_digest {
            request["outputSchemaDigest"] = json!(digest);
        }
        if turn.limits != Default::default() {
            request["turnLimits"] = json!(turn.limits);
        }
        // Who answers its cards, as its client said: written only when said, so that an
        // admission without it, older ones included, comes back unattended.
        if turn.attended {
            request["attended"] = json!(true);
        }
        if turn.unattended {
            request["unattended"] = json!(true);
        }
        if let Some(response) = response {
            request["idempotentResponse"] = response.clone();
        }
        if let Some(decision) = &identity.decision {
            request["decision"] = decision.clone();
        }
        let (key, digest) = (&identity.key_digest, &identity.request_digest);
        // `None`: the thread went on since the turn the client saw, nothing was admitted.
        let admitted = match (guard, identity.expected_turn) {
            (Some(AdmissionGuard::AfterTurn(seq)), _) => self
                .harness
                .queue_closed_turn_at(task, key, digest, request, seq)
                .map(Some),
            (Some(AdmissionGuard::Fresh(guard)), _) => self
                .harness
                .queue_fresh_turn(task, key, digest, request, guard)
                .map(Some),
            (None, Some(expected)) => self
                .harness
                .queue_turn_after(task, key, digest, request, expected),
            (None, None) => self
                .harness
                .queue_user_turn_idempotent(task, key, digest, request)
                .map(Some),
        };
        // Only a duplicate, a confirmed conflict or a thread that went on proves that this
        // new attachment directory was not admitted. Other failures can be
        // ambiguous after a commit and must leave the bytes in place.
        let discarded = matches!(&admitted, Ok(None | Some((_, false))))
            || matches!(
                &admitted,
                Err(orcharness_kernel_core::HarnessError::Journal(
                    orcharness_kernel_store::journal::JournalError::IdempotencyConflict
                ))
            );
        if discarded && turn.has_staged_inputs() {
            let discarded = root.join("queued-turns").join(&id);
            if let Err(error) = std::fs::remove_dir_all(&discarded) {
                eprintln!("[orcharness] attachments of a repeated admission not removed: {error}");
            }
        }
        let (event, created) = admitted
            .map_err(|error| error.to_string())?
            .ok_or(orcharness_rpc::admission::EXPECTED_TURN_CHANGED)?;
        let admitted = event.payload["admissionId"]
            .as_str()
            .ok_or("admission without an identifier")?;
        Ok((admitted.into(), created))
    }

    pub fn recover(&self, task: &str) -> Result<Vec<(Turn, String)>, String> {
        self.recover_under(task, None)
    }

    /// `resume`: a mode that bounds every recovered turn, as a later request in the
    /// journal would ([`Self::reopen`]).
    fn recover_under(
        &self,
        task: &str,
        resume: Option<PermissionMode>,
    ) -> Result<Vec<(Turn, String)>, String> {
        let events = self
            .harness
            .journal()
            .task_events(task)
            .map_err(|e| e.to_string())?;
        let consumed: HashSet<_> = events.iter().filter_map(consumed_admission).collect();
        let applied_mode = |event: &orcharness_kernel_store::journal::Event| {
            match event.kind.as_str() {
                "task.created" => event.payload["permissionMode"].as_str(),
                "task.mode_changed" => event.payload["to"].as_str(),
                _ => None,
            }
            .and_then(PermissionMode::recorded)
        };
        let current_mode = events
            .iter()
            .rev()
            .find_map(applied_mode)
            .unwrap_or_default();
        // The reverse scan records restrictions that must already be in force
        // when replay reaches this request. Later pending grants never widen it, and a
        // request never runs wider than any mode journaled after its admission (Plan then
        // Full keeps it in Plan); a change whose mode does not read bounds it by the current.
        let mut ceiling = resume;
        let mut newer_model = false;
        let mut later_choices = HashMap::new();
        for event in events.iter().rev() {
            let p = &event.payload;
            match event.kind.as_str() {
                "task.mode_changed" => {
                    narrow(&mut ceiling, applied_mode(event).unwrap_or(current_mode))
                }
                "task.model_selected" => newer_model = true,
                "turn.queued_by_user" => {
                    if p["admissionId"]
                        .as_str()
                        .is_some_and(|id| !consumed.contains(id))
                    {
                        later_choices.insert(event.seq, (ceiling, newer_model));
                        if let Some(mode) = p["permissionMode"]
                            .as_str()
                            .and_then(PermissionMode::recorded)
                        {
                            narrow(&mut ceiling, mode);
                        }
                    }
                    newer_model |= !p["model"].is_null();
                }
                _ => {}
            }
        }
        let mut turns = Vec::new();
        let mut intended_mode = PermissionMode::default();
        for event in &events {
            if let Some(mode) = applied_mode(event) {
                intended_mode = mode;
            }
            if event.kind != "turn.queued_by_user" {
                continue;
            }
            let p = &event.payload;
            let id = p["admissionId"]
                .as_str()
                .ok_or("admission without an identifier")?;
            if consumed.contains(id) {
                // Dispatched or failed before a crash, its journal entry committed: what it
                // staged is never read again.
                release(&self.dir, task, id);
                continue;
            }
            let (ceiling, newer_model) = later_choices[&event.seq];
            let mut turn = match self.restore_turn(task, p, newer_model) {
                Ok(turn) => turn,
                Err(reason) => {
                    // Its failure committed first; only then its staged bytes go.
                    self.harness
                        .fail_queued_turn(task, id, &reason)
                        .map_err(|e| e.to_string())?;
                    release(&self.dir, task, id);
                    continue;
                }
            };
            let chosen_mode = turn.permission_mode;
            if let Some(mode) = chosen_mode {
                intended_mode = mode;
            }
            if chosen_mode.is_some() || ceiling.is_some() {
                turn.permission_mode =
                    Some(intended_mode.narrowest(ceiling.unwrap_or(PermissionMode::Full)));
            }
            turns.push((turn, id.into()));
        }
        Ok(turns)
    }

    fn restore_turn(&self, task: &str, p: &Value, newer_model: bool) -> Result<Turn, String> {
        let mut turn = Turn::mail();
        turn.consigne = p["consigne"]
            .as_str()
            .ok_or("admission without a prompt")?
            .into();
        let root = self.dir.join("runtime-context").join(task);
        (turn.attachments, turn.images) = Turn::recover_attachments(&root, &p["attachments"])?;
        if let Some(digest) = p.get("outputSchemaDigest") {
            let digest = digest
                .as_str()
                .ok_or("pending outputSchema digest is unreadable")?;
            let id = p["admissionId"]
                .as_str()
                .ok_or("outputSchema without an admission id")?;
            turn.output_schema = Some(Box::new(Turn::recover_output_schema(&root, id, digest)?));
        }
        turn.runtime = decode(&p["runtime"])?;
        if let Some(limits) = p.get("turnLimits") {
            turn.limits = decode::<orcharness_rpc::session::TurnLimitFields>(limits)?.checked()?;
        }
        turn.review = decode(&p["review"])?;
        turn.request_review = decode(&p["requestReview"])?;
        turn.attended = p["attended"] == true;
        turn.unattended = p["unattended"] == true;
        turn.permission_mode = if p["permissionMode"] == "ask" {
            PermissionMode::recorded("ask")
        } else {
            decode(&p["permissionMode"])?
        };
        // A fresh start belongs to the exact message that established the
        // boundary, even if a different choice accompanies a later resume.
        if !p["model"].is_null() && (!newer_model || p["freshContext"] == true) {
            turn.model = Some(decode(&p["model"])?);
        }
        Ok(turn)
    }
}

fn narrow(ceiling: &mut Option<PermissionMode>, mode: PermissionMode) {
    *ceiling = Some(ceiling.map_or(mode, |previous| previous.narrowest(mode)));
}

fn decode<T: serde::de::DeserializeOwned>(value: &Value) -> Result<T, String> {
    serde_json::from_value(value.clone()).map_err(|e| format!("pending request unreadable: {e}"))
}
