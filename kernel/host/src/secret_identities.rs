//! The values of the secret broker's identities (flag `secrets.broker`, orcharness-kernel-core
//! `harness::secret_broker`), in the machine's vault: the one that keeps the instances'
//! API keys (keychain on macOS, else private files), under `secret-identity-<name>`.
//!
//! The harness reads them through [`VaultStore`]; the CLI stores, removes and lists them
//! ([`store`], [`remove`], [`list`]). A value is only stored for an identity that
//! `secret-identities.json` declares, is never shown back, and is never shorter than the
//! masking can see (it must be maskable in every answer and every output).
use crate::providers::vault::Vault;
use orcharness_kernel_core::engine_env::SecretValue;
use orcharness_kernel_core::harness::{secret_identity_reference, SecretIdentities, SecretStore};
use orcharness_kernel_core::secret_values::forms::MIN_FORM_CHARS;
use std::path::Path;

/// The machine's vault as the secret broker reads it.
#[derive(Debug)]
pub(crate) struct VaultStore(pub(crate) Vault);

impl SecretStore for VaultStore {
    fn get(&self, reference: &str) -> Result<Option<SecretValue>, String> {
        self.0.get(reference)
    }

    fn contains(&self, reference: &str) -> Result<bool, String> {
        self.0.contains(reference)
    }
}

/// A declared identity, and whether the vault holds its value (never the value).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IdentityState {
    /// Human-readable identity name used in tool requests.
    pub name: String,
    /// Hosts the identity is allowed to be used with.
    pub hosts: Vec<String>,
    /// `Ok(true)` when a value is stored; an unreadable vault says why.
    pub stored: Result<bool, String>,
}

/// The identities `secret-identities.json` declares, in its order, each with whether a
/// value is stored. An absent or malformed file is the broker's own refusal.
pub fn list(data_dir: &Path, vault: &Vault) -> Result<Vec<IdentityState>, String> {
    let identities = SecretIdentities::read(data_dir)?;
    Ok(identities
        .names()
        .into_iter()
        .filter_map(|name| identities.get(name))
        .map(|identity| IdentityState {
            name: identity.name.clone(),
            hosts: identity.hosts.iter().map(ToString::to_string).collect(),
            stored: vault.contains(&secret_identity_reference(&identity.name)),
        })
        .collect())
}

/// Keeps `value` as the credential of `name`, replacing the one stored. Refused for an
/// identity the file does not declare, and for a value the masking could not hide.
pub fn store(
    data_dir: &Path,
    vault: &Vault,
    name: &str,
    value: &SecretValue,
) -> Result<(), String> {
    declared(data_dir, name)?;
    if value.expose().chars().count() < MIN_FORM_CHARS {
        return Err(format!(
            "value of {name} too short ({MIN_FORM_CHARS} characters at least): it could not be masked"
        ));
    }
    if value.expose().trim() != value.expose() {
        return Err(format!(
            "value of {name}: spaces at the start or the end, refused rather than altered"
        ));
    }
    vault.put(&secret_identity_reference(name), value)
}

/// Refused unless `secret-identities.json` declares `name`, naming those it declares.
pub fn declared(data_dir: &Path, name: &str) -> Result<(), String> {
    let identities = SecretIdentities::read(data_dir)?;
    if identities.get(name).is_some() {
        return Ok(());
    }
    let names = identities.names();
    Err(match names.is_empty() {
        true => format!("identity {name} not declared: the file declares none"),
        false => format!(
            "identity {name} not declared in secret-identities.json (declared: {})",
            names.join(", ")
        ),
    })
}

/// Takes the value of `name` out of the vault; false when there was none. A name the
/// file no longer declares is accepted: removing is how its value is cleaned up.
pub fn remove(vault: &Vault, name: &str) -> Result<bool, String> {
    vault.remove(&secret_identity_reference(name))
}

fn vault_name(vault: &Vault) -> &'static str {
    match vault.backend() {
        crate::providers::vault::Backend::Keychain => "keychain",
        crate::providers::vault::Backend::File => "file",
    }
}

/// What a window reads of the identities (`harness_secret_identities`): each as
/// declared and whether the vault holds its value. Never a value.
fn view(data_dir: &Path, vault: &Vault) -> orcharness_rpc::modules::SecretIdentities {
    use orcharness_rpc::modules::{FileState, SecretIdentityEntry, SecretIdentityView};
    let file = data_dir.join(orcharness_kernel_core::harness::SECRET_IDENTITIES_FILE);
    let (state, reason, identities) = match SecretIdentities::read(data_dir) {
        Err(_) if !file.exists() => (FileState::Absent, None, Vec::new()),
        Err(reason) => (FileState::Refused, Some(reason), Vec::new()),
        Ok(identities) => {
            let views = identities
                .names()
                .into_iter()
                .filter_map(|name| identities.get(name))
                .map(|identity| {
                    let stored = vault.contains(&secret_identity_reference(&identity.name));
                    SecretIdentityView {
                        entry: SecretIdentityEntry {
                            name: identity.name.clone(),
                            hosts: identity.hosts.iter().map(ToString::to_string).collect(),
                            // As its file writes it: `Name: text{secret}text`.
                            header: format!("{:?}", identity.header),
                        },
                        stored: stored.as_ref().is_ok_and(|stored| *stored),
                        vault_error: stored.err(),
                    }
                })
                .collect();
            (FileState::Ready, None, views)
        }
    };
    orcharness_rpc::modules::SecretIdentities {
        file: file.display().to_string(),
        state,
        reason,
        identities,
        vault: vault_name(vault).to_owned(),
    }
}

