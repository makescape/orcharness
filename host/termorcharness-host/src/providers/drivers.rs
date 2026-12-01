//! API drivers switched off on a machine (`api-drivers.json`): a driver billed to the API
//! (OpenRouter) that the user does not want offered, whatever its connections. Its
//! instances keep their keys and their own `enabled`; while the driver is off, the
//! window does not offer it (`enabled: false` in `harness_engines`) and no engine starts
//! on it ([`super::Bound::identity`]). Drivers with a program of their own are turned off
//! by their connections, or by their settings (native OpenCode), never here.
//!
//! An unreadable file counts every API driver as off, with its reason: never an engine
//! started on a driver the user may have switched off.
use crate::engines::EngineChoice;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeSet;
use std::path::Path;
use std::sync::Mutex;

const FILE: &str = "api-drivers.json";
/// A larger file is not one termorcharness wrote.
const MAX_BYTES: u64 = 16 * 1024;
static WRITE: Mutex<()> = Mutex::new(());

#[derive(Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Settings {
    #[serde(default)]
    disabled: BTreeSet<String>,
}

fn load(data_dir: &Path) -> Result<Settings, String> {
    let path = data_dir.join(FILE);
    match std::fs::metadata(&path) {
        Ok(meta) if meta.len() > MAX_BYTES => {
            return Err(format!("{} trop volumineux", path.display()))
        }
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Settings::default()),
        Err(e) => return Err(format!("{} illisible : {e}", path.display())),
    }
    let bytes = std::fs::read(&path).map_err(|e| format!("{} illisible : {e}", path.display()))?;
    serde_json::from_slice(&bytes).map_err(|e| {
        format!(
            "{} illisible (ligne {}, colonne {})",
            path.display(),
            e.line(),
            e.column()
        )
    })
}

/// Why no engine starts on `driver` now, if it is an API driver switched off here (or
/// the file saying so cannot be read); `None` for any other driver.
pub(crate) fn refusal(data_dir: &Path, driver: EngineChoice) -> Option<String> {
    if !driver.is_api() {
        return None;
    }
    match load(data_dir) {
        Ok(settings) if settings.disabled.contains(driver.id()) => Some(format!(
            "fournisseur {} désactivé sur cette machine",
            driver.name()
        )),
        Ok(_) => None,
        Err(reason) => Some(format!(
            "fournisseur {} tenu pour désactivé : {reason}",
            driver.name()
        )),
    }
}

/// Marks each API driver of the registry the window reads (`harness_engines`) with
/// `enabled`; the other entries are left as they are.
pub(crate) fn describe(data_dir: &Path, engines: &mut Value) -> Result<(), String> {
    let settings = load(data_dir);
    if let Err(reason) = &settings {
        eprintln!("[termorcharness] {reason} : fournisseurs API tenus pour désactivés");
    }
    for entry in engines
        .as_array_mut()
        .ok_or("registre des moteurs illisible")?
    {
        if entry["api"] != true {
            continue;
        }
        let id = entry["id"].as_str().unwrap_or_default();
        let on = settings
            .as_ref()
            .is_ok_and(|settings| !settings.disabled.contains(id));
        entry["enabled"] = Value::Bool(on);
    }
    Ok(())
}

/// Switches `driver` on or off on this machine. Only an API driver: refused for any
/// other, which its connections or settings turn off. Running turns are not stopped;
/// the refusal applies at the next start of an engine.
pub(crate) fn set(data_dir: &Path, driver: EngineChoice, enabled: bool) -> Result<(), String> {
    if !driver.is_api() {
        return Err(format!(
            "{} se désactive par ses connexions, pas comme fournisseur",
            driver.name()
        ));
    }
    let _write = WRITE
        .lock()
        .map_err(|_| "réglage des fournisseurs verrouillé")?;
    // An unreadable file is reported, never replaced: it may hold other drivers.
    let mut settings = load(data_dir)?;
    let changed = if enabled {
        settings.disabled.remove(driver.id())
    } else {
        settings.disabled.insert(driver.id().to_owned())
    };
    if !changed {
        return Ok(());
    }
    let mut tmp = tempfile::NamedTempFile::new_in(data_dir).map_err(|e| e.to_string())?;
    termorcharness_platform::restrict_file(tmp.path()).map_err(|e| e.to_string())?;
    use std::io::Write;
    tmp.write_all(&serde_json::to_vec_pretty(&settings).map_err(|e| e.to_string())?)
        .map_err(|e| e.to_string())?;
    tmp.as_file().sync_all().map_err(|e| e.to_string())?;
    tmp.persist(data_dir.join(FILE))
        .map_err(|e| e.error.to_string())?;
    Ok(())
}

