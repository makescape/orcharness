//! `schedules-state.json`: what the host did with each schedule, so a restart neither
//! fires a slot again nor forgets one. Written whole or not at all. A state that does
//! not read is set aside and admissions stop until the state is restored or explicitly reset.
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};

pub const STATE_FILE: &str = "schedules-state.json";
const VERSION: u32 = 1;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub(crate) struct Kept {
    /// The digest of the entry this state is about; another one starts over.
    pub(crate) digest: String,
    /// When the host first saw the entry as it is: no slot before it fires.
    pub(crate) since: DateTime<Utc>,
    /// The last slot handled: fired, skipped or failed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) last_slot: Option<DateTime<Utc>>,
    /// The task of the last run started.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) last_task: Option<String>,
    /// Starts that failed in a row.
    #[serde(default)]
    pub(crate) failures: u32,
    /// Why the host stopped this schedule; changing its entry starts it again.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) disabled: Option<String>,
    /// The task being started: written before the start, cleared once it returned. Read
    /// back after a restart, it is a start the host may have died in.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) starting: Option<String>,
    /// Why a start cannot be reconciled without an operator.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) start_reason: Option<String>,
    /// Last run for which a terminal result was recorded by the scheduler.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) finished_task: Option<String>,
    /// Run whose engine start was confirmed and whose outcome must be reconciled.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) confirmed_task: Option<String>,
}

impl Kept {
    pub(crate) fn new(digest: &str, now: DateTime<Utc>) -> Self {
        Self {
            digest: digest.to_owned(),
            since: now,
            ..Self::default()
        }
    }

    /// Slots at or before it never fire.
    pub(crate) fn anchor(&self) -> DateTime<Utc> {
        self.last_slot
            .map_or(self.since, |slot| slot.max(self.since))
    }
}

#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct StateFile {
    version: u32,
    schedules: BTreeMap<String, Kept>,
}

pub(crate) fn path(data_dir: &Path) -> PathBuf {
    data_dir.join(STATE_FILE)
}

/// The state kept; empty when absent. `Err`: why it did not read, once set aside.
pub(crate) fn read(data_dir: &Path) -> Result<BTreeMap<String, Kept>, String> {
    let file = path(data_dir);
    let data = match std::fs::read(&file) {
        Ok(data) => data,
        Err(e) if e.kind() == ErrorKind::NotFound => {
            let aside = file.with_extension("json.illisible");
            if aside.exists() {
                return Err(format!("état des planifications à réconcilier : {} ; restaurer un état vérifié avant de reprendre", aside.display()));
            }
            return Ok(BTreeMap::new());
        }
        Err(e) => return Err(set_aside(&file, &e.to_string())),
    };
    match serde_json::from_slice::<StateFile>(&data) {
        Ok(state) if state.version == VERSION => Ok(state.schedules),
        Ok(state) => Err(set_aside(
            &file,
            &format!("version {} inconnue", state.version),
        )),
        Err(e) => Err(set_aside(&file, &e.to_string())),
    }
}

/// The state as kept now, for a reader that must change nothing: `None` when the file
/// is absent or does not read (the scheduler sets it aside at its next tick, not here).
pub(crate) fn peek(data_dir: &Path) -> Option<BTreeMap<String, Kept>> {
    let data = std::fs::read(path(data_dir)).ok()?;
    let state = serde_json::from_slice::<StateFile>(&data).ok()?;
    (state.version == VERSION).then_some(state.schedules)
}

/// Read-only diagnosis for the window. Never moves or resets the state file.
pub(crate) fn problem(data_dir: &Path) -> Option<String> {
    let file = path(data_dir);
    match std::fs::read(&file) {
        Ok(data) => match serde_json::from_slice::<StateFile>(&data) {
            Ok(state) if state.version == VERSION => None,
            _ => Some(format!("État des planifications illisible : {}. Restaurer un état vérifié avant de reprendre.", file.display())),
        },
        Err(error) if error.kind() == ErrorKind::NotFound => {
            let aside = file.with_extension("json.illisible");
            aside.exists().then(|| format!("État des planifications à réconcilier : {}. Restaurer un état vérifié avant de reprendre.", aside.display()))
        }
        Err(error) => Some(format!("État des planifications illisible : {error}")),
    }
}

fn set_aside(file: &Path, reason: &str) -> String {
    let aside = file.with_extension("json.illisible");
    let copied = (|| -> std::io::Result<()> {
        let mut source = std::fs::File::open(file)?;
        let mut target = termorcharness_platform::private_file(
            std::fs::OpenOptions::new().write(true).create_new(true),
        )
        .open(&aside)?;
        let result = std::io::copy(&mut source, &mut target).and_then(|_| target.sync_all());
        drop(target);
        if result.is_err() {
            let _ = std::fs::remove_file(&aside);
        }
        result?;
        #[cfg(unix)]
        std::fs::File::open(file.parent().unwrap_or_else(|| Path::new(".")))?.sync_all()?;
        Ok(())
    })();
    let moved = match copied {
        Ok(()) => format!("copié dans {}", aside.display()),
        Err(e) => format!("copie indisponible : {e}"),
    };
    format!(
        "{} illisible ({reason}, {moved}) : planifications suspendues jusqu’à réconciliation",
        file.display()
    )
}

/// Written whole or not at all, private to the user.
pub(crate) fn write(data_dir: &Path, schedules: &BTreeMap<String, Kept>) -> std::io::Result<()> {
    std::fs::create_dir_all(data_dir)?;
    let file = path(data_dir);
    let partial = file.with_extension(format!("json.{}.tmp", std::process::id()));
    let body = serde_json::to_vec_pretty(&StateFile {
        version: VERSION,
        schedules: schedules.clone(),
    })?;
    let written = (|| {
        let mut out = termorcharness_platform::private_file(
            std::fs::OpenOptions::new()
                .write(true)
                .create(true)
                .truncate(true),
        )
        .open(&partial)?;
        out.write_all(&body)?;
        out.sync_all()?;
        drop(out);
        std::fs::rename(&partial, &file)?;
        #[cfg(unix)]
        std::fs::File::open(data_dir)?.sync_all()?;
        Ok(())
    })();
    if written.is_err() {
        let _ = std::fs::remove_file(&partial);
    }
    written
}
