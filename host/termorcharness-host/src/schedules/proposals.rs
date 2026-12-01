//! Human-approved schedules and journal-backed recovery of publication.
use super::{file, rule};
use crate::workers::HostWorkers;
use chrono::{Local, Utc};
use serde::Deserialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::path::Path;
use std::sync::{Mutex, MutexGuard};
use termorcharness_core::flags::{Flag, Flags};
use termorcharness_core::harness::{Harness, Task};
use termorcharness_core::permissions::PermissionMode;
use termorcharness_rpc::modules::{ScheduleApproval, ScheduleEntry, ScheduleRule};

static EDIT: Mutex<()> = Mutex::new(());

pub(super) fn edit() -> MutexGuard<'static, ()> {
    EDIT.lock().unwrap_or_else(|error| error.into_inner())
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Input {
    rule: ScheduleRule,
    instruction: String,
    mode: String,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Proposal {
    Draft(DraftRef),
    Custom(Input),
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DraftRef {
    draft: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Drafts {
    schedules: std::collections::BTreeMap<String, Input>,
}

pub(crate) fn prepare(
    host: &HostWorkers,
    task: &Task,
    request: &str,
    input: &Value,
) -> Result<Value, String> {
    let input = match serde_json::from_value(input.clone()).map_err(|error| error.to_string())? {
        Proposal::Custom(input) => input,
        Proposal::Draft(reference) => {
            let text = task
                .system_schedule_drafts()
                .ok_or_else(|| "Aucune proposition dans le système de cette session.".to_owned())?;
            let mut drafts: Drafts =
                serde_json::from_str(text).map_err(|error| format!("schedules.json : {error}"))?;
            if drafts.schedules.len() > file::MAX_SCHEDULES {
                return Err("Le système contient trop de propositions.".into());
            }
            drafts
                .schedules
                .remove(&reference.draft)
                .ok_or_else(|| "Proposition du système introuvable.".to_owned())?
        }
    };
    // The approval card previews bounded text. Never schedule instructions the human cannot read in full.
    if input.instruction.chars().count() > 1800 {
        return Err("La consigne dépasse 1 800 caractères.".into());
    }
    let mode = PermissionMode::parse(&input.mode)
        .filter(|mode| *mode != PermissionMode::Full)
        .ok_or_else(|| "La planification exige le mode Plan, Demander ou Auto.".to_owned())?
        .narrowest(task.mode());
    let choice = task.system_binding();
    let (engine, bound) = host
        .home
        .as_ref()
        .ok_or_else(|| "Aucun moteur de coordination".to_owned())?;
    if engine.is_native() || termorcharness_sandbox::host_reason().is_some() {
        return Err("Proposer une planification exige un moteur et un kernel isolés.".into());
    }
    let common_dir = (task.worktree.path != task.worktree.repo)
        .then(|| {
            task.worktree
                .common_dir()
                .map(|path| path.display().to_string())
        })
        .transpose()
        .map_err(|error| error.to_string())?;
    let directory_identity = termorcharness_platform::directory_identity(
        common_dir
            .as_deref()
            .map(Path::new)
            .unwrap_or(&task.worktree.repo),
    )
    .map_err(|error| error.to_string())?;
    let digest = format!("{:x}", Sha256::digest(format!("{}\0{request}", task.id)));
    let entry = ScheduleEntry {
        id: format!("approved-{}", &digest[..30]),
        enabled: true,
        rule: input.rule,
        project: task.worktree.repo.display().to_string(),
        prompt: input.instruction,
        engine: engine.id().to_owned(),
        instance: Some(bound.id.to_string()),
        mode: serde_json::to_value(mode)
            .ok()
            .and_then(|value| value.as_str().map(str::to_owned))
            .ok_or_else(|| "Mode de permission invalide".to_owned())?,
        model: None,
        effort: None,
        approval: Some(ScheduleApproval {
            coordinator: task.id.clone(),
            common_dir,
            directory_identity: Some(directory_identity),
            system: choice.map(|binding| binding.id.clone()),
            system_digest: choice.map(|binding| binding.digest.clone()),
        }),
    };
    let checked = file::proposal_rule(&entry)?;
    verify(
        &host.harness,
        &host.flags,
        &entry.project,
        entry.approval.as_ref().expect("prepared above"),
    )?;
    let now = Utc::now();
    let next = rule::next_slot(&checked, &Local, now)
        .ok_or_else(|| "Aucune prochaine occurrence".to_owned())?;
    let snapshot = file::view(&host.data_dir);
    if let Some(reason) = snapshot.reason {
        return Err(reason);
    }
    if snapshot.schedules.len() >= file::MAX_SCHEDULES {
        return Err(format!("Au plus {} planifications", file::MAX_SCHEDULES));
    }
    Ok(json!({
        "entry": entry,
        "timeZone": format!("heure locale de la machine ({})", next.with_timezone(&Local).offset()),
        "nextRun": next.with_timezone(&Local).to_rfc3339(),
    }))
}

fn approved_steps(
    harness: &Harness,
    coordinator: &str,
    id: &str,
) -> Result<(Option<ScheduleEntry>, bool), String> {
    let mut entry = None;
    let mut accepted = false;
    let mut published = false;
    for event in harness
        .journal()
        .task_events(coordinator)
        .map_err(|error| error.to_string())?
    {
        if event.kind == "schedule.proposed" && event.payload["entry"]["id"] == id {
            entry = Some(
                serde_json::from_value(event.payload["entry"].clone())
                    .map_err(|error| error.to_string())?,
            );
        } else if event.payload["schedule"] == id {
            match event.kind.as_str() {
                "schedule.proposal_decided" => {
                    accepted = event.payload["decision"]["decision"] == "allow"
                }
                "schedule.proposal_published" => published = true,
                _ => {}
            }
        }
    }
    Ok((entry.filter(|_| accepted), published))
}

pub(super) fn check_saved(harness: &Harness, entry: &file::Schedule) -> Result<(), String> {
    let Some(approval) = &entry.approval else {
        return Ok(());
    };
    let (approved, published) = approved_steps(harness, &approval.coordinator, &entry.id)?;
    let Some(approved) = approved.filter(|_| published) else {
        return Err("L’approbation de cette planification est introuvable.".into());
    };
    let checked = file::checked_entry(approved)?;
    if entry.approved_digest != checked.approved_digest {
        return Err("Les paramètres de la planification ont changé depuis l’approbation.".into());
    }
    Ok(())
}

pub(crate) fn publish(host: &HostWorkers, proposal: &Value) -> Result<(), String> {
    let entry: ScheduleEntry =
        serde_json::from_value(proposal["entry"].clone()).map_err(|error| error.to_string())?;
    let _edit = edit();
    publish_locked(&host.harness, &host.flags, &host.data_dir, entry)
}

fn publish_locked(
    harness: &Harness,
    flags: &Flags,
    data_dir: &Path,
    entry: ScheduleEntry,
) -> Result<(), String> {
    let approval = entry
        .approval
        .as_ref()
        .ok_or_else(|| "Approbation absente".to_owned())?;
    let (approved, published) = approved_steps(harness, &approval.coordinator, &entry.id)?;
    if published {
        return Ok(());
    }
    if approved.as_ref() != Some(&entry) {
        return Err("Approbation introuvable".into());
    }
    verify(harness, flags, &entry.project, approval)?;
    let coordinator = approval.coordinator.clone();
    let id = entry.id.clone();
    file::append(data_dir, entry)?;
    harness
        .journal()
        .append(
            &coordinator,
            None,
            "schedule.proposal_published",
            json!({"schedule": id}),
        )
        .map_err(|error| error.to_string())?;
    Ok(())
}

pub(super) fn recover(harness: &Harness, flags: &Flags, data_dir: &Path) -> Result<(), String> {
    if !flags.on(Flag::ScheduleProposals) {
        return Ok(());
    }
    let _edit = edit();
    let events = harness
        .journal()
        .kinds_since(
            0,
            &["schedule.proposal_decided", "schedule.proposal_published"],
        )
        .map_err(|error| error.to_string())?;
    let mut pending = std::collections::BTreeSet::new();
    for event in events {
        let Some(id) = event.payload["schedule"].as_str() else {
            continue;
        };
        let key = (event.task_id, id.to_owned());
        if event.kind == "schedule.proposal_decided"
            && event.payload["decision"]["decision"] == "allow"
        {
            pending.insert(key);
        } else {
            pending.remove(&key);
        }
    }
    for (coordinator, id) in pending {
        if let (Some(entry), false) = approved_steps(harness, &coordinator, &id)? {
            if let Err(reason) = publish_locked(harness, flags, data_dir, entry) {
                eprintln!("[termorcharness] proposition {id} non enregistrée : {reason}");
            }
        }
    }
    Ok(())
}

pub(super) fn verify(
    harness: &Harness,
    flags: &Flags,
    path: &str,
    approval: &ScheduleApproval,
) -> Result<(), String> {
    if !flags.on(Flag::ScheduleProposals) {
        return Err("Les propositions de planification sont désactivées.".into());
    }
    if !termorcharness_core::engine::engine_sandboxed(flags) {
        return Err(
            "L’isolement des moteurs est requis pour les planifications approuvées.".into(),
        );
    }
    let folder = crate::api::folder(path)?;
    if folder != Path::new(path) || !folder.is_dir() {
        return Err("Le projet approuvé n’est plus disponible.".into());
    }
    if let Some(common) = &approval.common_dir {
        let found = termorcharness_git::common_dir(&folder).map_err(|error| error.to_string())?;
        if found != Path::new(common) {
            return Err("Le dépôt Git approuvé a changé.".into());
        }
    }
    if let Some(expected) = &approval.directory_identity {
        let identity_path = approval
            .common_dir
            .as_deref()
            .map(Path::new)
            .unwrap_or(&folder);
        if &termorcharness_platform::directory_identity(identity_path)
            .map_err(|error| error.to_string())?
            != expected
        {
            return Err("Le projet approuvé a été remplacé.".into());
        }
    }
    let trust = harness
        .project_trust(&folder)
        .map_err(|error| error.to_string())?;
    if !matches!(
        trust.state,
        termorcharness_core::harness::TrustState::Nothing
            | termorcharness_core::harness::TrustState::Trusted
    ) {
        return Err("La confiance du projet doit être renouvelée.".into());
    }
    if let (Some(id), Some(digest)) = (&approval.system, &approval.system_digest) {
        let bound = harness.bind_system(id).map_err(|error| error.to_string())?;
        if &bound.binding().digest != digest
            || !trust.trusted.iter().any(|declaration| {
                declaration.kind == termorcharness_core::harness::DeclarationKind::System
                    && &declaration.name == id
                    && &declaration.sha256 == digest
            })
        {
            return Err("Le système approuvé ou sa confiance a changé.".into());
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use termorcharness_core::harness::HarnessConfig;
    use termorcharness_core::permissions::{Decision, StaticApprover};

    #[test]
    fn approved_publication_recovers_once_and_does_not_resurrect_a_deleted_entry() {
        if termorcharness_sandbox::unwrapped() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let project = dir.path().join("project");
        std::fs::create_dir(&project).unwrap();
        let data = dir.path().join("data");
        let flags = Flags::load(
            &data,
            Some("schedules,orchestration.schedule-proposals"),
            &[],
        )
        .unwrap();
        let mut config = HarnessConfig::new(&data);
        config.flags = flags.clone();
        let harness = Harness::open(
            config,
            Arc::new(StaticApprover(Decision::Allow)),
            Arc::new(crate::hub::Hub::default()),
        )
        .unwrap();
        let entry = json!({
            "id":"approved-qa", "enabled":true, "rule":{"times":["23:00"]},
            "project":termorcharness_platform::canonicalize(&project).unwrap(), "prompt":"Inspect the project",
            "engine":"codex", "mode":"ask",
            "approval":{"coordinator":"desk-qa","commonDir":null,"system":null,"systemDigest":null}
        });
        let journal = harness.journal();
        journal
            .append(
                "desk-qa",
                Some(1),
                "schedule.proposed",
                json!({"entry": entry}),
            )
            .unwrap();
        recover(&harness, &flags, &data).unwrap();
        assert!(file::read(&data).unwrap().is_empty());
        journal
            .append(
                "desk-qa",
                Some(1),
                "schedule.proposal_decided",
                json!({"schedule":"approved-qa","decision":{"decision":"allow"}}),
            )
            .unwrap();
        recover(&harness, &flags, &data).unwrap();
        recover(&harness, &flags, &data).unwrap();
        assert_eq!(file::read(&data).unwrap().len(), 1);
        let saved = file::view(&data).schedules.remove(0).entry;
        check_saved(&harness, &file::checked_entry(saved.clone()).unwrap()).unwrap();
        let mut paused = saved.clone();
        paused.enabled = false;
        check_saved(&harness, &file::checked_entry(paused).unwrap()).unwrap();
        let mut modified = saved;
        "A different instruction".clone_into(&mut modified.prompt);
        assert!(check_saved(&harness, &file::checked_entry(modified).unwrap()).is_err());
        assert_eq!(
            journal
                .task_events("desk-qa")
                .unwrap()
                .iter()
                .filter(|event| event.kind == "schedule.proposal_published")
                .count(),
            1
        );
        file::save(&data, &[]).unwrap();
        recover(&harness, &flags, &data).unwrap();
        assert!(file::read(&data).unwrap().is_empty());
    }
}
