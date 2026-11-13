//! `schedules.json`, the schedules of this machine, kept by the user. Read again at
//! every tick, so a change applies without a restart. A file that does not read, or
//! holds one entry that does not hold, schedules nothing at all and says why: never
//! half of a file, never a guess.
use super::rule::{Rule, DAYS};
use crate::engines::EngineChoice;
use crate::providers::InstanceId;
use chrono::NaiveTime;
use escape_core::permissions::PermissionMode;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;
use std::io::ErrorKind;
use std::path::Path;

pub const SCHEDULES_FILE: &str = "schedules.json";
pub(crate) const MAX_SCHEDULES: usize = 32;
const MAX_ID: usize = 40;
const MAX_TIMES: usize = 24;
pub(crate) const MIN_EVERY_MINUTES: u32 = 15;
pub(crate) const MAX_EVERY_MINUTES: u32 = 720;
const MAX_PROMPT: usize = 16 * 1024;

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct SchedulesFile {
    schedules: Vec<Entry>,
}

/// One schedule as written. Its digest is that of this whole entry: any change to it
/// starts the schedule over (failures forgotten, no past slot fired).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Entry {
    id: String,
    enabled: bool,
    rule: RuleEntry,
    project: String,
    prompt: String,
    engine: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    instance: Option<String>,
    mode: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    effort: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct RuleEntry {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    times: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    every_minutes: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    days: Option<Vec<String>>,
}

/// A schedule, checked.
#[derive(Debug, Clone)]
pub(crate) struct Schedule {
    pub(crate) id: String,
    pub(crate) enabled: bool,
    pub(crate) rule: Rule,
    pub(crate) project: String,
    pub(crate) prompt: String,
    pub(crate) engine: EngineChoice,
    pub(crate) instance: Option<String>,
    pub(crate) mode: PermissionMode,
    pub(crate) model: Option<String>,
    pub(crate) effort: Option<String>,
    pub(crate) digest: String,
}

/// The schedules of the file; none when it is absent. `Err`: why nothing is scheduled.
pub(crate) fn read(data_dir: &Path) -> Result<Vec<Schedule>, String> {
    let file = data_dir.join(SCHEDULES_FILE);
    let data = match std::fs::read(&file) {
        Ok(data) => data,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(unreadable(&file, &e.to_string())),
    };
    parse(&data).map_err(|reason| unreadable(&file, &reason))
}

fn unreadable(file: &Path, reason: &str) -> String {
    format!(
        "{} illisible ({reason}) : aucune planification ne s'applique",
        file.display()
    )
}

pub(crate) fn parse(data: &[u8]) -> Result<Vec<Schedule>, String> {
    let parsed: SchedulesFile = serde_json::from_slice(data).map_err(|e| e.to_string())?;
    if parsed.schedules.len() > MAX_SCHEDULES {
        return Err(format!("au plus {MAX_SCHEDULES} planifications"));
    }
    let mut ids = BTreeSet::new();
    let mut schedules = Vec::with_capacity(parsed.schedules.len());
    for entry in parsed.schedules {
        if !ids.insert(entry.id.clone()) {
            return Err(format!("{} : identifiant en double", entry.id));
        }
        let id = entry.id.clone();
        schedules.push(check(entry).map_err(|reason| format!("{id} : {reason}"))?);
    }
    Ok(schedules)
}

