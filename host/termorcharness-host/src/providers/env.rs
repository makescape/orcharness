//! An instance's environment: the variables its driver declares (`InstanceSpec.env`),
//! each a literal or a reference to the machine's vault ([`super::vault`]). An API key
//! is always a reference, and an instance whose key the vault does not hold is
//! unavailable: never a key inherited from termorcharness's own environment instead.
//!
//! At launch, [`resolve_env`] reads the vault; the engine gets the values last, after
//! its environment is cleaned (`ClaudeConfig::secret_env`), and [`mask_for_task`] makes
//! them known to the harness first, so that they are masked like the values of a
//! `.env` and taint the task when masked.
use super::model::{AuthMethod, Home, Instance};
use super::vault::{check_reference, Vault};
use crate::engines::EngineChoice;
use std::path::Path;
use termorcharness_core::engine_env::SecretValue;
use termorcharness_core::{Harness, Task};

/// The variables that are always secrets: an instance gives them by reference to the
/// vault, never as a value in `providers.json`, and only with [`AuthMethod::ApiKey`].
pub const SECRET_VARS: &[&str] = &[
    "ANTHROPIC_API_KEY",
    "OPENAI_API_KEY",
    "OPENROUTER_API_KEY",
    super::declarative::KEY_VAR,
];

/// Why `instance` cannot start an engine because of its environment, if it cannot.
/// Asks the vault whether each secret is there, without reading it.
pub(super) fn check(
    engine: EngineChoice,
    instance: &Instance,
    vault: &Vault,
) -> Result<(), String> {
    let spec = engine.instances();
    let mut keys = 0;
    for var in &instance.environment {
        let name = var.name.as_str();
        if !spec.env.contains(&name) {
            return Err(format!(
                "variable {name} refusée pour {} : seules celles que son moteur déclare passent",
                engine.name()
            ));
        }
        if var.value.is_some() == var.secret.is_some() {
            return Err(format!(
                "variable {name} : une valeur ou un secret, l’un des deux"
            ));
        }
        if !SECRET_VARS.contains(&name) {
            continue;
        }
        if var.value.is_some() {
            return Err(format!(
                "variable {name} : une clé ne s’écrit pas dans providers.json, seulement dans le coffre de la machine"
            ));
        }
        if instance.auth != AuthMethod::ApiKey {
            return Err(format!(
                "variable {name} : une clé d’API ne sert qu’à une instance « clé d’API »"
            ));
        }
        keys += 1;
    }
    if instance.auth == AuthMethod::ApiKey {
        if keys != 1 {
            return Err(format!(
                "une instance « clé d’API » de {} a une clé et une seule",
                engine.name()
            ));
        }
        if instance.home == Home::Borrowed {
            return Err("une instance « clé d’API » n’emprunte pas le login du CLI".into());
        }
    }
    for var in &instance.environment {
        let Some(reference) = &var.secret else {
            continue;
        };
        check_reference(reference)?;
        if !vault.contains(reference)? {
            return Err(format!(
                "{} : clé absente du coffre de la machine",
                var.name
            ));
        }
    }
    Ok(())
}

/// The variables `instance` gives its engine, values read from the vault of the machine
/// whose data directory is `data_dir`. Refused when the instance's environment is not
/// valid, when it is disabled, or when a secret is absent or unreadable: an engine never
/// starts on another identity than its instance's.
pub fn resolve_env(
    data_dir: &Path,
    instance: &Instance,
) -> Result<Vec<(String, SecretValue)>, String> {
    let engine = EngineChoice::parse_on(&instance.driver, data_dir)?;
    if !instance.enabled {
        return Err("instance désactivée".into());
    }
    let vault = Vault::for_machine(data_dir);
    check(engine, instance, &vault)?;
    let mut resolved = Vec::new();
    for var in &instance.environment {
        let value = match (&var.value, &var.secret) {
            (Some(value), None) => SecretValue::new(value.clone()),
            (None, Some(reference)) => vault
                .get(reference)?
                .ok_or_else(|| format!("{} : clé absente du coffre de la machine", var.name))?,
            _ => {
                return Err(format!(
                    "variable {} : une valeur ou un secret, l’un des deux",
                    var.name
                ))
            }
        };
        resolved.push((var.name.clone(), value));
    }
    Ok(resolved)
}

/// Makes the secret values of `resolved` (those `instance` takes from the vault) known
/// to the harness for `task`, before its engine starts: masked in every event and in
/// what reaches the model, a masking taints the task and names the variable. To call at
/// every opening of the task and every start of its engine: the harness keeps them in
/// memory only.
pub fn mask_for_task(
    harness: &Harness,
    task: &mut Task,
    instance: &Instance,
    resolved: &[(String, SecretValue)],
) -> Result<(), String> {
    for var in instance.environment.iter().filter(|v| v.secret.is_some()) {
        let values = resolved
            .iter()
            .filter(|(name, _)| *name == var.name)
            .map(|(_, value)| value);
        harness
            .add_known_secrets(task, &var.name, values)
            .map_err(|e| e.to_string())?;
    }
    Ok(())
}