impl crate::HarnessHost {
    /// Switches an API driver on or off on this machine, then gives the registry as
    /// `harness_engines` does, so that the window shows the new state at once.
    pub fn driver_enable(&self, driver: &str, enabled: bool) -> Result<Value, String> {
        let data_dir = &self.ready_ref()?.data_dir;
        set(data_dir, self.engine_named(driver)?, enabled)?;
        self.engine_descriptors()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn openrouter() -> EngineChoice {
        EngineChoice::parse("openrouter").unwrap()
    }

    #[test]
    fn an_api_driver_switched_off_is_refused_until_switched_on_again() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(refusal(dir.path(), openrouter()), None);
        set(dir.path(), openrouter(), false).unwrap();
        let refused = refusal(dir.path(), openrouter()).unwrap();
        assert!(refused.contains("OpenRouter désactivé"), "{refused}");
        // Twice the same choice changes nothing.
        set(dir.path(), openrouter(), false).unwrap();
        set(dir.path(), openrouter(), true).unwrap();
        assert_eq!(refusal(dir.path(), openrouter()), None);
    }

    #[test]
    fn a_driver_with_a_program_is_never_switched_off_here() {
        let dir = tempfile::tempdir().unwrap();
        let codex = EngineChoice::parse("codex").unwrap();
        let refused = set(dir.path(), codex, false).unwrap_err();
        assert!(refused.contains("ses connexions"), "{refused}");
        assert!(!dir.path().join(FILE).exists());
        assert_eq!(refusal(dir.path(), codex), None);
    }

    #[test]
    fn an_unreadable_file_holds_api_drivers_off_and_is_never_overwritten() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join(FILE), b"{ pas du json").unwrap();
        let refused = refusal(dir.path(), openrouter()).unwrap();
        assert!(refused.contains("tenu pour désactivé"), "{refused}");
        assert!(set(dir.path(), openrouter(), true).is_err());
        assert_eq!(
            std::fs::read(dir.path().join(FILE)).unwrap(),
            b"{ pas du json"
        );
        let mut engines = serde_json::to_value(crate::engines::descriptors()).unwrap();
        describe(dir.path(), &mut engines).unwrap();
        let api = engines
            .as_array()
            .unwrap()
            .iter()
            .find(|e| e["id"] == "openrouter")
            .unwrap();
        assert_eq!(api["enabled"], false);
    }

    #[test]
    fn the_registry_says_which_api_drivers_are_on() {
        let dir = tempfile::tempdir().unwrap();
        let read = |dir: &Path| {
            let mut engines = serde_json::to_value(crate::engines::descriptors()).unwrap();
            describe(dir, &mut engines).unwrap();
            engines
        };
        let engines = read(dir.path());
        for entry in engines.as_array().unwrap() {
            let expected = if entry["api"] == true {
                Value::Bool(true)
            } else {
                Value::Null
            };
            assert_eq!(entry["enabled"], expected, "{}", entry["id"]);
        }
        set(dir.path(), openrouter(), false).unwrap();
        let engines = read(dir.path());
        let api = engines
            .as_array()
            .unwrap()
            .iter()
            .find(|e| e["id"] == "openrouter")
            .unwrap();
        assert_eq!(api["enabled"], false);
    }
}