impl crate::HarnessHost {
    fn broker(&self) -> Result<(std::path::PathBuf, Vault), String> {
        let ready = self.ready_ref()?;
        crate::modules::require(
            &ready.flags,
            orcharness_kernel_core::flags::Flag::SecretsBroker,
            "secrets broker",
        )?;
        Ok((ready.data_dir.clone(), Vault::for_machine(&ready.data_dir)))
    }

    /// The identities of this machine, for a window.
    pub fn secret_identities(&self) -> Result<orcharness_rpc::modules::SecretIdentities, String> {
        let (data_dir, vault) = self.broker()?;
        Ok(view(&data_dir, &vault))
    }

    /// Replaces the declared identities, checked whole by the broker's own parser
    /// first. The value of an identity that is no longer declared is taken out of the
    /// vault: nothing could use it any more, and it must not outlive its declaration.
    pub fn save_secret_identities(
        &self,
        save: orcharness_rpc::modules::SecretIdentitiesSave,
    ) -> Result<orcharness_rpc::modules::SecretIdentities, String> {
        let (data_dir, vault) = self.broker()?;
        let body = serde_json::to_string_pretty(
            &serde_json::json!({ "version": 1, "identities": save.identities }),
        )
        .map_err(|e| e.to_string())?;
        let declared = SecretIdentities::parse(&body)?;
        let file = data_dir.join(orcharness_kernel_core::harness::SECRET_IDENTITIES_FILE);
        let before = SecretIdentities::read(&data_dir);
        let readable = before.is_ok() || !file.exists();
        crate::modules::replace(&file, body.as_bytes(), readable)?;
        let mut left = Vec::new();
        for name in before.iter().flat_map(SecretIdentities::names) {
            if declared.get(name).is_none() {
                if let Err(error) = remove(&vault, name) {
                    left.push(format!("{name} ({error})"));
                }
            }
        }
        if !left.is_empty() {
            return Err(format!(
                "identities saved, but the value of {} stays in the vault: remove it by hand",
                left.join(", ")
            ));
        }
        Ok(view(&data_dir, &vault))
    }

    /// Keeps the value of a declared identity in the machine's vault; never read back.
    pub fn set_secret_value(
        &self,
        set: orcharness_rpc::modules::SecretValueSet,
    ) -> Result<orcharness_rpc::modules::SecretIdentities, String> {
        let (data_dir, vault) = self.broker()?;
        store(&data_dir, &vault, &set.name, &SecretValue::new(set.value))?;
        Ok(view(&data_dir, &vault))
    }

    /// Takes the value of an identity out of the vault.
    pub fn remove_secret_value(
        &self,
        name: &str,
    ) -> Result<orcharness_rpc::modules::SecretIdentities, String> {
        let (data_dir, vault) = self.broker()?;
        remove(&vault, name)?;
        Ok(view(&data_dir, &vault))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DECLARED: &str = r#"{"version": 1, "identities": [
        {"name": "gh", "hosts": ["api.github.com"], "header": "Authorization: Bearer {secret}"},
        {"name": "corp", "hosts": ["api.corp.example:8443"], "header": "X-Api-Key: {secret}"}
    ]}"#;

    #[test]
    fn values_are_stored_for_declared_identities_only_and_never_listed() {
        let dir = tempfile::tempdir().unwrap();
        let vault = Vault::file(dir.path());
        let value = SecretValue::new("ghp-test-value-1234".into());
        // No file: the broker's own refusal, nothing written.
        let none = store(dir.path(), &vault, "gh", &value).unwrap_err();
        assert!(none.contains("no identity is declared"), "{none}");
        assert!(!dir.path().join("secrets").exists());
        std::fs::write(dir.path().join("secret-identities.json"), DECLARED).unwrap();
        let undeclared = store(dir.path(), &vault, "other", &value).unwrap_err();
        assert!(undeclared.contains("gh, corp"), "{undeclared}");
        for (short, why) in [
            ("tiny", "too short"),
            (" padded-value ", "spaces"),
            ("two\nlines-value", "control character"),
        ] {
            let refused =
                store(dir.path(), &vault, "gh", &SecretValue::new(short.into())).unwrap_err();
            assert!(refused.contains(why), "{refused}");
            assert!(
                !refused.contains(short.trim()),
                "never the value: {refused}"
            );
        }
        assert!(!vault.contains("secret-identity-gh").unwrap());

        store(dir.path(), &vault, "gh", &value).unwrap();
        assert_eq!(
            vault.get("secret-identity-gh").unwrap(),
            Some(value.clone())
        );
        let listed = list(dir.path(), &vault).unwrap();
        assert_eq!(
            listed,
            vec![
                IdentityState {
                    name: "gh".into(),
                    hosts: vec!["api.github.com".into()],
                    stored: Ok(true)
                },
                IdentityState {
                    name: "corp".into(),
                    hosts: vec!["api.corp.example:8443".into()],
                    stored: Ok(false)
                },
            ]
        );
        assert!(!format!("{listed:?}").contains(value.expose()));
        // The broker reads what was stored, through the same vault.
        let store_view = VaultStore(vault.clone());
        assert!(SecretStore::contains(&store_view, "secret-identity-gh").unwrap());

        assert!(remove(&vault, "gh").unwrap());
        assert!(!remove(&vault, "gh").unwrap(), "already gone");
        // Undeclared since: its value can still be cleaned up; a bad name cannot be a reference.
        assert!(!remove(&vault, "retired").unwrap());
        assert!(remove(&vault, "Bad Name").is_err());
    }
}
