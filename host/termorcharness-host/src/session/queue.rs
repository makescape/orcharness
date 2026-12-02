//! Accepted human requests survive a lost session thread. The journal owns
//! admission; attachment bytes are flushed before their references are accepted.
use super::*;
use crate::attachments::RequestIdentity;
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};

/// The staged files and images of an admission whose turn is journaled (`turn.started`, or
/// its failure): recovery never reads them again, and they leave the disk now rather than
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
            eprintln!(
                "[termorcharness] pièces jointes d’une admission jouée non retirées : {error}"
            );
        }
    }
}

pub(crate) struct Queue {
    pub harness: Arc<Harness>,
    pub dir: PathBuf,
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
        self.accept_keyed(task, &first, identity, Some(response))?;
        self.recover(task)
    }

    /// An unkeyed resume request is not journaled before the turns recovered ahead of it,
    /// so its mode bounds them here: none runs with more rights than the resume chose.
    pub fn reopen(&self, task: &str, first: Turn) -> Result<Vec<(Turn, Option<String>)>, String> {
        let mut pending: Vec<_> = self
            .recover_under(task, first.permission_mode)?
            .into_iter()
            .map(|(turn, id)| (turn, Some(id)))
            .collect();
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
                    .ok_or_else(|| "admission sans identifiant".to_owned())
            })
            .transpose()
    }

    pub fn lookup_event(
        &self,
        task: &str,
        identity: &RequestIdentity,
    ) -> Result<Option<termorcharness_store::journal::Event>, String> {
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
            return Err("la clé d’idempotence a déjà servi pour une autre demande".into());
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
        if turn.has_files() {
            termorcharness_platform::private_dir(&root).map_err(|e| e.to_string())?;
        }
        let attachments = turn.persist_attachments(&root, &id)?;
        let mut request = json!({
            "admissionId": id, "consigne": turn.consigne, "attachments": attachments,
            "runtime": turn.runtime, "review": turn.review, "requestReview": turn.request_review,
            "permissionMode": turn.permission_mode,
            "model": turn.model.as_ref().map(|m| json!({"model":m.model,"effort":m.effort,"fast":m.fast})),
        });
        if let Some(response) = response {
            request["idempotentResponse"] = response.clone();
        }
        let admitted = self.harness.queue_user_turn_idempotent(
            task,
            &identity.key_digest,
            &identity.request_digest,
            request,
        );
        // Only a duplicate or a confirmed conflict proves that this new
        // attachment directory was not admitted. Other failures can be
        // ambiguous after a commit and must leave the bytes in place.
        let discarded = matches!(&admitted, Ok((_, false)))
            || matches!(
                &admitted,
                Err(termorcharness_core::HarnessError::Journal(
                    termorcharness_store::journal::JournalError::IdempotencyConflict
                ))
            );
        if discarded && turn.has_files() {
            let discarded = root.join("queued-turns").join(&id);
            if let Err(error) = std::fs::remove_dir_all(&discarded) {
                eprintln!(
                    "[termorcharness] pièces jointes d’une admission répétée non retirées : {error}"
                );
            }
        }
        let (event, created) = admitted.map_err(|error| error.to_string())?;
        let admitted = event.payload["admissionId"]
            .as_str()
            .ok_or("admission sans identifiant")?;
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
        let consumed: HashSet<_> = events
            .iter()
            .filter(|e| matches!(e.kind.as_str(), "turn.started" | "turn.admission_failed"))
            .filter_map(|e| e.payload["admissionId"].as_str())
            .collect();
        let applied_mode = |event: &termorcharness_store::journal::Event| {
            match event.kind.as_str() {
                "task.created" => event.payload["permissionMode"].as_str(),
                "task.mode_changed" => event.payload["to"].as_str(),
                _ => None,
            }
            .and_then(PermissionMode::parse)
        };
        let current_mode = events
            .iter()
            .rev()
            .find_map(applied_mode)
            .unwrap_or_default();
        // The reverse scan records restrictions that must already be in force
        // when replay reaches this request. Later pending grants never widen it.
        let mut ceiling = resume;
        let mut newer_model = false;
        let mut later_choices = HashMap::new();
        // A mode change belongs to the turn whose start (or admission failure) follows it:
        // that turn set its own mode, or the reopen set the resume's before the engine. One
        // made for a request admitted at or before this one is replay, never a later choice:
        // it does not narrow the request (a Full resume replayed after a Plan turn stays
        // Full). One made for a later request, or that no admitted turn claims, does.
        let admitted: HashMap<&str, i64> = events
            .iter()
            .filter(|e| e.kind == "turn.queued_by_user")
            .filter_map(|e| Some((e.payload["admissionId"].as_str()?, e.seq)))
            .collect();
        let mut next_owner: Option<i64> = None;
        let mut replayed_for: Option<i64> = None;
        for event in events.iter().rev() {
            let p = &event.payload;
            match event.kind.as_str() {
                "turn.started" | "turn.admission_failed" => {
                    next_owner = p["admissionId"]
                        .as_str()
                        .and_then(|id| admitted.get(id).copied());
                }
                "task.mode_changed" => match next_owner {
                    Some(owner) => replayed_for = replayed_for.max(Some(owner)),
                    None => narrow(&mut ceiling, current_mode),
                },
                "task.model_selected" => newer_model = true,
                "turn.queued_by_user" => {
                    if p["admissionId"]
                        .as_str()
                        .is_some_and(|id| !consumed.contains(id))
                    {
                        let mut bound = ceiling;
                        if replayed_for.is_some_and(|owner| owner > event.seq) {
                            narrow(&mut bound, current_mode);
                        }
                        later_choices.insert(event.seq, (bound, newer_model));
                        if let Some(mode) =
                            p["permissionMode"].as_str().and_then(PermissionMode::parse)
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
                .ok_or("admission sans identifiant")?;
            if consumed.contains(id) {
                // Started or failed before a crash, its journal entry committed: what it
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
            .ok_or("admission sans consigne")?
            .into();
        (turn.attachments, turn.images) = Turn::recover_attachments(
            &self.dir.join("runtime-context").join(task),
            &p["attachments"],
        )?;
        turn.runtime = decode(&p["runtime"])?;
        turn.review = decode(&p["review"])?;
        turn.request_review = decode(&p["requestReview"])?;
        turn.permission_mode = decode(&p["permissionMode"])?;
        if !p["model"].is_null() && !newer_model {
            turn.model = Some(termorcharness_core::engine::ModelChoice {
                model: decode(&p["model"]["model"])?,
                effort: decode(&p["model"]["effort"])?,
                fast: decode(&p["model"]["fast"])?,
            });
        }
        Ok(turn)
    }
}

fn narrow(ceiling: &mut Option<PermissionMode>, mode: PermissionMode) {
    *ceiling = Some(ceiling.map_or(mode, |previous| previous.narrowest(mode)));
}

fn decode<T: serde::de::DeserializeOwned>(value: &Value) -> Result<T, String> {
    serde_json::from_value(value.clone()).map_err(|e| format!("demande en attente illisible : {e}"))
}