fn schedule_id(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= MAX_ID
        && value.as_bytes()[0].is_ascii_lowercase()
        && value
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

fn check(entry: Entry) -> Result<Schedule, String> {
    if !schedule_id(&entry.id) {
        return Err(format!(
            "identifiant invalide (a-z, 0-9, -, {MAX_ID} caractères au plus, une lettre d'abord)"
        ));
    }
    let digest = {
        let canonical = serde_json::to_vec(&entry).map_err(|e| e.to_string())?;
        format!("{:x}", Sha256::digest(&canonical))
    };
    let mode = match PermissionMode::parse(&entry.mode) {
        Some(PermissionMode::Full) => {
            return Err(
                "le mode full n'est pas permis à une planification : plan, ask ou auto".into(),
            )
        }
        Some(mode) => mode,
        None => return Err(format!("mode inconnu {:?} : plan, ask ou auto", entry.mode)),
    };
    let project = crate::api::project_path(&entry.project)?
        .display()
        .to_string();
    if entry.prompt.trim().is_empty() {
        return Err("la consigne est vide".into());
    }
    if entry.prompt.len() > MAX_PROMPT {
        return Err(format!("la consigne dépasse {} Kio", MAX_PROMPT / 1024));
    }
    let engine = EngineChoice::parse(&entry.engine)?;
    if let Some(instance) = &entry.instance {
        InstanceId::parse(instance)?;
    }
    Ok(Schedule {
        id: entry.id,
        enabled: entry.enabled,
        rule: rule(&entry.rule)?,
        project,
        prompt: entry.prompt,
        engine,
        instance: entry.instance,
        mode,
        model: entry.model,
        effort: entry.effort,
        digest,
    })
}

fn rule(entry: &RuleEntry) -> Result<Rule, String> {
    let times = match (&entry.times, entry.every_minutes) {
        (Some(times), None) => {
            if times.is_empty() || times.len() > MAX_TIMES {
                return Err(format!("de 1 à {MAX_TIMES} heures dans rule.times"));
            }
            times
                .iter()
                .map(|text| time(text))
                .collect::<Result<BTreeSet<_>, _>>()?
        }
        (None, Some(every)) => {
            if !(MIN_EVERY_MINUTES..=MAX_EVERY_MINUTES).contains(&every) {
                return Err(format!(
                    "rule.everyMinutes va de {MIN_EVERY_MINUTES} à {MAX_EVERY_MINUTES} : pas {every}"
                ));
            }
            // From each local midnight: 0, every, 2 × every… before the next one.
            (0..24 * 60)
                .step_by(every as usize)
                .map(|minute| {
                    NaiveTime::from_hms_opt(minute / 60, minute % 60, 0).expect("within a day")
                })
                .collect()
        }
        _ => return Err("rule demande soit times, soit everyMinutes".into()),
    };
    let days = match &entry.days {
        None => [true; 7],
        Some(names) if names.is_empty() => return Err("rule.days est vide".into()),
        Some(names) => {
            let mut days = [false; 7];
            for name in names {
                let at = DAYS
                    .iter()
                    .position(|day| day == name)
                    .ok_or_else(|| format!("jour inconnu {name:?} : {}", DAYS.join(", ")))?;
                if days[at] {
                    return Err(format!("jour en double : {name}"));
                }
                days[at] = true;
            }
            days
        }
    };
    Ok(Rule {
        times: times.into_iter().collect(),
        days,
    })
}

/// `HH:MM`, 24 hours, two digits each: nothing else is read as a time.
fn time(text: &str) -> Result<NaiveTime, String> {
    let invalid = || format!("heure invalide {text:?} : HH:MM attendu");
    let bytes = text.as_bytes();
    if !text.is_ascii() || bytes.len() != 5 || bytes[2] != b':' {
        return Err(invalid());
    }
    let number = |part: &str| {
        part.bytes()
            .all(|b| b.is_ascii_digit())
            .then(|| part.parse::<u32>().ok())
            .flatten()
    };
    let (Some(hour), Some(minute)) = (number(&text[..2]), number(&text[3..])) else {
        return Err(invalid());
    };
    NaiveTime::from_hms_opt(hour, minute, 0)
        .filter(|_| hour < 24 && minute < 60)
        .ok_or_else(invalid)
}

/// What a window reads of the schedules (`harness_schedules`): each entry as written,
/// with what the host kept of its runs when that state is about this very entry.
pub(crate) fn view(data_dir: &Path) -> escape_rpc::modules::Schedules {
    use escape_rpc::modules::{FileState, ScheduleRun, ScheduleView, SchedulesSave};
    let file = data_dir.join(SCHEDULES_FILE);
    let (state, reason, entries) = match std::fs::read(&file) {
        Err(e) if e.kind() == ErrorKind::NotFound => (FileState::Absent, None, Vec::new()),
        Err(e) => (
            FileState::Refused,
            Some(unreadable(&file, &e.to_string())),
            Vec::new(),
        ),
        Ok(data) => match parse(&data) {
            Err(reason) => (
                FileState::Refused,
                Some(unreadable(&file, &reason)),
                Vec::new(),
            ),
            // Checked: the same bytes read as the window's own shape of an entry.
            Ok(checked) => match serde_json::from_slice::<SchedulesSave>(&data) {
                Ok(written) => (
                    FileState::Ready,
                    None,
                    written.schedules.into_iter().zip(checked).collect(),
                ),
                Err(e) => (
                    FileState::Refused,
                    Some(unreadable(&file, &e.to_string())),
                    Vec::new(),
                ),
            },
        },
    };
    let kept = super::state::peek(data_dir).unwrap_or_default();
    let schedules = entries
        .into_iter()
        .map(|(entry, checked)| {
            // A state of another digest is about an entry that changed since.
            let run = kept
                .get(&entry.id)
                .filter(|kept| kept.digest == checked.digest)
                .map(|kept| ScheduleRun {
                    since_ms: kept.since.timestamp_millis(),
                    last_slot_ms: kept.last_slot.map(|slot| slot.timestamp_millis()),
                    last_task: kept.last_task.clone(),
                    failures: kept.failures,
                    disabled: kept.disabled.clone(),
                });
            ScheduleView { entry, run }
        })
        .collect();
    escape_rpc::modules::Schedules {
        file: file.display().to_string(),
        state,
        reason,
        schedules,
        max_schedules: MAX_SCHEDULES,
        min_every_minutes: MIN_EVERY_MINUTES,
        max_every_minutes: MAX_EVERY_MINUTES,
        max_failures: super::MAX_FAILURES,
    }
}

/// Replaces the schedules with `entries`, checked whole by [`parse`] first. The loop
/// reads the file again at its next tick; an entry that changed starts over, as when
/// the file is edited by hand. A file that did not read is kept beside the new one.
pub(crate) fn save(
    data_dir: &Path,
    entries: &[escape_rpc::modules::ScheduleEntry],
) -> Result<(), String> {
    let body = serde_json::to_vec_pretty(&serde_json::json!({ "schedules": entries }))
        .map_err(|e| e.to_string())?;
    parse(&body)?;
    let file = data_dir.join(SCHEDULES_FILE);
    let readable = match std::fs::read(&file) {
        Ok(data) => parse(&data).is_ok(),
        Err(_) => true,
    };
    crate::modules::replace(&file, &body, readable)
}
