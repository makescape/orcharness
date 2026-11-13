//! `schedules-state.json`: what the host did with each schedule, so a restart neither
//! fires a slot again nor forgets one. Written whole or not at all. A state that does
//! not read is set aside and every schedule starts over from now: a run may be lost,
//! never fired in a burst.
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
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(BTreeMap::new()),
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

fn set_aside(file: &Path, reason: &str) -> String {
    let aside = file.with_extension("json.illisible");
    let moved = match std::fs::rename(file, &aside) {
        Ok(()) => format!("mis de côté dans {}", aside.display()),
        Err(e) => format!("non déplacé : {e}"),
    };
    format!(
        "{} illisible ({reason}, {moved}) : chaque planification repart de maintenant",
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
        let mut out = escape_platform::private_file(
            std::fs::OpenOptions::new()
                .write(true)
                .create(true)
                .truncate(true),
        )
        .open(&partial)?;
        out.write_all(&body)?;
        out.sync_all()?;
        drop(out);
        std::fs::rename(&partial, &file)
    })();
    if written.is_err() {
        let _ = std::fs::remove_file(&partial);
    }
    written
}
