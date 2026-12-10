//! An instance's environment: the variables its driver declares (`InstanceSpec.env`),
//! each a literal or a reference to the machine's vault ([`super::vault`]). An API key
//! is always a reference, and an instance whose key the vault does not hold is
//! unavailable: never a key inherited from orcharness's own environment instead.
//!
//! At launch, [`resolve_env`] reads the vault; the engine gets the values last, after
//! its environment is cleaned (`ClaudeConfig::secret_env`), and [`mask_for_task`] makes
//! them known to the harness first, so that they are masked like the values of a
//! `.env` and taint the task when masked.
use super::model::{AuthMethod, Home, Instance};
use super::vault::{check_reference, Vault};
use crate::engines::EngineChoice;
use orcharness_kernel_core::engine_env::SecretValue;
use orcharness_kernel_core::{Harness, Task};
use std::path::Path;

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
                "variable {name} refused for {}: only those its engine declares go through",
                engine.name()
            ));
        }
        if var.value.is_some() == var.secret.is_some() {
            return Err(format!(
                "variable {name}: a value or a secret, one of the two"
            ));
        }
        if !SECRET_VARS.contains(&name) {
            continue;
        }
        if var.value.is_some() {
            return Err(format!(
                "variable {name}: a key is not written in providers.json, only in the machine's vault"
            ));
        }
        if instance.auth != AuthMethod::ApiKey {
            return Err(format!(
                "variable {name}: an API key only serves an \"API key\" instance"
            ));
        }
        keys += 1;
    }
    if instance.auth == AuthMethod::ApiKey {
        if keys != 1 {
            return Err(format!(
                "an \"API key\" instance of {} has one key and only one",
                engine.name()
            ));
        }
        if instance.home == Home::Borrowed {
            return Err("an \"API key\" instance does not borrow the CLI's login".into());
        }
    }
    for var in &instance.environment {
        let Some(reference) = &var.secret else {
            continue;
        };
        check_reference(reference)?;
        if !vault.contains(reference)? {
            return Err(format!(
                "{}: key missing from the machine's vault",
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
        return Err("instance disabled".into());
    }
    let vault = Vault::for_machine(data_dir);
    check(engine, instance, &vault)?;
    let mut resolved = Vec::new();
    for var in &instance.environment {
        let value = match (&var.value, &var.secret) {
            (Some(value), None) => SecretValue::new(value.clone()),
            (None, Some(reference)) => vault
                .get(reference)?
                .ok_or_else(|| format!("{}: key missing from the machine's vault", var.name))?,
            _ => {
                return Err(format!(
                    "variable {}: a value or a secret, one of the two",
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
